//! What the chat module may look up itself (decision D82): Lucia's own notes, memory, assets,
//! schedules, and goals, read in the hub's process from the same stores the worker uses. A
//! question about her own state ("when does the domain renew?", "what did we decide about the
//! importer?") is then answered in the turn it was asked, instead of as a task of its own.
//!
//! Only reading. Each tool here wraps the worker's own and lets through only the actions that
//! read; anything else is refused with a result that says the Principal does it. No tool here
//! changes a store, so the chat module still holds nothing that acts.
//!
//! Since decision D114 these are the tools of chat's lookups, which call them side by side, and
//! a search here waits for its query's embedding at most `QUICK_QUERY_WAIT` before it ranks by
//! words.
//!
//! Since decision D84 chat also reads files on the devices (`read`, `grep`, `find`, `ls`),
//! through the conversation's place and at the owner's focus, under three guards that keep a
//! read from ever holding the owner up: the Inspector's guard and approval policy are judged
//! before the call, and a read that would ask the owner is refused at once instead of asking;
//! the call has 1.5 seconds; and what it returns is cut to 4,000 characters.
//!
//! Since decision D105 chat also reads the public web with `web_fetch` (tools/web_fetch.rs):
//! GET only, public addresses only, no credentials, 3.5 seconds and 6,000 characters, scrubbed
//! of secrets; judged like a device read and refused at once where it would need approval.

use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::{ContentBlock, ToolDefinition};
use serde_json::Value;

/// How long a search of chat's waits for its query's embedding before ranking by words
/// (decision D114): a slow embedding source never holds a lookup up.
pub const QUICK_QUERY_WAIT: std::time::Duration = std::time::Duration::from_millis(800);

/// The longest excerpt of a vault note chat is shown; the worker reads whole notes.
pub const VAULT_EXCERPT_CHARS: usize = 2000;

/// The worker's tools chat gets, each with the actions it may use (none: the tool only reads)
/// and how much of its result it is shown.
const READ_ONLY: [(&str, &[&str], Option<usize>); 7] = [
    ("vault_search", &[], None),
    ("vault_list", &[], None),
    ("vault_read", &[], Some(VAULT_EXCERPT_CHARS)),
    ("memory", &["recall"], None),
    ("asset_manage", &["list", "get", "expiring_within_days"], None),
    ("schedule", &["list"], None),
    ("goals", &["list"], None),
];

/// Whether a call of store tool `name` with `arguments` only reads (decision D87: any other
/// call changes a store).
pub fn reads_only(name: &str, arguments: &Value) -> bool {
    WEB_READS.contains(&name)
        || READ_ONLY.iter().any(|(tool, actions, _)| {
            *tool == name && (actions.is_empty() || arguments["action"].as_str().is_some_and(|a| actions.contains(&a)))
        })
}

/// How long a device read of chat's may take.
pub const DEVICE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);
/// What a device read of chat's returns, at most.
pub const DEVICE_READ_CHARS: usize = 4000;
/// The device tools chat reads with.
pub const DEVICE_READS: [&str; 4] = ["read", "grep", "find", "ls"];
/// The web tools chat reads with (decision D105).
pub const WEB_READS: [&str; 1] = ["web_fetch"];

/// Chat's quick read of the public web (decision D105): `web_fetch` at chat's limits, scrubbed
/// with `scrubber`, judged by `inspector` and never asked about.
pub fn web_reads(
    inspector: Arc<crate::inspector::Inspector>,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
) -> Vec<Arc<dyn Tool>> {
    let inner: Arc<dyn Tool> = Arc::new(crate::tools::web_fetch::WebFetchTool::for_chat(scrubber));
    vec![Arc::new(Unasked { inner, inspector }) as Arc<dyn Tool>]
}

/// A tool of chat's that the Inspector judges before the call and that never waits for the
/// user: what would need approval is refused at once, as a result chat can act on.
struct Unasked {
    inner: Arc<dyn Tool>,
    inspector: Arc<crate::inspector::Inspector>,
}

