//! Causal traces (decision D107): one piece of work followed across the three planes, from the
//! chat turn or the trigger that began it, through the Principal's activations and the workers'
//! tasks, to what chat finally said. The board stitches them from what the planes already keep
//! on disk (`/api/traces`, `/api/trace/:id`); nothing new is stored, and no full system or user
//! prompt is kept.

use serde::{Deserialize, Serialize};

use crate::{
    ActivationKind, ActivationPriority, ActivationStep, BriefingItemView, ChatToolCall, PinnedNote, Plane, SignalPill,
    StimulusView, StoryStep, TaskStanding, Topic, TurnOrigin,
};

/// `/api/traces`: the newest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraceList {
    pub traces: Vec<TraceSummary>,
    /// How many matched before `limit` cut the list.
    pub total: u32,
}

/// The tokens a span or a trace spent, split the way the provider bills them.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    /// Input that was not read from the provider's cache.
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cost: f64,
}

impl Usage {
    /// `cache_read / (input + cache_read + cache_write)`, as a percentage: the share of every
    /// prompt token that was read from the cache; None when no prompt token was spent. The one
    /// definition NyPi uses everywhere (decision D121, `nypi_core::read_model::cache_hit_pct`); this
    /// crate depends on nothing of NyPi, so it is written here again, and a test of the board's
    /// holds the two together.
    pub fn cache_hit_pct(&self) -> Option<f64> {
        let prompt = self.input_tokens + self.cache_read_tokens + self.cache_write_tokens;
        (prompt > 0).then(|| self.cache_read_tokens as f64 * 100.0 / prompt as f64)
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.output_tokens += other.output_tokens;
        self.cost += other.cost;
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraceSummary {
    /// URL-safe; `/api/trace/<id>` and `/trace/<id>` take it as it is.
    pub id: String,
    /// What its first span is.
    pub title: SpanLabel,
    pub origin: TraceOrigin,
    pub status: TraceStatus,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_ms: u64,
    /// The planes it went through, in order of first use: chat, the Principal, a worker.
    pub planes: Vec<Plane>,
    pub total_cost: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: Option<f64>,
    pub has_error: bool,
    pub has_retry: bool,
    /// A task in it changed a file and reported Done with nothing checking it afterwards.
    pub unchecked_change: bool,
    /// Longer than 30 seconds from start to end.
    pub slow: bool,
    /// The most times the Principal sent one of its tasks back, plus one.
    pub rounds: u32,
    pub span_count: u32,
    /// The chat turn that began it, when one did; the turns in it, for `/?turn=`.
    pub root_turn_id: Option<String>,
    pub turn_ids: Vec<String>,
    pub tasks_count: u32,
    pub activations_count: u32,
}

/// What began a trace.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TraceOrigin {
    /// A chat turn of the user's.
    User,
    /// A schedule that fired.
    Schedule,
    /// Material that came in on the inbound webhook.
    Webhook,
    /// A Global Duty Review.
    Dmn,
    /// A task started from a terminal, with no activation above it.
    #[default]
    Direct,
}

/// How a trace, or one span of it, stands.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TraceStatus {
    Running,
    #[default]
    Ok,
    Error,
    /// On the user or a schedule.
    Waiting,
    Cancelled,
    /// A task's span whose process is gone while its ledger says it runs.
    Interrupted,
}

/// What a span of a trace is.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpanKind {
    /// A turn of chat's.
    #[default]
    Turn,
    Activation,
    Briefing,
    Task,
    Tool,
    Review,
    Delivery,
    Evidence,
    Retry,
    Compaction,
    Approval,
    /// One model call.
    Model,
}

