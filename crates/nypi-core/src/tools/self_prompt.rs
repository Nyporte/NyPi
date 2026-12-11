//! `self_prompt`: the agent's versioned, audited access to its own read-write prompt layer
//! (requirement R4). The core layer stays read-only; see docs/architecture.md §4.3. A change
//! reads the prompt and writes it back through the vault's one way of doing that
//! (`atomic::replace_with_history`, decision D150), as a look back's lessons do
//! (reflection.rs): whole, the user's alone, and never from a version another change is replacing.

use std::path::PathBuf;

use anyhow::bail;
use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use super::edit::apply_edits;

/// Keeps the self layer small enough to stay a guide rather than a second system prompt.
const MAX_SELF_PROMPT_BYTES: usize = 16 * 1024;

/// One change to the self-prompt, as a call asks for it.
enum Edit {
    Append(String),
    Replace { old: String, new: String },
    Rewrite(String),
}

impl Edit {
    /// The prompt after the change, made from the prompt as it stands.
    fn apply(self, current: &str) -> anyhow::Result<String> {
        let updated = match self {
            Edit::Append(text) => {
                let separator = if current.is_empty() || current.ends_with("\n\n") {
                    ""
                } else if current.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                };
                format!("{current}{separator}{}\n", text.trim_end())
            }
            Edit::Replace { old, new } => apply_edits(current, &[(old, new)], "self prompt")?,
            Edit::Rewrite(text) => format!("{}\n", text.trim_end()),
        };
        if updated.len() > MAX_SELF_PROMPT_BYTES {
            bail!(
                "Self prompt would be {} bytes (limit {MAX_SELF_PROMPT_BYTES}). Condense it: keep durable, high-value guidance only.",
                updated.len()
            );
        }
        Ok(updated)
    }
}

pub struct SelfPromptTool {
    /// `~/.nypi/agents/<name>/self.md`
    pub path: PathBuf,
}

#[async_trait]
impl Tool for SelfPromptTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "self_prompt".into(),
            description: "View or change your own self-prompt: the read-write layer of your system prompt where you keep durable lessons, working preferences, and knowledge about the user that should shape future sessions. Changes apply from the next user message. Every change is versioned and audited. The core layer (identity and conduct) cannot be changed.".into(),
            parameters: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["view", "append", "replace", "rewrite", "history"], "description": "view: show current text; append: add text at the end; replace: exact oldText -> newText; rewrite: replace everything; history: list saved versions" },
                    "text": { "type": "string", "description": "Text to append (append) or the full new content (rewrite)" },
                    "oldText": { "type": "string", "description": "Exact text to replace (replace)" },
                    "newText": { "type": "string", "description": "Replacement text (replace)" },
                    "reason": { "type": "string", "description": "Why this change makes you more effective; recorded with the version" }
                }
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let field = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let action = field("action");
        // Only what this call adds is looked at: the prompt as it stands was looked at when it
        // was written.
        let added = match action.as_str() {
            "append" | "rewrite" => field("text"),
            "replace" => field("newText"),
            _ => String::new(),
        };
        if let Some(refused) = super::raw_secret_refusal("The self prompt", [added.as_str()]) {
            return Ok(refused);
        }
        let edit = match action.as_str() {
            "view" => {
                let current = tokio::fs::read_to_string(&self.path).await.unwrap_or_default();
                return Ok(ToolOutput::text(if current.trim().is_empty() { "(empty)".to_string() } else { current }));
            }
            "history" => {
                return Ok(
                    ToolOutput::text(self.history().join("\n")).with_details(json!({ "dir": self.history_dir() }))
                );
            }
            "append" if field("text").trim().is_empty() => bail!("append needs non-empty text"),
            "append" => Edit::Append(field("text")),
            "replace" => Edit::Replace { old: field("oldText"), new: field("newText") },
            "rewrite" => Edit::Rewrite(field("text")),
            other => bail!("Unknown action: {other}"),
        };
        let reason = field("reason");
        // The change reads the prompt and writes it back, synced, under the file's write lock:
        // a lock of threads, taken and let go off the async threads, so none of them waits on it
        // or on the disk and no guard of it is held across an await.
        let (version, bytes) = tokio::task::spawn_blocking({
            let (path, history, reason) = (self.path.clone(), self.history_dir(), reason.clone());
            move || {
                nypi_vault::atomic::replace_with_history(&path, &history, &reason, |current| {
                    let updated = edit.apply(current)?;
                    let bytes = updated.len();
                    anyhow::Ok((Some(updated), bytes))
                })
            }
        })
        .await??;
        let Some(version) = version else { bail!("The self prompt was left as it was.") };
        Ok(ToolOutput::text(format!(
            "Self prompt updated ({action}); {bytes} bytes. Previous version saved as {}. Takes effect from the next user message.",
            version.display()
        ))
        .with_details(json!({ "path": self.path, "previousVersion": version, "reason": reason })))
    }
}

