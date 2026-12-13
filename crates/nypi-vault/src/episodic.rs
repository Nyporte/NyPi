//! Episodic long-term memory (docs/architecture.md §4.4, requirement R6; in this crate since
//! decision D77, used by the runtime as `nypi_core::memory`): durable facts, preferences,
//! decisions, and events that outlive sessions, kept in `~/.nypi/memory/memories.jsonl` as an
//! append-only event log (added, recalled, updated, forgotten). Relevance is semantic first: the
//! cosine similarity of centered embeddings (decisions D33, D112), with BM25 keyword evidence
//! over the text and the agent's tags adding to it, so names and numbers still match exactly
//! (the blend is `ranking.rs`'s, shared with the vault's index). Without a vector, keywords alone
//! decide, so memory works with no model. Ranking is gated: relevance
//! decides whether a memory counts, and importance, emotional intensity, and activation (how
//! recently and often it was used) only re-rank relevant ones (decision D31). Only the harness
//! writes the log; the agent goes through the `memory` tool.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::embed::{Embed, EmbedKind};
pub use crate::ranking::tokens;
use crate::ranking::{Blend, Corpus};

/// Recalls kept per memory for activation; older ones add almost nothing.
const RECALLS_KEPT: usize = 100;
/// Activation treats anything more recent than this as this old, so a fresh memory is not infinite.
const MIN_AGE_DAYS: f64 = 1.0 / 24.0;

/// How a memory felt: valence -1 (painful) to 1 (joyful), arousal 0 (calm) to 1 (intense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Emotion {
    pub valence: f64,
    pub arousal: f64,
}

impl Emotion {
    pub fn clamped(self) -> Self {
        Emotion { valence: self.valence.clamp(-1.0, 1.0), arousal: self.arousal.clamp(0.0, 1.0) }
    }
}

/// The weights of the gated score `R × (relevance + importance·I + emotion·E + activation·A)`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetrievalWeights {
    pub relevance: f64,
    pub importance: f64,
    pub emotion: f64,
    pub activation: f64,
    /// Keyword relevance is `s / (s + kappa)` for BM25 score `s`; kappa is about one solid match.
    pub kappa: f64,
    /// Memories with relevance below this are not returned.
    pub floor: f64,
    /// Cosine similarity of unrelated text for the embedding model; it maps to relevance 0.
    pub embedding_baseline: f64,
    /// Cosine similarity of a clearly relevant memory; it maps to relevance 1.
    pub embedding_full: f64,
    /// When a memory has a vector, keyword relevance `k` adds to semantic relevance `s` as
    /// `s + (1 - s)·keywords·k`: exact names and numbers help, but never pull a meaning down.
    pub keywords: f64,
    /// Activation time constant in days, by kind label; kinds left out keep their default.
    pub tau_days: BTreeMap<String, f64>,
}

/// How long a memory of each kind stays fresh without use: events go stale fast, preferences
/// and people barely at all.
fn default_tau_days(kind: MemoryKind) -> f64 {
    match kind {
        MemoryKind::Preference | MemoryKind::Person | MemoryKind::Decision => 365.0,
        MemoryKind::Fact | MemoryKind::Commitment => 90.0,
        MemoryKind::Event => 14.0,
    }
}

impl Default for RetrievalWeights {
    fn default() -> Self {
        RetrievalWeights {
            relevance: 0.55,
            importance: 0.20,
            emotion: 0.10,
            activation: 0.15,
            kappa: Blend::default().kappa,
            floor: 0.15,
            embedding_baseline: Blend::default().baseline,
            embedding_full: Blend::default().full,
            keywords: Blend::default().keywords,
            tau_days: BTreeMap::new(),
        }
    }
}

impl RetrievalWeights {
    /// The four weights scaled to sum to 1, so their meaning does not depend on their units.
    fn normalized(&self) -> [f64; 4] {
        let raw = [self.relevance, self.importance, self.emotion, self.activation].map(|w| w.max(0.0));
        let sum: f64 = raw.iter().sum();
        if sum <= 0.0 { [1.0, 0.0, 0.0, 0.0] } else { raw.map(|w| w / sum) }
    }

    /// How words and meaning make relevance, by these weights.
    fn blend(&self) -> Blend {
        Blend {
            kappa: self.kappa,
            baseline: self.embedding_baseline,
            full: self.embedding_full,
            keywords: self.keywords,
        }
    }

    fn tau(&self, kind: MemoryKind) -> f64 {
        self.tau_days.get(kind.label()).copied().filter(|t| *t > 0.0).unwrap_or_else(|| default_tau_days(kind))
    }
}

/// What `MemoryStore::add` stores.
#[derive(Clone, Debug, Default)]
pub struct NewMemory {
    pub text: String,
    pub tags: Vec<String>,
    pub kind: MemoryKind,
    pub importance: f64,
    pub provenance: Provenance,
    pub emotion: Option<Emotion>,
    pub sensitive: bool,
    pub embedding: Option<(String, Vec<f32>)>,
}

/// Why a memory ranked where it did (principle A2): each factor from 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Factors {
    pub relevance: f64,
    pub importance: f64,
    pub emotion: f64,
    pub activation: f64,
}

