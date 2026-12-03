//! Coding tools: read, write, edit, bash, grep, find, ls (ported from Pi's coding-agent tools).

pub mod assets;
pub(crate) mod bash;
pub(crate) mod body;
pub mod command;
mod edit;
mod files;
mod find;
mod goals;
mod grep;
pub mod http_request;
mod ls;
pub mod memory;
mod output_log;
mod read;
pub mod schedule;
mod self_prompt;
pub mod truncate;
pub mod vault;
pub mod web_fetch;
mod write;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use nypi_agent::Tool;

pub use bash::BashTool;
pub use edit::EditTool;
pub use find::FindTool;
pub use goals::GoalsTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use read::ReadTool;
pub use self_prompt::SelfPromptTool;
pub use write::WriteTool;

/// Names of the tools enabled by default: Pi's default set plus the self-prompt layer and goals.
pub const DEFAULT_TOOLS: [&str; 12] = [
    "read",
    "bash",
    "edit",
    "write",
    "self_prompt",
    "goals",
    "memory",
    "schedule",
    "vault",
    "assets",
    "http_request",
    "web_fetch",
];
/// `memory` needs the runtime (store, task, embedder), so the runtime builds it, not `create_tools`.
/// `vault` stands for the six `vault_*` tools (`vault.rs`) and `assets` for `asset_manage`; the
/// runtime builds those and `http_request` too, since they need its stores, and `web_fetch`,
/// which scrubs with the secret store of its home.
pub const ALL_TOOLS: [&str; 15] = [
    "read",
    "bash",
    "edit",
    "write",
    "grep",
    "find",
    "ls",
    "self_prompt",
    "goals",
    "memory",
    "schedule",
    "vault",
    "assets",
    "http_request",
    "web_fetch",
];

/// The device tools (`place::DEVICE_TOOLS`) among `names`, working in `cwd` under `sandbox` and
/// kept from what `protected` names: what a node of this computer carries out. Other names are
/// ignored.
pub fn create_device_tools(
    names: &[String],
    cwd: &Path,
    sandbox: &crate::sandbox::Sandbox,
    protected: &Arc<crate::protected::Protected>,
) -> Vec<Arc<dyn Tool>> {
    names
        .iter()
        .filter_map(|name| -> Option<Arc<dyn Tool>> {
            let cwd = cwd.to_path_buf();
            Some(match name.as_str() {
                "read" => Arc::new(ReadTool { cwd, protected: protected.clone() }),
                "write" => Arc::new(WriteTool { cwd, protected: protected.clone() }),
                "edit" => Arc::new(EditTool { cwd, protected: protected.clone() }),
                "bash" => Arc::new(BashTool { cwd, sandbox: sandbox.clone() }),
                "grep" => Arc::new(GrepTool { cwd, protected: protected.clone() }),
                "find" => Arc::new(FindTool { cwd, protected: protected.clone() }),
                "ls" => Arc::new(LsTool { cwd, protected: protected.clone() }),
                _ => return None,
            })
        })
        .collect()
}

/// Lucia's own file-backed tools among `names` (`self_prompt`, `goals`), which stay with the
/// runtime wherever its device tools run. Other names are ignored.
pub fn create_own_tools(names: &[String], self_prompt_path: &Path, goals_path: &Path) -> Vec<Arc<dyn Tool>> {
    names
        .iter()
        .filter_map(|name| -> Option<Arc<dyn Tool>> {
            Some(match name.as_str() {
                "self_prompt" => Arc::new(SelfPromptTool { path: self_prompt_path.to_path_buf() }),
                // The goals file is in NyPi's home, and so is the vault its projects are in.
                "goals" => Arc::new(GoalsTool {
                    path: goals_path.to_path_buf(),
                    vault: goals_path.parent().map(|home| crate::config::Paths { home: home.to_path_buf() }.vault()),
                }),
                _ => return None,
            })
        })
        .collect()
}

/// The near-miss fix-ups of the device tools (`place::DEVICE_TOOLS`), for a call the hub sends
/// to a node on another device: they run before the hub checks the arguments against the
/// declared schema, where the node's own tool cannot be asked without a round trip.
pub fn prepare_device_arguments(tool: &str, arguments: serde_json::Value) -> serde_json::Value {
    match tool {
        "edit" => edit::prepare(arguments),
        _ => arguments,
    }
}

