//! What an ACP agent on the Principal may do with tools (decision D84: the Principal acts through
//! its own tools alone). Its session's MCP server is the only one whose calls are let run; every
//! other question is answered no, without asking anybody, and a tool of the agent's own that runs
//! without having asked is found in what the agent reports.
//!
//! A call of the session's own server is told by the name the agent gives it (`mcp_<server>_<tool>`),
//! or, for an agent that loads MCP tools lazily (agy 1.5.26, decision D140), by the server and tool
//! its wrapper (`call_mcp_tool`) names. Such an agent first reads the tool's schema from a file of
//! its own (`.../mcp/<server>/<tool>.json`), unasked: a read of that file, and of nothing else, is
//! of the session's own too. Each call is judged as it stands after every report of it: what an
//! update leaves out it said before, and what it says anew is judged again.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::acp_worker::mcp_call::{self, CALL_MCP_TOOL, Wrapped};
use crate::acp_worker::raw_input;

/// How long a call that says it is running has to ask: agents announce a call just before they ask.
const ASKS_WITHIN: Duration = Duration::from_millis(250);

/// The calls of one session, told apart by whose tool each is of.
pub(super) struct Lockdown {
    server: String,
    tools: HashSet<String>,
    /// Every call reported, as it stands.
    calls: HashMap<String, Reported>,
    foreign: HashMap<String, Foreign>,
}

/// What the agent said of one call, each part as it last said it.
#[derive(Default)]
struct Reported {
    name: Option<String>,
    title: Option<String>,
    kind: Option<String>,
    input: Option<Value>,
    locations: Option<Vec<String>>,
}

impl Reported {
    /// Take in what a report says anew; what it leaves out stands.
    fn merge(&mut self, call: &Value) {
        let text = |key: &str| call[key].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string);
        if let Some(name) = text("name") {
            self.name = Some(name);
        }
        if let Some(title) = text("title") {
            self.title = Some(title);
        }
        if let Some(kind) = text("kind") {
            self.kind = Some(kind);
        }
        if let Some(input) = raw_input(call) {
            self.input = Some(input.clone());
        }
        let locations: Vec<String> = call["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|location| location["path"].as_str().map(str::to_string))
            .collect();
        if !locations.is_empty() {
            self.locations = Some(locations);
        }
    }
}

/// Whose a call is, as it stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Whose {
    /// A tool of the session's own server, or a read of one's schema.
    Own,
    /// The agent's wrapper, which has not said yet what it calls: it runs nothing of the agent's
    /// own until it does, so it is not timed, but it is let run only once it names a tool of ours.
    Unsaid,
    /// A tool of the agent's own, or of another server.
    Foreign,
}

/// A call of a tool of the agent's own.
struct Foreign {
    name: String,
    /// It asked, and was refused.
    asked: bool,
    running_since: Option<Instant>,
}

impl Lockdown {
    pub(super) fn new(server: &str, tools: impl Iterator<Item = String>) -> Lockdown {
        Lockdown { server: server.into(), tools: tools.collect(), calls: HashMap::new(), foreign: HashMap::new() }
    }

    /// Whether a name is that of a tool of the session's own MCP server, as agents write it.
    fn names_own(&self, name: &str) -> bool {
        mcp_call::eager(name, &self.server).is_some_and(|tool| self.tools.contains(tool))
    }

    /// Whose a call is: by the name the agent gives it, else, for a call never found foreign, by
    /// a title that is such a name and nothing more. The wrapper is judged by what it calls, and
    /// any other call is the session's own only when it reads one of its tools' schemas and
    /// nothing else.
    fn whose(&self, id: &str, call: &Reported) -> Whose {
        let title = call.title.as_deref().filter(|title| !self.foreign.contains_key(id) && self.names_own(title));
        let name = call.name.as_deref().or(title);
        match name {
            Some(name) if self.names_own(name) => Whose::Own,
            Some(CALL_MCP_TOOL) => match mcp_call::wrapped(call.input.as_ref().unwrap_or(&Value::Null)) {
                Wrapped::Calls { server, tool, .. } if server == self.server && self.tools.contains(&tool) => {
                    Whose::Own
                }
                Wrapped::Unsaid => Whose::Unsaid,
                Wrapped::Calls { .. } | Wrapped::Unclear => Whose::Foreign,
            },
            _ if self.reads_a_schema(call) => Whose::Own,
            _ => Whose::Foreign,
        }
    }

