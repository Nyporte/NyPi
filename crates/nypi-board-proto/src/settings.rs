//! The Settings page's wire types (decision D106): every model Lucia's parts run on, the models
//! there are to choose from, and every prompt with its built-in text. What is saved there
//! applies from the next turn, planning step, or task, without a restart.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub models: Vec<ModelSetting>,
    pub catalog: Vec<ModelChoice>,
    /// The thinking levels there are, lowest first.
    pub levels: Vec<String>,
    pub prompts: Vec<PromptSetting>,
}

/// One model a part of Lucia runs on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSetting {
    /// The settings key, as `chat.model`.
    pub key: String,
    pub title: String,
    pub about: String,
    /// The model chosen; None when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What runs without one ("the Work model"); None when one is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// Its thinking level's key and value, for the parts that have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
}

/// A model there is to choose.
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