impl Factors {
    pub fn explain(&self) -> String {
        format!("R {:.2} · I {:.2} · E {:.2} · A {:.2}", self.relevance, self.importance, self.emotion, self.activation)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    #[default]
    Fact,
    Preference,
    Decision,
    Event,
    Person,
    Commitment,
}

impl MemoryKind {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "fact" => MemoryKind::Fact,
            "preference" => MemoryKind::Preference,
            "decision" => MemoryKind::Decision,
            "event" => MemoryKind::Event,
            "person" => MemoryKind::Person,
            "commitment" => MemoryKind::Commitment,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            MemoryKind::Fact => "fact",
            MemoryKind::Preference => "preference",
            MemoryKind::Decision => "decision",
            MemoryKind::Event => "event",
            MemoryKind::Person => "person",
            MemoryKind::Commitment => "commitment",
        }
    }
}

/// Where a memory came from (principle A4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Provenance {
    pub session: Option<String>,
    pub task: Option<String>,
    /// Who recorded it: the agent's name, or "user" for `nypi memory add`.
    pub by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MemoryEvent {
    Added {
        id: String,
        at: String,
        text: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        kind: MemoryKind,
        /// 0 to 1: how much it matters that this is remembered.
        #[serde(default = "default_importance")]
        importance: f64,
        #[serde(default)]
        provenance: Provenance,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emotion: Option<Emotion>,
        /// Health, money, loss, conflict, and the like: never surfaced unasked in a light moment.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sensitive: bool,
        /// Present when an embedding model was configured: (model reference, vector).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        embedding: Option<(String, Vec<f32>)>,
    },
    Updated {
        id: String,
        at: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        tags: Option<Vec<String>>,
        #[serde(default)]
        importance: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emotion: Option<Emotion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sensitive: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        embedding: Option<(String, Vec<f32>)>,
    },
    Recalled {
        id: String,
        at: String,
    },
    Forgotten {
        id: String,
        at: String,
        reason: String,
    },
}

fn default_importance() -> f64 {
    0.5
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub id: String,
    pub text: String,
    pub tags: Vec<String>,
    pub kind: MemoryKind,
    pub importance: f64,
    pub provenance: Provenance,
    pub created: String,
    pub last_recalled: Option<String>,
    pub recall_count: u32,
    pub emotion: Option<Emotion>,
    pub sensitive: bool,
    /// Recent recall times, for activation.
    #[serde(skip)]
    pub recalls: Vec<String>,
    #[serde(skip)]
    pub embedding: Option<(String, Vec<f32>)>,
}

impl Memory {
    /// Marked sensitive, or remembered as painful and intense.
    pub fn is_sensitive(&self) -> bool {
        self.sensitive || self.emotion.is_some_and(|e| e.valence <= -0.3 && e.arousal >= 0.4)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub memory: Memory,
    pub score: f64,
    pub factors: Factors,
}

pub struct MemoryStore {
    path: PathBuf,
    live: crate::jsonl::Folded<Live>,
}

/// The live memories as the log's events leave them, in the order they were added, with what
/// ranking needs of them made once rather than at every query: their parsed times, kept in step
/// with every event, and the BM25 corpus of their words, made at the first search after the words
/// changed.
#[derive(Default)]
struct Live {
    /// Shared with whoever is reading; copied only when an event arrives while someone still is.
    list: Arc<Vec<Memory>>,
    /// Where each id is in `list`.
    place: std::collections::HashMap<String, usize>,
    /// The parsed `created` and `recalls` of each memory, at the same place as in `list`.
    stamps: Arc<Vec<Stamps>>,
    /// The corpus of `list`'s documents (`document`), in `list`'s order. Emptied only when a
    /// memory comes or goes or its text or tags change: a recall, or an update of importance,
    /// emotion, sensitivity, or embedding, changes no word, so the corpus stands.
    corpus: std::sync::OnceLock<Arc<Corpus>>,
}

/// A memory's times as ranking reads them, parsed once when its event is taken in. A time that
/// does not parse stays None, which activation reads exactly as it reads the unparsed text.
#[derive(Clone, Debug, Default)]
struct Stamps {
    created: Option<chrono::DateTime<chrono::Utc>>,
    /// In the order of `Memory::recalls`, as many.
    recalls: Vec<Option<chrono::DateTime<chrono::Utc>>>,
}

fn parse_time(at: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(at).ok().map(|t| t.with_timezone(&chrono::Utc))
}

impl Stamps {
    fn of(memory: &Memory) -> Stamps {
        Stamps {
            created: parse_time(&memory.created),
            recalls: memory.recalls.iter().map(|at| parse_time(at)).collect(),
        }
    }

    /// Creation first, then each recall, the order activation sums them in.
    fn times(&self) -> impl Iterator<Item = Option<chrono::DateTime<chrono::Utc>>> + '_ {
        std::iter::once(self.created).chain(self.recalls.iter().copied())
    }
}

impl Live {
    /// The words of the memories changed: the next search makes the corpus again.
    fn words_changed(&mut self) {
        self.corpus = std::sync::OnceLock::new();
    }

    fn remove(&mut self, id: &str) {
        let Some(index) = self.place.remove(id) else { return };
        Arc::make_mut(&mut self.list).remove(index);
        Arc::make_mut(&mut self.stamps).remove(index);
        for place in self.place.values_mut().filter(|place| **place > index) {
            *place -= 1;
        }
        self.words_changed();
    }

