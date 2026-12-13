//! The three planes on the board (decision D86): chat, the Principal and its activations, the
//! tasks under the goals they serve, and the vault. What the service sends for `/api/chat`,
//! `/api/activation/:id`, `/api/vault`, and the planes on the home screen.

use serde::{Deserialize, Serialize};

use crate::{ReviewWhy, Step, TaskNode};

/// The chat module and the Principal, as the home screen shows them.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Planes {
    pub chat: ChatCard,
    pub principal: PrincipalCard,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatCard {
    /// Whether chat has a model to answer on (decision D152): a hub runs, or the settings name one
    /// for chat or for the work, which chat runs on without one of its own. False only in a home
    /// where no model was chosen yet, which the page leads to Settings.
    pub has_model: bool,
    /// The turn in flight, when there is one (decision D88).
    pub live: Option<PlaneLive>,
}

/// What a plane is doing this moment, as its process reports it to the board (decision D88).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaneLive {
    /// Chat, the Principal, or a worker (a task's run).
    pub plane: Plane,
    /// The activation (`a-...`), the pulse of chat's turn, or the board's name for the
    /// process running the task.
    pub id: String,
    /// What it is doing (decision D148): thinking, writing, or running a tool; `idle` once it
    /// ended.
    pub step: Step,
    /// The end of the text being written, at most `TAIL_CHARS` characters.
    pub tail: String,
    /// Everything written so far in the turn, activation, or task's reply (decision D101), so a
    /// page opened in the middle shows it at once: the model, when it began, its reasoning
    /// (`thinking_now` while that is being written), its reply, and its tool calls. What it answers
    /// is `origin_kind` and the ids below, worded by the page (decision D158).
    pub model: String,
    pub started_at: String,
    pub thinking: String,
    pub thinking_now: bool,
    pub text: String,
    pub tools: Vec<ToolLive>,
    /// How many pieces it has taken in. A `planeDelta` or `planeTool` event whose `seq` is not
    /// above this is already in it.
    pub seq: u64,
    /// What it answers, by kind (decision D127): a page tells a lookup from a reply, or the
    /// Principal's update from the user's turn, by this.
    pub origin_kind: OriginKind,
    /// The chat turn it writes, minted before the turn began, so the turn's record (`ChatTurn`)
    /// carries the same id when it arrives (decision D127).
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The ledger task a worker's run is of.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The Principal's activation it is, or that the update it conveys came from.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activation_id: Option<String>,
    /// The causal trace it belongs to (`/api/trace/<id>`), when it is known as it starts.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// Named only, without its words, tools, or `seq` (the home snapshot's, decision D120): a
    /// page keeps the flight it holds and never takes this one as newer.
    pub brief: bool,
}

/// A plane of the system. A flight is chat's, the Principal's, or a worker's; a span of a trace
/// may also be the harness's.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Plane {
    #[default]
    Chat,
    Principal,
    /// A task's run.
    Worker,
    /// What the harness did around a run: a retry, a compaction, an approval.
    Harness,
}

/// What a flight answers (decision D127).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OriginKind {
    /// Not said (a flight from a board before D127).
    #[default]
    Other,
    /// Chat's first reply to what the user said.
    UserSay,
    /// Chat's lookup after a reply that promised one (decision D114).
    ChatLookup,
    /// Chat conveying what the Principal asked it to tell the user.
    PrincipalStimulus,
    /// One of the Principal's activations.
    Activation,
    /// A worker's run of a task.
    Task,
}

impl PlaneLive {
    /// The flight as the home snapshot names it: who and at what step, without its words.
    pub fn in_brief(&self) -> PlaneLive {
        PlaneLive {
            tail: String::new(),
            thinking: String::new(),
            text: String::new(),
            tools: Vec::new(),
            seq: 0,
            brief: true,
            ..self.clone()
        }
    }
}

/// One tool call of a plane's or a task's reply under way (decision D101).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolLive {
    pub call_id: String,
    pub name: String,
    pub summary: String,
    pub status: ToolStatus,
    pub duration_ms: Option<u64>,
    /// The last lines a running command printed, scrubbed (decision D107): at most
    /// `OUTPUT_TAIL_LINES` lines and `OUTPUT_TAIL_BYTES` bytes.
    pub output_tail: String,
}

/// How a tool call of a flight stands.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolStatus {
    #[default]
    Running,
    Ok,
    Failed,
}

pub const OUTPUT_TAIL_LINES: usize = 24;
pub const OUTPUT_TAIL_BYTES: usize = 2048;

/// The end of `text`: its last `OUTPUT_TAIL_LINES` lines, cut to the last `OUTPUT_TAIL_BYTES`
/// bytes on a character boundary.
pub fn output_tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(OUTPUT_TAIL_LINES)..].join("\n");
    if kept.len() <= OUTPUT_TAIL_BYTES {
        return kept;
    }
    let mut start = kept.len() - OUTPUT_TAIL_BYTES;
    while !kept.is_char_boundary(start) {
        start += 1;
    }
    kept[start..].to_string()
}

