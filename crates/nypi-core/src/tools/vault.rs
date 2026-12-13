//! The agent's hands on its own vault (decision D77): `vault_search`, `vault_read`,
//! `vault_write`, `vault_list`, `vault_attach`, and `vault_archive`. They run in the harness's
//! process, because NyPi's home is closed to every subprocess; the vault checks each path
//! (`Vault::resolve`), `vault_attach` copies in only what `Protected` lets be read, and a write
//! is in the index before the call returns. A failure is a result the model reads, never a panic.
//!
//! A search waits for its query's embedding at most `QUERY_EMBED_TIMEOUT`, or less when the
//! harness says so in the call's context (`ToolContext::wait_at_most`: chat's lookups, decision
//! D114); nothing the model sends changes the wait. Every other call reads or writes files and
//! the vault's index synchronously, so it runs on Tokio's blocking threads (`off_thread`), never
//! on the async threads every plane shares; a search's own wait is async already.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use nypi_vault::store::{QUERY_EMBED_TIMEOUT, VaultStore};
use nypi_vault::vault::{VaultError, WriteMode};
use serde_json::{Value, json};

use crate::protected::Protected;

const DEFAULT_HITS: usize = 6;
const MAX_HITS: usize = 20;

#[derive(Clone, Copy)]
enum Action {
    Search,
    /// A call that reads or writes files, run off the async threads (`on_disk`).
    Disk(OnDisk),
}

#[derive(Clone, Copy)]
enum OnDisk {
    Read,
    Write,
    List,
    Attach,
    Archive,
}

struct VaultTool {
    action: Action,
    store: Arc<VaultStore>,
    /// What `vault_attach` may not copy in: key files and the rest no tool may read.
    protected: Arc<Protected>,
    /// Where a relative `source` of `vault_attach` is looked for.
    cwd: PathBuf,
}

/// The six vault tools. `protected` decides which files on this computer `vault_attach` may
/// copy in; `cwd` is where its relative paths start.
pub fn vault_tools(store: &Arc<VaultStore>, protected: &Arc<Protected>, cwd: &Path) -> Vec<Arc<dyn Tool>> {
    [
        Action::Search,
        Action::Disk(OnDisk::Read),
        Action::Disk(OnDisk::Write),
        Action::Disk(OnDisk::List),
        Action::Disk(OnDisk::Attach),
        Action::Disk(OnDisk::Archive),
    ]
    .into_iter()
    .map(|action| {
        Arc::new(VaultTool { action, store: store.clone(), protected: protected.clone(), cwd: cwd.to_path_buf() })
            as Arc<dyn Tool>
    })
    .collect()
}

/// The names of the vault's tools, for a runtime that offers them as one set.
pub const VAULT_TOOLS: [&str; 6] =
    ["vault_search", "vault_read", "vault_write", "vault_list", "vault_attach", "vault_archive"];

/// Tell the board of this process that a note changed: a goal's card on its home screen shows
/// whether its `plan.md` is there (decision D157).
fn noted(store: &VaultStore) {
    crate::board_link::committed(store.vault().root(), crate::board_link::CommittedLog::VaultNote, Vec::new());
}

fn refused(error: VaultError) -> ToolOutput {
    ToolOutput::error(error.to_string())
}

