//! JSONL session files in Pi's v3 format: a header line, then entries that form a tree via
//! `parentId`. The active branch is the path from the root to the current leaf. A store given
//! the home's secret scrubber (`scrub_with`) writes no known secret to its file.
//!
//! The file is written and read as every log of NyPi's is (`nypi_vault::jsonl`, decision D134):
//! whole lines in one write, synced, under the file's one write lock, the user's alone; and a line
//! a crash tore, inside a character or not, costs only itself. The tree (`tree`) is read and
//! copied in a module of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use nypi_ai::{ContentBlock, Message, UserMessage, content_from_string_or_blocks, now_ms, text_of};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod tree;

pub const SESSION_VERSION: u32 = 3;

const COMPACTION_SUMMARY_PREFIX: &str =
    "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
/// Type of the non-model session entry that identifies a task round for recovery.
const TASK_ROUND: &str = "nypi-task-round";

const COMPACTION_SUMMARY_SUFFIX: &str = "\n</summary>";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
}

/// Fields every tree entry carries.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String,
}

impl Meta {
    /// When the entry was made, in milliseconds; now, for a time that does not read (which no
    /// reply before this moment can be newer than).
    fn at_ms(&self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(&self.timestamp).map_or_else(|_| now_ms(), |at| at.timestamp_millis())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Entry {
    Message {
        #[serde(flatten)]
        meta: Meta,
        message: Message,
    },
    ModelChange {
        #[serde(flatten)]
        meta: Meta,
        provider: String,
        model_id: String,
    },
    ThinkingLevelChange {
        #[serde(flatten)]
        meta: Meta,
        thinking_level: String,
    },
    Compaction {
        #[serde(flatten)]
        meta: Meta,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
    },
    /// Pi's edit of an earlier message in model context: `None` omits it, a replacement swaps its
    /// content. The message itself stays in the file.
    ContextEdit {
        #[serde(flatten)]
        meta: Meta,
        target_id: String,
        replacement: Option<Replacement>,
    },
    /// A session's display name; an empty name clears it (Pi's `session_info`).
    SessionInfo {
        #[serde(flatten)]
        meta: Meta,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Entry types NyPi does not interpret (Pi labels, custom entries, ...). Kept for tree integrity.
    #[serde(skip)]
    Other { meta: Meta, raw: Value },
}

impl Entry {
    pub fn meta(&self) -> &Meta {
        match self {
            Entry::Message { meta, .. }
            | Entry::ModelChange { meta, .. }
            | Entry::ThinkingLevelChange { meta, .. }
            | Entry::Compaction { meta, .. }
            | Entry::ContextEdit { meta, .. }
            | Entry::SessionInfo { meta, .. }
            | Entry::Other { meta, .. } => meta,
        }
    }

    pub fn id(&self) -> &str {
        &self.meta().id
    }

    /// The entry as it is stored, including the fields of entry types NyPi does not interpret.
    pub fn to_json(&self) -> Value {
        match self {
            Entry::Other { raw, .. } => raw.clone(),
            entry => serde_json::to_value(entry).unwrap_or(Value::Null),
        }
    }

    fn set_parent(&mut self, parent_id: Option<String>) {
        if let Entry::Other { raw, .. } = self {
            raw["parentId"] = parent_id.clone().map_or(Value::Null, Value::String);
        }
        match self {
            Entry::Message { meta, .. }
            | Entry::ModelChange { meta, .. }
            | Entry::ThinkingLevelChange { meta, .. }
            | Entry::Compaction { meta, .. }
            | Entry::ContextEdit { meta, .. }
            | Entry::SessionInfo { meta, .. }
            | Entry::Other { meta, .. } => meta.parent_id = parent_id,
        }
    }

    /// The type name in the file.
    fn kind(&self) -> &str {
        match self {
            Entry::Other { raw, .. } => raw["type"].as_str().unwrap_or_default(),
            Entry::Message { .. } => "message",
            Entry::ModelChange { .. } => "model_change",
            Entry::ThinkingLevelChange { .. } => "thinking_level_change",
            Entry::Compaction { .. } => "compaction",
            Entry::ContextEdit { .. } => "context_edit",
            Entry::SessionInfo { .. } => "session_info",
        }
    }
}

/// New content for an edited message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Replacement {
    #[serde(deserialize_with = "content_from_string_or_blocks")]
    pub content: Vec<ContentBlock>,
}

/// The context edits on a branch by target entry, the latest one winning (Pi's projection).
pub(crate) type Edits = HashMap<String, Option<Replacement>>;

/// What the active branch implies for the next request.
#[derive(Clone, Debug, Default)]
pub struct SessionContext {
    pub messages: Vec<Message>,
    /// Last model selected on the branch, as `provider/id`.
    pub model: Option<String>,
    pub thinking_level: Option<String>,
}

/// Summary row for session pickers.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub path: PathBuf,
    pub id: String,
    pub modified: std::time::SystemTime,
    pub first_message: String,
    pub message_count: usize,
}

pub struct SessionStore {
    pub path: PathBuf,
    pub header: Header,
    entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
    leaf: Option<String>,
    header_written: bool,
    /// What takes the home's secrets out of every line written; a store made from this one
    /// (a branch, a child) keeps it.
    scrubber: Option<std::sync::Arc<nypi_vault::secrets::LiveScrubber>>,
}

impl SessionStore {
    /// Take every secret of `scrubber`'s store out of what this session writes from now on.
    pub fn scrub_with(&mut self, scrubber: std::sync::Arc<nypi_vault::secrets::LiveScrubber>) {
        self.scrubber = Some(scrubber);
    }

