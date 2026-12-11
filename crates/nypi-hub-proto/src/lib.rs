//! What an interface and the hub say to each other, beyond Pi's RPC command records (decisions
//! D79, D128). The hub holds one conversation, the primary one. An interface attaches to it and
//! says where its owner is (`AmbientFocus`: a device and a folder), so that what they ask for is
//! done there; every record of the conversation comes back, whoever asked. Serde only, like
//! `nypi-node-proto`: an interface on a phone needs nothing else of NyPi to speak it.
//!
//! The framing is one JSON object per line, as before. `ToHub` names the lines that are NyPi's
//! own (the first line of a connection, a change of focus); every other line an interface sends
//! is an RPC command record (`prompt`, `steer`, `abort`, `get_state`, ...), which `Command` reads
//! the common part of. A line of an older interface that does not say where it is still reads:
//! its focus is the one its connection attached with. What the hub sends back is a `Record`
//! (`from_hub.rs`): every record the hub makes, typed, and a run's own events as the run said them.

use std::path::PathBuf;

mod exchange;
mod from_hub;
pub use exchange::{ExchangeTracker, Observed};
pub use from_hub::*;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an interface's owner is: the folder they have open, and the device it is on when that
/// is not the computer the hub runs on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AmbientFocus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub cwd: PathBuf,
}

impl std::fmt::Display for AmbientFocus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.device {
            Some(device) => write!(f, "{}:{}", device, self.cwd.display()),
            None => write!(f, "{}", self.cwd.display()),
        }
    }
}

/// What a connection is to the hub. An interface speaks as the owner (prompts, approvals); a
/// node carries out calls and never speaks for anyone. A connection's role is fixed when it is
/// made and cannot be changed by anything it sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientRole {
    #[default]
    Interface,
    Node,
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// A line of NyPi's own that an interface sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToHub {
    /// The first line of a connection: where the interface is, and whether somebody there can
    /// answer an approval. `node` names the device the folder is on (the older spelling of
    /// `AmbientFocus::device`, kept on the wire).
    Attach {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        #[serde(default = "yes")]
        answers: bool,
        #[serde(default)]
        role: ClientRole,
        /// Whether this interface reads the conversation (decision D122): its records come back
        /// on the connection, and it counts as somebody there to see what happens, so no notice
        /// is posted. False for one that only speaks for the user (the board's reused
        /// connection, whose replies are read on the board's own stream). Left out when true, so
        /// an older hub reads the line as before.
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        follows: bool,
    },
    /// The owner moved: what this connection sends from now on is asked from here.
    Focus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        cwd: PathBuf,
    },
    /// The register of paired devices changed (`nypi devices remove`): links of devices no
    /// longer in it are closed now (decision D83). Only the first line of a connection to the
    /// owner's socket; the answer is `peers_checked`.
    PeersChanged,
}

impl ToHub {
    pub fn attach(focus: Option<&AmbientFocus>, answers: bool) -> ToHub {
        ToHub::Attach {
            cwd: focus.map(|focus| focus.cwd.clone()),
            node: focus.and_then(|focus| focus.device.clone()),
            answers,
            role: ClientRole::Interface,
            follows: true,
        }
    }

    /// The first line of a connection that only speaks for the user and reads nothing back but
    /// the hub's answers to it (decision D122): never counted as somebody reading, never asked an
    /// approval.
    pub fn speaker() -> ToHub {
        ToHub::Attach { cwd: None, node: None, answers: false, role: ClientRole::Interface, follows: false }
    }

    /// The focus an attach line names, when it names a folder.
    pub fn focus(&self) -> Option<AmbientFocus> {
        match self {
            ToHub::Attach { cwd: Some(cwd), node, .. } => Some(AmbientFocus { device: node.clone(), cwd: cwd.clone() }),
            ToHub::Attach { .. } => None,
            ToHub::Focus { device, cwd } => Some(AmbientFocus { device: device.clone(), cwd: cwd.clone() }),
            ToHub::PeersChanged => None,
        }
    }

