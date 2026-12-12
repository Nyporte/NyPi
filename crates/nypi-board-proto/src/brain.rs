//! What Lucia keeps, read-only on the board's Brain view (decision D107): the Vault (through
//! `/api/vault`), Memory, the Portrait, her Self prompt and Reflections, the Global Duty Review's
//! passes, Assets, the Outbox, Specialists, and every schedule (`/api/brain/*`, `/api/schedules`).
//! Secrets appear only as `cred://` handles; the secret store is never opened for these.

use serde::{Deserialize, Serialize};

/// `/api/brain/summary`: how much each store holds, for the Brain view's tabs.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrainSummary {
    pub agent: String,
    pub vault_notes: u32,
    pub memories: u32,
    pub portrait_traits: u32,
    pub reflections: u32,
    /// Global Duty Reviews since local midnight.
    pub reviews_today: u32,
    pub assets: u32,
}

/// `/api/brain/memories?q=&sort=recent|importance|recalls&limit=`.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryList {
    pub memories: Vec<MemoryItem>,
    /// How many matched before `limit` cut the list.
    pub total: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemoryItem {
    pub id: String,
    /// A memory marked sensitive keeps its text off the board: `text` is empty and
    /// `sensitive` true.
    pub text: String,
    pub sensitive: bool,
    /// `episodic`, `semantic`, ...
    pub kind: String,
    pub tags: Vec<String>,
    pub importance: f64,
    pub created: String,
    pub last_recalled: Option<String>,
    pub recalls: u32,
    /// Where it came from (decision D158): the page says it in words.
    pub source: Provenance,
}

/// Where a memory came from: who wrote it, and the task and session it was written in.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Provenance {
    /// Empty when it does not say.
    pub by: String,
    pub task: Option<String>,
    pub session: Option<String>,
}

/// `/api/brain/portrait`.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PortraitView {
    pub traits: Vec<PortraitTrait>,
    pub updated: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PortraitTrait {
    pub id: String,
    pub category: String,
    pub text: String,
    /// Times the user showed it, including evidence no longer kept.
    pub shown: u32,
    pub created: String,
    pub updated: String,
    /// The user's own words it rests on.
    pub evidence: Vec<EvidenceQuote>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EvidenceQuote {
    pub at: String,
    pub quote: String,
}

/// `/api/brain/self`: the agent's Self prompt and the Reflections that propose changes to it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfView {
    pub agent: String,
    pub text: String,
    pub modified: Option<String>,
    pub bytes: u64,
    pub reflections: Vec<ReflectionItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReflectionItem {
    pub at: String,
    pub title: String,
    pub task: Option<String>,
    /// The reflection as written, Markdown.
    pub text: String,
    /// Changes it proposes to skills or the Self prompt, in brief.
    pub proposals: Vec<String>,
}

/// `/api/brain/review`: the Global Duty Review (decisions D145, D149) as its pass log tells it:
/// whether it is on, today's reviews (a count, set against no limit: decision D146), and the
/// passes, newest first. The log (`dmn/passes.jsonl`) holds the older engines' passes too.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewView {
    /// `globalReview.enabled`.
    pub enabled: bool,
    /// Passes since local midnight, of every kind and those asked for by hand among them.
    pub used_today: u32,
    pub cost_today: f64,
    pub passes: Vec<ReviewPass>,
}

/// One review of the pass log.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPass {
    pub at: String,
    pub why: ReviewWhy,
    pub outcome: ReviewOutcome,
    pub tokens: u64,
    pub cost: f64,
    pub task: Option<String>,
    pub note: Option<String>,
    /// The trace it belongs to, when one can be found.
    pub trace_id: Option<String>,
}

/// Why a review ran (`nypi_core::review_log::Why`). The first three are what a review is started
/// for now; the rest are the reasons of the engines it replaced (decision D145), which the pass
/// log still holds.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewWhy {
    /// No task had run for ten minutes.
    Quiet,
    /// An hour had passed since the last review while tasks ran.
    Periodic,
    /// The user asked for one.
    Manual,
    Idle,
    Interval,
    GoalReview,
    Autopilot,
}