    /// New session for `cwd` under `sessions_dir`. The file is created on the first append.
    pub fn create(sessions_dir: &Path, cwd: &Path) -> Self {
        let id = uuid::Uuid::now_v7().to_string();
        let now = chrono::Utc::now();
        let file = format!("{}_{}.jsonl", now.format("%Y-%m-%dT%H-%M-%S-%3fZ"), id);
        SessionStore {
            path: session_dir(sessions_dir, cwd).join(file),
            header: Header {
                kind: "session".into(),
                version: SESSION_VERSION,
                id,
                timestamp: now.to_rfc3339(),
                cwd: cwd.display().to_string(),
                parent_session: None,
            },
            entries: Vec::new(),
            by_id: HashMap::new(),
            leaf: None,
            header_written: false,
            scrubber: None,
        }
    }

    /// In-memory session that never touches disk (`--no-session`).
    pub fn ephemeral(cwd: &Path) -> Self {
        let mut store = Self::create(Path::new(""), cwd);
        store.path = PathBuf::new();
        store
    }

    pub fn is_persistent(&self) -> bool {
        !self.path.as_os_str().is_empty()
    }

    /// Load a session file; the leaf is the last entry.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("Cannot read session {}", path.display()))?;
        // Cut at newlines before decoding: bytes torn inside a character spoil only their own line.
        let mut lines =
            bytes.split(|byte| *byte == b'\n').map(String::from_utf8_lossy).filter(|line| !line.trim().is_empty());
        let header: Header = serde_json::from_str(&lines.next().unwrap_or_default())
            .with_context(|| format!("Invalid session header in {}", path.display()))?;
        if header.kind != "session" {
            bail!("{} is not a session file", path.display());
        }
        let mut store = SessionStore {
            path: path.to_path_buf(),
            header,
            entries: Vec::new(),
            by_id: HashMap::new(),
            leaf: None,
            header_written: true,
            scrubber: None,
        };
        // Where the tree stood at the last line that could not be read, if there was one.
        let mut before_lost: Option<Option<String>> = None;
        for line in lines {
            let Some(mut entry) = parse_entry(&line) else {
                before_lost = Some(store.leaf.clone());
                continue;
            };
            // What followed the lost entry follows the one before it: without that, everything
            // said before a spoiled line would leave the branch, and the model's context with it.
            if let Some(before) = &before_lost
                && entry.meta().parent_id.as_ref().is_some_and(|parent| !store.by_id.contains_key(parent))
            {
                entry.set_parent(before.clone());
            }
            store.index(entry);
        }
        Ok(store)
    }

    /// The hub's one conversation (decision D79): the newest session in `sessions/primary`,
    /// whatever folder the hub was started in, or a new one there.
    pub fn primary(sessions_dir: &Path, cwd: &Path) -> anyhow::Result<Self> {
        let dir = sessions_dir.join(PRIMARY_DIR);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        // A file whose first line never ended was torn before anything was said in it: the
        // conversation is still the one before, or a new one, and the hub must start (D134).
        files.retain(|path| path.extension().is_some_and(|x| x == "jsonl") && !torn_at_birth(path));
        // A session's file name begins with when it was made.
        files.sort();
        match files.pop() {
            Some(newest) => SessionStore::open(&newest),
            None => {
                let mut store = SessionStore::create(sessions_dir, cwd);
                if let Some(name) = store.path.file_name().map(|name| name.to_os_string()) {
                    store.path = dir.join(name);
                }
                Ok(store)
            }
        }
    }

    /// Most recently modified session for `cwd`.
    pub fn most_recent(sessions_dir: &Path, cwd: &Path) -> Option<PathBuf> {
        Self::list(sessions_dir, cwd).into_iter().next().map(|info| info.path)
    }

    /// Sessions for `cwd`, newest first.
    pub fn list(sessions_dir: &Path, cwd: &Path) -> Vec<SessionInfo> {
        let Ok(dir) = std::fs::read_dir(session_dir(sessions_dir, cwd)) else { return Vec::new() };
        let mut infos: Vec<SessionInfo> = dir
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
            .filter_map(|e| {
                let store = SessionStore::open(&e.path()).ok()?;
                let messages: Vec<&Message> = store
                    .entries
                    .iter()
                    .filter_map(|entry| match entry {
                        Entry::Message { message, .. } => Some(message),
                        _ => None,
                    })
                    .collect();
                let first_message = messages
                    .iter()
                    .find_map(|m| match m {
                        Message::User(u) => Some(text_of(&u.content)),
                        _ => None,
                    })
                    .unwrap_or_default();
                Some(SessionInfo {
                    path: e.path(),
                    id: store.header.id.clone(),
                    modified: e.metadata().and_then(|m| m.modified()).ok()?,
                    first_message,
                    message_count: messages.len(),
                })
            })
            .collect();
        infos.sort_by_key(|info| std::cmp::Reverse(info.modified));
        infos
    }