impl PlaneLive {
    /// Take in a piece of reasoning or reply text that arrived as event `seq`, at `at`: its step
    /// becomes thinking or writing, since `at` when it was not that already. Returns false when
    /// the piece is already in it.
    pub fn take_delta(&mut self, seq: u64, thinking: bool, text: &str, at: &str) -> bool {
        if seq <= self.seq {
            return false;
        }
        self.seq = seq;
        self.thinking_now = thinking;
        if thinking {
            self.thinking.push_str(text);
            if !matches!(self.step, Step::Thinking { .. }) {
                self.step = Step::Thinking { since: at.to_string() };
            }
        } else {
            self.text.push_str(text);
            if !matches!(self.step, Step::Writing { .. }) {
                self.step = Step::Writing { since: at.to_string() };
            }
            self.tail.push_str(text);
            let chars = self.tail.chars().count();
            if chars > TAIL_CHARS {
                self.tail = self.tail.chars().skip(chars - TAIL_CHARS).collect();
            }
        }
        true
    }

    /// Take in a tool call that began or finished, as event `seq`.
    pub fn take_tool(&mut self, seq: u64, tool: &ToolLive) -> bool {
        if seq <= self.seq {
            return false;
        }
        self.seq = seq;
        self.thinking_now = false;
        match self.tools.iter_mut().find(|known| known.call_id == tool.call_id) {
            Some(known) => *known = tool.clone(),
            None => self.tools.push(tool.clone()),
        }
        true
    }
}

/// How much of the reply's end `tail` keeps.
pub const TAIL_CHARS: usize = 600;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrincipalCard {
    pub model: String,
    /// The activation running now.
    pub active: Option<ActivationCard>,
    /// Set aside for a higher-priority one, the top of the stack last.
    pub suspended: Vec<ActivationCard>,
    /// Waiting, in the order they will run.
    pub queued: Vec<ActivationCard>,
    pub decisions_today: u32,
    /// Unknown while the Principal's journals cannot be read. A quiet day reports zero.
    pub cost_today: Option<f64>,
    /// The activation in flight, as it is written (decision D88).
    pub live: Option<PlaneLive>,
}

/// One activation, in brief.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivationCard {
    pub id: String,
    pub priority: ActivationPriority,
    pub kind: ActivationKind,
    pub topic: Topic,
    /// Steps completed so far (model turns and tool results).
    pub steps: u32,
    pub created: String,
}

/// What an activation is about, in its parts, from what woke it (decision D158): the page says it
/// in words. The user's words, a task's name, a note, and a schedule's text are as they were.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Topic {
    /// Named by words as they were kept: the user's request in a line, or the topic an older log
    /// wrote, whose trigger is not read.
    Said { text: String },
    /// A settled task's report to review; `again` when an earlier review's model call failed.
    Review { task: String, name: String, again: bool },
    /// Tasks reviewed together: for one goal, or started by one activation.
    ReviewBatch { tasks: Vec<String>, goal: Option<String> },
    /// Material that came in from outside, to file.
    Material { note: String },
    /// A schedule fired with what it asks.
    Schedule { text: String },
    /// A Global Duty Review, by the clock it came by or asked for by hand.
    GlobalReview { why: ReviewWhy },
}

impl Default for Topic {
    fn default() -> Self {
        Topic::Said { text: String::new() }
    }
}

/// How urgent what woke the Principal is. The tags are the labels the decision journal keeps
/// (`P2 Idle`), so a line written long ago reads as it is.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActivationPriority {
    /// The user, through chat.
    #[serde(rename = "P0 User")]
    P0,
    /// An event: a task settled, material was handed in, a schedule fired.
    #[serde(rename = "P1 Event")]
    P1,
    /// A Global Duty Review.
    #[serde(rename = "P2 Idle")]
    P2,
    /// None said, or one this version does not know.
    #[default]
    #[serde(other, rename = "other")]
    Other,
}

