//! The board's wire types (decision D56): what the board service sends its page, and the
//! actions the page sends back. The service (nypi-board) uses these; the page (nypi-board-ui) and
//! NyPi.app are held to them by the contract test (`contract.rs`, decision D123), which renders the
//! page's TypeScript from them and checks the golden fixture all three read. Times are RFC 3339
//! strings.

use serde::{Deserialize, Serialize};

mod brain;
mod inbox;
mod planes;
mod settings;
mod telemetry;
mod traces;
pub use brain::*;
pub use inbox::*;
pub use planes::*;
pub use settings::*;
pub use telemetry::*;
pub use traces::*;

/// The home screen: what needs the owner, what runs, and the day so far.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Now {
    pub inbox: Vec<InboxItem>,
    pub processes: Vec<Process>,
    pub today: Today,
    pub upcoming: Vec<Upcoming>,
    /// What is being worked on, as a tree: a task under the task it works for (decision D80).
    #[serde(default)]
    pub graph: Vec<TaskNode>,
    /// The hub's devices: the computers and phones whose nodes carry out calls.
    #[serde(default)]
    pub devices: Vec<DeviceCard>,
    /// What changed last in Lucia's vault: the inbox and the workspaces of tasks.
    #[serde(default)]
    pub vault: Vec<VaultNote>,
    /// Chat and the Principal (decision D86).
    #[serde(default)]
    pub planes: Planes,
    /// The open tasks and the newest settled ones, under the goals they serve (decision D85).
    #[serde(default)]
    pub campaigns: Vec<GoalGroup>,
}

/// One task in the tree of what is being worked on.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNode {
    pub id: String,
    pub goal: String,
    /// `running`, `waiting`, `blocked`, `done`, ...
    pub state: String,
    /// How deep under the task it works for: 0 for a task of its own.
    pub depth: u32,
    /// Where it works: a folder's name, and the device when it is another.
    pub place: String,
    /// What a waiting task waits on, in a few words.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
    /// Its workspace in the vault.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The card of the process working on it now.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The goal it serves, and the Principal's activation that started it (decision D85).
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceCard {
    pub name: String,
    /// `computer`, `android`, `iphone`.
    pub kind: String,
    pub system: String,
    /// The NyPi version it runs (decision D98).
    pub version: String,
    pub connected: bool,
    /// Connected since then, or last seen then.
    pub since: String,
    pub tools: Vec<String>,
    /// What it is paired as over the network (`node`, `interface`); empty for one that
    /// comes over a forwarded socket.
    pub paired: Vec<String>,
    /// Calls it was carrying out when it last reported.
    pub running: u32,
    /// The coding agents it hosts (decision D110), as it last declared them.
    pub harnesses: Vec<HarnessBadge>,
}

/// A coding agent a device hosts, and whether it can start there now (decision D111).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HarnessBadge {
    pub name: String,
    pub available: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultNote {
    /// Relative to the vault.
    pub path: String,
    pub modified: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRef {
    pub id: String,
    pub goal: String,
}

/// A NyPi process connected to the board.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    /// The board's name for the connection.
    pub id: String,
    pub pid: u32,
    /// Where it runs: tui, cli, telegram, print, rpc, ...
    pub front_end: String,
    pub agent: String,
    pub model: String,
    pub cwd: String,
    pub session_id: String,
    pub connected_at: String,
    /// The task it works on; None when idle.
    pub task: Option<TaskRef>,
    pub step: Step,
    /// Tokens the last request filled, and the model's window.
    pub context_tokens: u64,
    pub context_window: u64,
    /// The current run's cost so far.
    pub run_cost: f64,
    pub run_started: Option<String>,
    /// Events the process could not send because the board fell behind.
    pub dropped: u64,
}

/// What a process is doing at this moment.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Step {
    #[default]
    Idle,
    /// Waiting for the model's first words.
    Waiting {
        since: String,
    },
    Thinking {
        since: String,
    },
    /// The end of the reply so far (only while someone watches; else empty).
    Writing {
        since: String,
        tail: String,
    },
    Tool {
        since: String,
        name: String,
        summary: String,
    },
    Retrying {
        since: String,
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    Compacting {
        since: String,
        reason: String,
    },
    Approval {
        since: String,
        id: String,
        tool: String,
    },
}

