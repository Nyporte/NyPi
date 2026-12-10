//! Causal traces (decision D107): one piece of work followed across the three planes, from the
//! chat turn or the trigger that began it, through the Principal's activations and the workers'
//! tasks, to what chat finally said. The board stitches them from what the planes already keep
//! on disk (`/api/traces`, `/api/trace/:id`); nothing new is stored, and no full system or user
//! prompt is kept.

use serde::{Deserialize, Serialize};

use crate::{ActivationStep, BriefingItemView, ChatToolCall, PinnedNote, SignalPill, StimulusView, StoryStep};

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
    pub title: String,
    /// `user` (a chat turn), `schedule`, `webhook`, `dmn` (a Global Duty Review), or `direct` (a
    /// task started from a terminal, with no activation above it).
    pub origin: String,
    /// `running`, `ok`, `error`, `waiting` (on the user or a schedule), `cancelled`.
    pub status: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_ms: u64,
    /// The planes it went through, in order of first use: `chat`, `principal`, `worker`.
    pub planes: Vec<String>,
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
    /// `chat`, `principal`, `worker`, or `harness` (a retry, a compaction, an approval).
    pub plane: String,
    /// `turn`, `activation`, `briefing`, `task`, `tool`, `review`, `delivery`, `evidence`,
    /// `retry`, `compaction`, `approval`, `model`.
    pub kind: String,
    pub label: String,
    pub model: String,
    /// `running`, `ok`, `error`, `waiting`, `cancelled`.
    pub status: String,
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
        origin: String,
        focus: Option<String>,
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
        priority: String,
        trigger_kind: String,
        topic: String,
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
        state: String,
        prompt: String,
        place: String,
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
        manifest: Option<String>,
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
        detail: String,
    },
    Approval {
        tool: String,
        summary: String,
        decision: String,
    },
}