impl SelfPromptTool {
    fn history_dir(&self) -> PathBuf {
        self.path.with_file_name("history")
    }

    fn history(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.history_dir())
            .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            names.push("(no previous versions)".into());
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_agent::ToolContext;
    use tokio_util::sync::CancellationToken;

    fn ctx() -> ToolContext {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        ToolContext::new("c".into(), "self_prompt".into(), CancellationToken::new(), tx)
    }

    #[tokio::test]
    async fn edits_are_versioned() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SelfPromptTool { path: dir.path().join("lucia/self.md") };
        tool.execute(json!({ "action": "append", "text": "User prefers Rust.", "reason": "stated" }), ctx())
            .await
            .unwrap();
        tool.execute(json!({ "action": "replace", "oldText": "Rust", "newText": "Rust and Go" }), ctx()).await.unwrap();
        let view = tool.execute(json!({ "action": "view" }), ctx()).await.unwrap();
        assert_eq!(nypi_ai::text_of(&view.content).trim(), "User prefers Rust and Go.");
        assert_eq!(std::fs::read_dir(dir.path().join("lucia/history")).unwrap().count(), 2);
        // The prompt and its versions are the user's alone, written whole (decision D150).
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&tool.path), 0o600);
        for kept in std::fs::read_dir(dir.path().join("lucia/history")).unwrap().flatten() {
            assert_eq!(mode(&kept.path()), 0o600);
        }
        let left: Vec<String> = std::fs::read_dir(dir.path().join("lucia"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "the prompt and its history, and no temporary file: {left:?}");

        // A change that is refused writes nothing and keeps nothing.
        let long = "x".repeat(MAX_SELF_PROMPT_BYTES + 1);
        assert!(tool.execute(json!({ "action": "rewrite", "text": long }), ctx()).await.is_err());
        assert!(
            tool.execute(json!({ "action": "replace", "oldText": "Python", "newText": "C" }), ctx()).await.is_err()
        );
        assert!(tool.execute(json!({ "action": "append", "text": "  " }), ctx()).await.is_err());
        assert_eq!(std::fs::read_to_string(&tool.path).unwrap().trim(), "User prefers Rust and Go.");
        assert_eq!(std::fs::read_dir(dir.path().join("lucia/history")).unwrap().count(), 2);
    }

    /// Decision D150: two changes of the self-prompt at once, the tool's and another writer's
    /// (a look back's lessons take the same lock), lose neither.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn changes_at_once_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tool = std::sync::Arc::new(SelfPromptTool { path: dir.path().join("lucia/self.md") });
        let mut writers = tokio::task::JoinSet::new();
        for n in 0..12 {
            let tool = tool.clone();
            writers.spawn(async move {
                tool.execute(json!({ "action": "append", "text": format!("lesson {n}"), "reason": "x" }), ctx())
                    .await
                    .unwrap();
            });
        }
        while let Some(written) = writers.join_next().await {
            written.unwrap();
        }
        let text = std::fs::read_to_string(&tool.path).unwrap();
        for n in 0..12 {
            assert_eq!(text.matches(&format!("lesson {n}\n")).count(), 1, "{text}");
        }
        assert_eq!(std::fs::read_dir(dir.path().join("lucia/history")).unwrap().count(), 12);
    }

    /// A raw secret never goes into the prompt every later turn reads: refused, with the handle
    /// to name instead, and nothing written.
    #[tokio::test]
    async fn a_raw_secret_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SelfPromptTool { path: dir.path().join("lucia/self.md") };
        let text = "Deploys send it as a bearer token.\nAuthorization: Bearer abcdef0123456789abcdef0123";
        for args in [
            json!({ "action": "append", "text": text }),
            json!({ "action": "rewrite", "text": text }),
            json!({ "action": "replace", "oldText": "x", "newText": "key sk-live-9aF3kLmN0pQrStUvWx" }),
        ] {
            let refused = tool.execute(args, ctx()).await.unwrap();
            let said = nypi_ai::text_of(&refused.content);
            assert!(refused.is_error && said.contains("looks like it holds") && said.contains("cred://"), "{said}");
            assert!(!said.contains("abcdef0123456789abcdef0123") && !said.contains("9aF3kLmN0pQr"), "{said}");
        }
        assert!(!tool.path.exists());
    }
}