#[async_trait]
impl Tool for Unasked {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let name = self.inner.definition().name;
        match self.inspector.allowed_unasked(&name, &arguments) {
            Ok(()) => self.inner.execute(arguments, ctx).await,
            Err(why) if why.contains("requires approval") => Ok(ToolOutput::error(format!(
                "{name} would need the user's approval here; to have a worker do it, escalate to the Principal (end \
                 your reply with [[PRINCIPAL]])"
            ))),
            Err(why) => Ok(ToolOutput::error(why)),
        }
    }
}

/// Chat's time-boxed reads of `tools` (the worker's device tools), judged by `inspector`, at
/// the owner's `focus` (decision D84). `here` is the name of the computer the hub runs on, when
/// the place is routed: a call names its device, so it never follows the worker's focus.
pub fn device_reads(
    tools: &[Arc<dyn Tool>],
    inspector: Arc<crate::inspector::Inspector>,
    focus: Arc<std::sync::Mutex<Option<crate::place::Focus>>>,
    here: Option<String>,
) -> Vec<Arc<dyn Tool>> {
    DEVICE_READS
        .iter()
        .filter_map(|name| {
            let inner = tools.iter().find(|tool| tool.definition().name == *name)?.clone();
            let routed = inner.definition().parameters["properties"]["device"].is_object();
            Some(Arc::new(TimeBoxed {
                inner,
                inspector: inspector.clone(),
                focus: focus.clone(),
                here: here.clone().filter(|_| routed),
            }) as Arc<dyn Tool>)
        })
        .collect()
}

struct TimeBoxed {
    inner: Arc<dyn Tool>,
    inspector: Arc<crate::inspector::Inspector>,
    focus: Arc<std::sync::Mutex<Option<crate::place::Focus>>>,
    here: Option<String>,
}

impl TimeBoxed {
    /// The call as it is carried out: at the owner's focus, a relative path made absolute
    /// against it, and the device named.
    fn placed(&self, mut arguments: Value) -> Value {
        let Some(object) = arguments.as_object_mut() else { return arguments };
        let focus = self.focus.lock().unwrap().clone();
        let named = object.get("device").and_then(Value::as_str).is_some_and(|device| !device.trim().is_empty());
        if let Some(focus) = focus.filter(|_| !named) {
            let folder = std::path::Path::new(&focus.folder);
            let path = object.get("path").and_then(Value::as_str).map(str::to_string);
            let absolute = match path {
                Some(path) if std::path::Path::new(&path).is_absolute() || path.starts_with('~') => path,
                Some(path) => folder.join(path).display().to_string(),
                None => focus.folder.clone(),
            };
            object.insert("path".into(), Value::String(absolute));
            if let Some(device) = focus.device.or_else(|| self.here.clone()) {
                object.insert("device".into(), Value::String(device));
            }
        } else if !named && let Some(here) = &self.here {
            object.insert("device".into(), Value::String(here.clone()));
        }
        arguments
    }
}

#[async_trait]
impl Tool for TimeBoxed {
    fn definition(&self) -> ToolDefinition {
        let mut definition = self.inner.definition();
        definition.description = format!(
            "{} Read only, and quick: relative paths start at the folder the user is at; a read that takes over 1.5 \
             seconds is stopped, one that would need the user's approval is refused, and you are shown at most \
             {DEVICE_READ_CHARS} characters. For a longer search, escalate to the Principal (end your reply with \
             [[PRINCIPAL]]).",
            definition.description
        );
        definition
    }

    fn prepare_arguments(&self, arguments: Value) -> Value {
        self.inner.prepare_arguments(arguments)
    }

    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let name = self.inner.definition().name;
        let arguments = self.placed(arguments);
        // Judged before the call, never asked about: a read never waits on the owner.
        if let Err(why) = self.inspector.allowed_unasked(&name, &arguments) {
            return Ok(ToolOutput::error(why));
        }
        // Its own stop, so a read that runs over ends without ending chat's turn.
        let mut ctx = ctx;
        ctx.cancel = ctx.cancel.child_token();
        let cancel = ctx.cancel.clone();
        let run = self.inner.execute(arguments, ctx);
        tokio::pin!(run);
        tokio::select! {
            output = &mut run => {
                let mut output = output?;
                output.content = output.content.into_iter().map(|block| excerpt(block, DEVICE_READ_CHARS)).collect();
                Ok(output)
            }
            _ = tokio::time::sleep(DEVICE_READ_TIMEOUT) => {
                // Stopped, not dropped: a read on another device is told to stop there too, and
                // given a moment to do so.
                cancel.cancel();
                let _ = tokio::time::timeout(std::time::Duration::from_millis(250), &mut run).await;
                Ok(ToolOutput::error(
                    "Read timed out (>1.5s); tell the user, and escalate to the Principal (end your reply with \
                     [[PRINCIPAL]]) for a background scan",
                ))
            }
        }
    }
}