/// What came of a review (`nypi_core::review_log::Outcome`).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewOutcome {
    /// It looked and did nothing.
    Nothing,
    /// It acted: started or steered a task, changed a store, or had chat tell the user.
    Note,
    /// It failed before it was through.
    Failed,
}

/// `/api/brain/assets`: Assets, the Outbox, and the Specialists.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AssetsView {
    pub assets: Vec<AssetItem>,
    pub outbox: Vec<OutboxItem>,
    pub specialists: Vec<SpecialistItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AssetItem {
    pub id: String,
    pub kind: String,
    pub steward: String,
    pub name: String,
    /// What it is known by outside: a domain, a user name, a host.
    pub identifier: String,
    /// `cred://scope/name` handles only, never a value.
    pub secret_refs: Vec<String>,
    pub renews_at: Option<String>,
    pub notes: String,
    pub updated_at: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutboxItem {
    pub id: String,
    pub at: String,
    pub level: String,
    pub source: String,
    pub text: String,
    pub task: Option<String>,
    pub status: OutboxStatus,
    pub delivered: Vec<String>,
    pub failed: Vec<String>,
    pub attempts: u32,
    pub last_attempt: Option<String>,
}

/// How far a notice of the outbox got.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutboxStatus {
    /// Not tried yet.
    #[default]
    Pending,
    /// Delivered on a channel.
    Sent,
    /// The user saw it on an interface before it was sent anywhere.
    Seen,
    /// Tried, and delivered nowhere.
    Failed,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpecialistItem {
    pub name: String,
    pub kind: SpecialistKind,
    pub description: String,
    pub domain: String,
    pub model: Option<String>,
    pub tools: Vec<String>,
}

/// How a specialist runs.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpecialistKind {
    /// In NyPi's own loop.
    #[default]
    Native,
    /// An agent program of its own: no longer run (decision D129), and shown so the user sees it.
    External,
}

/// `/api/schedules`: every schedule, the active ones first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SchedulesView {
    pub schedules: Vec<ScheduleItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleItem {
    /// The device on which this schedule acts, absent for the hub.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub id: String,
    /// What sets it off, in its parts: the page says it in words (decision D148).
    pub trigger: ScheduleTrigger,
    pub action: ScheduleAction,
    /// What it tells the user, or asks of Lucia.
    pub text: String,
    pub by: String,
    pub place: String,
    /// Whether it fires again after it fired: a timer always does, a time named once never, and a
    /// condition when it was set to.
    pub repeat: bool,
    pub finished: bool,
    pub created: String,
    pub last_fired: Option<String>,
    pub next_fire: Option<String>,
    pub fired: u32,
    pub goal_id: Option<String>,
    /// The newest activation it started, and its trace.
    pub last_activation: Option<String>,
    pub last_trace: Option<String>,
}

/// What sets a schedule off (`nypi_core::schedule::Trigger`): a time, or a condition.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ScheduleTrigger {
    /// Once, at this instant.
    At {
        at: String,
    },
    Every {
        minutes: u64,
    },
    /// Every day at `time` (`HH:MM`, the hub's local time), or only on `weekdays` when it names
    /// some.
    Daily {
        time: String,
        weekdays: Vec<Weekday>,
    },
    /// When the file at `path` changes.
    FileChanged {
        path: String,
    },
    /// A command run every `every_minutes`, and what of it sets the schedule off.
    Command {
        command: String,
        every_minutes: u64,
        when: CommandWhen,
    },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// What of a schedule's command sets it off.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandWhen {
    /// It exits 0, and did not at the check before.
    Succeeds,
    /// Its output differs from the check before.
    Changes,
}

/// What a schedule does when it fires.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleAction {
    /// Tells the user.
    Notify,
    /// Hands its text to Lucia as work.
    Prompt,
}