/// What a span is, in its parts (decision D158): the page says it in words. Names, ids, and the
/// words somebody wrote are carried as they are.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SpanLabel {
    /// Named by words somebody wrote: what the user said, the headline of an update, a task's
    /// title.
    Said {
        text: String,
    },
    /// A chat turn with no words of its own to be named by; `live` while it is being written.
    Turn {
        origin: TurnOrigin,
        live: bool,
    },
    /// An activation of the Principal's, by how urgent it is and what woke it.
    Activation {
        priority: ActivationPriority,
        topic: Topic,
    },
    /// The Briefing Pack put before an activation.
    Briefing {
        items: u32,
    },
    /// One model call: its number in its activation (none for a task's), the tools it called,
    /// and, for the call under way, whether the model thinks or writes.
    Model {
        call: Option<u32>,
        tools: Vec<String>,
        now: Option<Busy>,
    },
    /// A tool call, with its arguments in brief.
    Tool {
        name: String,
        summary: String,
    },
    /// The Principal's review of a task's report: accepted when it sent none back.
    Review {
        sent_back: Vec<String>,
    },
    /// The task was reviewed with tasks of other traces, in that activation.
    ReviewedWith {
        activation: String,
    },
    /// What the Principal reviews a task by; `unchecked` when it changed a file nothing checked.
    Evidence {
        unchecked: bool,
    },
    Retry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
    },
    GaveUp {
        attempts: u32,
    },
    Compaction {
        tokens_before: u64,
    },
    Approval {
        tool: String,
    },
    /// A direct task's answer handed to chat with no review (decision D105).
    Delivery {
        headline: String,
    },
}

impl Default for SpanLabel {
    fn default() -> Self {
        SpanLabel::Said { text: String::new() }
    }
}

/// What a model call under way does now.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Busy {
    Thinking,
    Writing,
}

/// `/api/trace/:id`: the summary and every span, the tree flattened in pre-order (a span comes
/// right before its children).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraceDetail {
    pub summary: TraceSummary,
    pub spans: Vec<TraceSpan>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraceSpan {
    /// Unique within the trace.
    pub id: String,
    pub parent_id: Option<String>,
    pub depth: u32,
    pub plane: Plane,
    pub kind: SpanKind,
    pub label: SpanLabel,
    pub model: String,
    pub status: TraceStatus,
    /// When it began, and its offset from the trace's start.
    pub at: String,
    pub start_ms: u64,
    /// So far, for one still running.
    pub duration_ms: u64,
    pub cost: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub is_error: bool,
    /// What it is on the board: the turn's id, the activation's (`a-…`), the task's, or the
    /// tool call's.
    pub ref_id: Option<String>,
    pub detail: SpanPayload,
}

/// What the inspector shows of a span. Every text in it went through the board's scrubber.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SpanPayload {
    #[default]
    None,
    Chat {
        origin: TurnOrigin,
        focus: Option<crate::Focus>,
        user_text: Option<String>,
        stimulus: Option<StimulusView>,
        recalled_memories: Vec<String>,
        thinking: String,
        tool_calls: Vec<ChatToolCall>,
        signals: Vec<SignalPill>,
        reply_text: String,
        skipped: bool,
    },
    Principal {
        priority: ActivationPriority,
        trigger_kind: ActivationKind,
        topic: Topic,
        /// What woke it, as indented JSON.
        trigger: String,
        summary: String,
        disposition: String,
        steps: Vec<ActivationStep>,
    },
    Briefing {
        took_ms: u64,
        items: Vec<BriefingItemView>,
    },
    Worker {
        task_id: String,
        goal: String,
        state: TaskStanding,
        prompt: String,
        place: crate::Focus,
        brief: Option<String>,
        findings: Option<String>,
        plan: Option<PinnedNote>,
        rounds: u32,
        steps: Vec<StoryStep>,
    },
    /// The worker's `report.md` beside the manifest the harness drew from its session
    /// (decision D87).
    Evidence {
        report: Option<String>,
        manifest: Option<crate::EvidenceManifest>,
        verified_refs: Vec<String>,
        unknown_refs: Vec<String>,
        unchecked_change: bool,
    },
    Tool {
        name: String,
        arguments: String,
        output: String,
        is_error: bool,
        timed_out: bool,
        device: Option<String>,
    },
    /// The Principal's verdict on a task's report.
    Review {
        accepted: bool,
        summary: String,
    },
    /// A `direct` task's answer handed to chat with no review (decision D105).
    Delivery {
        headline: String,
        must_convey: Vec<String>,
    },
    Retry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    Compaction {
        reason: String,
        tokens_before: u64,
    },
    Approval {
        tool: String,
        summary: String,
        decision: ApprovalDecision,
        /// What was said with a refusal; empty when nothing was.
        note: String,
    },
}

/// What came of an approval question.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalDecision {
    Approved,
    Denied,
    /// Not answered yet.
    #[default]
    Waiting,
}