    pub fn leaf(&self) -> Option<&str> {
        self.leaf.as_deref()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn append_message(&mut self, message: Message) -> anyhow::Result<String> {
        let meta = self.next_meta();
        self.append(Entry::Message { meta, message })
    }

    pub fn append_model_change(&mut self, provider: &str, model_id: &str) -> anyhow::Result<String> {
        self.append_model_selection(provider, model_id, None)
    }

    /// Save a model selection and any resulting level as one write on the current branch.
    pub(crate) fn append_model_selection(
        &mut self,
        provider: &str,
        model_id: &str,
        thinking: Option<&str>,
    ) -> anyhow::Result<String> {
        let meta = self.next_meta();
        let id = meta.id.clone();
        let mut entries = vec![Entry::ModelChange { meta, provider: provider.into(), model_id: model_id.into() }];
        if let Some(level) = thinking {
            let meta = self.next_meta_after(Some(&id));
            entries.push(Entry::ThinkingLevelChange { meta, thinking_level: level.into() });
        }
        self.append_all(entries)?;
        Ok(id)
    }

    pub fn append_thinking_change(&mut self, level: &str) -> anyhow::Result<String> {
        let meta = self.next_meta();
        self.append(Entry::ThinkingLevelChange { meta, thinking_level: level.into() })
    }

    pub fn append_compaction(
        &mut self,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u64,
        details: Option<Value>,
    ) -> anyhow::Result<String> {
        let meta = self.next_meta();
        self.append(Entry::Compaction { meta, summary, first_kept_entry_id, tokens_before, details })
    }

    /// Omit (`None`) or replace the content of an earlier message on the active branch in model
    /// context (Pi's `appendContextEdit`). Only user, assistant, and tool result messages can be
    /// edited.
    pub fn append_context_edit(&mut self, target_id: &str, replacement: Option<Replacement>) -> anyhow::Result<String> {
        let branch = self.branch();
        let Some(target) = branch.iter().find(|e| e.id() == target_id) else {
            bail!("Entry {target_id} is not on the active branch")
        };
        if !matches!(
            target,
            Entry::Message { message: Message::User(_) | Message::Assistant(_) | Message::ToolResult(_), .. }
        ) {
            bail!("Entry {target_id} does not contribute editable model content");
        }
        let meta = self.next_meta();
        self.append(Entry::ContextEdit { meta, target_id: target_id.into(), replacement })
    }

    /// The id of the entry holding `message`, searched from the leaf back.
    pub fn entry_id_of(&self, message: &Message) -> Option<String> {
        self.branch().into_iter().rev().find_map(|entry| match entry {
            Entry::Message { meta, message: m } if m == message => Some(meta.id.clone()),
            _ => None,
        })
    }

    /// The context edits on the active branch.
    pub(crate) fn edits(&self) -> Edits {
        self.branch()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::ContextEdit { target_id, replacement, .. } => Some((target_id.clone(), replacement.clone())),
                _ => None,
            })
            .collect()
    }

    /// Entries from the root to the current leaf.
    pub fn branch(&self) -> Vec<&Entry> {
        self.path_to(self.leaf.as_deref())
    }

    /// Entries from the root to `leaf`.
    fn path_to(&self, leaf: Option<&str>) -> Vec<&Entry> {
        let mut path = Vec::new();
        let mut cursor = leaf.map(str::to_string);
        // A malformed file could hold a cycle; no path is longer than the file.
        while let Some(id) = cursor
            && path.len() < self.entries.len()
        {
            let Some(&index) = self.by_id.get(&id) else { break };
            let entry = &self.entries[index];
            cursor = entry.meta().parent_id.clone();
            path.push(entry);
        }
        path.reverse();
        path
    }

    /// A Pi custom entry marks the branch where an accepted task round starts, invisible to models.
    pub(crate) fn append_task_round(&mut self, task: &crate::ledger::TaskId, round: u32) -> anyhow::Result<String> {
        let meta = self.next_meta();
        let raw = serde_json::json!({"type":"custom", "customType":TASK_ROUND, "id":meta.id,
            "parentId":meta.parent_id, "timestamp":meta.timestamp, "data":{"task":task,"round":round}});
        self.append(Entry::Other { meta, raw })
    }

    /// Check the saved branch before resuming. Neither an older answer to the same words nor
    /// added context in the current prompt changes which round owns that message.
    pub(crate) fn round_saw_prompt(
        &self,
        marker: &str,
        task: &crate::ledger::TaskId,
        round: u32,
        accepted: &std::collections::BTreeMap<crate::ledger::TaskId, crate::ledger::TaskRecord>,
    ) -> anyhow::Result<bool> {
        let branch = self.branch();
        let entry = |e: &Entry| matches!(e, Entry::Other { raw, .. } if raw["type"] == "custom" && raw["customType"] == TASK_ROUND);
        let Some(at) = branch.iter().position(|e| e.id() == marker) else {
            anyhow::bail!("The session branch no longer contains the start of task {task} round {round}");
        };
        anyhow::ensure!(
            entry(branch[at])
                && matches!(branch[at], Entry::Other {raw,..}
            if raw["data"]["task"] == task.0 && raw["data"]["round"].as_u64() == Some(u64::from(round))),
            "The saved session marker does not identify task {task} round {round}"
        );
        let tail = &branch[at + 1..];
        // A marker is written before its ledger admission. A failed admission left no work.
        for newer in tail.iter().filter(|e| entry(e)) {
            let Entry::Other { raw, .. } = newer else { unreachable!() };
            let owner = raw["data"]["task"].as_str().ok_or_else(|| anyhow::anyhow!("Invalid task round marker"))?;
            let number = raw["data"]["round"].as_u64().ok_or_else(|| anyhow::anyhow!("Invalid task round number"))?;
            if let Some(record) = accepted.get(&crate::ledger::TaskId(owner.into())) {
                anyhow::ensure!(
                    record.session_round.as_ref().map(|start| start.entry.as_str()) != Some(newer.id())
                        && u64::from(record.round) <= number,
                    "Another task round has since opened on this session branch"
                );
            }
        }
        Ok(tail.iter().any(|e| matches!(e, Entry::Message { message: Message::User(_), .. })))
    }

    /// Record a shell command the user ran, as Pi's `bashExecution` message entry.
    pub fn append_bash_execution(&mut self, run: &BashExecution) -> anyhow::Result<String> {
        let meta = self.next_meta();
        let mut message = serde_json::to_value(run)?;
        message["role"] = Value::String("bashExecution".into());
        let raw = serde_json::json!({
            "type": "message", "id": meta.id, "parentId": meta.parent_id, "timestamp": meta.timestamp,
            "message": message,
        });
        self.append(Entry::Other { meta, raw })
    }

    /// Name the session (Pi's `appendSessionInfo`); line breaks become spaces.
    pub fn append_session_info(&mut self, name: &str) -> anyhow::Result<String> {
        let name = name.split(['\r', '\n']).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        let meta = self.next_meta();
        self.append(Entry::SessionInfo { meta, name: Some(name.trim().to_string()) })
    }

    /// The name from the newest `session_info` entry; an empty one clears it.
    pub fn session_name(&self) -> Option<String> {
        self.entries
            .iter()
            .rev()
            .find_map(|e| match e {
                Entry::SessionInfo { name, .. } => Some(name.clone().unwrap_or_default()),
                _ => None,
            })
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    }

    /// Model context for the active branch, honoring the latest compaction and context edits.
    pub fn context(&self) -> SessionContext {
        let branch = self.branch();
        let edits = self.edits();
        let entry_message = |entry: &&Entry| entry_message(entry, &edits);
        let mut ctx = SessionContext::default();
        for entry in &branch {
            match entry {
                Entry::ModelChange { provider, model_id, .. } => ctx.model = Some(format!("{provider}/{model_id}")),
                Entry::ThinkingLevelChange { thinking_level, .. } => ctx.thinking_level = Some(thinking_level.clone()),
                _ => {}
            }
        }
        let compaction = branch.iter().rposition(|e| matches!(e, Entry::Compaction { .. }));
        let Some(compaction_index) = compaction else {
            ctx.messages = branch.iter().filter_map(entry_message).collect();
            return ctx;
        };
        let Entry::Compaction { meta, summary, first_kept_entry_id, .. } = branch[compaction_index] else {
            unreachable!()
        };
        let kept_from = branch[..compaction_index].iter().position(|e| e.id() == first_kept_entry_id);
        // The summarized part held the leading system message and any updates to it: their
        // replay leads the compacted transcript, so the prompt and tools survive compaction.
        let dropped: Vec<Message> =
            branch[..kept_from.unwrap_or(compaction_index)].iter().filter_map(entry_message).collect();
        if nypi_ai::transcript::has_leading_system(&dropped)
            && let Some(head) = nypi_ai::transcript::current_system(&dropped)
        {
            ctx.messages.push(Message::System(head));
        }
        ctx.messages.push(summary_message(summary, meta.at_ms()));
        if let Some(start) = kept_from {
            ctx.messages.extend(branch[start..compaction_index].iter().filter_map(entry_message));
        }
        ctx.messages.extend(branch[compaction_index + 1..].iter().filter_map(entry_message));
        ctx
    }

    fn next_meta(&self) -> Meta {
        self.next_meta_after(self.leaf.as_deref())
    }

    /// A parent in the same pending append does not appear in the index yet.
    fn next_meta_after(&self, parent: Option<&str>) -> Meta {
        let mut id = short_id();
        while self.by_id.contains_key(&id) || parent == Some(id.as_str()) {
            id = short_id();
        }
        Meta { id, parent_id: parent.map(str::to_owned), timestamp: chrono::Utc::now().to_rfc3339() }
    }

    fn append(&mut self, entry: Entry) -> anyhow::Result<String> {
        let id = entry.id().to_string();
        self.append_all(vec![entry])?;
        Ok(id)
    }

    /// Add `entries`, each following the one before it, to the file in one write, then here: what
    /// could not be written is not in the tree either.
    fn append_all(&mut self, entries: Vec<Entry>) -> anyhow::Result<()> {
        if self.is_persistent() && !entries.is_empty() {
            // The header goes with the first entry, so a file holds both or is torn and held
            // neither. One removed meanwhile begins again: without a header it could not be opened.
            let mut lines = Vec::with_capacity(entries.len() + 1);
            if !self.header_written || !self.path.exists() {
                lines.push(Line::Header(&self.header));
            }
            let scrubber = self.scrubber.as_ref().map(|scrubber| scrubber.current());
            let scrubber = scrubber.as_deref().filter(|scrubber| !scrubber.is_empty());
            for entry in &entries {
                lines.push(line_of(entry, scrubber)?);
            }
            nypi_vault::jsonl::append_all(&self.path, &lines)?;
            self.header_written = true;
        }
        for entry in entries {
            self.index(entry);
        }
        Ok(())
    }

    fn index(&mut self, entry: Entry) {
        self.leaf = Some(entry.id().to_string());
        self.by_id.insert(entry.id().to_string(), self.entries.len());
        self.entries.push(entry);
    }
}