    fn push(&mut self, memory: Memory) {
        self.place.insert(memory.id.clone(), self.list.len());
        Arc::make_mut(&mut self.stamps).push(Stamps::of(&memory));
        Arc::make_mut(&mut self.list).push(memory);
        self.words_changed();
    }

    fn get_mut(&mut self, id: &str) -> Option<(&mut Memory, &mut Stamps)> {
        let index = *self.place.get(id)?;
        let memory = Arc::make_mut(&mut self.list).get_mut(index)?;
        let stamps = Arc::make_mut(&mut self.stamps).get_mut(index)?;
        Some((memory, stamps))
    }

    /// The corpus of the memories now, made if the words changed since it was last made. Called
    /// under the fold's lock, so it is made once however many search at the same time.
    fn corpus(&self) -> Arc<Corpus> {
        self.corpus.get_or_init(|| Arc::new(corpus_of(&self.list))).clone()
    }
}

impl crate::jsonl::LogFold for Live {
    fn apply(&mut self, line: &str, _: u64) {
        take_in(self, line);
    }
}

/// Take one line of the log into the fold. Unreadable lines are skipped.
fn take_in(live: &mut Live, line: &str) {
    let Ok(event) = serde_json::from_str::<MemoryEvent>(line) else { return };
    match event {
        MemoryEvent::Added { id, at, text, tags, kind, importance, provenance, emotion, sensitive, embedding } => {
            let memory = Memory {
                id: id.clone(),
                text,
                tags,
                kind,
                importance: importance.clamp(0.0, 1.0),
                provenance,
                created: at,
                last_recalled: None,
                recall_count: 0,
                emotion: emotion.map(Emotion::clamped),
                sensitive,
                recalls: Vec::new(),
                embedding,
            };
            // Added again under the same id, it is the newer one, in the newer place.
            live.remove(&id);
            live.push(memory);
        }
        MemoryEvent::Updated { id, text, tags, importance, emotion, sensitive, embedding, .. } => {
            let mut words_changed = false;
            if let Some((memory, _)) = live.get_mut(&id) {
                if let Some(text) = text {
                    words_changed |= memory.text != text;
                    memory.text = text;
                }
                if let Some(tags) = tags {
                    words_changed |= memory.tags != tags;
                    memory.tags = tags;
                }
                if let Some(importance) = importance {
                    memory.importance = importance.clamp(0.0, 1.0);
                }
                if let Some(emotion) = emotion {
                    memory.emotion = Some(emotion.clamped());
                }
                if let Some(sensitive) = sensitive {
                    memory.sensitive = sensitive;
                }
                if embedding.is_some() {
                    memory.embedding = embedding;
                }
            }
            if words_changed {
                live.words_changed();
            }
        }
        MemoryEvent::Recalled { id, at } => {
            if let Some((memory, stamps)) = live.get_mut(&id) {
                // The parsed times follow `recalls` one for one, trimmed alike.
                stamps.recalls.push(parse_time(&at));
                memory.recalls.push(at.clone());
                if memory.recalls.len() > RECALLS_KEPT {
                    memory.recalls.remove(0);
                    stamps.recalls.remove(0);
                }
                memory.last_recalled = Some(at);
                memory.recall_count += 1;
            }
        }
        MemoryEvent::Forgotten { id, .. } => live.remove(&id),
    }
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl MemoryStore {
    pub fn new(path: PathBuf) -> Self {
        let live = crate::jsonl::Folded::shared(&path);
        MemoryStore { path, live }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Append one event, synced to disk; a partial last line from a crash is closed first.
    pub fn append(&self, event: &MemoryEvent) -> std::io::Result<()> {
        crate::jsonl::append(&self.path, event)
    }

    /// Every live memory, oldest first, as a snapshot nothing has to copy: recall happens on
    /// every message and on every pause in typing, and each memory carries a vector. Only what
    /// was appended to the log since the last look is read (jsonl.rs).
    pub fn snapshot(&self) -> std::io::Result<Arc<Vec<Memory>>> {
        self.live.read(|live| live.list.clone())
    }

    /// Every live memory, oldest first, as a copy to keep.
    pub fn load(&self) -> std::io::Result<Vec<Memory>> {
        Ok(self.snapshot()?.as_ref().clone())
    }

    pub fn get(&self, id: &str) -> std::io::Result<Option<Memory>> {
        self.live.read(|live| live.place.get(id).map(|index| live.list[*index].clone()))
    }

    /// Store a memory; returns its id.
    pub fn add(&self, memory: NewMemory) -> std::io::Result<String> {
        let id = format!("m-{}", &uuid::Uuid::now_v7().simple().to_string()[20..]);
        self.append(&MemoryEvent::Added {
            id: id.clone(),
            at: now(),
            text: memory.text.trim().to_string(),
            tags: memory.tags.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
            kind: memory.kind,
            importance: memory.importance.clamp(0.0, 1.0),
            provenance: memory.provenance,
            emotion: memory.emotion.map(Emotion::clamped),
            sensitive: memory.sensitive,
            embedding: memory.embedding,
        })?;
        Ok(id)
    }

    /// The best `limit` memories for `query`, best first. `query_embedding` blends in semantic
    /// similarity for memories embedded with the same model. Records the recall of each hit.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        query_embedding: Option<(&str, &[f32])>,
        weights: &RetrievalWeights,
    ) -> std::io::Result<Vec<Hit>> {
        let hits = self.ranked(query, limit, query_embedding, weights, chrono::Utc::now())?;
        self.record_recalls(hits.iter().map(|h| h.memory.id.as_str()));
        Ok(hits)
    }

    /// `rank` over the live memories at `now`, with the corpus and parsed times the fold keeps:
    /// the same hits, scores, and order as `rank` of a snapshot, without tokenizing every memory
    /// and parsing every time again at each query.
    fn ranked(
        &self,
        query: &str,
        limit: usize,
        query_embedding: Option<(&str, &[f32])>,
        weights: &RetrievalWeights,
        now: chrono::DateTime<chrono::Utc>,
    ) -> std::io::Result<Vec<Hit>> {
        // One look under the fold's lock, so the three agree on which memory is at which place.
        let (memories, corpus, stamps) =
            self.live.read(|live| (live.list.clone(), live.corpus(), live.stamps.clone()))?;
        let activation_of = |index: usize, tau: f64| activation_at(stamps[index].times(), tau, now);
        Ok(rank_in(&memories, &corpus, activation_of, query, limit, query_embedding, weights))
    }

    /// Embed memories that have no vector from the active embedding model (none yet, or another
    /// model's), at most `limit`, so a new or changed model covers the whole store. Returns how
    /// many were embedded.
    pub async fn backfill(&self, embeddings: &dyn Embed, limit: usize) -> anyhow::Result<usize> {
        let Some(active) = embeddings.active() else { return Ok(0) };
        let stale: Vec<Memory> = self
            .snapshot()?
            .iter()
            .filter(|m| m.embedding.as_ref().is_none_or(|(model, _)| *model != active))
            .take(limit)
            .cloned()
            .collect();
        let mut done = 0;
        for batch in stale.chunks(8) {
            let texts: Vec<String> = batch.iter().map(|m| embedding_text(&m.text, &m.tags)).collect();
            let (reference, vectors) = embeddings.embed(&texts, EmbedKind::Document).await?;
            let at = now();
            let updates: Vec<MemoryEvent> = batch
                .iter()
                .zip(vectors)
                .map(|(memory, vector)| MemoryEvent::Updated {
                    id: memory.id.clone(),
                    at: at.clone(),
                    text: None,
                    tags: None,
                    importance: None,
                    emotion: None,
                    sensitive: None,
                    embedding: Some((reference.clone(), vector)),
                })
                .collect();
            // One write and one sync for the chunk, not one per memory: the vectors of a chunk
            // come together and are kept together, or none of them is.
            crate::jsonl::append_all(&self.path, &updates)?;
            done += updates.len();
        }
        Ok(done)
    }

    /// Note that these memories were used, which keeps their activation up.
    pub fn record_recalls<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let at = now();
        let events: Vec<MemoryEvent> =
            ids.into_iter().map(|id| MemoryEvent::Recalled { id: id.to_string(), at: at.clone() }).collect();
        let _ = crate::jsonl::append_all(&self.path, &events);
    }
}