    /// A read of the schema of a tool of the session's own server, and of nothing else.
    fn reads_a_schema(&self, call: &Reported) -> bool {
        let paths = mcp_call::paths_named(call.input.as_ref(), call.locations.as_deref().unwrap_or_default());
        call.kind.as_deref() == Some("read")
            && !paths.is_empty()
            && paths.iter().all(|path| mcp_call::is_schema_of(path, &self.server, |tool| self.tools.contains(tool)))
    }

    /// Take in a report of a call, and say whose it now is.
    fn judge(&mut self, call: &Value) -> (String, Whose) {
        let id = call["toolCallId"].as_str().unwrap_or_default().to_string();
        let reported = self.calls.entry(id.clone()).or_default();
        reported.merge(call);
        let whose = self.whose(&id, &self.calls[&id]);
        if whose != Whose::Foreign {
            // A call that changed whose tool it is of is judged by what it now says.
            self.foreign.remove(&id);
        }
        (id, whose)
    }

    /// The agent asks to run `call`: whether it may.
    pub(super) fn asked(&mut self, call: &Value) -> bool {
        let (id, whose) = self.judge(call);
        if whose == Whose::Own {
            return true;
        }
        self.foreign_call(&id).asked = true;
        false
    }

    fn foreign_call(&mut self, id: &str) -> &mut Foreign {
        let reported = &self.calls[id];
        let name = reported.name.as_deref().or(reported.title.as_deref()).or(reported.kind.as_deref());
        let name: String = name.unwrap_or("a tool").chars().take(120).collect();
        self.foreign.entry(id.to_string()).or_insert_with(|| Foreign { name, asked: false, running_since: None })
    }

    /// The agent reports on a call. Why the turn must stop, when a tool of its own ran.
    pub(super) fn update(&mut self, update: &Value, now: Instant) -> Option<String> {
        let (id, whose) = self.judge(update);
        if whose == Whose::Own {
            return None;
        }
        let call = self.foreign_call(&id);
        match update["status"].as_str() {
            // Ended without a question, or done in spite of the answer.
            Some("completed") => Some(violation(&call.name)),
            Some("failed") if !call.asked => Some(violation(&call.name)),
            Some("in_progress") if whose == Whose::Foreign => {
                call.running_since.get_or_insert(now);
                None
            }
            _ => None,
        }
    }

    /// When a call that says it is running must have asked by.
    pub(super) fn look_again_at(&self) -> Option<Instant> {
        let waiting = self.foreign.values().filter(|call| !call.asked);
        waiting.filter_map(|call| call.running_since).min().map(|since| since + ASKS_WITHIN)
    }

    /// Why the turn must stop, when such a call did not.
    pub(super) fn overdue(&self, now: Instant) -> Option<String> {
        self.foreign
            .values()
            .find(|call| !call.asked && call.running_since.is_some_and(|since| since + ASKS_WITHIN <= now))
            .map(|call| violation(&call.name))
    }
}

fn violation(name: &str) -> String {
    format!("the agent used a tool of its own, which the Principal never may ({name})")
}