/// The day so far, across all three planes (decision D107): the workers' audit logs, chat's
/// turns, and the Principal's decisions.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Today {
    pub done: u32,
    pub blocked: u32,
    pub failed: u32,
    pub continuing: u32,
    pub tool_calls: u32,
    pub tool_failures: u32,
    pub retries: u32,
    pub retries_recovered: u32,
    /// Input not read from the provider's cache; what was is `cache_read_tokens`.
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost: f64,
    pub chat_cost: f64,
    pub principal_cost: f64,
    pub worker_cost: f64,
    /// `cache_read / (tokens_in + cache_read + cache_write)`, as a percentage (decision D121).
    pub cache_hit_pct: Option<f64>,
    /// Model calls and tool calls that failed today, on any plane.
    pub errors: u32,
    /// The average daily cost over the seven days before today.
    pub cost_week_average: f64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upcoming {
    pub at: String,
    pub label: String,
}

/// One task as a story: its header and its steps, oldest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub id: String,
    pub goal: String,
    pub prompt: String,
    /// done, blocked, failed, continuing, running, stalled, cancelled, planned.
    pub state: String,
    pub note: String,
    pub owner: String,
    pub origin: String,
    pub created: String,
    pub updated: String,
    pub attempts: u32,
    pub parent: Option<TaskRef>,
    pub children: Vec<TaskRef>,
    /// What its model calls spent, split the way the provider bills them (decision D121).
    #[serde(default)]
    pub usage: Usage,
    pub steps: Vec<StoryStep>,
    /// The connected process running it, when it runs now.
    pub live: Option<String>,
    /// Its reply under way, with what it thought and wrote so far (decision D101).
    #[serde(default)]
    pub flight: Option<PlaneLive>,
    /// The goal it serves and the activation that started it (decision D85).
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub activation: Option<String>,
    /// Where it works: the folder, and the device when it is another.
    #[serde(default)]
    pub place: String,
    /// What the worker works under, as it reads now: the goal's plan, and the workspace's
    /// brief and findings (decision D86).
    #[serde(default)]
    pub plan: Option<PinnedNote>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub brief: Option<String>,
    #[serde(default)]
    pub findings: Option<String>,
    /// How many times the Principal sent it back.
    #[serde(default)]
    pub rounds: u32,
    /// The worker's `report.md` and the evidence manifest the harness drew from the task's
    /// session, as the Principal reviews them (decision D87).
    #[serde(default)]
    pub report: Option<String>,
    #[serde(default)]
    pub manifest: Option<String>,
    /// The references the report cites that resolve to a call of the task (`t3`), and those
    /// that match none.
    #[serde(default)]
    pub verified_refs: Vec<String>,
    #[serde(default)]
    pub unknown_refs: Vec<String>,
    /// The task changed a file and reported Done with nothing checking it afterwards.
    #[serde(default)]
    pub unchecked_change: bool,
}

/// One step of a task's story.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoryStep {
    /// What the owner (or whoever started it) asked.
    Prompt { at: String, text: String, from: String },
    /// The model's reply in one turn.
    Said {
        at: String,
        model: String,
        text: String,
        thinking: String,
        /// The call's spending, split the way the provider bills it (decision D121).
        #[serde(default)]
        usage: Usage,
        error: Option<String>,
    },
    /// A tool call and, once finished, its result.
    Tool {
        at: String,
        call_id: String,
        name: String,
        summary: String,
        arguments: String,
        output: Option<String>,
        truncated: bool,
        is_error: bool,
        duration_ms: Option<u64>,
        /// The device the call was carried out on, when it was not this computer.
        #[serde(default)]
        device: Option<String>,
    },
    /// The observer of the run's course steered it (decision D78).
    Steer { at: String, text: String },
    /// The Principal's verdict on the report (decision D84): accepted, or sent back.
    Review { at: String, activation: String, accepted: bool, summary: String },
    /// Something the harness did or saw: a retry, a compaction, an approval, a steering message.
    Note { at: String, tone: Tone, title: String, detail: String },
    /// Work handed to a specialist, as a child task.
    Child { at: String, task: TaskRef, state: String },
    /// How the run ended.
    Ended { at: String, status: String, text: String, answer: String },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Warning,
    Bad,
}

