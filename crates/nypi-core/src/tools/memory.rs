//! `memory`: the agent's access to long-term memory (nypi-vault/src/episodic.rs, as `nypi_core::memory`): remember, recall,
//! update, forget. The guard blocks writing the memory log any other way.
//!
//! A memory's vector is waited for at most `INLINE_EMBED_WAIT` (decision D105): a slow
//! embedding source must not hold up the turn that remembers. Past that, the memory is written
//! at once without one (found by keywords meanwhile), and the vector is added when it comes,
//! unless the memory was forgotten or changed since. A vector the process does not live to add
//! is made by the backfill at the next start.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use nypi_ai::embeddings::{EmbedKind, Embeddings};
use serde_json::{Value, json};

use crate::ledger::TaskId;
use crate::memory::{
    Emotion, Hit, MemoryEvent, MemoryKind, MemoryStore, NewMemory, Provenance, RetrievalWeights, embedding_text, now,
};

const DEFAULT_RECALL: usize = 8;
const MAX_RECALL: usize = 20;
/// How long `remember` and `update` wait for a memory's vector before writing it without one.
const INLINE_EMBED_WAIT: Duration = Duration::from_millis(250);

/// A vector with the model that made it.
type Embedding = (String, Vec<f32>);
type InFlight = tokio::task::JoinHandle<anyhow::Result<Embedding>>;

/// What the inline wait for a memory's vector came to.
enum Embedded {
    /// Finished in time (a vector, or why there is none), or nothing to embed with.
    Now(Option<Embedding>, Option<String>),
    /// Still running: the memory is written without it and the vector added when it comes.
    Later(InFlight),
}

pub struct MemoryTool {
    pub store: Arc<MemoryStore>,
    pub embeddings: Option<Arc<Embeddings>>,
    pub weights: RetrievalWeights,
    pub agent: String,
    pub session: String,
    pub task: Arc<Mutex<Option<TaskId>>>,
}

