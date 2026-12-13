//! Every record the hub sends an interface (decision D128): the protocol's own (the greeting, a
//! command's response, approvals, alerts, a run's end, chat's turns, the Principal's
//! activations, join requests, an admin command's text) as typed values, and a run's own events
//! as the run said them (`FromHub::Event`, whose type the reader names: the hub's in-process
//! readers use the agent's event type, an interface on a phone a plain JSON value).
//!
//! One record is one JSON object per line, tagged by `type`, as it always was on the wire: the
//! hub serializes it once where it leaves, and an interface reads it once where it arrives.
//! Records of a module carry `"module"`, those of a task working beside the conversation's own run
//! carry `"lane"`, and those of one piece of work carry its causal trace, `"trace_id"` (decision
//! D136), all beside the record's own fields (`Record`). A record this version
//! does not know (a newer hub's) is kept as `Unknown`, never an error, and so is one whose known
//! type is malformed. A reader with no event type of its own reads events as `PlainEvent`, which
//! takes only an object whose `type` is not one of the protocol's own, so a malformed record of
//! the protocol's or a line with no type still ends up `Unknown` (decision D132).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{AmbientFocus, LaneSummary, Origin, TaskSummary};

/// Which part of the conversation a record comes from, when it is not the protocol's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Module {
    /// The chat module, the only plane that speaks to the user (decision D84).
    Chat,
    /// A worker of the task pool.
    Worker,
    /// A module a newer hub names.
    #[serde(other)]
    Other,
}

/// One line the hub sends: what it is, which module and lane it came from, and which piece of
/// work it is of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(bound(serialize = "E: Serialize", deserialize = "E: Deserialize<'de>"))]
pub struct Record<E = PlainEvent> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<Module>,
    /// The task a record belongs to when that task works beside the conversation's own run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// The causal trace it is of (decisions D121, D136): the user's message, the schedule, or
    /// whatever else began the work, as every plane's logs name it. A response names the trace of
    /// what its command began. None for what is of no one piece of work, and from a hub of before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(flatten)]
    pub body: FromHub<E>,
}

impl<E> Record<E> {
    pub fn module(&self) -> Option<Module> {
        self.module
    }

    /// Marked as `module`'s.
    pub fn from_module(mut self, module: Module) -> Self {
        self.module = Some(module);
        self
    }

    /// Marked as the task `lane`'s, which works beside the conversation's own run.
    pub fn in_lane(mut self, lane: impl Into<String>) -> Self {
        self.lane = Some(lane.into());
        self
    }

    /// Marked as of the trace `trace`, when it is of one.
    pub fn in_trace(mut self, trace: Option<String>) -> Self {
        self.trace_id = trace;
        self
    }

    /// Whether the chat module said it.
    pub fn is_chat(&self) -> bool {
        self.module == Some(Module::Chat)
    }
}

impl<E> From<FromHub<E>> for Record<E> {
    fn from(body: FromHub<E>) -> Self {
        Record { module: None, lane: None, trace_id: None, body }
    }
}