/// A row of the activity list: a task or a notable event, newest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    pub at: String,
    /// task, alert, approval, trigger, reflection, dmn.
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub task: Option<TaskRef>,
    pub state: Option<String>,
    pub agent: String,
    pub origin: String,
}

/// The whole program as a map (decision D65): every module, how they connect, and what each
/// one is doing now. The service says what exists and its state; the page decides where to draw
/// it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Topology {
    pub groups: Vec<TopoGroup>,
    pub nodes: Vec<TopoNode>,
    pub edges: Vec<TopoEdge>,
}

/// A region of the map: modules that belong together.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopoGroup {
    pub id: String,
    pub title: String,
    pub note: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopoNode {
    pub id: String,
    pub group: String,
    pub name: String,
    /// One sentence: what it is for.
    pub role: String,
    /// Where it lives in the code, relative to the repository.
    pub source: String,
    pub state: NodeState,
    /// What it is doing or holds right now, in a few words.
    pub status: String,
    /// More of the same, for the detail panel.
    pub facts: Vec<Fact>,
    /// A screen of the board that shows more (a task, a filtered activity list).
    pub link: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fact {
    pub label: String,
    pub value: String,
}

/// How a module is right now.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeState {
    /// Working at this moment.
    Active,
    /// There and waiting for work.
    #[default]
    Ready,
    /// Not there now, and that is fine: it exists only while it is used.
    Absent,
    /// Turned off, or not set up.
    Off,
    /// Should be there and is not, or holds something that has not reached the owner.
    Down,
}

/// A connection: `from` acts on `to`.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopoEdge {
    pub from: String,
    pub to: String,
    pub label: String,
    pub kind: EdgeKind,
    /// Something is going over it at this moment.
    pub active: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeKind {
    /// What the owner and the agent say to each other.
    Message,
    /// Work handed on: a model call, a tool call, a delegation, a fired prompt.
    Work,
    /// Supervision: keeping alive, checking, guarding.
    Watch,
    /// Reading or writing what is kept on disk.
    Record,
    /// Telling the owner something they did not ask for at that moment.
    Notice,
}

/// A file the user attached to a message (decision D141): kept once in the vault's
/// `attachments/`, and named everywhere else by this, never by its bytes. `mimeType` is what the
/// board read from the bytes, never what a browser said; `GET /api/attachment?path=` serves it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAttachment {
    /// Where it is in the vault: `attachments/<name>`.
    pub path: String,
    /// What the user called it.
    pub name: String,
    pub mime_type: String,
    pub bytes: u64,
}