#[async_trait]
impl Tool for MemoryTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory".into(),
            description: "Your long-term memory, which outlives sessions. recall: search it (do this before \
                answering anything about the user, the people in their life, past decisions, or earlier work). \
                remember: store a durable fact, preference, decision, person, event, or commitment the user shares, \
                in one self-contained sentence, with tags that will help find it later (synonyms, other languages, \
                names); rate importance, set emotion when it carried feeling (a loss, a fear, a joy), and mark it \
                sensitive when it concerns health, money, loss, or conflict. Recall ranks by relevance first, then \
                importance, emotional intensity, and recent use. Relevant memories are also attached to messages \
                automatically (<recalled-memories>). update or forget a memory that changed or was wrong. Never store passwords, keys, or other \
                secrets."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["recall", "remember", "update", "forget"] },
                    "query": { "type": "string", "description": "What to look for (recall)" },
                    "limit": { "type": "integer", "description": "How many memories to return (recall, default 8)" },
                    "text": { "type": "string", "description": "The memory, as one self-contained sentence" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "kind": { "type": "string", "enum": ["fact", "preference", "decision", "event", "person", "commitment"] },
                    "importance": { "type": "number", "description": "0 to 1; 0.5 is ordinary" },
                    "emotion": {
                        "type": "object",
                        "description": "How it felt to the user, when it mattered emotionally (remember, update)",
                        "properties": {
                            "valence": { "type": "number", "description": "-1 painful to 1 joyful" },
                            "arousal": { "type": "number", "description": "0 calm to 1 intense" }
                        }
                    },
                    "sensitive": {
                        "type": "boolean",
                        "description": "Health, money, loss, conflict: never brought up unasked in a light moment"
                    },
                    "id": { "type": "string", "description": "Memory id (update, forget)" },
                    "reason": { "type": "string", "description": "Why it is forgotten (forget)" }
                }
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let text = |key: &str| args[key].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let tags: Option<Vec<String>> =
            args["tags"].as_array().map(|t| t.iter().filter_map(|v| v.as_str().map(str::to_string)).collect());
        let sensitive = args["sensitive"].as_bool();
        let emotion = args["emotion"].is_object().then(|| Emotion {
            valence: args["emotion"]["valence"].as_f64().unwrap_or(0.0),
            arousal: args["emotion"]["arousal"].as_f64().unwrap_or(0.0),
        });
        Ok(match args["action"].as_str().unwrap_or_default() {
            "recall" => {
                let Some(query) = text("query") else { return Ok(ToolOutput::error("recall needs a `query`")) };
                let limit = args["limit"].as_u64().map_or(DEFAULT_RECALL, |n| n as usize).clamp(1, MAX_RECALL);
                // A lookup of chat's waits briefly, then matches by words (decision D114).
                let wait = args[nypi_vault::tools::QUERY_WAIT_ARG].as_u64().map(std::time::Duration::from_millis);
                let (vector, note) = match wait {
                    Some(wait) => match tokio::time::timeout(wait, self.embed(&query, EmbedKind::Query)).await {
                        Ok(embedded) => embedded,
                        Err(_) => (None, Some("embedding took too long".to_string())),
                    },
                    None => self.embed(&query, EmbedKind::Query).await,
                };
                let query_embedding = vector.as_ref().map(|(model, v)| (model.as_str(), v.as_slice()));
                let hits = self.store.search(&query, limit, query_embedding, &self.weights);
                let mut out = render(&hits);
                if let Some(note) = note {
                    out.push_str(&format!("\n({note}; matched by keywords only)"));
                }
                ToolOutput::text(out)
            }
            "remember" => {
                let Some(memory) = text("text") else {
                    return Ok(ToolOutput::error("remember needs the memory as `text`"));
                };
                let tag_texts = tags.iter().flatten().map(String::as_str);
                if let Some(refused) = super::raw_secret_refusal("The memory", tag_texts.chain([memory.as_str()])) {
                    return Ok(refused);
                }
                let normalized = memory.to_lowercase();
                if let Some(existing) = self.store.load().into_iter().find(|m| m.text.to_lowercase() == normalized) {
                    return Ok(ToolOutput::text(format!("Already remembered as {}.", existing.id)));
                }
                let tags = tags.unwrap_or_default();
                let kind = args["kind"].as_str().and_then(MemoryKind::parse).unwrap_or_default();
                let importance = args["importance"].as_f64().unwrap_or(0.5);
                let embedded_text = embedding_text(&memory, &tags);
                let (embedding, note, later) = match self.embed_document(embedded_text.clone()).await {
                    Embedded::Now(embedding, note) => (embedding, note, None),
                    Embedded::Later(task) => (None, None, Some(task)),
                };
                let provenance = Provenance {
                    session: Some(self.session.clone()),
                    task: self.task.lock().unwrap().as_ref().map(|t| t.0.clone()),
                    by: self.agent.clone(),
                };
                let id = self.store.add(NewMemory {
                    text: memory,
                    tags,
                    kind,
                    importance,
                    provenance,
                    emotion,
                    sensitive: sensitive.unwrap_or(false),
                    embedding,
                })?;
                if let Some(task) = later {
                    self.add_vector_later(id.clone(), embedded_text, task);
                }
                let note = note.map(|n| format!(" ({n}; it is still found by keywords)")).unwrap_or_default();
                ToolOutput::text(format!("Remembered as {id}.{note}"))
            }
            "update" => {
                let Some(id) = text("id") else { return Ok(ToolOutput::error("update needs the memory `id`")) };
                let Some(current) = self.store.get(&id) else {
                    return Ok(ToolOutput::error(format!("No memory {id}")));
                };
                let new_text = text("text");
                let given = tags.iter().flatten().map(String::as_str).chain(new_text.as_deref());
                if let Some(refused) = super::raw_secret_refusal("The memory", given) {
                    return Ok(refused);
                }
                let (embedding, later) = if new_text.is_some() || tags.is_some() {
                    let text = new_text.as_deref().unwrap_or(&current.text);
                    let all_tags = tags.as_deref().unwrap_or(&current.tags);
                    let embedded_text = embedding_text(text, all_tags);
                    match self.embed_document(embedded_text.clone()).await {
                        Embedded::Now(embedding, _) => (embedding, None),
                        Embedded::Later(task) => (None, Some((embedded_text, task))),
                    }
                } else {
                    (None, None)
                };
                self.store.append(&MemoryEvent::Updated {
                    id: id.clone(),
                    at: now(),
                    text: new_text,
                    tags,
                    importance: args["importance"].as_f64(),
                    emotion,
                    sensitive,
                    embedding,
                })?;
                if let Some((embedded_text, task)) = later {
                    self.add_vector_later(id.clone(), embedded_text, task);
                }
                ToolOutput::text(format!("Updated {id}."))
            }
            "forget" => {
                let Some(id) = text("id") else { return Ok(ToolOutput::error("forget needs the memory `id`")) };
                if self.store.get(&id).is_none() {
                    return Ok(ToolOutput::error(format!("No memory {id}")));
                }
                let reason = text("reason").unwrap_or_else(|| "no reason given".into());
                self.store.append(&MemoryEvent::Forgotten { id: id.clone(), at: now(), reason })?;
                ToolOutput::text(format!("Forgot {id}."))
            }
            other => ToolOutput::error(format!("Unknown action: {other}")),
        })
    }
}