/// What a line of the hub is. The protocol's own records are typed here; a run's events are
/// `Event`, read as `E`; anything else is `Unknown`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[serde(bound(serialize = "E: Serialize", deserialize = "E: Deserialize<'de>"))]
pub enum FromHub<E = PlainEvent> {
    /// The greeting: what the conversation is, and where this connection is taken to be.
    DaemonHello(Hello),
    /// Private response to a local login. It never joins the conversation stream.
    WechatQr {
        content: crate::command::Hidden,
    },
    /// The primary channel's receipt for one local notice.
    WechatDelivery {
        accepted: bool,
    },
    /// The connection, or a place it asked for, was refused. `daemon_refused` is what a hub of
    /// before decision D100 says.
    #[serde(alias = "daemon_refused")]
    HubRefused {
        reason: String,
    },
    /// Records were dropped because this interface read too slowly.
    DaemonLagged {
        missed: u64,
    },
    /// This connection's focus changed, as it asked.
    Focused {
        focus: AmbientFocus,
    },
    /// One of the hub's commands ran (decision D96): its text and exit code.
    AdminResult {
        output: String,
        code: i32,
        /// The hub has notices in this result. Acknowledge after the terminal accepts the output.
        #[serde(default, rename = "confirmDisplay", skip_serializing_if = "is_false")]
        confirm_display: bool,
    },
    /// An outstanding notice offered only to the terminal that asked for it.
    MissedNotice(MissedNotice),
    /// The answer to a command, in Pi's envelope.
    Response(Response),
    /// A message of the user's, as the conversation took it.
    UserSaid {
        text: String,
    },
    /// A prompt that is not the user's words is about to run.
    SourcedPrompt(SourcedPrompt),
    ApprovalRequest(ApprovalAsked),
    /// A question was answered or closed, wherever that happened.
    ApprovalResolved {
        id: String,
        approved: bool,
    },
    Alert(AlertRecord),
    /// What Lucia recalls for the draft being typed.
    MemoryHint(MemoryHint),
    /// What a reflection on a finished task said.
    Reflection {
        summary: String,
    },
    CompactionStart {
        reason: String,
    },
    CompactionEnd {
        #[serde(rename = "tokensBefore", default)]
        tokens_before: u64,
        #[serde(default)]
        error: Option<String>,
    },
    /// How a run ended.
    AgentSettled(Settled),
    /// A settled task's report, shown because the Principal accepted it without words of chat's.
    TaskReport(Settled),
    /// A task began on a worker.
    TaskStarted {
        task: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pulse: Option<String>,
    },
    /// The Principal's verdict on a settled task.
    TaskReviewed(Reviewed),
    /// Chat's reply ended.
    ChatSettled(ChatSettled),
    /// A reply that had begun to show was set aside for the user's message (decision D101).
    ChatCancelled,
    /// The chat model did not answer.
    ChatFailed(ChatFailed),
    /// Something was handed to the Principal as an activation.
    ActivationQueued {
        activation: String,
        #[serde(default)]
        origin: Option<Origin>,
    },
    /// An activation of the Principal ended: its entry of the decision journal.
    ActivationFinished(ActivationFinished),
    /// A machine or a browser asks to join (decision D93).
    JoinRequest(JoinAsked),
    /// A join request was answered, or went.
    JoinResolved {
        id: String,
    },
    /// A run's own event, as the run said it.
    #[serde(untagged)]
    Event(E),
    /// A record this version does not know.
    #[serde(untagged)]
    Unknown(Value),
}

/// A run's event as a reader with no event type of its own reads it: any JSON object whose
/// `type` is a string the protocol does not use for a record of its own. Were it any value, it
/// would take every line `FromHub` could not type, and `Unknown` would never be reached.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PlainEvent(pub Value);

impl PlainEvent {
    /// The event's `type`.
    pub fn kind(&self) -> &str {
        self.0.get("type").and_then(Value::as_str).unwrap_or_default()
    }
}

impl<'de> Deserialize<'de> for PlainEvent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value.get("type").and_then(Value::as_str) {
            Some(kind) if !OWN_TYPES.contains(&kind) => Ok(PlainEvent(value)),
            Some(kind) => Err(serde::de::Error::custom(format!("a malformed `{kind}` record"))),
            None => Err(serde::de::Error::custom("a line with no type")),
        }
    }
}

/// The `type` of every record the protocol types itself (`FromHub`'s variants and aliases).
pub const OWN_TYPES: &[&str] = &[
    "daemon_hello",
    "hub_refused",
    "daemon_refused",
    "daemon_lagged",
    "focused",
    "admin_result",
    "missed_notice",
    "wechat_qr",
    "wechat_delivery",
    "response",
    "user_said",
    "sourced_prompt",
    "approval_request",
    "approval_resolved",
    "alert",
    "memory_hint",
    "reflection",
    "compaction_start",
    "compaction_end",
    "agent_settled",
    "task_report",
    "task_started",
    "task_reviewed",
    "chat_settled",
    "chat_cancelled",
    "chat_failed",
    "activation_queued",
    "activation_finished",
    "join_request",
    "join_resolved",
];

impl<E> FromHub<E> {
    /// As a record of no module or lane.
    pub fn record(self) -> Record<E> {
        Record::from(self)
    }
}

fn yes() -> bool {
    true
}

/// The greeting, `daemon_hello`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    /// Where this connection's owner is taken to be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<AmbientFocus>,
    /// What is being worked on now.
    #[serde(default)]
    pub tasks: Vec<TaskSummary>,
    /// The pool's tasks at work beside the conversation's own run (decision D136): what an
    /// interface that just attached can watch and stop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<LaneSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The worker's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// The model the conversation's chat module runs on (decision D152). None on a job's thread,
    /// which is no conversation.
    #[serde(default)]
    pub chat: Option<String>,
    /// The folder the conversation (or, once focused, this connection) works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    /// Whether the worker's model has a key.
    #[serde(default = "yes")]
    pub has_key: bool,
    /// Where the hub's notices go besides the interfaces.
    #[serde(default)]
    pub notifies: Option<Vec<String>>,
    /// Something works: the conversation's own run, or a task of the pool's (`lanes`).
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub clients: usize,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// What a newer hub says beyond these.
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