pub(crate) fn text_of(args: &Value, key: &str) -> Option<String> {
    args[key].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

#[async_trait]
impl Tool for VaultTool {
    fn definition(&self) -> ToolDefinition {
        let (name, description, parameters) = match self.action {
            Action::Search => (
                "vault_search",
                "Search your vault: your own Markdown notes (00-inbox, 10-workspaces, 20-playbooks, 30-entities, \
                 90-archive). Finds sections by meaning and by words, and brings along the notes linked to or from \
                 the best hits. Search before starting work on a project, system, or person you have notes on.",
                json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "description": "How many results (default 6)" }
                    }
                }),
            ),
            Action::Disk(OnDisk::Read) => (
                "vault_read",
                "Read a note of your vault by its path (relative to the vault), whole, or one section by `heading`.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string", "description": "For example 30-entities/atlas.md" },
                        "heading": { "type": "string", "description": "Only the section under this heading" }
                    }
                }),
            ),
            Action::Disk(OnDisk::Write) => (
                "vault_write",
                "Write a Markdown note in your vault (the only way to change it; shell commands cannot). `replace` \
                 writes the whole note, `append` adds to its end. Link related notes with [[note name]]; optional \
                 frontmatter between --- lines: title, kind, tags, status, aliases, updated. Never write a password, \
                 key, or token into a note: name it by its cred:// handle.",
                json!({
                    "type": "object",
                    "required": ["path", "content"],
                    "properties": {
                        "path": { "type": "string", "description": "Relative to the vault, ending in .md" },
                        "content": { "type": "string" },
                        "mode": { "type": "string", "enum": ["replace", "append"], "description": "Default replace" }
                    }
                }),
            ),
            Action::Disk(OnDisk::List) => (
                "vault_list",
                "List a folder of your vault (the top without a path).",
                json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            ),
            Action::Disk(OnDisk::Attach) => (
                "vault_attach",
                "Copy a file from this computer (a screenshot, a PDF, an export) into your vault's attachments/, \
                 so a note can refer to it after the original is gone.",
                json!({
                    "type": "object",
                    "required": ["source"],
                    "properties": {
                        "source": { "type": "string", "description": "Path of the file to copy in" },
                        "name": { "type": "string", "description": "Name to keep it under (default: its own)" }
                    }
                }),
            ),
            Action::Disk(OnDisk::Archive) => (
                "vault_archive",
                "Move a finished workspace (a folder under 10-workspaces/) into 90-archive/<YYYY-MM>/.",
                json!({
                    "type": "object",
                    "required": ["workspace"],
                    "properties": {
                        "workspace": { "type": "string", "description": "The workspace's folder name" },
                        "month": { "type": "string", "description": "YYYY-MM (default: this month)" }
                    }
                }),
            ),
        };
        ToolDefinition { name: name.into(), description: description.into(), parameters }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        if let Action::Disk(action) = self.action {
            // The same checks and the same result, on a blocking thread. A call whose future is
            // dropped (its run stopped) still finishes there: a write is whole or not at all.
            let (store, protected, cwd) = (self.store.clone(), self.protected.clone(), self.cwd.clone());
            return Ok(off_thread(move || on_disk(action, &store, &protected, &cwd, &args))
                .await
                .unwrap_or_else(ToolOutput::error));
        }
        let store = &self.store;
        // A search: its wait for the query's embedding is async, so it stays here.
        let Some(query) = text_of(&args, "query") else {
            return Ok(ToolOutput::error("`query` must not be empty"));
        };
        let limit = args["limit"].as_u64().map_or(DEFAULT_HITS, |n| (n as usize).clamp(1, MAX_HITS));
        let wait = ctx.wait_at_most.unwrap_or(QUERY_EMBED_TIMEOUT);
        let hits = store.search_within(&query, limit, wait).await;
        if hits.is_empty() {
            return Ok(ToolOutput::text("Nothing in the vault matches."));
        }
        let lines: Vec<String> = hits
            .iter()
            .map(|hit| {
                let via = hit.linked_from.as_ref().map(|from| format!(" (linked from {from})")).unwrap_or_default();
                format!("- {} · {}{via}\n  {}", hit.chunk, hit.title, hit.snippet)
            })
            .collect();
        Ok(ToolOutput::text(lines.join("\n")).with_details(json!({
            "hits": hits.iter().map(|hit| json!({ "chunk": hit.chunk, "score": hit.score, "linkedFrom": hit.linked_from })).collect::<Vec<_>>()
        })))
    }
}

/// Run `work` on Tokio's blocking threads and give back what it made. A panic in it is an error
/// the model reads (a tool never panics on model input), and one whose thread was taken away
/// (the runtime shutting down) says so.
async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => Ok(done),
        Err(error) if error.is_panic() => {
            let panic = error.into_panic();
            let why = panic
                .downcast_ref::<&str>()
                .map(|why| why.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "no message".into());
            Err(format!("The vault call failed inside NyPi ({why}); it may not have been carried out."))
        }
        Err(_) => Err("The vault call was stopped before it finished; it may not have been carried out.".into()),
    }
}