    /// Read a line as one of NyPi's own, or None for an RPC command record.
    pub fn read(line: &Value) -> Option<ToHub> {
        match line["type"].as_str() {
            Some("attach" | "focus" | "peers_changed") => serde_json::from_value(line.clone()).ok(),
            _ => None,
        }
    }
}

/// The part of an RPC command record the hub reads for every command: its name, and where the
/// owner was when they sent it, when the line says.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Command {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub focus: Option<AmbientFocus>,
}

/// The commands that ask for work, which is done where their sender is.
pub const FOCUSED_COMMANDS: [&str; 4] = ["prompt", "steer", "follow_up", "bash"];

/// Put `focus` on a command record that asks for work and does not say where from.
pub fn with_focus(mut command: Value, focus: &AmbientFocus) -> Value {
    let asks = command["type"].as_str().is_some_and(|kind| FOCUSED_COMMANDS.contains(&kind));
    if asks && command.get("focus").is_none_or(Value::is_null) {
        command["focus"] = serde_json::to_value(focus).unwrap_or(Value::Null);
    }
    command
}

/// A task of the conversation, as the hub lists it for an interface.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskSummary {
    pub id: String,
    /// What it is for, in a line.
    pub goal: String,
    /// `running`, `waiting`, `blocked`, `done`, `failed`, `cancelled`, ...
    pub state: String,
    /// Where it works.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<AmbientFocus>,
    /// Its workspace in the vault, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Whether it works beside the conversation's own run.
    pub beside: bool,
}