/// The tool names chat may look things up with.
pub fn names() -> Vec<&'static str> {
    READ_ONLY.iter().map(|(name, _, _)| *name).chain(WEB_READS).collect()
}

/// Chat's read-only view of `tools` (the worker's): the ones in `READ_ONLY` that the runtime
/// has, each limited to reading.
pub fn read_only_tools(tools: &[Arc<dyn Tool>]) -> Vec<Arc<dyn Tool>> {
    READ_ONLY
        .iter()
        .filter_map(|(name, actions, cap)| {
            let inner = tools.iter().find(|tool| tool.definition().name == *name)?.clone();
            Some(Arc::new(ReadOnly { inner, actions, cap: *cap }) as Arc<dyn Tool>)
        })
        .collect()
}

struct ReadOnly {
    inner: Arc<dyn Tool>,
    /// The actions let through; empty for a tool that has none and only reads.
    actions: &'static [&'static str],
    cap: Option<usize>,
}

#[async_trait]
impl Tool for ReadOnly {
    fn definition(&self) -> ToolDefinition {
        let mut definition = self.inner.definition();
        if !self.actions.is_empty() {
            if let Some(action) = definition.parameters.pointer_mut("/properties/action") {
                action["enum"] = Value::from(self.actions.to_vec());
            }
            definition.description = format!(
                "Read only here ({}): for changes, escalate to the Principal with [[PRINCIPAL]]. {}",
                self.actions.join(", "),
                definition.description
            );
        }
        if let Some(cap) = self.cap {
            definition.description = format!(
                "{} You are shown at most {cap} characters; a worker reads the whole note.",
                definition.description
            );
        }
        definition
    }

    // What only reads runs beside other reads (decision D114): the memory tool asks for calls
    // in turn for its writes, which never get through here.
    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Parallel
    }

    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let name = self.inner.definition().name;
        if !self.actions.is_empty() {
            let action = arguments["action"].as_str().unwrap_or_default();
            if !self.actions.contains(&action) {
                return Ok(ToolOutput::error(format!(
                    "{name} only reads here ({}). To {} anything, escalate to the Principal (end your reply with \
                     [[PRINCIPAL]]).",
                    self.actions.join(", "),
                    if action.is_empty() { "change" } else { action }
                )));
            }
        }
        let mut arguments = arguments;
        if ["vault_search", "memory"].contains(&name.as_str())
            && let Some(object) = arguments.as_object_mut()
        {
            let wait = u64::try_from(QUICK_QUERY_WAIT.as_millis()).unwrap_or(u64::MAX);
            object.insert(nypi_vault::tools::QUERY_WAIT_ARG.into(), Value::from(wait));
        }
        let mut output = self.inner.execute(arguments, ctx).await?;
        if let Some(cap) = self.cap {
            output.content = output.content.into_iter().map(|block| excerpt(block, cap)).collect();
        }
        Ok(output)
    }
}

