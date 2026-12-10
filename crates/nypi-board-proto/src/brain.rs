//! What Lucia keeps, read-only on the board's Brain view (decision D107): the Vault (through
//! `/api/vault`), Memory, the Portrait, her Self prompt and Reflections, the Global Duty Review's
//! passes, Assets, the Outbox, Specialists, and every schedule (`/api/brain/*`, `/api/schedules`).
//! Secrets appear only as `cred://` handles; the secret store is never opened for these.

use serde::{Deserialize, Serialize};

/// `/api/brain/summary`: how much each store holds, and when it last changed.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrainSummary {
    pub agent: String,
    pub vault_notes: u32,
    pub vault_updated: Option<String>,
    pub memories: u32,
    pub memory_updated: Option<String>,
    pub portrait_traits: u32,
    pub portrait_updated: Option<String>,
    pub self_bytes: u64,
    pub self_updated: Option<String>,
    pub reflections: u32,
    pub reflections_updated: Option<String>,
    /// Global Duty Reviews since local midnight (the pass log is still `dmn/passes.jsonl`).
    pub dmn_today: u32,
    /// The most reviews the clocks start in a day: a limit in code, not a setting (decision D145).
    pub dmn_budget: Option<u32>,
    pub assets: u32,
    pub outbox_pending: u32,
    pub outbox_sent: u32,
    pub specialists: u32,
    pub schedules: u32,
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
    /// Where it came from, in a few words (the session, the task).
    pub source: String,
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

/// `/api/brain/dmn`: the Global Duty Review (decision D145) as its pass log tells it: whether it
/// is on, today's reviews against the day's limit, and the passes, newest first. The address and
/// these names are the log's (`dmn/passes.jsonl`), which holds the older engines' passes too.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DmnView {
    /// `globalReview.enabled`.
    pub enabled: bool,
    /// The most reviews the clocks start in a day: a limit in code, not a setting.
    pub budget_per_day: Option<u32>,
    /// Passes since local midnight, of every kind and those asked for by hand among them.
    pub used_today: u32,
    pub cost_today: f64,
    pub passes: Vec<DmnPass>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DmnPass {
    pub at: String,
    /// `quiet` (ten minutes after work stopped), `periodic` (the hourly look), `manual` (asked
    /// for), or what an older line says: `idle`, `interval`, `goalReview`, `autopilot`.
    pub why: String,
    /// `nothing`, `note` (it acted), or `failed`.
    pub outcome: String,
    pub tokens: u64,
    pub cost: f64,
    pub task: Option<String>,
    pub note: Option<String>,
    /// The trace it belongs to, when one can be found.
    pub trace_id: Option<String>,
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
    /// `pending`, `sent`, `seen`, `failed`.
    pub status: String,
    pub delivered: Vec<String>,
    pub failed: Vec<String>,
    pub attempts: u32,
    pub last_attempt: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpecialistItem {
    pub name: String,
    /// `native` or `external`.
    pub kind: String,
    pub description: String,
    pub domain: String,
    pub model: Option<String>,
    pub tools: Vec<String>,
}

/// `/api/schedules`: every schedule, the active ones first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SchedulesView {
    pub schedules: Vec<ScheduleItem>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScheduleItem {
    pub id: String,
    /// `at`, `every`, `daily`, `fileChanged`, `command`, ...
    pub trigger_kind: String,
    /// The trigger in words: `every 30 min`, `daily 09:00 mon–fri`.
    pub trigger: String,
    /// `notify` or `prompt`.
    pub action: String,
    pub text: String,
    pub by: String,
    pub place: String,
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