/// The answer to a permission question: this call only, never "always", or no. An agent that
/// offers no such option is told the question is withdrawn, which runs nothing.
pub(super) fn permission_answer(options: &Value, allowed: bool) -> Value {
    let kind = if allowed { "allow_once" } else { "reject_once" };
    let option = options.as_array().into_iter().flatten().find(|option| option["kind"] == kind);
    match option.and_then(|option| option["optionId"].as_str()) {
        Some(option) => json!({ "outcome": "selected", "optionId": option }),
        None => json!({ "outcome": "cancelled" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lockdown() -> Lockdown {
        Lockdown::new("nypi_abc", ["start_task".to_string()].into_iter())
    }

    #[test]
    fn only_the_sessions_own_tools_are_its_own() {
        let mut lockdown = lockdown();
        for name in ["mcp_nypi_abc_start_task", "mcp__nypi_abc__start_task"] {
            assert!(lockdown.asked(&json!({ "toolCallId": name, "name": name })), "{name}");
            assert!(lockdown.asked(&json!({ "toolCallId": format!("{name}-t"), "title": name })), "by its title");
        }
        for name in
            ["start_task", "mcp_other_start_task", "mcp_nypi_abc_run_command", "mcp_nypi_abc_", "run_command", ""]
        {
            assert!(!lockdown.asked(&json!({ "toolCallId": format!("x{name}"), "name": name })), "{name}");
        }
        // A name decides, whatever the title says.
        let call = json!({ "toolCallId": "9", "name": "run_command", "title": "mcp_nypi_abc_start_task" });
        assert!(!lockdown.asked(&call));
    }

    #[test]
    fn an_unasked_call_of_its_own_is_found_and_a_refused_one_that_failed_is_not() {
        let now = Instant::now();
        let update = |id: &str, status: &str| json!({ "toolCallId": id, "name": "view_file", "status": status });
        assert!(lockdown().update(&update("1", "completed"), now).unwrap().contains("view_file"));
        assert!(lockdown().update(&update("1", "failed"), now).is_some());

        // Announced as running, then asked about: refused, and no more than that.
        let mut asks = lockdown();
        assert!(asks.update(&update("1", "in_progress"), now).is_none());
        assert_eq!(asks.look_again_at(), Some(now + ASKS_WITHIN));
        assert!(asks.overdue(now).is_none());
        assert!(!asks.asked(&json!({ "toolCallId": "1" })));
        assert!(asks.look_again_at().is_none() && asks.overdue(now + ASKS_WITHIN).is_none());
        assert!(asks.update(&update("1", "failed"), now).is_none());
        assert!(asks.update(&update("1", "completed"), now).is_some(), "done in spite of the no");

        let mut runs = lockdown();
        assert!(runs.update(&update("1", "in_progress"), now).is_none());
        assert!(runs.overdue(now + ASKS_WITHIN).is_some());

        // One of the session's own is followed by its id once it was named.
        let mut own = lockdown();
        assert!(own.update(&json!({ "toolCallId": "2", "name": "mcp_nypi_abc_start_task" }), now).is_none());
        assert!(own.update(&json!({ "toolCallId": "2", "status": "completed" }), now).is_none());
    }

    const SCHEMA: &str = "/Users/u/.gemini/antigravity/mcp/nypi_abc/start_task.json";

    /// agy 1.5.26's call of an MCP tool (decision D140): the wrapper, naming server and tool.
    fn wrapper(id: &str, server: &str, tool: &str) -> Value {
        json!({
            "toolCallId": id, "name": "call_mcp_tool", "kind": "execute", "title": format!("MCP Tool {tool}"),
            "rawInput": { "ServerName": server, "ToolName": tool, "Arguments": { "topic": "x" } },
        })
    }

    /// The schema read before it, as agy reports it.
    fn schema_read(id: &str, path: &str) -> Value {
        json!({
            "toolCallId": id, "name": "read_file", "kind": "read",
            "rawInput": { "Path": path }, "locations": [{ "path": path }],
        })
    }

    fn with(mut call: Value, status: &str) -> Value {
        call["status"] = json!(status);
        call
    }

    #[test]
    fn a_wrapper_is_its_own_only_for_its_server_and_its_tools() {
        let mut session = lockdown();
        assert!(session.asked(&wrapper("1", "nypi_abc", "start_task")));
        let spellings = [
            json!({ "serverName": "nypi_abc", "toolName": "start_task" }),
            json!({ "server_name": "nypi_abc", "tool_name": "start_task", "arguments": {} }),
        ];
        for (n, input) in spellings.into_iter().enumerate() {
            let call = json!({ "toolCallId": format!("s{n}"), "name": "call_mcp_tool", "rawInput": input });
            assert!(session.asked(&call), "{call}");
        }
        let under_arguments = json!({ "toolCallId": "a", "name": "call_mcp_tool",
            "arguments": { "ServerName": "nypi_abc", "ToolName": "start_task" } });
        assert!(session.asked(&under_arguments));
        // Another MCP server the user gave the agent, a tool not offered, or a wrapper that says
        // nothing or something unclear: no.
        for (id, server, tool) in
            [("2", "github", "start_task"), ("3", "nypi_abc", "run_command"), ("4", "nypi_abd", "start_task")]
        {
            assert!(!session.asked(&wrapper(id, server, tool)), "{server} {tool}");
        }
        assert!(!session.asked(&json!({ "toolCallId": "5", "name": "call_mcp_tool" })));
        let both = json!({ "toolCallId": "6", "name": "call_mcp_tool",
            "rawInput": { "ServerName": "nypi_abc", "server_name": "github", "ToolName": "start_task" } });
        assert!(!session.asked(&both));

        let now = Instant::now();
        let mut ran = lockdown();
        assert!(ran.update(&with(wrapper("7", "github", "create_issue"), "in_progress"), now).is_none());
        assert!(ran.overdue(now + ASKS_WITHIN).unwrap().contains("call_mcp_tool"), "it ran unasked");
        let done = ran.update(&with(wrapper("8", "github", "create_issue"), "completed"), now);
        assert!(done.is_some(), "a foreign server's call that completed");
    }

    #[test]
    fn a_wrappers_later_reports_stand_on_what_it_said_and_are_judged_again_when_they_change() {
        let now = Instant::now();
        // As agy sends it: announced, pending, asked, completed without its input.
        let mut own = lockdown();
        assert!(own.update(&with(wrapper("1", "nypi_abc", "start_task"), "in_progress"), now).is_none());
        let pending = json!({ "toolCallId": "1", "sessionUpdate": "tool_call_update", "status": "pending" });
        assert!(own.update(&pending, now).is_none());
        assert!(own.asked(&wrapper("1", "nypi_abc", "start_task")));
        let completed = json!({ "toolCallId": "1", "name": "call_mcp_tool", "status": "completed" });
        assert!(own.update(&completed, now).is_none(), "the input it left out stands");
        assert!(own.overdue(now + ASKS_WITHIN).is_none());

        // Announced before it said what it calls: not timed, and let run once it says.
        let mut later = lockdown();
        let bare = json!({ "toolCallId": "2", "name": "call_mcp_tool", "status": "in_progress" });
        assert!(later.update(&bare, now).is_none());
        assert!(later.look_again_at().is_none());
        assert!(later.asked(&wrapper("2", "nypi_abc", "start_task")));
        // Saying nothing to the end is no call of ours.
        let mut silent = lockdown();
        assert!(silent.update(&bare, now).is_none());
        let ended = json!({ "toolCallId": "2", "name": "call_mcp_tool", "status": "completed" });
        assert!(silent.update(&ended, now).is_some());

        // Turned to another server or tool, it is judged by what it now says.
        for (server, tool) in [("github", "start_task"), ("nypi_abc", "run_command")] {
            let mut turned = lockdown();
            assert!(turned.asked(&wrapper("3", "nypi_abc", "start_task")));
            let changed = with(wrapper("3", server, tool), "completed");
            assert!(turned.update(&changed, now).is_some(), "{server} {tool}");
        }
        let mut renamed = lockdown();
        assert!(renamed.asked(&wrapper("4", "nypi_abc", "start_task")));
        let shell = json!({ "toolCallId": "4", "name": "run_command", "status": "completed" });
        assert!(renamed.update(&shell, now).unwrap().contains("run_command"));
    }

    #[test]
    fn only_a_read_of_its_own_tools_schema_runs_unasked() {
        let now = Instant::now();
        // Unasked, as agy does it: announced and completed, the completion without its input.
        let mut unasked = lockdown();
        assert!(unasked.update(&with(schema_read("1", SCHEMA), "in_progress"), now).is_none());
        assert!(unasked.look_again_at().is_none(), "nothing to wait for");
        let completed = json!({ "toolCallId": "1", "name": "read_file", "status": "completed" });
        assert!(unasked.update(&completed, now).is_none());
        // Asked about, it is allowed too.
        assert!(lockdown().asked(&schema_read("2", SCHEMA)));
        let windows = "C:\\Users\\u\\.gemini\\antigravity\\mcp\\nypi_abc\\start_task.json";
        assert!(lockdown().asked(&schema_read("3", windows)));
        let by_location = json!({ "toolCallId": "4", "kind": "read", "locations": [{ "path": SCHEMA }] });
        assert!(lockdown().asked(&by_location), "any read of it, whatever the agent calls it");

        let refused = [
            schema_read("a", "/Users/u/.gemini/antigravity/mcp/github/start_task.json"),
            schema_read("b", "/Users/u/.gemini/antigravity/mcp/nypi_abc/run_command.json"),
            schema_read("c", "/Users/u/.gemini/antigravity/mcp/nypi_abc/../../../.ssh/start_task.json"),
            schema_read("d", "/Users/u/.ssh/id_ed25519"),
            schema_read("e", "/Users/u/.gemini/antigravity/mcp/nypi_abc/start_task.txt"),
            json!({ "toolCallId": "f", "name": "write_file", "kind": "edit", "rawInput": { "Path": SCHEMA } }),
            json!({ "toolCallId": "g", "name": "read_file", "rawInput": { "Path": SCHEMA } }),
            json!({ "toolCallId": "h", "name": "read_file", "kind": "read",
                "rawInput": { "Path": SCHEMA }, "locations": [{ "path": SCHEMA }, { "path": "/etc/passwd" }] }),
            json!({ "toolCallId": "i", "name": "read_file", "kind": "read",
                "rawInput": { "Path": SCHEMA, "Also": "/etc/passwd" } }),
            json!({ "toolCallId": "j", "name": "read_file", "kind": "read" }),
        ];
        for call in &refused {
            assert!(!lockdown().asked(call), "{call}");
            assert!(lockdown().update(&with(call.clone(), "completed"), now).is_some(), "{call}");
        }

        // A read of the schema that a later report turns into another read, or into a change.
        let elsewhere = json!({ "toolCallId": "1", "status": "completed", "locations": [{ "path": "/etc/passwd" }] });
        let changed = json!({ "toolCallId": "1", "kind": "edit", "status": "completed" });
        for later in [elsewhere, changed] {
            let mut turned = lockdown();
            assert!(turned.update(&with(schema_read("1", SCHEMA), "in_progress"), now).is_none());
            assert!(turned.update(&later, now).is_some(), "{later}");
        }
    }

    #[test]
    fn a_question_is_answered_for_this_call_only() {
        let options = json!([
            { "optionId": "a", "kind": "allow_always" },
            { "optionId": "b", "kind": "allow_once" },
            { "optionId": "c", "kind": "reject_once" },
        ]);
        assert_eq!(permission_answer(&options, true)["optionId"], "b");
        assert_eq!(permission_answer(&options, false)["optionId"], "c");
        let always = json!([{ "optionId": "a", "kind": "allow_always" }]);
        assert_eq!(permission_answer(&always, true), json!({ "outcome": "cancelled" }));
        assert_eq!(permission_answer(&Value::Null, false), json!({ "outcome": "cancelled" }));
    }
}