/// What the owner asks the board to do.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Action {
    Approve {
        id: String,
    },
    Deny {
        id: String,
        reason: Option<String>,
    },
    /// Abort the process's current run.
    Stop {
        process: String,
    },
    /// Cut short only the tool call the process is carrying out now; the run goes on with
    /// the call's result marked as interrupted (decision D107).
    InterruptTool {
        process: String,
    },
    /// Send a message into the process's run (steering), or start one when idle.
    Message {
        process: String,
        text: String,
    },
    /// Take an item out of the inbox.
    Acknowledge {
        key: String,
    },
    /// Say something to Lucia, as the owner, in the hub's one conversation (decision D86),
    /// optionally from a place (decision D102): a folder on the hub, or on a connected device.
    Say {
        text: String,
        #[cfg_attr(test, ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        #[cfg_attr(test, ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        /// Files the page uploaded first (`POST /api/attachments`), by what the board answered
        /// (decision D141); the text may be empty when there are some. The board checks each
        /// against the vault again before it says anything.
        #[cfg_attr(test, ts(as = "Option<Vec<UserAttachment>>", optional))]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<UserAttachment>,
    },
    /// The user is writing a message (decision D120): the draft so far, so the hub can have the
    /// model's connection ready and recall memories for it before it is sent. Answered at once.
    Typing {
        text: String,
    },
    /// Answer a join request (decision D93): admit as the user's own, as exec-only, or refuse.
    Admit {
        code: String,
        exec_only: bool,
    },
    Refuse {
        code: String,
    },
    /// Choose the model a part of Lucia runs on (decision D106): `key` is one of the Settings
    /// page's (`chat.model`, ...); None goes back to what runs without one.
    SetModel {
        key: String,
        model: Option<String>,
    },
    /// Choose a thinking level (`chat.thinking`, ...).
    SetThinking {
        key: String,
        level: String,
    },
    /// Choose who runs the Principal (decision D137): one of the Settings page's `choices`.
    SetPrincipalRunner {
        runner: String,
    },
    /// Whether NyPi's own loop takes an activation over when the Principal's coding agent fails.
    SetPrincipalFallback {
        enabled: bool,
    },
    /// Save the user's version of a prompt.
    SavePrompt {
        name: String,
        text: String,
    },
    /// Go back to a prompt's built-in text.
    ResetPrompt {
        name: String,
    },
    /// Update DMN idle-pass settings; hot-reloaded on the next scheduler tick (decision D142).
    SetDmn {
        dmn: DmnSetting,
    },
    /// Update GoalReview cadence and independent daily budget; hot-reloaded immediately (decision D142).
    SetGoals {
        goals: GoalsSetting,
    },
    /// Update Autopilot continuous progression settings; disabling cancels any armed cooldown immediately (decision D142).
    SetAutopilot {
        autopilot: AutopilotSetting,
    },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
}