/// One line of the file. Typed entries keep their field order (Pi's), and a system message its
/// sections in theirs; the rest are written as they were read.
#[derive(Serialize)]
#[serde(untagged)]
enum Line<'a> {
    Header(&'a Header),
    Typed(&'a Entry),
    Raw(&'a Value),
    Scrubbed(Value),
}

/// `entry` as its line. One holding a known secret is written scrubbed as a value (as JSON text,
/// a secret holding a newline or a quote is escaped and no longer matches), and loses only that
/// order.
fn line_of<'a>(entry: &'a Entry, scrubber: Option<&nypi_vault::secrets::SecretScrubber>) -> anyhow::Result<Line<'a>> {
    let plain = match entry {
        Entry::Other { raw, .. } => Line::Raw(raw),
        typed => Line::Typed(typed),
    };
    let Some(scrubber) = scrubber else { return Ok(plain) };
    let before = serde_json::to_value(&plain)?;
    let mut value = before.clone();
    scrubber.scrub_value(&mut value);
    Ok(if value == before { plain } else { Line::Scrubbed(value) })
}

/// Whether the file at `path` holds nothing but the start of its first line.
fn torn_at_birth(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else { return false };
    // A header is a few hundred bytes; a first line longer than this is not one torn.
    let mut start = Vec::new();
    file.take(64 << 10).read_to_end(&mut start).is_ok() && start.len() < (64 << 10) && !start.contains(&b'\n')
}

