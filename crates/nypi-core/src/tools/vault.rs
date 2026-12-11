//! The agent's hands on its own vault (decision D77): `vault_search`, `vault_read`,
//! `vault_write`, `vault_list`, `vault_attach`, and `vault_archive`. They run in the harness's
//! process, because NyPi's home is closed to every subprocess; the vault checks each path
//! (`Vault::resolve`), `vault_attach` copies in only what `Protected` lets be read, and a write
//! is in the index before the call returns. A failure is a result the model reads, never a panic.
//!
//! A search waits for its query's embedding at most `QUERY_EMBED_TIMEOUT`, or less when the
//! harness says so in the call's context (`ToolContext::wait_at_most`: chat's lookups, decision
//! D114); nothing the model sends changes the wait.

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
    [Action::Search, Action::Read, Action::Write, Action::List, Action::Attach, Action::Archive]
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
            Action::Read => (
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
            Action::Write => (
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
            Action::List => (
                "vault_list",
                "List a folder of your vault (the top without a path).",
                json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            ),
            Action::Attach => (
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
            Action::Archive => (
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
        let store = &self.store;
        Ok(match self.action {
            Action::Search => {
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
                        let via =
                            hit.linked_from.as_ref().map(|from| format!(" (linked from {from})")).unwrap_or_default();
                        format!("- {} · {}{via}\n  {}", hit.chunk, hit.title, hit.snippet)
                    })
                    .collect();
                ToolOutput::text(lines.join("\n")).with_details(json!({
                    "hits": hits.iter().map(|hit| json!({ "chunk": hit.chunk, "score": hit.score, "linkedFrom": hit.linked_from })).collect::<Vec<_>>()
                }))
            }
            Action::Read => {
                let Some(path) = text_of(&args, "path") else { return Ok(ToolOutput::error("`path` is required")) };
                // `path#heading`, as a search result names a section, reads that section.
                let (path, in_path) = match path.split_once('#') {
                    Some((path, heading)) => (path.to_string(), Some(heading.to_string())),
                    None => (path, None),
                };
                match text_of(&args, "heading").or(in_path) {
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
            Action::Write => {
                let Some(path) = text_of(&args, "path") else { return Ok(ToolOutput::error("`path` is required")) };
                let content = args["content"].as_str().unwrap_or_default();
                if let Some(hit) = nypi_vault::secrets::find_secret_hit(content) {
                    return Ok(ToolOutput::error(format!(
                        "The note looks like it holds {} (line {}: {}). Notes never hold secrets: the user stores \
                         it with `nypi secrets set <scope>/<name>`, and the note names it as cred://<scope>/<name>.",
                        hit.what, hit.line, hit.masked
                    )));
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
            Action::List => match store.vault().list(args["path"].as_str().unwrap_or_default()) {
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
            Action::Attach => {
                let Some(source) = text_of(&args, "source") else {
                    return Ok(ToolOutput::error("`source` is required"));
                };
                let source = if let Some(rest) = source.strip_prefix("~/") {
                    dirs::home_dir().unwrap_or_default().join(rest)
                } else {
                    self.cwd.join(&source)
                };
                if let Some(why) = self.protected.read_denied(&crate::protected::real_path(&source)) {
                    return Ok(ToolOutput::error(format!("Refused: {why}")));
                }
                let size = match std::fs::metadata(&source) {
                    Ok(meta) if meta.is_file() => meta.len(),
                    _ => return Ok(ToolOutput::error(format!("{} is not a file", source.display()))),
                };
                if size > nypi_vault::vault::MAX_ATTACHMENT_BYTES {
                    return Ok(ToolOutput::error(format!("{} is {size} bytes, too large to attach", source.display())));
                }
                let bytes = match std::fs::read(&source) {
                    Ok(bytes) => bytes,
                    Err(error) => return Ok(ToolOutput::error(format!("cannot read {}: {error}", source.display()))),
                };
                let name = text_of(&args, "name")
                    .or_else(|| source.file_name().map(|name| name.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                match store.vault().attach(&name, &bytes) {
                    Ok(kept) => ToolOutput::text(format!("Attached as {kept} ({size} bytes)."))
                        .with_details(json!({ "path": kept })),
                    Err(error) => refused(error),
                }
            }
            Action::Archive => {
                let Some(workspace) = text_of(&args, "workspace") else {
                    return Ok(ToolOutput::error("`workspace` is required"));
                };
                let month = text_of(&args, "month").unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
                match store.archive(&workspace, &month) {
                    Ok(archived) => {
                        noted(store);
                        ToolOutput::text(format!("Archived to {archived}."))
                    }
                    Err(error) => refused(error),
                }
            }
        })
    }
}