/// One-line description each tool contributes to the worker's `<tools>` section.
/// Behavioral guidelines for each tool live in `prompts/worker-tool-rules.md` (`PromptBook`).
pub fn prompt_snippet(name: &str) -> Option<&'static str> {
    Some(match name {
        "read" => "Read file contents",
        "bash" => "Execute bash commands (ls, grep, find, etc.)",
        "edit" => "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
        "write" => "Create or overwrite files",
        "grep" => "Search file contents for patterns (respects .gitignore)",
        "find" => "Find files by glob pattern (respects .gitignore)",
        "ls" => "List directory contents",
        "self_prompt" => "View and evolve your own read-write self-prompt (versioned)",
        "memory" => "Long-term memory across sessions: recall, remember, update, forget",
        "schedule" => "Timers and condition triggers that notify the user or run a prompt later",
        "vault" => {
            "Your own Markdown vault: vault_search, vault_read, vault_write, vault_list, vault_attach, vault_archive"
        }
        "assets" => {
            "asset_manage: the registry of accounts, servers, domains, subscriptions, and deliverables you look after"
        }
        "http_request" => "One HTTP request, with a credential used on your behalf by handle (auth), never seen",
        "web_fetch" => "Read one public https:// page or API as text (GET only, no credentials)",
        "goals" => "Read and update the user's goals (versioned)",
        _ => return None,
    })
}

/// Resolve a model-supplied path against `cwd`, expanding `~`.
pub(crate) fn resolve_path(cwd: &Path, path: &str) -> PathBuf {
    resolve_path_in(cwd, path, &dirs::home_dir().unwrap_or_default())
}

/// `resolve_path` with `~` as `home`: the user's home on the device the path is on.
pub(crate) fn resolve_path_in(cwd: &Path, path: &str, home: &Path) -> PathBuf {
    // As Pi's `resolveToCwd`: copied text and models put Unicode spaces where a path has plain
    // ones, and a leading `@` is a mention, not part of the name.
    let path: String = path.trim().chars().map(|c| if is_unicode_space(c) { ' ' } else { c }).collect();
    let path = path.strip_prefix('@').unwrap_or(&path);
    let expanded = if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    };
    if expanded.is_absolute() { expanded } else { cwd.join(expanded) }
}

/// The space variants Pi's path handling reads as a plain space.
fn is_unicode_space(c: char) -> bool {
    matches!(c, '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}')
}

/// `resolve_path` for a file to read; when nothing is there, the forms macOS stores names in,
/// as Pi's `resolveReadPath` tries them: a narrow no-break space before AM or PM (screenshot
/// names), decomposed accents (NFD), a curly apostrophe ("Capture d’écran"), and the last two
/// together.
pub(crate) fn resolve_read_path(cwd: &Path, path: &str) -> PathBuf {
    use unicode_normalization::UnicodeNormalization;
    static AM_PM: OnceLock<regex::Regex> = OnceLock::new();
    let resolved = resolve_path(cwd, path);
    if resolved.exists() {
        return resolved;
    }
    let text = resolved.to_string_lossy().into_owned();
    let am_pm = AM_PM.get_or_init(|| regex::Regex::new(r"(?i) (AM|PM)\.").expect("pattern compiles"));
    let nfd: String = text.nfd().collect();
    let candidates = [
        am_pm.replace_all(&text, "\u{202F}$1.").into_owned(),
        nfd.clone(),
        text.replace('\'', "\u{2019}"),
        nfd.replace('\'', "\u{2019}"),
    ];
    candidates.into_iter().find(|c| *c != text && Path::new(c).exists()).map(PathBuf::from).unwrap_or(resolved)
}

/// The file a read reaches through `path`, symlinks followed, once `protected` agrees it may be
/// read. The guard checked the call before it ran; this is the same check where the file is
/// opened, on the path that is opened, so nothing (a symlink made by a parallel `bash` call, a
/// name form found only now) can come between the check and the read.
pub(crate) fn readable(protected: &crate::protected::Protected, path: &Path) -> anyhow::Result<PathBuf> {
    let real = crate::protected::real_path(path);
    match protected.read_denied(&real) {
        Some(why) => anyhow::bail!("Refused: {why}"),
        None => Ok(real),
    }
}

/// `readable` for a write: the file a write would create or change, once `protected` agrees.
pub(crate) fn writable(protected: &crate::protected::Protected, path: &Path) -> anyhow::Result<PathBuf> {
    let real = crate::protected::real_path(path);
    match protected.write_denied(&real) {
        Some(why) => anyhow::bail!("Refused: {why}"),
        None => Ok(real),
    }
}