/// Every message of the session file at `path`, in the order written, for a reader that keeps no
/// tree: one line is in memory at a time, and one that does not read is passed over, as `open`
/// passes over it.
pub fn read_messages(path: &Path, mut take: impl FnMut(Message)) -> anyhow::Result<()> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut line = Vec::new();
    let mut header = true;
    while reader.read_until(b'\n', &mut line)? > 0 {
        let text = String::from_utf8_lossy(&line);
        if !text.trim().is_empty() {
            if std::mem::take(&mut header) {
                let header: Header = serde_json::from_str(&text)?;
                if header.kind != "session" {
                    bail!("{} is not a session file", path.display());
                }
            } else if let Some(Entry::Message { message, .. }) = parse_entry(&text) {
                take(message);
            }
        }
        line.clear();
    }
    Ok(())
}

fn parse_entry(line: &str) -> Option<Entry> {
    // Deserialize directly from `line` first so ordered maps such as `SystemMessage::sections`
    // keep their written order instead of being sorted by `serde_json::Value`'s `BTreeMap`.
    if let Ok(entry) = serde_json::from_str::<Entry>(line) {
        return Some(entry);
    }
    let value: Value = serde_json::from_str(line).ok()?;
    // Kept as written, so the tree stays whole: Pi's other message roles (`bashExecution`,
    // `custom`, `branchSummary`) are not provider messages, and other entry types are Pi's.
    let meta: Meta = serde_json::from_value(value.clone()).ok()?;
    Some(Entry::Other { meta, raw: value })
}

/// A shell command the user ran, as Pi records it (`!command`; `!!command` keeps it out of
/// model context).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashExecution {
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclude_from_context: bool,
}

impl BashExecution {
    /// What the model sees (Pi's `bashExecutionToText`).
    pub fn context_text(&self) -> String {
        let mut text = format!("Ran `{}`\n", self.command);
        if self.output.is_empty() {
            text.push_str("(no output)");
        } else {
            text.push_str(&format!("```\n{}\n```", self.output));
        }
        if self.cancelled {
            text.push_str("\n\n(command cancelled)");
        } else if let Some(code) = self.exit_code.filter(|c| *c != 0) {
            text.push_str(&format!("\n\nCommand exited with code {code}"));
        }
        if let (true, Some(path)) = (self.truncated, &self.full_output_path) {
            text.push_str(&format!("\n\n[Output truncated. Full output: {path}]"));
        }
        text
    }

    /// The user-role message the model sees, or None when it is kept out of context.
    pub fn context_message(&self) -> Option<Message> {
        (!self.exclude_from_context)
            .then(|| user_message(vec![ContentBlock::text(self.context_text())], self.timestamp))
    }
}

const BRANCH_SUMMARY_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
const BRANCH_SUMMARY_SUFFIX: &str = "</summary>";

fn user_message(content: Vec<ContentBlock>, timestamp: i64) -> Message {
    Message::User(UserMessage { content, timestamp })
}