impl MemoryTool {
    /// The embedding of `text` with the model that made it, or why there is none.
    async fn embed(&self, text: &str, kind: EmbedKind) -> (Option<(String, Vec<f32>)>, Option<String>) {
        let Some(embeddings) = &self.embeddings else { return (None, None) };
        match embeddings.embed_one(text, kind).await {
            Ok(embedding) => (Some(embedding), None),
            Err(error) => (None, Some(format!("embedding failed: {error:#}"))),
        }
    }

    /// The vector of a memory's `text`, waited for at most `INLINE_EMBED_WAIT`.
    async fn embed_document(&self, text: String) -> Embedded {
        let Some(embeddings) = self.embeddings.clone() else { return Embedded::Now(None, None) };
        let mut task = tokio::spawn(async move { embeddings.embed_one(&text, EmbedKind::Document).await });
        match tokio::time::timeout(INLINE_EMBED_WAIT, &mut task).await {
            Ok(Ok(Ok(embedding))) => Embedded::Now(Some(embedding), None),
            Ok(Ok(Err(error))) => Embedded::Now(None, Some(format!("embedding failed: {error:#}"))),
            Ok(Err(error)) => Embedded::Now(None, Some(format!("embedding failed: {error}"))),
            Err(_) => Embedded::Later(task),
        }
    }

    /// Append memory `id`'s vector when `task` finishes, if the memory is still there and still
    /// reads as `embedded_text`: a later update brings a vector of its own.
    fn add_vector_later(&self, id: String, embedded_text: String, task: InFlight) {
        let store = self.store.clone();
        tokio::spawn(async move {
            let Ok(Ok(embedding)) = task.await else { return };
            let unchanged =
                store.get(&id).is_some_and(|memory| embedding_text(&memory.text, &memory.tags) == embedded_text);
            if unchanged {
                let _ = store.append(&MemoryEvent::Updated {
                    id,
                    at: now(),
                    text: None,
                    tags: None,
                    importance: None,
                    emotion: None,
                    sensitive: None,
                    embedding: Some(embedding),
                });
            }
        });
    }
}

fn render(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return "No memories match.".into();
    }
    hits.iter()
        .map(|hit| {
            let m = &hit.memory;
            let date = m.created.get(..10).unwrap_or_default();
            let tags = if m.tags.is_empty() { String::new() } else { format!(" (tags: {})", m.tags.join(", ")) };
            let feeling = m
                .emotion
                .filter(|e| e.arousal > 0.0 || e.valence != 0.0)
                .map(|e| format!(" · felt {:+.1}/{:.1}", e.valence, e.arousal))
                .unwrap_or_default();
            let sensitive = if m.is_sensitive() { " · sensitive" } else { "" };
            format!(
                "{} [{} · importance {:.1}{feeling}{sensitive} · {date} · {}] {}{tags}",
                m.id,
                m.kind.label(),
                m.importance,
                hit.factors.explain(),
                m.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