/// The files being changed in this process, each with its lock while anyone holds it.
static FILE_LOCKS: crate::shared::SharedByKey<PathBuf, tokio::sync::Mutex<()>> = crate::shared::SharedByKey::new();

/// Per-file lock so parallel edit/write calls to the same file cannot interleave. Held for the
/// change; a file nobody is changing keeps no entry (decision D124). One lock however the file is
/// spelled, whether or not it exists yet.
pub(crate) fn file_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    FILE_LOCKS.get_or_insert_with(nypi_vault::home::real_path(path), tokio::sync::Mutex::default)
}

/// A refusal the model reads when `text`, which `what` would keep (a memory, a goal, the self
/// prompt), looks like it holds a raw secret: where it is, masked, and the handle to name
/// instead, as the vault's notes and the asset registry refuse one. The text is prompt-written,
/// and whatever a store keeps is read again into a later prompt.
pub(crate) fn raw_secret_refusal<'a>(
    what: &str,
    texts: impl IntoIterator<Item = &'a str>,
) -> Option<nypi_agent::ToolOutput> {
    let hit = texts.into_iter().find_map(nypi_vault::secrets::find_secret_hit)?;
    Some(nypi_agent::ToolOutput::error(format!(
        "{what} looks like it holds {} (line {}: {}). It never holds secrets: the user stores it with \
         `nypi secrets set <scope>/<name>`, and it names it as cred://<scope>/<name>.",
        hit.what, hit.line, hit.masked
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Changes to one file wait for each other; a file nobody changes keeps no lock.
    #[tokio::test]
    async fn a_files_lock_lasts_as_long_as_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "x").unwrap();
        let first = file_lock(&path);
        let held = first.lock().await;
        let second = file_lock(&path);
        assert!(Arc::ptr_eq(&first, &second), "one lock per file");
        assert!(second.try_lock().is_err(), "the second change waits for the first");
        drop(held);
        drop((first, second));
        let key = nypi_vault::home::real_path(&path);
        assert!(!FILE_LOCKS.holds(&key), "nobody changes it any more");
        for n in 0..50 {
            let other = dir.path().join(format!("f{n}"));
            drop(file_lock(&other));
        }
        let _last = file_lock(&dir.path().join("last"));
        for n in 0..50 {
            assert!(!FILE_LOCKS.holds(&nypi_vault::home::real_path(&dir.path().join(format!("f{n}")))));
        }
    }

    /// A file about to be made has the lock it will have once it exists, by any spelling.
    #[test]
    fn a_file_not_made_yet_has_one_lock_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::os::unix::fs::symlink("src", dir.path().join("link")).unwrap();
        let plain = file_lock(&dir.path().join("src/new.rs"));
        let linked = file_lock(&dir.path().join("link/new.rs"));
        assert!(Arc::ptr_eq(&plain, &linked));
        std::fs::write(dir.path().join("src/new.rs"), "x").unwrap();
        assert!(Arc::ptr_eq(&plain, &file_lock(&dir.path().join("link/../src/new.rs"))));
    }

    #[test]
    fn paths_lose_mentions_and_unicode_spaces() {
        let cwd = Path::new("/work");
        assert_eq!(resolve_path(cwd, "@src/main.rs"), Path::new("/work/src/main.rs"));
        assert_eq!(resolve_path(cwd, "my\u{00A0}notes.txt"), Path::new("/work/my notes.txt"));
        assert_eq!(resolve_path(cwd, "/abs/file"), Path::new("/abs/file"));
    }

    #[test]
    fn reads_find_the_names_macos_stores() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let screenshot = "Screenshot 2026-11-04 at 10.00.00\u{202F}AM.png";
        let french = "Capture d\u{2019}écran.png";
        for name in [screenshot, french] {
            std::fs::write(cwd.join(name), "x").unwrap();
        }
        // Typed with a plain space and a straight apostrophe, as people type them.
        let found = resolve_read_path(cwd, "Screenshot 2026-11-04 at 10.00.00 AM.png");
        assert_eq!(found.file_name().unwrap().to_str(), Some(screenshot));
        assert!(resolve_read_path(cwd, "Capture d'écran.png").exists());
        assert_eq!(resolve_read_path(cwd, "missing.txt"), cwd.join("missing.txt"), "the plain path when none exists");
    }
}
