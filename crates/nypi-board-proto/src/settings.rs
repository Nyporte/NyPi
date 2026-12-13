//! The Settings page's wire types (decision D106): every model Lucia's parts run on, the models
//! there are to choose from, who runs the Principal (decision D137), the Global Duty Review's
//! switch (decision D145), and every prompt with its built-in text. What is saved there applies
//! from the next turn, planning step, or task, without a restart.

use serde::{Deserialize, Serialize};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub models: Vec<ModelSetting>,
    pub catalog: Vec<ModelChoice>,
    pub harnesses: Vec<HarnessHealth>,
    /// The thinking levels there are, lowest first.
    pub levels: Vec<String>,
    pub prompts: Vec<PromptSetting>,
    pub principal: RunnerSettings,
    pub worker: RunnerSettings,
    /// The Global Duty Review (`globalReview`, decision D145): its one switch, and what it does.
    #[serde(default)]
    pub global_review: GlobalReviewSetting,
}

/// Account state reported by a protocol check or a refused task.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessUnavailable {
    Quota,
    RateLimited,
    SignedOut,
}

/// Local configuration and the latest explicit end-to-end check, when one was performed.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHealth {
    pub name: String,
    pub binary: String,
    pub readiness: HarnessReadiness,
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<HarnessCheck>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessReadiness {
    Disabled,
    Missing,
    Installed,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HarnessCheck {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub unavailable: Option<HarnessUnavailable>,
    pub at: String,
    pub passed: bool,
}

/// The user's review switch and the clocks it controls. The review view owns the observed history.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalReviewSetting {
    /// `globalReview.enabled`: on unless the user turned it off. On, the hub's Principal reviews
    /// by the two clocks; off, a review comes only when the user asks for one.
    pub enabled: bool,
    /// Minutes from work going quiet, and from one review to the next, while no task runs.
    pub quiet_minutes: u32,
    /// Minutes from one review to the next while tasks keep running.
    pub periodic_minutes: u32,
}

/// Plane-specific routing and saved harness model ids and thinking levels, including currently
/// unused harnesses. Native's model and level are the plane's own slot's (`ModelSetting`).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunnerSettings {
    pub order: Vec<String>,
    pub models: std::collections::BTreeMap<String, Option<String>>,
    /// Each harness's own level as saved (decision D219). None: on the Principal's plane its
    /// slot's level (`principal.thinking`); on the Worker's, the harness's own default.
    pub thinking: std::collections::BTreeMap<String, Option<String>>,
}

/// Only the two planes that execute work have an executor order.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunnerRole {
    Principal,
    Worker,
}

/// A settings visit reads these from a fresh session on the hub's device.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerCatalog {
    pub agents: std::collections::BTreeMap<String, HarnessModels>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum HarnessModels {
    Ready {
        models: Vec<String>,
        /// The thinking levels a fresh session offers that NyPi can ask for, lowest first.
        #[serde(default)]
        levels: Vec<String>,
        /// A listed model whose id carries one of its levels, and that level: it stands over the
        /// executor's thinking setting while that model is chosen.
        #[serde(default)]
        pinned: std::collections::BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<HarnessAccount>,
    },
    Unavailable {
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable: Option<HarnessUnavailable>,
    },
}

/// Identity-free account details from this visit. A usage percentage by itself cannot establish a refusal.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessAccount {
    pub signed_in: bool,
    pub unavailable: Option<HarnessUnavailable>,
    pub primary_used_percent: Option<u32>,
    pub secondary_used_percent: Option<u32>,
}

/// Why the settings do not let a coding agent run.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunnerProblem {
    /// No agent of that name is under `tasks.acpAgents`.
    NotSetUp,
    /// It is set up, and turned off.
    Off,
}

/// One model a part of Lucia runs on. The card says which part, what runs without a model of its
/// own, and when a choice takes effect as facts; the page has the words for each (decision D148).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSetting {
    pub slot: ModelSlot,
    /// The settings key, as `chat.model`: what `setModel` takes.
    pub key: String,
    /// The model chosen; None when none is.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The part whose model runs when none is chosen here; None when this one needs its own.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<ModelSlot>,
    /// What a model chosen now first runs; whatever is under way finishes on the one it began with.
    pub applies_from: AppliesFrom,
    /// Its thinking level's key and value, for the parts that have one.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_key: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
}

/// A part of Lucia that runs on a model (`SlotId` in nypi-core).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelSlot {
    /// Chat's first reply.
    Chat,
    /// Chat's read-only lookups.
    Lookup,
    /// The Principal, in NyPi's own loop.
    Principal,
    /// The workers.
    Work,
    /// The look back after a finished task.
    Reflection,
    /// The portrait of the user's preferences.
    Portrait,
    /// The observer of a long run.
    Observer,
    /// The approval reviewer.
    Guardian,
}

/// What a newly chosen model first runs: the next one of these to begin.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppliesFrom {
    /// Chat's next turn.
    Turn,
    /// Chat's next lookup.
    Lookup,
    /// The Principal's next activation.
    Activation,
    /// The next activation NyPi's own loop takes over: the Principal runs on a coding agent, and
    /// this model only stands in when that fails.
    Takeover,
    /// The next task that starts, and the look back on it.
    Task,
    /// The next approval request.
    Request,
    /// The next time the part runs: a pass with no longer run of its own.
    Pass,
}

/// A model there is to choose.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    /// `provider/id`.
    pub reference: String,
    pub name: String,
    pub provider: String,
    /// Whether NyPi has a key for it.
    pub ready: bool,
    pub reasoning: bool,
    pub context_window: u64,
}

/// One prompt the user may rewrite.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSetting {
    /// Its id: the file is `<name>.md`.
    pub name: String,
    /// What reads it and when, in English as the prompts themselves are.
    pub reads: String,
    /// The text in use now.
    pub text: String,
    pub builtin: String,
    /// Whether the user's version is in use.
    pub edited: bool,
    /// The placeholders filled in where it is used, as `{{agent_name}}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placeholders: Vec<String>,
}
