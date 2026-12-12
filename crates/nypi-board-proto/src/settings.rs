//! The Settings page's wire types (decision D106): every model Lucia's parts run on, the models
//! there are to choose from, who runs the Principal (decision D137), the Global Duty Review's
//! switch (decision D145), and every prompt with its built-in text. What is saved there applies
//! from the next turn, planning step, or task, without a restart.

use serde::{Deserialize, Serialize};

use crate::brain::ReviewOutcome;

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
    pub principal: PrincipalSetting,
    /// The Global Duty Review (`globalReview`, decision D145): its one switch, and what it does.
    #[serde(default)]
    pub global_review: GlobalReviewSetting,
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
    pub at: String,
    pub passed: bool,
}

/// The Global Duty Review on the Settings page (decision D145): the one switch there is to set,
/// and beside it what the review does by itself, to read and never to set. The day's count is a
/// count and no more: no limit stands beside it (decision D146).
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
    /// Reviews so far today, those asked for by hand among them.
    pub reviews_today: u32,
    /// When the last review ended (RFC 3339); None when there was none yet.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<String>,
    /// What came of it.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<ReviewOutcome>,
}

/// Who runs the Principal (decision D137): a coding agent over ACP, or NyPi's own loop on the
/// Planning model, and what happens when the agent fails.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrincipalSetting {
    /// `principal.runner`: `native`, `auto`, or a coding agent's name.
    pub runner: String,
    /// What it may be set to, and what it is set to when that is none of them.
    pub choices: Vec<RunnerChoice>,
    /// The coding agent that comes to, `auto` followed to what it names; None for NyPi's own loop.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent's own model (`principal.acpModel`); what it chooses itself without one.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_model: Option<String>,
    /// Why the agent cannot run as the settings are; None when it can.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<RunnerProblem>,
    /// Whether NyPi's own loop takes an activation over when the agent fails.
    pub fallback_to_native: bool,
    /// The model of NyPi's own loop: `principal.model`, else the Work model; None when neither is set.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_model: Option<String>,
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

/// Something the Principal may be set to run on.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerChoice {
    /// What `setPrincipalRunner` takes.
    pub runner: String,
    /// The coding agent it comes to; None for NyPi's own loop.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Whether the settings let it run. Whether the program starts is known when it is tried.
    pub available: bool,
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
