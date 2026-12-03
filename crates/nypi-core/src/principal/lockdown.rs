//! What an ACP agent on the Principal may do with tools (decision D84: the Principal acts through
//! its own tools alone). Its session's MCP server is the only one whose calls are let run; every
//! other question is answered no, without asking anybody, and a tool of the agent's own that runs
//! without having asked is found in what the agent reports.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

/// How long a call that says it is running has to ask: agents announce a call just before they ask.
const ASKS_WITHIN: Duration = Duration::from_millis(250);

/// The calls of one session, told apart by whose tool each is of.
pub(super) struct Lockdown {
    server: String,
    tools: HashSet<String>,
    /// The ids of calls of the session's own MCP server.
    own: HashSet<String>,
    foreign: HashMap<String, Foreign>,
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
        Lockdown { server: server.into(), tools: tools.collect(), own: HashSet::new(), foreign: HashMap::new() }
    }

    /// Whether a name is that of a tool of the session's own MCP server, as agents write it.
    fn names_own(&self, name: &str) -> bool {
        let rest = name
            .strip_prefix(&format!("mcp__{}__", self.server))
            .or_else(|| name.strip_prefix(&format!("mcp_{}_", self.server)));
        rest.is_some_and(|tool| self.tools.contains(tool))
    }

    /// Whether `call` is of the session's own server: by the name the agent gives it, else by what
    /// it was said to be before, else by a title that is such a name and nothing more.
    fn is_own(&self, call: &Value) -> bool {
        if let Some(name) = call["name"].as_str().filter(|name| !name.trim().is_empty()) {
            return self.names_own(name);
        }
        let id = call["toolCallId"].as_str().unwrap_or_default();
        if self.own.contains(id) {
            return true;
        }
        !self.foreign.contains_key(id) && call["title"].as_str().is_some_and(|title| self.names_own(title.trim()))
    }

    /// The agent asks to run `call`: whether it may.
    pub(super) fn asked(&mut self, call: &Value) -> bool {
        let id = call["toolCallId"].as_str().unwrap_or_default();
        if self.is_own(call) {
            self.own.insert(id.to_string());
            return true;
        }
        // A call that changed whose tool it is of is judged by what it now says.
        self.own.remove(id);
        self.foreign_call(id, call).asked = true;
        false
    }

    fn foreign_call(&mut self, id: &str, call: &Value) -> &mut Foreign {
        self.foreign.entry(id.to_string()).or_insert_with(|| {
            let name = ["name", "title", "kind"].iter().find_map(|key| call[*key].as_str());
            let name: String = name.unwrap_or("a tool").chars().take(120).collect();
            Foreign { name, asked: false, running_since: None }
        })
    }

    /// The agent reports on a call. Why the turn must stop, when a tool of its own ran.
    pub(super) fn update(&mut self, update: &Value, now: Instant) -> Option<String> {
        let id = update["toolCallId"].as_str().unwrap_or_default();
        if self.is_own(update) {
            self.own.insert(id.to_string());
            return None;
        }
        self.own.remove(id);
        let call = self.foreign_call(id, update);
        match update["status"].as_str() {
            // Ended without a question, or done in spite of the answer.
            Some("completed") => Some(violation(&call.name)),
            Some("failed") if !call.asked => Some(violation(&call.name)),
            Some("in_progress") => {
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