/// What woke the Principal (`Trigger::kind` in nypi-core), as the activations' logs keep it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivationKind {
    /// Chat handed the user's request up.
    UserSignal,
    /// A task settled, and is reviewed.
    TaskSettled,
    /// Several settled together.
    TaskSettledBatch,
    /// Material came in from outside (a webhook).
    Inbound,
    /// A schedule's prompt fired.
    SchedulePrompt,
    /// A Global Duty Review.
    Idle,
    /// A kind this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// How an activation stands, from its index: under way while the Principal's process holds it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivationState {
    Queued,
    Active,
    /// Set aside for one of a higher priority.
    Suspended,
    /// It became part of another activation.
    Joined,
    Finished,
    /// Left under way by a process that is gone.
    Stopped,
    /// A state this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// What a turn of chat's answers, as `chat/turns.jsonl` keeps it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnOrigin {
    /// What the user said.
    UserSay,
    /// The read-only lookup that follows a reply (decision D114).
    ChatLookup,
    /// What the Principal asked chat to tell the user.
    PrincipalStimulus,
    /// None said, or one this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// A goal with the tasks that serve it, for the home screen's tree (decision D85).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalGroup {
    /// None for the tasks that serve no goal.
    pub goal: Option<GoalCard>,
    pub tasks: Vec<TaskNode>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalCard {
    pub id: String,
    pub term: GoalTerm,
    pub text: String,
    pub done: bool,
    pub due: Option<String>,
    pub next: Option<String>,
    /// Its project folder in the vault (`10-projects/<slug>`).
    pub project: Option<String>,
    /// Its `plan.md`, when there is one.
    pub plan: Option<String>,
    /// Tasks that served it.
    pub tasks: u32,
    /// Its project folder on disk, as a chat turn's structured `focus` (
    /// decision D144): the folder the goal names (`dir:`), else where its newest task worked in a
    /// project folder. The board's composer takes it as its place when the user picks the goal.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub spot: Option<crate::Focus>,
}

/// How far ahead a goal looks.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoalTerm {
    #[default]
    Short,
    Medium,
    Long,
}

/// `/api/chat`: the conversation as chat's turns, oldest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatView {
    pub turns: Vec<ChatTurn>,
    /// The turn in flight, when there is one (decision D89): a page opened mid-turn shows it at once.
    pub live: Option<PlaneLive>,
}

/// One turn of chat's, step by step.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatTurn {
    pub turn_id: String,
    pub at: String,
    pub origin: TurnOrigin,
    /// A `chatLookup` turn's `userSay` turn, whose reply it follows.
    pub parent_turn_id: Option<String>,
    /// From the turn's start to the first character the user saw, in milliseconds (decision
    /// D114); zero in turns logged before.
    pub ttft_ms: u64,
    /// The device and exact folder the message was sent from.
    pub focus: Option<crate::Focus>,
    /// Absent on records written before decisions were addressable.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub input: Option<crate::UserInput>,
    pub user_text: Option<String>,
    /// What the user attached to their message (decision D141); empty in turns logged before.
    pub user_attachments: Vec<crate::UserAttachment>,
    pub stimulus: Option<StimulusView>,
    pub recalled_memories: Vec<String>,
    pub thinking: String,
    pub tool_calls: Vec<ChatToolCall>,
    pub signals: Vec<SignalPill>,
    pub reply_text: String,
    /// A stimulus the conversation had already covered: nothing was shown.
    pub skipped: bool,
    pub tokens: u64,
    pub cost: f64,
    /// How the turn's model calls were spent (decision D107); zero in turns logged before.
    pub model: String,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// The causal trace the turn is part of (`/api/trace/<id>`).
    pub trace_id: Option<String>,
    /// What can be opened beneath the reply (decision D114): the reports and evidence of the
    /// tasks it tells of, notes, artifacts, and the lookups it made. Drawn from what the planes
    /// keep, never stored.
    pub attachments: Vec<TurnAttachment>,
}

/// One thing beneath a chat reply that opens in the inspector (decision D114).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TurnAttachment {
    /// A task's report: its `report.md`, or its final reply.
    Report {
        task_id: String,
        /// Historical report selected by a chat turn, when a later round exists.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        round: Option<u32>,
        title: String,
        has_report_md: bool,
        chars: u32,
    },
    /// The evidence manifest the harness drew from a task's session.
    Evidence { task_id: String, verified: u32, unknown: u32, changes: u32, unchecked_change: bool },
    /// A note in the vault.
    VaultNote { path: String, label: String },
    /// A file or a link the Principal named (`artifact_kind`: `file` or `url`).
    Artifact { artifact_kind: String, label: String, target: String },
    /// The read-only lookups the turn made.
    Lookups { count: u32, tools: Vec<String>, errors: u32, timed_out: u32 },
}

/// What the Principal asked chat to tell the owner.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StimulusView {
    pub activation: String,
    pub kind: String,
    pub headline: String,
    pub must_convey: Vec<String>,
    pub ask_user: Option<String>,
    /// The ledger tasks it tells of (decision D114).
    pub task_ids: Vec<String>,
    /// What the user may pick from (decision D144): two to four, left out when there are none.
    #[cfg_attr(test, ts(as = "Option<Vec<DecisionChoiceView>>", optional))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<DecisionChoiceView>,
}

