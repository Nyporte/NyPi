//! The Settings page's wire types (decision D106): every model Lucia's parts run on, the models
//! there are to choose from, who runs the Principal (decision D137), and every prompt with its
//! built-in text. What is saved there
//! applies from the next turn, planning step, or task, without a restart.

use serde::{Deserialize, Serialize};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub models: Vec<ModelSetting>,
    pub catalog: Vec<ModelChoice>,
    /// The thinking levels there are, lowest first.
    pub levels: Vec<String>,
    pub prompts: Vec<PromptSetting>,
    pub principal: PrincipalSetting,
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
    /// Why the agent cannot run as the settings are: turned off, or not set up.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Whether NyPi's own loop takes an activation over when the agent fails.
    pub fallback_to_native: bool,
    /// The model of NyPi's own loop: `principal.model`, else the Work model; None when neither is set.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_model: Option<String>,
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

/// One model a part of Lucia runs on.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSetting {
    /// The settings key, as `chat.model`.
    pub key: String,
    pub title: String,
    pub about: String,
    /// The model chosen; None when none is.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What runs without one ("the Work model"); None when one is needed.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// Its thinking level's key and value, for the parts that have one.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_key: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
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
    pub name: String,
    pub title: String,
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