/// What a memory's vector is computed from: its sentence and its tags.
pub fn embedding_text(text: &str, tags: &[String]) -> String {
    if tags.is_empty() { text.to_string() } else { format!("{text} ({})", tags.join(", ")) }
}

/// What a memory is found by in words: its sentence and its tags.
fn document(memory: &Memory) -> String {
    format!("{} {}", memory.text, memory.tags.join(" "))
}

/// Rank memories for `query` (decision D31): `score = R × (wr + wi·I + we·E + wa·A)`, with the
/// weights summing to 1. R is relevance: embedding similarity plus keyword evidence when both
/// sides have vectors from the same model, keywords alone otherwise; memories below the relevance floor are dropped, so
/// importance or freshness can never surface an unrelated memory.
pub fn rank(
    memories: &[Memory],
    query: &str,
    limit: usize,
    query_embedding: Option<(&str, &[f32])>,
    weights: &RetrievalWeights,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Hit> {
    let corpus = corpus_of(memories);
    let activation_of = |index: usize, tau: f64| activation(&memories[index], tau, now);
    rank_in(memories, &corpus, activation_of, query, limit, query_embedding, weights)
}

/// The BM25 corpus of these memories' words, in their order.
fn corpus_of(memories: &[Memory]) -> Corpus {
    let texts: Vec<String> = memories.iter().map(document).collect();
    Corpus::new(texts.iter().map(String::as_str))
}

/// `rank`, with the corpus of `memories` and each one's activation (by its place and the time
/// constant of its kind) given: from scratch for `rank`, from the fold's cache for a search. One
/// body for both, so they cannot score or order differently.
fn rank_in(
    memories: &[Memory],
    corpus: &Corpus,
    activation_of: impl Fn(usize, f64) -> f64,
    query: &str,
    limit: usize,
    query_embedding: Option<(&str, &[f32])>,
    weights: &RetrievalWeights,
) -> Vec<Hit> {
    let terms = Corpus::terms(query);
    let blend = weights.blend();
    let [wr, wi, we, wa] = weights.normalized();
    let mut hits: Vec<Hit> = memories
        .iter()
        .enumerate()
        .filter_map(|(index, memory)| {
            let lexical = blend.lexical(corpus.bm25(index, &terms));
            let semantic = query_embedding.and_then(|(model, vector)| match &memory.embedding {
                Some((m, v)) if m == model => Some(blend.semantic(crate::ranking::cosine(vector, v))),
                _ => None,
            });
            let relevance = blend.relevance(lexical, semantic);
            if relevance < weights.floor {
                return None;
            }
            let factors = Factors {
                relevance,
                importance: memory.importance,
                emotion: memory.emotion.map_or(0.0, |e| e.arousal),
                activation: activation_of(index, weights.tau(memory.kind)),
            };
            let score = relevance * (wr + wi * factors.importance + we * factors.emotion + wa * factors.activation);
            Some(Hit { memory: memory.clone(), score, factors })
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then(b.memory.created.cmp(&a.memory.created))
    });
    hits.truncate(limit);
    hits
}

/// ACT-R-style base-level activation, squashed to 0..1: `ln(1 + Σ (age_j / tau)^-0.5)` over the
/// creation and every recall, so a memory in use stays strong and an unused one fades.
pub fn activation(memory: &Memory, tau_days: f64, now: chrono::DateTime<chrono::Utc>) -> f64 {
    activation_at(Stamps::of(memory).times(), tau_days, now)
}

/// `activation` from times already parsed, creation first: a time that did not parse counts as
/// `tau_days` old, as an unparsable text always did.
fn activation_at(
    times: impl Iterator<Item = Option<chrono::DateTime<chrono::Utc>>>,
    tau_days: f64,
    now: chrono::DateTime<chrono::Utc>,
) -> f64 {
    let age_days = |at: Option<chrono::DateTime<chrono::Utc>>| {
        at.map(|t| (now - t).num_seconds() as f64 / 86_400.0).unwrap_or(tau_days).max(MIN_AGE_DAYS)
    };
    let sum: f64 = times.map(|at| (age_days(at) / tau_days).powf(-0.5)).sum();
    let raw = (1.0 + sum).ln();
    raw / (raw + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first read is empty, a torn tail keeps prior entries, and an unreadable store fails
    /// lookup as well as listing. Using a directory also exercises the error when run as root.
    #[test]
    fn memory_distinguishes_missing_partial_and_unreadable() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memories.jsonl");
        let store = MemoryStore::new(path.clone());
        assert!(store.snapshot().unwrap().is_empty());
        let id = store.add(NewMemory { text: "one".into(), ..Default::default() }).unwrap();
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{").unwrap();
        assert_eq!(store.load().unwrap()[0].id, id);
        std::fs::rename(&path, dir.path().join("saved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.snapshot().is_err());
        assert!(store.get(&id).is_err());
    }

    #[test]
    fn stores_ranks_and_forgets() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path().join("memory/memories.jsonl"));
        let add = |text: &str, tags: &[&str], kind, importance| {
            let tags = tags.iter().map(|t| t.to_string()).collect();
            let provenance = Provenance { by: "lucia".into(), ..Default::default() };
            store
                .add(NewMemory { text: text.into(), tags, kind, importance, provenance, ..Default::default() })
                .unwrap()
        };
        let rust = add(
            "The user prefers Rust for new projects.",
            &["programming language", "编程语言"],
            MemoryKind::Preference,
            0.8,
        );
        let cat = add("The user's cat is called Miso.", &["pet"], MemoryKind::Fact, 0.4);
        add("用户住在成都。", &["city", "home"], MemoryKind::Fact, 0.5);

        let w = RetrievalWeights::default();
        let hits = store.search("which programming language should I use", 5, None, &w).unwrap();
        assert_eq!(hits.first().map(|h| h.memory.id.as_str()), Some(rust.as_str()));
        assert!(hits.iter().all(|h| h.memory.id != cat), "unrelated memories are left out");
        assert_eq!(
            store.search("编程语言", 5, None, &w).unwrap()[0].memory.id,
            rust,
            "a tag in another language matches"
        );
        assert!(
            store.search("成都", 5, None, &w).unwrap()[0].memory.text.contains("成都"),
            "Chinese text matches without spaces"
        );
        assert_eq!(
            store.search("my cats were called what", 5, None, &w).unwrap()[0].memory.id,
            cat,
            "word forms match"
        );
        let recalled = store.get(&rust).unwrap().unwrap();
        assert_eq!((recalled.recall_count, recalled.recalls.len()), (2, 2));

        store.append(&MemoryEvent::Forgotten { id: cat.clone(), at: now(), reason: "wrong".into() }).unwrap();
        assert!(store.get(&cat).unwrap().is_none());
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(store.path()).unwrap().write_all(b"{\"event\":\"add").unwrap();
        store
            .append(&MemoryEvent::Updated {
                id: rust.clone(),
                at: now(),
                text: None,
                tags: None,
                importance: Some(1.0),
                emotion: Some(Emotion { valence: 0.5, arousal: 3.0 }),
                sensitive: None,
                embedding: None,
            })
            .unwrap();
        let updated = store.get(&rust).unwrap().unwrap();
        assert_eq!(updated.importance, 1.0, "a crash's partial line does not swallow later events");
        assert_eq!(updated.emotion, Some(Emotion { valence: 0.5, arousal: 1.0 }), "emotion is clamped");
    }

    #[test]
    fn embeddings_blend_in_and_match_without_shared_words() {
        let memory = |id: &str, text: &str, vector: Vec<f32>| Memory {
            id: id.into(),
            text: text.into(),
            tags: vec![],
            kind: MemoryKind::Fact,
            importance: 0.5,
            provenance: Provenance::default(),
            created: now(),
            last_recalled: None,
            recall_count: 0,
            emotion: None,
            sensitive: false,
            recalls: vec![],
            embedding: Some(("m".into(), vector)),
        };
        let memories =
            vec![memory("a", "Dentist on Friday", vec![1.0, 0.0]), memory("b", "Groceries list", vec![0.0, 1.0])];
        let (w, at) = (RetrievalWeights::default(), chrono::Utc::now());
        let hits = rank(&memories, "teeth appointment", 5, Some(("m", &[0.9, 0.1])), &w, at);
        assert_eq!(hits.iter().map(|h| h.memory.id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(rank(&memories, "teeth appointment", 5, Some(("other-model", &[0.9, 0.1])), &w, at).is_empty());
    }

    /// The ranking's contract on a fixed set of memories (decision D31).
    #[test]
    fn evaluation_fixture() {
        let at = chrono::Utc::now();
        let ago = |days: f64| (at - chrono::Duration::seconds((days * 86_400.0) as i64)).to_rfc3339();
        let memory = |id: &str, text: &str, kind: MemoryKind, importance: f64, arousal: f64, age: f64| Memory {
            id: id.into(),
            text: text.into(),
            tags: vec![],
            kind,
            importance,
            provenance: Provenance::default(),
            created: ago(age),
            last_recalled: None,
            recall_count: 0,
            emotion: (arousal > 0.0).then_some(Emotion { valence: -0.8, arousal }),
            sensitive: false,
            recalls: vec![],
            embedding: None,
        };
        let w = RetrievalWeights::default();
        let ids = |memories: &[Memory], query: &str| -> Vec<String> {
            rank(memories, query, 10, None, &w, at).into_iter().map(|h| h.memory.id).collect()
        };

        // A vivid, important memory never surfaces for an unrelated query.
        let memories = vec![
            memory("mother", "The user's mother died in March; it still hurts.", MemoryKind::Event, 1.0, 1.0, 1.0),
            memory("editor", "The user's code editor is Helix.", MemoryKind::Preference, 0.3, 0.0, 300.0),
        ];
        assert_eq!(ids(&memories, "which editor do I use"), ["editor"]);
        assert!(ids(&memories, "what is the weather like").is_empty());

        // A single memory in the store still matches (the IDF prior).
        assert_eq!(ids(&memories[1..], "editor"), ["editor"]);

        // At equal relevance, importance and then emotion break the tie.
        let memories = vec![
            memory("minor", "The user has a meeting with Anna on Monday.", MemoryKind::Event, 0.3, 0.0, 2.0),
            memory("major", "The user has a meeting with Anna on Friday.", MemoryKind::Event, 0.9, 0.0, 2.0),
            memory("tense", "The user has a meeting with Anna on Sunday.", MemoryKind::Event, 0.3, 0.9, 2.0),
        ];
        assert_eq!(ids(&memories, "meeting with Anna"), ["major", "tense", "minor"]);

        // A clearly better match beats a weaker one with every other factor at its maximum.
        let memories = vec![
            memory("exact", "The user's passport expires in June 2027.", MemoryKind::Fact, 0.2, 0.0, 200.0),
            memory("loose", "The user dislikes June weather.", MemoryKind::Preference, 1.0, 1.0, 0.0),
        ];
        assert_eq!(ids(&memories, "when does my passport expire")[0], "exact");

        // Activation: recent use keeps a memory strong; events fade faster than preferences.
        let mut used = memory("used", "The user's dentist is Dr. Weber.", MemoryKind::Person, 0.5, 0.0, 400.0);
        used.recalls = vec![ago(3.0), ago(10.0), ago(30.0)];
        let unused = memory("unused", "The user's doctor is Dr. Weber's sister.", MemoryKind::Person, 0.5, 0.0, 400.0);
        let hits = rank(&[unused.clone(), used.clone()], "Dr. Weber", 10, None, &w, at);
        assert_eq!(hits[0].memory.id, "used", "{:?}", hits.iter().map(|h| h.factors).collect::<Vec<_>>());
        assert!(hits[0].factors.activation > hits[1].factors.activation);
        let event = memory("e", "x", MemoryKind::Event, 0.5, 0.0, 60.0);
        let preference = memory("p", "x", MemoryKind::Preference, 0.5, 0.0, 60.0);
        assert!(
            activation(&event, w.tau(MemoryKind::Event), at)
                < activation(&preference, w.tau(MemoryKind::Preference), at)
        );

        // Settings can override single weights and time constants.
        let custom: RetrievalWeights =
            serde_json::from_value(serde_json::json!({ "importance": 0.3, "tauDays": { "event": 30 } })).unwrap();
        assert_eq!((custom.importance, custom.relevance), (0.3, 0.55));
        assert_eq!((custom.tau(MemoryKind::Event), custom.tau(MemoryKind::Person)), (30.0, 365.0));

        // Every factor stays in 0..1, and the score is relevance times their weighted mix.
        for hit in rank(&[used, unused], "Weber dentist doctor", 10, None, &w, at) {
            let f = hit.factors;
            assert!([f.relevance, f.importance, f.emotion, f.activation].iter().all(|x| (0.0..=1.0).contains(x)));
            assert!(hit.score <= f.relevance + 1e-9);
        }
    }

    #[test]
    fn a_large_memory_is_parsed_once_and_a_recall_shares_it_without_copying() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path().join("memory.jsonl"));
        // A year of memories, each with the vector the local model gives it.
        let vector: Vec<f32> = (0..768).map(|n| n as f32 / 768.0).collect();
        let mut lines = String::new();
        for n in 0..1500 {
            let added = MemoryEvent::Added {
                id: format!("m-{n:05}"),
                at: now(),
                text: format!("The owner prefers option {n} for the quarterly report"),
                tags: vec!["report".into(), "preference".into()],
                kind: MemoryKind::Preference,
                importance: 0.5,
                provenance: Default::default(),
                emotion: None,
                sensitive: false,
                embedding: Some(("local/model".into(), vector.clone())),
            };
            lines.push_str(&serde_json::to_string(&added).unwrap());
            lines.push('\n');
        }
        std::fs::write(store.path(), &lines).unwrap();

        let started = std::time::Instant::now();
        let first = store.snapshot().unwrap();
        let parsed = started.elapsed();
        assert_eq!(first.len(), 1500);
        let started = std::time::Instant::now();
        for _ in 0..50 {
            assert!(Arc::ptr_eq(&store.snapshot().unwrap(), &first), "the same snapshot, not a copy");
        }
        let later = started.elapsed() / 50;
        eprintln!("1,500 memories with vectors: first read {parsed:?}, each later read {later:?}");
        assert!(later * 20 < parsed, "{later:?} against {parsed:?}");

        // What happens next is taken in from the end of the log: a recall, an update, a forgetting.
        store.record_recalls(["m-00007"]);
        store.append(&MemoryEvent::Forgotten { id: "m-00003".into(), at: now(), reason: "outdated".into() }).unwrap();
        let after = store.snapshot().unwrap();
        assert_eq!(after.len(), 1499);
        assert_eq!(store.get("m-00007").unwrap().unwrap().recall_count, 1);
        assert!(store.get("m-00003").unwrap().is_none());
        assert_eq!(after[3].id, "m-00004", "the order of the rest stands");
        assert_eq!(first.len(), 1500, "a reader's snapshot is not changed under it");
    }

    /// The corpus the fold keeps for searching right now.
    fn corpus_now(store: &MemoryStore) -> Arc<Corpus> {
        store.live.read(Live::corpus).unwrap()
    }

    /// The fields an update sets, the rest left out.
    #[derive(Default)]
    struct Change {
        text: Option<String>,
        tags: Option<Vec<String>>,
        importance: Option<f64>,
        emotion: Option<Emotion>,
        sensitive: Option<bool>,
        embedding: Option<(String, Vec<f32>)>,
    }

    fn updated(id: &str, change: Change) -> MemoryEvent {
        let Change { text, tags, importance, emotion, sensitive, embedding } = change;
        MemoryEvent::Updated { id: id.into(), at: now(), text, tags, importance, emotion, sensitive, embedding }
    }

    /// The corpus is made once and kept across recalls and updates that change no word
    /// (importance, emotion, an embedding, the same text again); it is made again when a memory
    /// comes or goes, or its text or tags change, and not for forgetting an id nobody has.
    #[test]
    fn the_corpus_is_kept_until_the_words_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path().join("memories.jsonl"));
        let a = store.add(NewMemory { text: "The user's editor is Helix.".into(), ..Default::default() }).unwrap();
        let b = store.add(NewMemory { text: "The user's cat is Miso.".into(), ..Default::default() }).unwrap();
        let first = corpus_now(&store);
        assert!(Arc::ptr_eq(&first, &corpus_now(&store)), "made once");

        let w = RetrievalWeights::default();
        assert!(!store.search("editor", 5, None, &w).unwrap().is_empty(), "a search records a recall");
        store.record_recalls([a.as_str(), b.as_str()]);
        let kept = |event: MemoryEvent| {
            store.append(&event).unwrap();
            assert!(Arc::ptr_eq(&first, &corpus_now(&store)), "rebuilt for {event:?}");
        };
        kept(updated(&a, Change { embedding: Some(("m".into(), vec![1.0, 0.0])), ..Default::default() }));
        kept(updated(&a, Change { importance: Some(0.9), emotion: Some(Emotion::default()), ..Default::default() }));
        kept(updated(&b, Change { sensitive: Some(true), ..Default::default() }));
        kept(updated(&a, Change { text: Some("The user's editor is Helix.".into()), ..Default::default() }));
        kept(updated("m-unknown", Change { text: Some("not here".into()), ..Default::default() }));
        kept(MemoryEvent::Forgotten { id: "m-unknown".into(), at: now(), reason: "never was".into() });

        let mut last = first;
        let mut changed = |event: MemoryEvent| {
            store.append(&event).unwrap();
            let now = corpus_now(&store);
            assert!(!Arc::ptr_eq(&last, &now), "kept across {event:?}");
            last = now;
        };
        changed(updated(&a, Change { text: Some("The user's editor is Zed.".into()), ..Default::default() }));
        changed(updated(&a, Change { tags: Some(vec!["tools".into()]), ..Default::default() }));
        changed(MemoryEvent::Forgotten { id: b.clone(), at: now(), reason: "gone".into() });
        let c = store.add(NewMemory { text: "The user lives in Lisbon.".into(), ..Default::default() }).unwrap();
        assert!(!Arc::ptr_eq(&last, &corpus_now(&store)), "a new memory");
        assert_eq!(store.search("Zed tools", 5, None, &w).unwrap()[0].memory.id, a, "the new words are found");
        assert_eq!(store.search("Lisbon", 5, None, &w).unwrap()[0].memory.id, c);
        assert!(store.search("Miso", 5, None, &w).unwrap().is_empty(), "a forgotten memory's words are not");
    }

    /// A search over the fold's corpus and parsed times gives exactly what `rank` gives for the
    /// same memories at the same moment: the same hits, scores, factors, and order, with vectors,
    /// recalls (more than are kept), ties, a time that does not parse, and a limit.
    #[test]
    fn a_search_ranks_exactly_as_rank_does() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memories.jsonl");
        let store = MemoryStore::new(path.clone());
        let at = chrono::Utc::now();
        let ago = |days: i64| (at - chrono::Duration::days(days)).to_rfc3339();
        let mut events = Vec::new();
        for n in 0..30i64 {
            let vector = vec![(n % 5) as f32, 1.0, (n % 3) as f32];
            events.push(MemoryEvent::Added {
                id: format!("m-{n:02}"),
                at: if n == 7 { "not a time".into() } else { ago(n * 11) },
                text: format!("The user's meeting with Anna number {} is on day {n}", n % 4),
                tags: if n % 2 == 0 { vec!["meeting".into()] } else { vec![] },
                kind: [MemoryKind::Event, MemoryKind::Fact, MemoryKind::Person][n as usize % 3],
                importance: (n % 10) as f64 / 10.0,
                provenance: Provenance::default(),
                emotion: (n % 4 == 0).then_some(Emotion { valence: 0.2, arousal: 0.7 }),
                sensitive: false,
                embedding: (n % 3 != 0).then(|| (if n % 6 == 1 { "other" } else { "m" }.into(), vector)),
            });
        }
        for n in 0..(RECALLS_KEPT as i64 + 5) {
            events.push(MemoryEvent::Recalled { id: "m-04".into(), at: ago(n % 40) });
        }
        events.push(MemoryEvent::Recalled { id: "m-09".into(), at: "garbled".into() });
        events.push(updated("m-12", Change { text: Some("Lunch with Anna".into()), ..Default::default() }));
        events.push(MemoryEvent::Forgotten { id: "m-13".into(), at: ago(0), reason: "wrong".into() });
        crate::jsonl::append_all(&path, &events).unwrap();

        let w = RetrievalWeights { floor: 0.0, ..Default::default() };
        let memories = store.snapshot().unwrap();
        assert_eq!(memories.iter().find(|m| m.id == "m-04").unwrap().recalls.len(), RECALLS_KEPT);
        let view = |hits: Vec<Hit>| -> Vec<(String, u64, [u64; 4])> {
            hits.into_iter()
                .map(|hit| {
                    let f = hit.factors;
                    let bits = [f.relevance, f.importance, f.emotion, f.activation].map(f64::to_bits);
                    (hit.memory.id, hit.score.to_bits(), bits)
                })
                .collect()
        };
        let vector = [2.0f32, 1.0, 1.0];
        for (query, embedding, limit) in [
            ("meeting with Anna", None, 50),
            ("meeting with Anna", Some(("m", &vector[..])), 50),
            ("Anna number 2", Some(("m", &vector[..])), 5),
            ("lunch", None, 3),
            ("nothing matches this", None, 10),
            ("day", Some(("other", &vector[..])), 0),
        ] {
            let cached = store.ranked(query, limit, embedding, &w, at).unwrap();
            let fresh = rank(&memories, query, limit, embedding, &w, at);
            assert_eq!(view(cached), view(fresh), "{query}");
        }
    }

    /// An embedding source for tests: a fixed vector for every text, counted.
    struct Fixed(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl Embed for Fixed {
        fn active(&self) -> Option<String> {
            Some("local/fixed".into())
        }

        async fn embed(&self, inputs: &[String], _: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(("local/fixed".into(), inputs.iter().map(|_| vec![0.5, 0.5]).collect()))
        }
    }

    /// Backfill writes each chunk of vectors as one append (one sync), and embeds every stale
    /// memory once.
    #[tokio::test]
    async fn backfill_appends_each_chunk_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path().join("memories.jsonl"));
        for n in 0..20 {
            store.add(NewMemory { text: format!("memory {n}"), ..Default::default() }).unwrap();
        }
        let source = Fixed(Default::default());
        let before = crate::jsonl::tests::commits();
        assert_eq!(store.backfill(&source, 100).await.unwrap(), 20);
        assert_eq!(crate::jsonl::tests::commits() - before, 3, "chunks of 8, 8, and 4");
        assert_eq!(source.0.load(std::sync::atomic::Ordering::SeqCst), 3);
        let memories = store.snapshot().unwrap();
        assert!(memories.iter().all(|m| m.embedding == Some(("local/fixed".into(), vec![0.5, 0.5]))));
        assert_eq!(store.backfill(&source, 100).await.unwrap(), 0, "nothing left to embed");
        assert_eq!(crate::jsonl::tests::commits() - before, 3);
    }
}