/// Content Pi stores as a string or as blocks.
#[derive(Deserialize)]
struct PiContent(#[serde(deserialize_with = "content_from_string_or_blocks")] Vec<ContentBlock>);

/// The user-role message a Pi entry NyPi keeps as written puts in context, as Pi's
/// `convertToLlm` turns its non-provider messages into user messages.
fn pi_context_message(meta: &Meta, raw: &Value) -> Option<Message> {
    let content = |value: &Value| serde_json::from_value::<PiContent>(value.clone()).ok().map(|c| c.0);
    let timestamp = |value: &Value| value.as_i64().unwrap_or_else(now_ms);
    let branch_summary = |summary: &str, at: i64| {
        user_message(vec![ContentBlock::text(format!("{BRANCH_SUMMARY_PREFIX}{summary}{BRANCH_SUMMARY_SUFFIX}"))], at)
    };
    match raw["type"].as_str()? {
        "message" => {
            let message = &raw["message"];
            match message["role"].as_str()? {
                "bashExecution" => serde_json::from_value::<BashExecution>(message.clone()).ok()?.context_message(),
                "custom" => Some(user_message(content(&message["content"])?, timestamp(&message["timestamp"]))),
                "branchSummary" => Some(branch_summary(message["summary"].as_str()?, timestamp(&message["timestamp"]))),
                _ => None,
            }
        }
        "custom_message" => Some(user_message(content(&raw["content"]).unwrap_or_default(), meta.at_ms())),
        "branch_summary" => raw["summary"].as_str().filter(|s| !s.is_empty()).map(|s| branch_summary(s, meta.at_ms())),
        _ => None,
    }
}

/// What `entry` puts in model context, after its context edit.
pub(crate) fn entry_message(entry: &Entry, edits: &Edits) -> Option<Message> {
    let (meta, message) = match entry {
        Entry::Message { meta, message } => (meta, message.clone()),
        Entry::Other { meta, raw } => (meta, pi_context_message(meta, raw)?),
        Entry::Compaction { meta, summary, .. } => return Some(summary_message(summary, meta.at_ms())),
        _ => return None,
    };
    match edits.get(&meta.id) {
        None => Some(message),
        Some(None) => None,
        Some(Some(replacement)) => {
            let mut message = message;
            match &mut message {
                Message::User(m) => m.content = replacement.content.clone(),
                Message::Assistant(m) => m.content = replacement.content.clone(),
                Message::ToolResult(m) => m.content = replacement.content.clone(),
                Message::System(_) => {}
            }
            Some(message)
        }
    }
}

#[cfg(test)]
fn message_content(message: &Message) -> Vec<ContentBlock> {
    match message {
        Message::User(m) => m.content.clone(),
        Message::Assistant(m) => m.content.clone(),
        Message::ToolResult(m) => m.content.clone(),
        Message::System(_) => Vec::new(),
    }
}

/// The user-role message a compaction summary becomes in model context, as of `at` (when the
/// compaction was made, in milliseconds): usage reported by replies after that is of the compacted
/// context, also in a session opened again long afterwards (decision D134).
pub fn summary_message(summary: &str, at: i64) -> Message {
    Message::User(UserMessage {
        content: vec![ContentBlock::text(format!("{COMPACTION_SUMMARY_PREFIX}{summary}{COMPACTION_SUMMARY_SUFFIX}"))],
        timestamp: at,
    })
}

/// True for the user-role message produced by `summary_message`.
pub fn is_summary_message(message: &Message) -> bool {
    matches!(message, Message::User(user)
        if matches!(user.content.first(), Some(ContentBlock::Text { text, .. }) if text.starts_with(COMPACTION_SUMMARY_PREFIX)))
}

/// `sessions/--Users-me-project--/`, Pi's per-cwd directory naming.
/// The folder under `sessions/` that holds the hub's one conversation.
pub const PRIMARY_DIR: &str = "primary";

fn session_dir(sessions_dir: &Path, cwd: &Path) -> PathBuf {
    let slug = cwd.display().to_string().trim_start_matches('/').replace(['/', '\\', ':'], "-");
    sessions_dir.join(format!("--{slug}--"))
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_reloads_and_applies_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work/proj"));
        store.append_model_change("anthropic", "claude-sonnet-5-5").unwrap();
        store.append_message(Message::user_text("one")).unwrap();
        let kept = store.append_message(Message::user_text("two")).unwrap();
        store.append_compaction("SUMMARY".into(), kept, 100, None).unwrap();
        store.append_message(Message::user_text("three")).unwrap();

        let reopened = SessionStore::open(&store.path).unwrap();
        let ctx = reopened.context();
        let texts: Vec<String> = ctx
            .messages
            .iter()
            .map(|m| match m {
                Message::User(u) => text_of(&u.content),
                _ => String::new(),
            })
            .collect();
        assert_eq!(texts.len(), 3);
        assert!(texts[0].contains("SUMMARY"));
        assert_eq!(&texts[1..], ["two", "three"]);
        assert_eq!(ctx.model.as_deref(), Some("anthropic/claude-sonnet-5-5"));
        assert_eq!(SessionStore::most_recent(dir.path(), Path::new("/work/proj")), Some(store.path.clone()));
    }

    /// A session given the home's scrubber writes no secret, one JSON text would escape
    /// included; a branch of it scrubs too, and what holds none is written as it was.
    #[test]
    fn a_scrubbed_session_writes_no_secret_to_its_file() {
        use nypi_vault::secrets::{Handle, LiveScrubber, Secret, SecretScrubber};
        let dir = tempfile::tempdir().unwrap();
        let pem = "-----BEGIN KEY-----\nQx7\"Zr8\\Wv5\tKp3\n-----END KEY-----";
        let scrubber = SecretScrubber::new([(Handle::parse("cred://tls/key").unwrap(), Secret::new(pem))]);
        let mut store = SessionStore::create(dir.path(), Path::new("/work/proj"));
        store.scrub_with(std::sync::Arc::new(LiveScrubber::fixed(scrubber)));
        store.append_message(Message::user_text("hello")).unwrap();
        let secret = store.append_message(Message::user_text(format!("the key: {pem}"))).unwrap();
        let branch = store.branched(&secret).unwrap();
        for path in [&store.path, &branch.path] {
            let text = std::fs::read_to_string(path).unwrap();
            assert!(!text.contains("Qx7") && !text.contains("Kp3"), "{text}");
            assert_eq!(texts(&SessionStore::open(path).unwrap()), ["hello", "the key: [REDACTED:cred://tls/key]"]);
        }
        let first = std::fs::read_to_string(&store.path).unwrap().lines().nth(1).unwrap().to_string();
        assert_eq!(first, serde_json::to_string(&store.entries()[0]).unwrap(), "written as it was");
    }

    fn texts(store: &SessionStore) -> Vec<String> {
        store.context().messages.iter().map(|m| text_of(&super::message_content(m))).collect()
    }

    #[test]
    fn context_edits_omit_or_replace_messages_and_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work/proj"));
        let first = store.append_message(Message::user_text("one")).unwrap();
        let second = store.append_message(Message::user_text("two")).unwrap();
        store.append_message(Message::user_text("three")).unwrap();
        store.append_context_edit(&first, None).unwrap();
        let replacement = Replacement { content: vec![ContentBlock::text("TWO")] };
        store.append_context_edit(&second, Some(replacement)).unwrap();
        assert_eq!(texts(&store), ["TWO", "three"]);

        let reopened = SessionStore::open(&store.path).unwrap();
        assert_eq!(texts(&reopened), ["TWO", "three"]);
        assert_eq!(reopened.entries().len(), 5, "the edited messages stay in the file");
        assert!(store.append_context_edit("missing", None).is_err());
    }

    #[test]
    fn reads_pi_context_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"s","timestamp":"t","cwd":"/"}"#, "\n",
                r#"{"type":"message","id":"a","parentId":null,"timestamp":"t","message":{"role":"user","content":"hi","timestamp":1}}"#, "\n",
                r#"{"type":"message","id":"b","parentId":"a","timestamp":"t","message":{"role":"user","content":"secret","timestamp":2}}"#, "\n",
                r#"{"type":"context_edit","id":"c","parentId":"b","timestamp":"t","targetId":"a","replacement":{"content":"hello"}}"#, "\n",
                r#"{"type":"context_edit","id":"d","parentId":"c","timestamp":"t","targetId":"b","replacement":null}"#, "\n",
            ),
        )
        .unwrap();
        let store = SessionStore::open(&path).unwrap();
        assert_eq!(texts(&store), ["hello"]);
    }

    /// Pi entries by hand: id, parent, type, and the rest of the fields.
    fn pi_session(dir: &Path, lines: &[serde_json::Value]) -> SessionStore {
        let path = dir.join("pi.jsonl");
        let mut text = r#"{"type":"session","version":3,"id":"s","timestamp":"t","cwd":"/work"}"#.to_string() + "\n";
        for line in lines {
            text.push_str(&format!("{line}\n"));
        }
        std::fs::write(&path, text).unwrap();
        SessionStore::open(&path).unwrap()
    }

    fn user(id: &str, parent: Option<&str>, at: &str, text: &str) -> serde_json::Value {
        serde_json::json!({ "type": "message", "id": id, "parentId": parent, "timestamp": at,
            "message": { "role": "user", "content": text, "timestamp": 1 } })
    }

    #[test]
    fn the_tree_has_pi_shape_with_branches_oldest_first_and_labels() {
        let dir = tempfile::tempdir().unwrap();
        let store = pi_session(
            dir.path(),
            &[
                user("a", None, "2026-01-01T00:00:00Z", "root"),
                user("c", Some("a"), "2026-01-01T00:00:02Z", "newer branch"),
                user("b", Some("a"), "2026-01-01T00:00:01Z", "older branch"),
                serde_json::json!({ "type": "label", "id": "l", "parentId": "c", "timestamp": "2026-01-01T00:00:03Z",
                "targetId": "b", "label": "keep" }),
            ],
        );
        let tree = store.tree_json();
        assert_eq!(tree.len(), 1);
        let children = tree[0]["children"].as_array().unwrap();
        let ids: Vec<&str> = children.iter().map(|n| n["entry"]["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["b", "c"], "children oldest first");
        assert_eq!(children[0]["label"], "keep");
        assert_eq!(children[1]["children"][0]["entry"]["type"], "label", "unknown entries keep their fields");
    }

    #[test]
    fn a_tree_as_deep_as_a_long_session_is_built_without_recursion() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work"));
        store.path = PathBuf::new();
        for i in 0..50_000 {
            store.append_message(Message::user_text(i.to_string())).unwrap();
        }
        // Built on a small stack, so a recursive build would overflow; written and freed on a
        // large one, as the RPC writer does.
        let tree = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || store.tree_json())
            .unwrap()
            .join()
            .expect("built without overflowing a 256 KB stack");
        let size = std::thread::Builder::new()
            .stack_size(512 << 20)
            .spawn(move || serde_json::Value::Array(tree).to_string().len())
            .unwrap()
            .join()
            .unwrap();
        assert!(size > 50_000 * 50);
    }

    #[test]
    fn a_branched_session_keeps_the_path_and_its_labels() {
        let dir = tempfile::tempdir().unwrap();
        let store = pi_session(
            dir.path(),
            &[
                user("a", None, "t1", "one"),
                serde_json::json!({ "type": "label", "id": "l", "parentId": "a", "timestamp": "t2", "targetId": "a", "label": "start" }),
                user("b", Some("l"), "t3", "two"),
                serde_json::json!({ "type": "compaction", "id": "k", "parentId": "b", "timestamp": "t4",
                "summary": "S", "firstKeptEntryId": "l", "tokensBefore": 10 }),
                user("x", Some("a"), "t5", "elsewhere"),
            ],
        );
        let branched = store.branched("k").unwrap();
        assert_eq!(branched.header.parent_session.as_deref(), Some(store.path.to_str().unwrap()));
        let entries = branched.entries();
        let ids: Vec<&str> = entries.iter().map(|e| e.id()).collect();
        assert_eq!(&ids[..3], ["a", "b", "k"], "the other branch and the label are not in the path");
        assert_eq!(entries[1].meta().parent_id.as_deref(), Some("a"), "re-chained past the label");
        assert!(matches!(&entries[2], Entry::Compaction { first_kept_entry_id, .. } if first_kept_entry_id == "b"));
        assert_eq!(entries[3].to_json()["targetId"], "a", "the label is re-created at the end");
        let reopened = SessionStore::open(&branched.path).unwrap();
        assert_eq!(reopened.entries().len(), 4);
    }

    #[test]
    fn session_names_come_from_the_newest_info_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work"));
        assert_eq!(store.session_name(), None);
        store.append_session_info("Trip\nplanning ").unwrap();
        assert_eq!(store.session_name().as_deref(), Some("Trip planning"));
        store.append_session_info("").unwrap();
        assert_eq!(SessionStore::open(&store.path).unwrap().session_name(), None, "an empty name clears it");
    }

    #[test]
    fn pi_messages_beyond_provider_roles_reach_context_as_pi_converts_them() {
        let dir = tempfile::tempdir().unwrap();
        let bash = |id: &str, parent: &str, command: &str, exclude: bool| {
            serde_json::json!({ "type": "message", "id": id, "parentId": parent, "timestamp": "t",
                "message": { "role": "bashExecution", "command": command, "output": "hi", "exitCode": 2,
                    "cancelled": false, "truncated": false, "timestamp": 5, "excludeFromContext": exclude } })
        };
        let store = pi_session(
            dir.path(),
            &[
                user("a", None, "t", "start"),
                bash("b", "a", "echo hi", false),
                bash("c", "b", "cat secrets", true),
                serde_json::json!({ "type": "custom_message", "id": "d", "parentId": "c", "timestamp": "t",
                "customType": "note", "content": "from an extension", "display": true }),
                serde_json::json!({ "type": "branch_summary", "id": "e", "parentId": "d", "timestamp": "t",
                "fromId": "x", "summary": "tried another way" }),
                user("f", Some("e"), "t", "end"),
            ],
        );
        let texts: Vec<String> = store.context().messages.iter().map(|m| text_of(&super::message_content(m))).collect();
        assert_eq!(texts.len(), 5, "{texts:?}");
        assert_eq!(texts[1], "Ran `echo hi`\n```\nhi\n```\n\nCommand exited with code 2");
        assert!(!texts.iter().any(|t| t.contains("secrets")), "!! output stays out of context");
        assert_eq!(texts[2], "from an extension");
        assert!(
            texts[3].starts_with("The following is a summary of a branch") && texts[3].contains("tried another way")
        );
        assert_eq!(texts[4], "end", "the entries after them stay on the branch");
    }

    #[test]
    fn keeps_unknown_pi_entries_in_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"s","timestamp":"t","cwd":"/"}"#, "\n",
                r#"{"type":"message","id":"a","parentId":null,"timestamp":"t","message":{"role":"user","content":"hi","timestamp":1}}"#, "\n",
                r#"{"type":"label","id":"b","parentId":"a","timestamp":"t","label":"x"}"#, "\n",
                r#"{"type":"message","id":"c","parentId":"b","timestamp":"t","message":{"role":"user","content":"there","timestamp":2}}"#, "\n",
            ),
        )
        .unwrap();
        let store = SessionStore::open(&path).unwrap();
        assert_eq!(store.context().messages.len(), 2);
    }

    /// What a crash leaves of a message that ended in `日`: cut inside that character.
    fn tear(path: &Path) {
        use std::io::Write;
        let line =
            r#"{"type":"message","id":"torn","parentId":null,"timestamp":"t","message":{"role":"user","content":"日"#;
        let torn = &line.as_bytes()[..line.len() - 1];
        assert!(std::str::from_utf8(torn).is_err());
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(torn).unwrap();
    }

    /// The primary conversation is what the hub starts on: a write cut off by a crash, inside a
    /// character even, costs that line alone, and the next entry is a line of its own.
    #[test]
    fn a_tail_torn_inside_a_character_costs_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::primary(dir.path(), Path::new("/work")).unwrap();
        store.append_message(Message::user_text("one")).unwrap();
        tear(&store.path);

        let mut reopened = SessionStore::primary(dir.path(), Path::new("/work")).unwrap();
        assert_eq!(
            (reopened.header.id.as_str(), texts(&reopened)),
            (store.header.id.as_str(), vec!["one".to_string()])
        );
        reopened.append_message(Message::user_text("two")).unwrap();
        let again = SessionStore::open(&store.path).unwrap();
        assert_eq!(texts(&again), ["one", "two"]);
        assert_eq!(again.entries().len(), 2);
    }

    /// A line spoiled between two that read: what follows it follows what came before it.
    #[test]
    fn what_followed_a_lost_line_stays_on_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work"));
        for text in ["one", "lost", "three", "four"] {
            store.append_message(Message::user_text(text)).unwrap();
        }
        let file = std::fs::read_to_string(&store.path).unwrap();
        let spoiled: Vec<String> =
            file.lines().map(|line| if line.contains("lost") { line[..20].to_string() } else { line.into() }).collect();
        std::fs::write(&store.path, spoiled.join("\n")).unwrap();
        assert_eq!(texts(&SessionStore::open(&store.path).unwrap()), ["one", "three", "four"]);
    }

    /// A session torn inside its header held nothing: the conversation before it is the newest,
    /// and a home with only that one begins a new conversation instead of never starting.
    #[test]
    fn a_session_torn_at_its_header_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join(PRIMARY_DIR);
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::write(primary.join("9999-torn.jsonl"), r#"{"type":"sess"#).unwrap();
        let mut store = SessionStore::primary(dir.path(), Path::new("/work")).unwrap();
        store.append_message(Message::user_text("hello")).unwrap();
        assert_eq!(texts(&SessionStore::primary(dir.path(), Path::new("/work")).unwrap()), ["hello"]);
        // One that is whole but not a session is still said, never passed over in silence.
        std::fs::write(primary.join("9999-torn.jsonl"), "{\"type\":\"other\"}\n").unwrap();
        assert!(SessionStore::primary(dir.path(), Path::new("/work")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_session_is_the_users_alone_and_two_stores_never_mix_their_lines() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut first = SessionStore::create(dir.path(), Path::new("/work"));
        first.append_message(Message::user_text("start")).unwrap();
        assert_eq!(std::fs::metadata(&first.path).unwrap().permissions().mode() & 0o777, 0o600);
        std::thread::scope(|scope| {
            for writer in 0..4 {
                let path = first.path.clone();
                scope.spawn(move || {
                    let mut store = SessionStore::open(&path).unwrap();
                    for i in 0..5 {
                        store.append_message(Message::user_text(format!("{writer} {i} {}", "x".repeat(9000)))).unwrap();
                    }
                });
            }
        });
        assert_eq!(SessionStore::open(&first.path).unwrap().entries().len(), 21);
    }

    /// A compacted session opened again: the summary is as old as its compaction, so the usage a
    /// reply since then reported counts, and the usage from before it does not.
    #[test]
    fn a_reopened_summary_keeps_the_time_of_its_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SessionStore::create(dir.path(), Path::new("/work"));
        let reply = |tokens: u64, at: i64| {
            let mut reply = nypi_ai::AssistantMessage::empty("faux", "faux", "m");
            reply.content = vec![ContentBlock::text("ok")];
            reply.usage.total_tokens = tokens;
            reply.timestamp = at;
            Message::Assistant(reply)
        };
        let kept = store.append_message(reply(90_000, now_ms() - 1000)).unwrap();
        store.append_compaction("SUMMARY".into(), kept, 90_000, None).unwrap();
        let open = || crate::compaction::context_tokens(&SessionStore::open(&store.path).unwrap().context().messages);
        assert!(open() < 1000, "the usage from before the compaction is of the context it replaced");
        let mut again = SessionStore::open(&store.path).unwrap();
        again.append_message(reply(4321, now_ms() + 5)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(open(), 4321);
    }
}