/// What the live stream carries; the server-sent event's name is the variant's tag (`now`,
/// `task`, `chat`, `chatTurns`, `activation`, `plane`, ...).
// An event is made, serialized, and sent (or read and taken apart) at once; none is kept in a
// collection, where the size of the largest variant would cost.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LiveEvent {
    Now {
        now: Now,
    },
    Task {
        task: Box<TaskDetail>,
    },
    /// The conversation as the stream opens (`chat=1`), and again whole after it fell behind.
    Chat {
        chat: Box<ChatView>,
    },
    /// The conversation's turns that were added or changed since the stream last said (decision
    /// D127), each whole: a page puts each in place by `turnId` and keeps the rest as they are.
    ChatTurns {
        turns: Vec<ChatTurn>,
    },
    /// An activation's story as it grows (`activation=<id>`), and the Principal's stack with it.
    Activation {
        activation: Box<ActivationDetail>,
        principal: Box<PrincipalCard>,
    },
    /// What chat or the Principal is doing this moment, while a turn or an activation is in
    /// flight (decision D88), with all it wrote so far (decision D101); `step` is `idle` when
    /// it ended. A task's run (`worker`) comes only to a stream that watches its process or its
    /// task.
    Plane {
        live: PlaneLive,
    },
    /// A piece of reasoning (`thinking`) or reply it just wrote, scrubbed (decision D101).
    PlaneDelta {
        plane: String,
        id: String,
        seq: u64,
        thinking: bool,
        text: String,
    },
    /// A tool call it began or finished.
    PlaneTool {
        plane: String,
        id: String,
        seq: u64,
        tool: ToolLive,
    },
    /// It ended; `cancelled` when it was stopped and what it wrote is not its reply.
    PlaneEnd {
        plane: String,
        id: String,
        cancelled: bool,
    },
    /// The traces that changed since the stream last said (`traces=1`, decision D122), each
    /// whole as `/api/traces` lists it, so a page that read the list once keeps it current
    /// without reading it again. `removed` names traces that are gone though not old (a chat turn
    /// in flight that became its record). `resync` when the stream missed some: the page reads
    /// the list again.
    Traces {
        traces: Vec<TraceSummary>,
        #[serde(default)]
        removed: Vec<String>,
        #[serde(default)]
        resync: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_traces_go_out_as_the_page_reads_them() {
        let summary = TraceSummary { id: "tr-1".into(), status: "running".into(), ..Default::default() };
        let event = LiveEvent::Traces { traces: vec![summary], removed: vec!["live-c1".into()], resync: false };
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["event"], "traces");
        assert_eq!(
            (wire["traces"][0]["id"].as_str(), wire["traces"][0]["status"].as_str()),
            (Some("tr-1"), Some("running"))
        );
        assert_eq!(wire["removed"], serde_json::json!(["live-c1"]));
        let bare: LiveEvent = serde_json::from_str(r#"{"event":"traces","traces":[]}"#).unwrap();
        assert_eq!(bare, LiveEvent::Traces { traces: Vec::new(), removed: Vec::new(), resync: false });
    }

    #[test]
    fn actions_and_steps_keep_their_wire_shape() {
        let action: Action = serde_json::from_str(r#"{"action":"deny","id":"a1","reason":"not now"}"#).unwrap();
        assert_eq!(action, Action::Deny { id: "a1".into(), reason: Some("not now".into()) });
        // Said from nowhere in particular, as a board before D102 says it; or from a place.
        let said: Action = serde_json::from_str(r#"{"action":"say","text":"hi"}"#).unwrap();
        assert_eq!(said, Action::Say { text: "hi".into(), device: None, folder: None, attachments: Vec::new() });
        let placed = Action::Say {
            text: "hi".into(),
            device: Some("laptop".into()),
            folder: Some("~/site".into()),
            attachments: Vec::new(),
        };
        let wire = serde_json::to_value(&placed).unwrap();
        assert_eq!(wire, serde_json::json!({ "action": "say", "text": "hi", "device": "laptop", "folder": "~/site" }));
        let step = Step::Retrying { since: "t".into(), attempt: 1, max_attempts: 3, delay_ms: 2000, error: "e".into() };
        assert_eq!(
            serde_json::to_value(&step).unwrap(),
            serde_json::json!({ "kind": "retrying", "since": "t", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "error": "e" })
        );
    }

    #[test]
    fn interrupting_a_tool_and_the_new_fields_keep_their_wire_shape() {
        let action: Action = serde_json::from_str(r#"{"action":"interruptTool","process":"p1"}"#).unwrap();
        assert_eq!(action, Action::InterruptTool { process: "p1".into() });
        assert_eq!(
            serde_json::to_value(&action).unwrap(),
            serde_json::json!({ "action": "interruptTool", "process": "p1" })
        );
        // What a board before D107 sent reads with the new fields empty.
        let tool: ToolLive = serde_json::from_str(r#"{"callId":"c","name":"bash","status":"running"}"#).unwrap();
        assert_eq!(tool.output_tail, "");
        let today: Today = serde_json::from_str(r#"{"done":1,"tokensIn":5,"cost":0.5}"#).unwrap();
        assert_eq!((today.done, today.cache_read_tokens, today.cache_hit_pct), (1, 0, None));
        let turn: ChatTurn = serde_json::from_str(r#"{"turnId":"t","tokens":9}"#).unwrap();
        assert_eq!((turn.tokens, turn.trace_id, turn.duration_ms), (9, None, 0));
    }

    #[test]
    fn an_output_tail_keeps_the_last_lines_within_its_bytes() {
        let text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
        let tail = output_tail(&text);
        assert_eq!(tail.lines().count(), OUTPUT_TAIL_LINES);
        assert!(tail.starts_with("line 17") && tail.ends_with("line 40"));
        let wide = "é".repeat(OUTPUT_TAIL_BYTES);
        let cut = output_tail(&wide);
        assert!(cut.len() <= OUTPUT_TAIL_BYTES && cut.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_cache_hit_counts_reads_over_every_prompt_token() {
        let usage = Usage { input_tokens: 25, cache_read_tokens: 75, ..Default::default() };
        assert_eq!(usage.cache_hit_pct(), Some(75.0));
        let written = Usage { cache_write_tokens: 100, ..usage };
        assert_eq!(written.cache_hit_pct(), Some(37.5), "tokens written to the cache were not read from it");
        assert_eq!(Usage::default().cache_hit_pct(), None);
    }
}

#[cfg(test)]
mod contract;