impl Hello {
    pub fn agent(&self) -> &str {
        self.agent.as_deref().unwrap_or("Lucia")
    }

    pub fn model(&self) -> &str {
        self.model.as_deref().unwrap_or("?")
    }

    /// The models at work, in a few words: chat's is named beside the worker's when it is another.
    pub fn models(&self) -> String {
        match self.chat.as_deref().filter(|chat| *chat != self.model()) {
            Some(chat) => format!("chat {chat}, worker {}", self.model()),
            None => self.model().to_string(),
        }
    }
}

/// A command's response, as Pi's RPC mode answers: `data` only when there is some, `error`
/// when it failed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// The command's own id, repeated (any JSON value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    pub command: String,
    pub success: bool,
    /// Present only when there is some; a `null` that was sent is kept (Pi's `cycle_model`
    /// answers `null` when there is nothing to cycle to).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A field that is there, whatever it holds.
fn present<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

/// How a prompt was taken, in a response's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// A run began.
    Started,
    /// It joins the run under way.
    Queued,
    /// It waits its turn behind what runs.
    Scheduled,
    /// Answered at once, with no run (a slash command, a join answer).
    Handled,
    /// Handed to the Principal.
    Activation,
}

/// A prompt's response data: how it was taken, and what goes with that (decision D150). Whoever
/// answers a prompt makes one, so the names `Response::disposition` and `Response::output` look
/// for are written here and nowhere else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub disposition: Disposition,
    /// A handled prompt's output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// The activation a prompt handed to the Principal began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
}

impl From<Disposition> for Taken {
    fn from(disposition: Disposition) -> Taken {
        Taken { disposition, output: None, activation: None }
    }
}

impl Taken {
    /// Answered at once, with `output`.
    pub fn handled(output: impl Into<String>) -> Taken {
        Taken { output: Some(output.into()), ..Disposition::Handled.into() }
    }

    /// Handed to the Principal as `activation`.
    pub fn activation(activation: impl Into<String>) -> Taken {
        Taken { activation: Some(activation.into()), ..Disposition::Activation.into() }
    }
}

impl Response {
    pub fn ok(id: Option<Value>, command: &str, data: Option<Value>) -> Response {
        Response { id, command: command.to_string(), success: true, data, error: None }
    }

    /// A prompt's response that says how it was taken.
    pub fn taken(id: Option<Value>, command: &str, how: Taken) -> Response {
        // Two words and a tag: it always has a JSON form.
        Response::ok(id, command, serde_json::to_value(how).ok())
    }

    pub fn failed(id: Option<Value>, command: &str, error: impl Into<String>) -> Response {
        Response { id, command: command.to_string(), success: false, data: None, error: Some(error.into()) }
    }

    /// How a prompt was taken, when the data says.
    pub fn disposition(&self) -> Option<Disposition> {
        let data = self.data.as_ref()?;
        serde_json::from_value(data.get("disposition")?.clone()).ok()
    }

    /// A handled prompt's output.
    pub fn output(&self) -> Option<&str> {
        self.data.as_ref()?.get("output")?.as_str()
    }

    /// Whether this answers the command whose id is `id`.
    pub fn answers(&self, id: &str) -> bool {
        self.id.as_ref().and_then(Value::as_str) == Some(id)
    }
}

/// A prompt that is not the user's words, as interfaces are told of it before it runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SourcedPrompt {
    /// Where it came from.
    #[serde(default)]
    pub origin: Option<Origin>,
    /// The pulse source it runs as.
    #[serde(default)]
    pub source: Value,
    pub text: String,
}

/// An approval the user is asked for, under the Inspector's id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalAsked {
    pub id: String,
    pub tool: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub reason: String,
    /// The board shows it too and can answer it.
    #[serde(default)]
    pub listened: bool,
}

/// How loud an alert is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertLevel {
    Notice,
    Warning,
    Error,
    #[serde(other)]
    Other,
}

impl AlertLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            AlertLevel::Notice => "notice",
            AlertLevel::Warning => "warning",
            AlertLevel::Error => "error",
            AlertLevel::Other => "alert",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlertRecord {
    pub level: AlertLevel,
    pub message: String,
    /// When it was raised; a reader takes a missing one as empty.
    #[serde(default)]
    pub at: String,
}

/// The outstanding notice's own id and content. The terminal formats its time in the user's timezone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MissedNotice {
    pub id: String,
    pub at: String,
    pub source: String,
    pub text: String,
}