/// A task of the pool at work beside the conversation's own run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LaneSummary {
    /// Its id in the ledger, which its records carry as their `lane`.
    pub id: String,
    /// What it is told to do.
    #[serde(default)]
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_lines_of_older_interfaces_still_read() {
        // The attach line as it was before the focus had a name.
        let old = json!({ "type": "attach", "cwd": "/code/site", "answers": false });
        let attach = ToHub::read(&old).unwrap();
        assert_eq!(
            attach,
            ToHub::Attach {
                cwd: Some("/code/site".into()),
                node: None,
                answers: false,
                role: ClientRole::Interface,
                follows: true
            }
        );
        assert_eq!(attach.focus(), Some(AmbientFocus { device: None, cwd: "/code/site".into() }));
        let remote = ToHub::read(&json!({ "type": "attach", "cwd": "/srv/app", "node": "mini" })).unwrap();
        assert_eq!(remote.focus().unwrap().to_string(), "mini:/srv/app");
        assert!(matches!(remote, ToHub::Attach { answers: true, .. }), "somebody can answer unless it says not");
        assert!(matches!(remote, ToHub::Attach { follows: true, .. }), "an interface reads unless it says not");
        // A speaker says so, and nothing else changes on the wire.
        assert_eq!(
            serde_json::to_value(ToHub::speaker()).unwrap(),
            json!({ "type": "attach", "answers": false, "role": "interface", "follows": false })
        );
        assert_eq!(ToHub::read(&json!({ "type": "attach" })).unwrap().focus(), None);
        // What we send is what an older hub reads.
        let focus = AmbientFocus { device: Some("mini".into()), cwd: "/srv/app".into() };
        assert_eq!(
            serde_json::to_value(ToHub::attach(Some(&focus), true)).unwrap(),
            json!({ "type": "attach", "cwd": "/srv/app", "node": "mini", "answers": true, "role": "interface" })
        );
        // An RPC command is not one of NyPi's own lines; its focus rides along when it has one.
        let prompt = json!({ "type": "prompt", "message": "hi" });
        assert_eq!(ToHub::read(&prompt), None);
        let stamped = with_focus(prompt, &focus);
        let command: Command = serde_json::from_value(stamped.clone()).unwrap();
        assert_eq!((command.kind.as_str(), command.focus.as_ref()), ("prompt", Some(&focus)));
        assert_eq!(with_focus(stamped.clone(), &AmbientFocus { device: None, cwd: "/x".into() }), stamped, "kept");
        assert!(with_focus(json!({ "type": "get_state" }), &focus).get("focus").is_none(), "only what asks for work");
    }

    #[test]
    fn a_role_cannot_be_anything_but_the_two() {
        assert!(serde_json::from_value::<ClientRole>(json!("owner")).is_err());
        assert_eq!(serde_json::from_value::<ClientRole>(json!("node")).unwrap(), ClientRole::Node);
        let hello =
            json!({ "type": "daemon_hello", "model": "x/y", "focus": { "cwd": "/a" }, "busy": false, "later": 1 });
        let record: Record = serde_json::from_value(hello).unwrap();
        let FromHub::DaemonHello(hello) = record.body else { panic!() };
        assert_eq!(hello.focus.as_ref().unwrap().cwd, PathBuf::from("/a"));
        assert_eq!((hello.model(), hello.agent(), hello.has_key), ("x/y", "Lucia", true));
        assert_eq!(hello.more["later"], 1, "what a newer hub says is kept");
        assert!(hello.tasks.is_empty() && hello.lanes.is_empty());
        let lanes = json!([{ "id": "t-1", "task": "count", "trace_id": "c-1" }]);
        let record: Record = serde_json::from_value(json!({ "type": "daemon_hello", "lanes": lanes })).unwrap();
        assert_eq!(serde_json::to_value(&record).unwrap()["lanes"], lanes);
    }

    /// Each record as the wire had it before it was typed: read, and written back the same.
    #[test]
    fn every_record_keeps_its_wire_shape() {
        let lines = [
            json!({ "type": "response", "id": 7, "command": "prompt", "success": true, "data": { "disposition": "started" } }),
            json!({ "type": "response", "command": "abort", "success": true }),
            json!({ "type": "response", "command": "cycle_model", "success": true, "data": null }),
            json!({ "type": "response", "command": "prompt", "success": false, "error": "message is required" }),
            json!({ "type": "hub_refused", "reason": "no" }),
            json!({ "type": "daemon_lagged", "missed": 3 }),
            json!({ "type": "focused", "focus": { "device": "mini", "cwd": "/srv" } }),
            json!({ "type": "peers_checked", "closed": 1 }),
            json!({ "type": "admin_result", "output": "ok\n", "code": 0 }),
            json!({ "type": "user_said", "text": "hi" }),
            json!({ "type": "sourced_prompt", "origin": "timer", "source": { "type": "timer", "schedule": "s-1" }, "text": "x" }),
            json!({ "type": "approval_request", "id": "a1", "tool": "bash", "summary": "git push", "reason": "remote", "listened": false }),
            json!({ "type": "approval_resolved", "id": "a1", "approved": true }),
            json!({ "type": "alert", "level": "warning", "message": "blocked", "at": "2026-12-01T00:00:00Z" }),
            json!({ "type": "memory_hint", "pulse": "p-1", "memories": [{ "text": "likes tea", "id": "m-1", "score": 0.5 }] }),
            json!({ "type": "reflection", "summary": "learned" }),
            json!({ "type": "compaction_start", "reason": "threshold", "module": "worker" }),
            json!({ "type": "compaction_end", "tokensBefore": 9000, "error": null }),
            json!({ "type": "agent_settled", "usage": { "tokens": 10, "cost": 0.5 }, "aborted": false,
                    "status": { "kind": "done", "text": "ok", "synthesized": false }, "pulse": "p-2",
                    "citations": { "cited": [], "toolResults": 0 }, "answer": "Done.", "task": "t-1",
                    "lane": "t-1", "review": "pending", "key": "t-1" }),
            json!({ "type": "agent_settled", "aborted": false, "error": "no key" }),
            json!({ "type": "task_report", "aborted": false, "answer": "report", "task": "t-1" }),
            json!({ "type": "task_started", "task": "count", "pulse": "p-3", "lane": "t-2" }),
            json!({ "type": "task_reviewed", "key": "t-1", "task": "t-1", "accepted": true, "said": false, "round": 1 }),
            json!({ "type": "chat_settled", "reply": "Hi.", "pulse": "p-4", "working": false, "stimulus": true }),
            json!({ "type": "chat_settled", "reply": "Let me look.", "working": true, "stimulus": false, "lookup": true }),
            json!({ "type": "chat_settled", "reply": "One.", "working": false, "stimulus": true, "words": true,
                    "trace_id": "c-1" }),
            json!({ "type": "chat_cancelled" }),
            json!({ "type": "chat_failed", "error": "429", "delegated": true, "working": false }),
            json!({ "type": "activation_queued", "activation": "a-1", "origin": "timer" }),
            json!({ "type": "activation_finished", "activationId": "a-1", "summary": "s", "disposition": "d",
                    "stimulatedChat": false, "seq": 3 }),
            json!({ "type": "join_request", "id": "j-1", "kind": "machine", "name": "mini", "system": "macOS",
                    "from": "10.0.0.2", "code": "123456", "expires": "e", "text": "mini asks" }),
            json!({ "type": "join_resolved", "id": "j-1" }),
            // Of one piece of work (decision D136), beside the record's own fields; the lines above
            // are those of a record of none, as they always were.
            json!({ "type": "response", "id": "c", "command": "prompt", "success": true,
                    "data": { "disposition": "started" }, "trace_id": "c-1" }),
            json!({ "type": "chat_settled", "reply": "On it.", "working": true, "stimulus": false, "trace_id": "c-1" }),
            json!({ "type": "chat_failed", "error": "429", "delegated": true, "working": true, "trace_id": "c-1" }),
            json!({ "type": "activation_queued", "activation": "a-1", "origin": "timer", "trace_id": "a-1" }),
            json!({ "type": "activation_finished", "activationId": "a-1", "summary": "s", "disposition": "d",
                    "stimulatedChat": true, "tasksTouched": ["t-1"],
                    "tasksWorking": [{ "id": "t-1", "task": "count", "trace_id": "c-1" }], "traceId": "c-1", "words": true, "trace_id": "c-1" }),
            json!({ "type": "task_started", "task": "count", "pulse": "p-3", "lane": "t-2", "trace_id": "c-1" }),
            json!({ "type": "agent_settled", "aborted": false, "task": "t-2", "lane": "t-2", "trace_id": "c-1" }),
            json!({ "type": "task_reviewed", "key": "t-2", "task": "t-2", "accepted": true, "said": true, "round": 1,
                    "words": true, "trace_id": "c-1" }),
            json!({ "type": "task_report", "aborted": false, "answer": "report", "task": "t-2", "trace_id": "c-1" }),
        ];
        for line in lines {
            assert!(OWN_TYPES.contains(&line["type"].as_str().unwrap()), "named as the protocol's own: {line}");
            let record: Record = serde_json::from_value(line.clone()).unwrap();
            assert!(!matches!(record.body, FromHub::Event(_) | FromHub::Unknown(_)), "typed: {line}");
            assert_eq!(serde_json::to_value(&record).unwrap(), line, "written back as it was read");
        }
        let lagged: Record = serde_json::from_value(json!({ "type": "daemon_refused", "reason": "old" })).unwrap();
        assert!(matches!(lagged.body, FromHub::HubRefused { reason } if reason == "old"), "an older hub's word");
    }

    /// A run's events are the reader's to type; what nobody knows is kept, never an error.
    #[test]
    fn events_are_the_readers_and_unknown_records_are_kept() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum Event {
            AgentStart,
            MessageUpdate { delta: String },
        }
        let delta = json!({ "type": "message_update", "delta": "Hel", "module": "chat" });
        let record: Record<Event> = serde_json::from_value(delta.clone()).unwrap();
        assert_eq!(
            (record.module, &record.body),
            (Some(Module::Chat), &FromHub::Event(Event::MessageUpdate { delta: "Hel".into() }))
        );
        assert_eq!(serde_json::to_value(&record).unwrap(), delta);
        let start = FromHub::Event(Event::AgentStart).record().from_module(Module::Worker).in_lane("t-9");
        assert_eq!(
            serde_json::to_value(&start).unwrap(),
            json!({ "type": "agent_start", "module": "worker", "lane": "t-9" })
        );

        let newer = json!({ "type": "something_new", "x": 1, "module": "planner" });
        let record: Record<Event> = serde_json::from_value(newer).unwrap();
        assert_eq!(record.module, Some(Module::Other));
        assert!(matches!(record.body, FromHub::Unknown(ref value) if value["x"] == 1));
        // A known type whose fields do not read is kept too, not taken for something else.
        let broken: Record<Event> = serde_json::from_value(json!({ "type": "chat_settled", "reply": 5 })).unwrap();
        assert!(matches!(broken.body, FromHub::Unknown(_)));
        // Without a reader's type, every event is a plain value.
        let plain: Record = serde_json::from_value(json!({ "type": "agent_start" })).unwrap();
        assert_eq!(plain.body, FromHub::Event(PlainEvent(json!({ "type": "agent_start" }))));
    }

    /// A reader with no event type of its own still tells a malformed record of the protocol's,
    /// or a line with no type, from a run's event (decision D132).
    #[test]
    fn an_untyped_reader_still_tells_unknown_from_events() {
        let broken: Record = serde_json::from_value(json!({ "type": "chat_settled", "reply": 5 })).unwrap();
        assert!(matches!(broken.body, FromHub::Unknown(ref value) if value["reply"] == 5), "{broken:?}");
        let untyped: Record = serde_json::from_value(json!({ "no": "type" })).unwrap();
        assert!(matches!(untyped.body, FromHub::Unknown(_)));
        let scalar: FromHub = serde_json::from_value(json!(5)).unwrap();
        assert!(matches!(scalar, FromHub::Unknown(_)));
        let event: Record = serde_json::from_value(json!({ "type": "message_update", "delta": "x" })).unwrap();
        assert!(matches!(event.body, FromHub::Event(ref plain) if plain.kind() == "message_update"));
        assert_eq!(serde_json::to_value(&event).unwrap(), json!({ "type": "message_update", "delta": "x" }));
    }

    #[test]
    fn a_response_says_how_a_prompt_was_taken() {
        let taken =
            Response::ok(Some(json!("c-1")), "prompt", Some(json!({ "disposition": "handled", "output": "Done." })));
        assert_eq!(
            (taken.disposition(), taken.output(), taken.answers("c-1")),
            (Some(Disposition::Handled), Some("Done."), true)
        );
        // Whoever answers writes it typed (decision D150), in the shape it always had.
        assert_eq!(Response::taken(Some(json!("c-1")), "prompt", Taken::handled("Done.")), taken);
        let data = |how: Taken| Response::taken(None, "prompt", how).data.unwrap();
        assert_eq!(data(Disposition::Started.into()), json!({ "disposition": "started" }));
        assert_eq!(data(Disposition::Queued.into()), json!({ "disposition": "queued" }));
        assert_eq!(data(Disposition::Scheduled.into()), json!({ "disposition": "scheduled" }));
        assert_eq!(data(Taken::activation("a-1")), json!({ "disposition": "activation", "activation": "a-1" }));
        let handed = Response::taken(None, "prompt", Taken::activation("a-1"));
        assert_eq!((handed.disposition(), handed.output()), (Some(Disposition::Activation), None));
        assert_eq!(serde_json::from_value::<Taken>(handed.data.unwrap()).unwrap(), Taken::activation("a-1"));
        let refused = Response::failed(None, "prompt", "no");
        assert_eq!(
            serde_json::to_value(FromHub::<Value>::Response(refused).record()).unwrap(),
            json!({ "type": "response", "command": "prompt", "success": false, "error": "no" })
        );
    }
}