/// A text block cut to `cap` characters, saying so.
fn excerpt(block: ContentBlock, cap: usize) -> ContentBlock {
    match block {
        ContentBlock::Text { text, .. } if text.chars().count() > cap => {
            let total = text.chars().count();
            let cut: String = text.chars().take(cap).collect();
            ContentBlock::text(format!("{cut}\n[excerpt: {cap} of {total} characters; a worker can read the rest]"))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use nypi_agent::ToolContext;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::config::Paths;
    use crate::inspector::{ApprovalSettings, Guard, Inspector};
    use crate::protected::Protected;

    /// A `read` that takes as long as it is told, and says whether it was stopped.
    struct SlowRead {
        takes: Duration,
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl Tool for SlowRead {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "read".into(),
                description: "Read a file.".into(),
                parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            }
        }

        async fn execute(&self, _arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
            tokio::select! {
                _ = tokio::time::sleep(self.takes) => Ok(ToolOutput::text("x".repeat(9000))),
                _ = ctx.cancel.cancelled() => {
                    self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(ToolOutput::error("stopped"))
                }
            }
        }
    }

    fn reads(takes: Duration) -> (Arc<dyn Tool>, Arc<std::sync::atomic::AtomicBool>, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let protected = Protected::from_parts(home.path(), None, Vec::new(), vec![paths.auth()]);
        let guard = Guard::new(&paths, home.path(), protected, false);
        let (alerts, _) = tokio::sync::mpsc::unbounded_channel();
        let inspector = Arc::new(Inspector::new(&paths, "s", &ApprovalSettings::default(), alerts, guard));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slow: Arc<dyn Tool> = Arc::new(SlowRead { takes, stopped: stopped.clone() });
        let tool = device_reads(&[slow], inspector, Arc::default(), None).remove(0);
        (tool, stopped, home)
    }

    fn ctx() -> ToolContext {
        let (sink, _) = tokio::sync::mpsc::unbounded_channel();
        ToolContext::new("c1".into(), "read".into(), CancellationToken::new(), sink)
    }

    #[tokio::test]
    async fn a_read_that_runs_over_is_stopped_at_its_time_and_says_what_to_do() {
        let (tool, stopped, _home) = reads(Duration::from_secs(30));
        let started = Instant::now();
        let output = tool.execute(json!({ "path": "big.log" }), ctx()).await.unwrap();
        let took = started.elapsed();
        assert!(took >= DEVICE_READ_TIMEOUT && took < Duration::from_secs(3), "{took:?}");
        assert!(output.is_error);
        assert!(nypi_ai::text_of(&output.content).contains("Read timed out (>1.5s)"));
        // The read itself was stopped, not left running.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(stopped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_quick_read_is_cut_to_what_chat_is_shown() {
        let (tool, _, _home) = reads(Duration::from_millis(10));
        let output = tool.execute(json!({ "path": "big.log" }), ctx()).await.unwrap();
        let text = nypi_ai::text_of(&output.content);
        assert!(!output.is_error && text.chars().count() < DEVICE_READ_CHARS + 100, "{}", text.chars().count());
    }

    #[tokio::test]
    async fn chats_web_read_is_quick_and_refused_at_once_where_it_would_be_asked_about() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let inspector = |approval: &ApprovalSettings| {
            let protected = Protected::from_parts(home.path(), None, Vec::new(), vec![paths.auth()]);
            let guard = Guard::new(&paths, home.path(), protected, false);
            let (alerts, _) = tokio::sync::mpsc::unbounded_channel();
            Arc::new(Inspector::new(&paths, "s", approval, alerts, guard))
        };
        let scrubber = Arc::new(nypi_vault::secrets::LiveScrubber::new(home.path()));
        let quick = web_reads(inspector(&ApprovalSettings::default()), scrubber.clone()).remove(0);
        assert_eq!(quick.definition().name, "web_fetch");
        assert!(quick.definition().description.contains("3.5 seconds"));
        assert!(reads_only("web_fetch", &json!({ "url": "https://api.example.com/" })));
        // Judged and let through: refused by the tool itself, a private address never reached.
        let output = quick.execute(json!({ "url": "https://10.0.0.1/" }), ctx()).await.unwrap();
        assert!(output.is_error && nypi_ai::text_of(&output.content).contains("private"));

        let listed = ApprovalSettings { tools: vec!["web_fetch".into()], ..Default::default() };
        let asked = web_reads(inspector(&listed), scrubber).remove(0);
        let started = Instant::now();
        let output = asked.execute(json!({ "url": "https://api.example.com/" }), ctx()).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(500), "nothing waited for an answer");
        let text = nypi_ai::text_of(&output.content);
        assert!(output.is_error && text.contains("[[PRINCIPAL]]"), "{text}");
    }
}