/// Every vault call but a search: what reads and writes files, with the vault's path checks,
/// `Protected`'s, the secret check, and the board's hint (`noted`) as they always were.
fn on_disk(action: OnDisk, store: &VaultStore, protected: &Protected, cwd: &Path, args: &Value) -> ToolOutput {
    match action {
        OnDisk::Read => {
            let Some(path) = text_of(args, "path") else { return ToolOutput::error("`path` is required") };
            // `path#heading`, as a search result names a section, reads that section.
            let (path, in_path) = match path.split_once('#') {
                Some((path, heading)) => (path.to_string(), Some(heading.to_string())),
                None => (path, None),
            };
            match text_of(args, "heading").or(in_path) {
                Some(heading) => match store.vault().resolve(&path) {
                    Err(error) => refused(error),
                    Ok(resolved) => match store.section(&store.vault().relative(&resolved), &heading) {
                        Some(section) => ToolOutput::text(section),
                        None => ToolOutput::error(format!("{path} has no section \"{heading}\"")),
                    },
                },
                None => match store.read(&path) {
                    Ok(text) => ToolOutput::text(text),
                    Err(error) => refused(error),
                },
            }
        }
        OnDisk::Write => {
            let Some(path) = text_of(args, "path") else { return ToolOutput::error("`path` is required") };
            let content = args["content"].as_str().unwrap_or_default();
            if let Some(hit) = nypi_vault::secrets::find_secret_hit(content) {
                return ToolOutput::error(format!(
                    "The note looks like it holds {} (line {}: {}). Notes never hold secrets: the user stores \
                         it with `nypi secrets set <scope>/<name>`, and the note names it as cred://<scope>/<name>.",
                    hit.what, hit.line, hit.masked
                ));
            }
            let mode = if args["mode"] == "append" { WriteMode::Append } else { WriteMode::Replace };
            match store.write(&path, content, mode) {
                Ok(written) => {
                    noted(store);
                    ToolOutput::text(format!("Wrote {written} ({} bytes).", content.len()))
                        .with_details(json!({ "path": written }))
                }
                Err(error) => refused(error),
            }
        }
        OnDisk::List => match store.vault().list(args["path"].as_str().unwrap_or_default()) {
            Ok(entries) if entries.is_empty() => ToolOutput::text("(empty)"),
            Ok(entries) => ToolOutput::text(
                entries
                    .iter()
                    .map(|entry| {
                        if entry.is_dir {
                            format!("{}/", entry.path)
                        } else {
                            format!("{} ({} bytes)", entry.path, entry.size)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(error) => refused(error),
        },
        OnDisk::Attach => {
            let Some(source) = text_of(args, "source") else {
                return ToolOutput::error("`source` is required");
            };
            let source = if let Some(rest) = source.strip_prefix("~/") {
                dirs::home_dir().unwrap_or_default().join(rest)
            } else {
                cwd.join(&source)
            };
            if let Some(why) = protected.read_denied(&crate::protected::real_path(&source)) {
                return ToolOutput::error(format!("Refused: {why}"));
            }
            let size = match std::fs::metadata(&source) {
                Ok(meta) if meta.is_file() => meta.len(),
                _ => return ToolOutput::error(format!("{} is not a file", source.display())),
            };
            if size > nypi_vault::vault::MAX_ATTACHMENT_BYTES {
                return ToolOutput::error(format!("{} is {size} bytes, too large to attach", source.display()));
            }
            let bytes = match std::fs::read(&source) {
                Ok(bytes) => bytes,
                Err(error) => return ToolOutput::error(format!("cannot read {}: {error}", source.display())),
            };
            let name = text_of(args, "name")
                .or_else(|| source.file_name().map(|name| name.to_string_lossy().into_owned()))
                .unwrap_or_default();
            match store.vault().attach(&name, &bytes) {
                Ok(kept) => ToolOutput::text(format!("Attached as {kept} ({size} bytes)."))
                    .with_details(json!({ "path": kept })),
                Err(error) => refused(error),
            }
        }
        OnDisk::Archive => {
            let Some(workspace) = text_of(args, "workspace") else {
                return ToolOutput::error("`workspace` is required");
            };
            let month = text_of(args, "month").unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
            match store.archive(&workspace, &month) {
                Ok(archived) => {
                    noted(store);
                    ToolOutput::text(format!("Archived to {archived}."))
                }
                Err(error) => refused(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(home: &Path) -> Vec<Arc<dyn Tool>> {
        let paths = crate::config::Paths { home: home.to_path_buf() };
        let store = VaultStore::open(&paths.vault(), None).unwrap();
        let protected = Arc::new(Protected::new(&paths, &[]));
        vault_tools(&store, &protected, home)
    }

    async fn call(tools: &[Arc<dyn Tool>], name: &str, args: Value) -> ToolOutput {
        let tool = tools.iter().find(|tool| tool.definition().name == name).unwrap();
        let (sink, _events) = tokio::sync::mpsc::unbounded_channel();
        let context = ToolContext::new("c1".into(), name.into(), Default::default(), sink);
        tool.execute(args, context).await.unwrap()
    }

    /// What a vault call does on disk runs on a blocking thread, never the async thread that
    /// awaits it, and a panic there is an error the model reads, not one that takes the runtime.
    #[tokio::test(flavor = "current_thread")]
    async fn disk_work_runs_off_the_async_thread_and_a_panic_is_an_error() {
        let here = std::thread::current().id();
        let there = off_thread(|| std::thread::current().id()).await.unwrap();
        assert_ne!(here, there, "the work ran on the thread that awaited it");
        let failed = off_thread(|| -> u8 { panic!("index torn") }).await.unwrap_err();
        assert!(failed.contains("index torn") && failed.contains("may not have been carried out"), "{failed}");
        let owned = off_thread(|| -> u8 { std::panic::panic_any(String::from("owned message")) }).await.unwrap_err();
        assert!(owned.contains("owned message"), "{owned}");
    }

    /// The calls behave as they did on the async thread, on a runtime with only one: a write
    /// lands and reads back, a path out of the vault and a secret are refused in band, a list
    /// and an archive work, and a search (still async) finds what was written.
    #[tokio::test(flavor = "current_thread")]
    async fn vault_calls_work_the_same_off_the_async_thread() {
        let home = tempfile::tempdir().unwrap();
        let tools = tools(home.path());
        let note =
            json!({ "path": "10-workspaces/260101-garden/notes.md", "content": "# Garden\n\nTomatoes by the wall.\n" });
        let wrote = call(&tools, "vault_write", note).await;
        assert!(!wrote.is_error, "{wrote:?}");
        let read = call(&tools, "vault_read", json!({ "path": "10-workspaces/260101-garden/notes.md" })).await;
        assert!(nypi_ai::text_of(&read.content).contains("Tomatoes by the wall."), "{read:?}");
        let outside = call(&tools, "vault_write", json!({ "path": "../outside.md", "content": "x" })).await;
        assert!(outside.is_error);
        let secret =
            json!({ "path": "notes/key.md", "content": "key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789" });
        let refused = call(&tools, "vault_write", secret).await;
        assert!(refused.is_error && nypi_ai::text_of(&refused.content).contains("never hold secrets"), "{refused:?}");
        let listed = call(&tools, "vault_list", json!({ "path": "10-workspaces" })).await;
        assert!(nypi_ai::text_of(&listed.content).contains("260101-garden"), "{listed:?}");
        let found = call(&tools, "vault_search", json!({ "query": "tomatoes" })).await;
        assert!(nypi_ai::text_of(&found.content).contains("notes.md"), "{found:?}");
        let archived = call(&tools, "vault_archive", json!({ "workspace": "260101-garden", "month": "2026-01" })).await;
        assert!(!archived.is_error, "{archived:?}");
        let missing = call(&tools, "vault_attach", json!({ "source": "no-such-file.txt" })).await;
        assert!(missing.is_error, "{missing:?}");
    }
}