/// One answer the user may pick, beneath chat's message (decision D144).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionChoiceView {
    /// A few words on its button.
    pub label: String,
    /// What is sent as the user's message when it is picked.
    pub reply: String,
    /// Its trade-off or effect, in one line.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The one the Principal recommends.
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatToolCall {
    pub name: String,
    /// The arguments, as indented JSON.
    pub arguments: String,
    pub duration_ms: u64,
    pub output: String,
    pub timed_out: bool,
    pub is_error: bool,
}

/// What chat handed up, and the activation it became.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SignalPill {
    pub topic: String,
    pub urgency: String,
    pub activation: String,
}

/// One activation in brief, at the head of its page: what it was, how it stands, and what it came
/// to.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivationRow {
    pub id: String,
    pub priority: ActivationPriority,
    pub kind: ActivationKind,
    pub topic: Topic,
    pub state: ActivationState,
    pub created: String,
    pub finished: Option<String>,
    /// Its decision, once it finished.
    pub summary: String,
    pub tokens: u64,
    pub cost: f64,
    pub tasks: Vec<String>,
    pub goals: Vec<String>,
    pub stimulated_chat: bool,
    /// How it was disposed of (decision D87): `stimulated_chat, tasks_touched`, or a
    /// `conclude_activation`'s `noted_only: why`.
    pub disposition: String,
}

/// `/api/activation/:id`: one activation, step by step.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivationDetail {
    /// The default place for tasks started by this activation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub focus: Option<crate::Focus>,
    pub row: ActivationRow,
    /// What woke it, as indented JSON: chat's hand-over, the settled task, the material, the
    /// schedule, or why a Global Duty Review runs.
    pub trigger: String,
    pub started: Option<String>,
    pub steps: Vec<ActivationStep>,
    /// What was looked up for it before its first model call (decision D88).
    pub briefing: Option<BriefingView>,
}

/// An activation's briefing pack: the plans, notes, memories, and assets put before it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BriefingView {
    pub took_ms: u64,
    pub items: Vec<BriefingItemView>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BriefingItemView {
    pub kind: BriefingKind,
    pub title: String,
    pub path: Option<String>,
    pub text: String,
    /// The notes one `[[link]]` away, for an excerpt.
    pub links: Vec<String>,
}

/// What an item of a Briefing Pack is, as the activation's log keeps it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BriefingKind {
    /// The goal's `plan.md`.
    Plan,
    /// A note of the vault about somebody or something.
    Entity,
    /// A note of the vault that says how a kind of work is done.
    Playbook,
    Memory,
    Asset,
    /// A task's `findings.md`.
    Findings,
    /// The conversation's latest turns.
    Conversation,
    /// What came in from outside, or what a schedule asks.
    Material,
    /// The tasks not at work now, which a Global Duty Review opens with (decision D149).
    Tasks,
    /// The notes in the vault's inbox nobody filed yet.
    Inbox,
    /// What keeping the vault in order leaves to a review: what was put away, and what to file.
    Upkeep,
    /// The reviews before this one: how many today, and what the last came to and said.
    Reviews,
    /// The goals by two clocks, in a pack from before decision D149 (they are on the radar).
    Digest,
    /// A kind this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// One step of an activation's story.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ActivationStep {
    /// A model turn: its reasoning, its text, and the tools it called.
    Said {
        at: String,
        thinking: String,
        text: String,
        calls: Vec<String>,
        stopped: bool,
        /// The model call's model, time, and spending (decision D107); empty before it.
        #[serde(default)]
        model: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        usage: crate::Usage,
    },
    /// A tool call and its result. `task` links a task the call started or acted on.
    Tool {
        at: String,
        name: String,
        arguments: String,
        output: String,
        duration_ms: u64,
        is_error: bool,
        task: Option<String>,
    },
    /// What it had chat tell the owner.
    Stimulus {
        at: String,
        stimulus: StimulusView,
    },
    /// Set aside for a higher-priority activation, after so many steps.
    Suspended {
        at: String,
        by: String,
        step_count: u32,
    },
    /// Taken up again, told what was decided meanwhile.
    Resumed {
        at: String,
        delta: String,
    },
    /// It stopped having disposed of nothing, and the harness asked it to (decision D87).
    Nudged {
        at: String,
        text: String,
    },
    /// More from the owner joined it.
    Joined {
        at: String,
        activation: String,
        topic: Topic,
    },
    Finished {
        at: String,
        summary: String,
        tokens: u64,
        cost: f64,
    },
}

/// `/api/vault`: the goals, and the notes of the vault by folder.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultView {
    pub goals: Vec<GoalCard>,
    pub folders: Vec<VaultFolder>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultFolder {
    pub name: String,
    pub notes: Vec<crate::VaultNote>,
}

/// `/api/vault?path=…`: one note.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultNoteText {
    pub path: String,
    pub modified: String,
    pub text: String,
}

/// A note a task works under, as it reads now.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PinnedNote {
    pub path: String,
    pub text: String,
}