/// Memories recalled for a draft.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MemoryHint {
    #[serde(default)]
    pub pulse: String,
    #[serde(default)]
    pub memories: Vec<Recalled>,
}

/// One recalled memory: its words, and what else the hub says of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Recalled {
    #[serde(default)]
    pub text: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A run's status line, as the agent stated it or the harness derived it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// `done`, `continuing`, `blocked`, `failed`, ...
    pub kind: String,
    #[serde(default)]
    pub text: String,
    /// The harness derived it because the reply had none.
    #[serde(default)]
    pub synthesized: bool,
}

/// Tokens and cost of a run's own messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub tokens: u64,
    pub cost: f64,
}

/// A settled run held back while the Principal reviews it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Review {
    Pending,
}

/// How a run ended (`agent_settled`), or the report the Principal let stand (`task_report`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settled {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub aborted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// The pulse that started the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<String>,
    /// What the answer cites, as the harness checked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Value>,
    /// The reply to show as the run's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The run's task in the ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The sources footer, when the answer cites any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<String>,
    /// The run failed to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The Principal reviews it before the user hears of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    /// The task's key in the review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl Settled {
    pub fn under_review(&self) -> bool {
        self.review == Some(Review::Pending)
    }

    /// The status's kind, `done` when the record has none.
    pub fn kind(&self) -> &str {
        self.status.as_ref().map_or("done", |status| status.kind.as_str())
    }

    /// Whether the run failed: it could not run, or its status says so.
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.kind() == "failed"
    }

    /// The answer, when it says anything.
    pub fn answer(&self) -> Option<&str> {
        self.answer.as_deref().filter(|answer| !answer.trim().is_empty())
    }
}

/// The Principal's verdict on a settled task.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reviewed {
    /// The task's key in the review.
    pub key: String,
    /// The task whose full report this is, when the held record named it.
    #[serde(default)]
    pub task: Option<String>,
    pub accepted: bool,
    /// Chat said something of its own about it.
    #[serde(default)]
    pub said: bool,
    #[serde(default)]
    pub round: u32,
    /// Chat has still to tell the user something of the same trace; as in `ChatSettled`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub words: bool,
}

/// Chat's reply ended. `working`: more is to come of this very exchange (the Principal was handed
/// something, or a lookup's reply follows), whatever else runs (decision D136). `stimulus`: the
/// Principal had chat tell the user. `words`: chat has still to tell them something of the same
/// trace.
/// `lookup`: this is a first reply whose lookup's reply follows (decision D114), so chat is
/// still answering; sent only when true, so the line of every other reply is as it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatSettled {
    pub reply: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse: Option<String>,
    #[serde(default)]
    pub working: bool,
    #[serde(default)]
    pub stimulus: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub lookup: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub words: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The chat model did not answer. `delegated`: the message went up to the Principal as it was
/// said, so more is to come (`working`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatFailed {
    pub error: String,
    #[serde(default)]
    pub delegated: bool,
    #[serde(default)]
    pub working: bool,
}

/// An activation of the Principal ended: its decision as the journal keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationFinished {
    #[serde(default)]
    pub activation_id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub disposition: String,
    /// Chat has still to tell the user something of the same trace; as in `ChatSettled`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub words: bool,
    /// The tasks it started or gave an instruction that work now, also one whose start is yet to
    /// be told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks_working: Vec<LaneSummary>,
    /// Whether it had chat tell the user something.
    #[serde(default)]
    pub stimulated_chat: bool,
    /// For a request that joined an activation under way: that one's trace, which carries it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_trace: Option<String>,
    /// The rest of the journal's entry.
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A join request, as the places that answer it show it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JoinAsked {
    pub id: String,
    /// `machine` or `browser`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub system: String,
    #[serde(default)]
    pub from: String,
    /// The six-digit confirmation code.
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub expires: String,
    /// The question, as the user reads it.
    #[serde(default)]
    pub text: String,
}

#[cfg(test)]
mod wechat_wire {
    use super::*;

    /// Local setup records and delivery receipts are typed; diagnostic formatting hides the QR.
    #[test]
    fn private_wechat_records_round_trip() {
        for value in [
            serde_json::json!({"type":"wechat_qr","content":"temporary-challenge"}),
            serde_json::json!({"type":"wechat_delivery","accepted":true}),
        ] {
            let record: Record = serde_json::from_value(value.clone()).unwrap();
            assert!(matches!(record.body, FromHub::WechatQr { .. } | FromHub::WechatDelivery { .. }));
            assert!(!format!("{record:?}").contains("temporary-challenge"));
            assert_eq!(serde_json::to_value(record).unwrap(), value);
        }
    }
}
