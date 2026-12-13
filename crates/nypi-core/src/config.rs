//! Filesystem layout and settings. Global state lives in `~/.nypi` (override with `NYPI_HOME`);
//! a trusted project's `.nypi/settings.json` may set the keys `PROJECT_SETTINGS` names, and no
//! others (`config/project.rs`). What NyPi is reached through and kept running as has its settings
//! in `config/surfaces.rs`; this file holds the rest, and how the files are read and written.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// NyPi's home and where each file is kept in it, defined below the runtime (decision D130) so
/// the mesh and the runtime name the same files.
pub use nypi_vault::home::{Paths, expand_home};

mod project;
mod read;
mod surfaces;
#[cfg(test)]
mod tests;

pub use project::{PROJECT_SETTINGS, REMOTE_TRUSTED_SETTINGS, USER_ONLY_SETTINGS, bounded_project};
pub(crate) use project::{RemoteTrusted, project_programs};
pub use read::{KeptSettings, SettingsError, SettingsFile};
pub use surfaces::*;

use project::{PROJECT_PROGRAMS, apply_project};
pub(crate) use read::settings_json;
use read::{read_settings_file, settings_of};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionSettings {
    pub enabled: bool,
    /// Compact when context tokens exceed `contextWindow - reserveTokens`.
    pub reserve_tokens: u64,
    /// Approximate recent tokens kept verbatim after compaction.
    pub keep_recent_tokens: u64,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        CompactionSettings { enabled: true, reserve_tokens: 16_384, keep_recent_tokens: 20_000 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The agent's name; differs per user.
    pub agent_name: String,
    /// The user's name or how the agent should address them, if known.
    pub user_name: Option<String>,
    /// Default model as `provider/id`.
    pub default_model: Option<String>,
    pub default_thinking: String,
    pub tools: Vec<String>,
    pub compaction: CompactionSettings,
    /// Retries of replies that failed with a transient provider error.
    pub retry: nypi_ai::retry::RetryPolicy,
    /// Models to cycle through, as Pi's `enabledModels`: `provider/id`, a bare id, or a glob,
    /// each with an optional `:level` (for example `gateway/gpt-*:high`). Empty: every model with a key.
    pub enabled_models: Vec<String>,
    /// How many steering messages one drain point takes (Pi's setting).
    pub steering_mode: nypi_agent::QueueMode,
    /// How many follow-up messages one drain point takes (Pi's setting).
    pub follow_up_mode: nypi_agent::QueueMode,
    /// Extra `KEY=value` files read into the private lookup after `~/.nypi/.env` (never into the
    /// environment, never over a variable already set), and again whenever one changes.
    pub env_files: Vec<String>,
    /// Extra skill directories.
    pub skill_paths: Vec<String>,
    /// Instructions appended to the situational prompt layer.
    pub append_system_prompt: Option<String>,
    /// MCP servers to start, keyed by name (Claude Desktop / Cursor format).
    pub mcp_servers: std::collections::BTreeMap<String, crate::mcp::McpServerConfig>,
    /// Ask once for the status line when a reply ends without one (principle B6). Off by
    /// default (decision D105): such a reply is taken as Done, with no extra turn and no
    /// warning; a stated Blocked, Failed, or Continuing is read as before.
    pub enforce_status_line: bool,
    /// How often a run that ends `Continuing` without a schedule to bring it back is told to go
    /// on, before it is reported as Blocked (decision D59). 0 accepts the word as given.
    pub max_continuations: u32,
    /// A run with no progress at all (no reply text, no tool call starting, ending, or writing
    /// output) for this many minutes is stopped and ends `Failed`, so a hung model stream, MCP
    /// call, or tool cannot hold its conversation forever (principle B6). 0 never stops one.
    pub stuck_minutes: f64,
    /// Run tool subprocesses in the operating system's sandbox when it has one (decision D62).
    pub sandbox: crate::sandbox::SandboxSettings,
    /// Set by `load`, never read from a file: the configuration found in the working directory
    /// that was left out because the user has not trusted the folder (decision D61).
    #[serde(skip)]
    pub untrusted_project: Vec<String>,
    /// Set by `load`, never read from a file: what a trusted folder's `.nypi/settings.json` says
    /// that it may not set (`PROJECT_SETTINGS`), and so was left out, as `approval.mode` or
    /// `mcpServers.github`.
    #[serde(skip)]
    pub ignored_project: Vec<String>,
    /// Set by `load`, never read from a file: the programs in a trusted folder's
    /// `.nypi/settings.json` (`mcpServers.docs`) that were left out because the user has not said
    /// yes to this folder with this version of the file (decision D133).
    #[serde(skip)]
    pub unpinned_project: Vec<String>,
    /// Which tool calls need the user's approval before they run.
    pub approval: crate::inspector::ApprovalSettings,
    /// Reports pushed to the user without being asked.
    pub notify: NotifySettings,
    /// External programs exposed as tools, keyed by tool name.
    pub command_tools: std::collections::BTreeMap<String, crate::tools::command::CommandToolConfig>,
    /// The chat module, which every conversation has in front (decisions D84, D152).
    pub chat: ChatSettings,
    /// The executive of the conversation (decision D84): its model and how many activations wait.
    pub principal: PrincipalSettings,
    pub tasks: TaskSettings,
    /// Interactive sessions use the full-screen UI.
    pub tui: bool,
    /// The periodic ledger check for stalled and interrupted tasks.
    pub watchdog: crate::watchdog::WatchdogSettings,
    /// Post-task reflection: when to look back on a task and what to learn from it.
    pub reflection: crate::reflection::ReflectionSettings,
    pub memory: MemorySettings,
    /// The user portrait: lasting traits learned from the user's words (decision D35).
    pub portrait: crate::portrait::PortraitSettings,
    /// The Global Duty Review (decision D145): the Principal looks over Lucia's duties every ten
    /// minutes while no task runs and every hour while tasks run. One switch, on unless turned off.
    pub global_review: crate::global_review::GlobalReviewSettings,
    /// The observer of working runs, which steers one that goes wrong (decision D78); off by default.
    pub thinking: crate::thinking::ThinkingSettings,
    /// The hub: whether the supervisor keeps it running, where it works, and how machines reach
    /// it directly (decisions D64, D80, D94, D100).
    pub hub: HubSettings,
    /// The relay this machine runs behind the entry, if any (decision D94).
    pub relay: RelaySettings,
    /// Where updates come from, and whether the supervisor checks for them or applies them
    /// (decision D98).
    pub update: UpdateSettings,
    /// The entry (`host:port`, `https://…`, or `http://host:port`; decisions D93, D97), empty for
    /// none; `NYPI_ENTRY` takes precedence, and `--entry` on `hub up` or `node up` saves one here.
    pub entry: String,
    /// The vault's upkeep, done before a Global Duty Review (decision D81).
    pub vault: VaultSettings,
    /// Inbound channels besides the interfaces (decision D81). `notify.channels` are the
    /// outbound ones.
    pub channels: ChannelSettings,
    /// The board as a service the supervisor keeps alive (decision D66, step 1).
    pub board: BoardSettings,
}

/// What the consolidator does with the vault before a Global Duty Review (decision D81).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultSettings {
    /// A task's workspace is moved to the archive this many days after the task settled.
    pub archive_after_days: u64,
}

impl Default for VaultSettings {
    fn default() -> Self {
        VaultSettings { archive_after_days: 7 }
    }
}

/// A settings file written before decision D145 names three engines where there is one switch
/// now, `globalReview.enabled`: `dmn.enabled`, `autopilot.enabled`, and `goals.reviewEveryHours`.
/// A file that sets the switch is taken at its word. One that does not is read for what it said
/// of the old engines: any of them on is on; none on and one switched off in so many words
/// (`"enabled": false`) is off, since the user had turned background work down and is not signed
/// up for it by an update; a file that says nothing is on, as a new home is. A `null` says
/// nothing. The old sections stay in the file and are not read again, `dmn.model` among them: it
/// named the model of a review run by hand where no Principal was, and a review is the
/// Principal's alone now (decision D149).
fn fold_review(file: &mut Value) {
    let Some(root) = file.as_object_mut() else { return };
    let old = |section: &str, key: &str| root.get(section).and_then(|section| section.get(key)).cloned();
    let (dmn, autopilot) = (old("dmn", "enabled"), old("autopilot", "enabled"));
    let timed = old("goals", "reviewEveryHours").and_then(|hours| hours.as_f64()).is_some_and(|hours| hours > 0.0);
    let said = |value: &Option<Value>, what: bool| value.as_ref().and_then(Value::as_bool) == Some(what);
    let any_on = said(&dmn, true) || said(&autopilot, true) || timed;
    let one_off = said(&dmn, false) || said(&autopilot, false);

    let review = root.entry("globalReview").or_insert(Value::Null);
    if review.is_null() {
        *review = Value::Object(Default::default());
    }
    let Some(review) = review.as_object_mut() else { return };
    if review.get("enabled").is_some_and(Value::is_null) {
        review.remove("enabled");
    }
    if !review.contains_key("enabled") && one_off && !any_on {
        review.insert("enabled".into(), Value::Bool(false));
    }
}

/// A settings file written before decision D100 says `"daemon": { "enabled", "cwd", "telegram" }`:
/// those are `hub.enabled`, `hub.cwd`, and `channels.telegram.enabled` now, taken where the same
/// file does not set the new key itself.
fn fold_daemon(file: &mut Value) {
    let Some(daemon) = file.as_object_mut().and_then(|root| root.remove("daemon")) else { return };
    let Some(daemon) = daemon.as_object() else { return };
    let mut put = |path: &[&str], value: &Value| {
        let mut at = &mut *file;
        for part in &path[..path.len() - 1] {
            if !at[*part].is_object() {
                at[*part] = Value::Object(Default::default());
            }
            at = &mut at[*part];
        }
        let last = path[path.len() - 1];
        if at.get(last).is_none() {
            at[last] = value.clone();
        }
    };
    for (old, new) in [
        ("enabled", &["hub", "enabled"][..]),
        ("cwd", &["hub", "cwd"]),
        ("telegram", &["channels", "telegram", "enabled"]),
    ] {
        if let Some(value) = daemon.get(old) {
            put(new, value);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemorySettings {
    /// Embedding sources in order of preference (decisions D33, D112): the Gemini API by default.
    /// A single object is accepted too; `[]` turns embeddings off, leaving keyword search.
    #[serde(deserialize_with = "one_or_many")]
    pub embeddings: Vec<EmbeddingSource>,
    /// How recall weighs relevance, importance, emotion, and activation (decision D31).
    pub weights: crate::memory::RetrievalWeights,
    /// When memories are attached to a message unasked (decision D32).
    pub valve: crate::valve::ValveSettings,
}

impl Default for MemorySettings {
    fn default() -> Self {
        MemorySettings {
            embeddings: vec![EmbeddingSource::default_gemini()],
            weights: Default::default(),
            valve: Default::default(),
        }
    }
}

/// The Gemini API (`provider: "gemini"`, a `model`, `dimensions`), or an OpenAI-compatible endpoint
/// (`baseUrl`, `model`). Either may name the variable holding its key (`apiKeyEnv`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EmbeddingSource {
    /// `gemini`; none for an OpenAI-compatible endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// For example `https://api.openai.com/v1`, or Ollama's `http://localhost:11434/v1`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// For Gemini, `gemini-embedding-2` when none is named.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// The vector's size, for Gemini (768 when none is named).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    /// Variable holding the key (read through the private lookup). For Gemini, when none is named,
    /// the Google key NyPi's models use (`GEMINI_API_KEY`, or `auth.json`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

impl EmbeddingSource {
    pub fn default_gemini() -> Self {
        EmbeddingSource {
            provider: Some("gemini".into()),
            model: nypi_ai::embeddings::DEFAULT_GEMINI_MODEL.into(),
            ..Default::default()
        }
    }

    /// What `nypi memory model` calls it.
    pub fn name(&self) -> String {
        match self.provider.as_deref() {
            Some(provider) => format!("{provider} {}", self.model),
            None => format!("{} at {}", self.model, self.base_url),
        }
    }
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<EmbeddingSource>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<EmbeddingSource>),
        One(EmbeddingSource),
        None(()),
    }
    Ok(match OneOrMany::deserialize(deserializer)? {
        OneOrMany::Many(sources) => sources,
        OneOrMany::One(source) => vec![source],
        OneOrMany::None(()) => Vec::new(),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatSettings {
    /// Model of the chat module as `provider/id`, for a fast one of its own. Unset: chat runs on
    /// the model the work runs on (decision D152).
    pub model: Option<String>,
    pub thinking: String,
    /// Chat messages kept; older ones are dropped at a user-turn boundary.
    pub history_messages: usize,
    /// Whether the Principal reviews a task's settlement against its brief before the user
    /// hears of it (decisions D78, D84): `auto` (scripted test models only with `always`),
    /// `always`, or `off`.
    pub review: ReviewMode,
    /// The model of chat's read-only lookups (decision D114); chat's own without one.
    pub lookup_model: Option<String>,
    /// Their thinking level; chat's without one.
    pub lookup_thinking: Option<String>,
}

/// The Principal (decision D84): the singleton executive behind the chat module, on the
/// strongest model, that advances the owner's goals and never speaks to them itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrincipalSettings {
    /// What its activations run on, as `tasks.defaultRunner` says it for tasks: an ACP agent by
    /// name (`agy` by default, which spends that agent's own plan), `native` for NyPi's own loop
    /// on `model`, or `auto` for what `tasks.defaultRunner` names (`runner_for`). A scripted test
    /// model never starts a real agent, whatever this says.
    pub runner: WorkerRunner,
    /// Ordered executors allowed for this plane. Absence loads the legacy single-runner settings.
    #[serde(default, deserialize_with = "read_runner_order")]
    pub runner_order: Option<Vec<WorkerRunner>>,
    /// Each harness has its own model namespace. Null explicitly chooses the harness default.
    pub runner_models: std::collections::BTreeMap<String, Option<String>>,
    /// Each harness's own thinking level on this plane (decision D219). Absent or null: `thinking`.
    pub runner_thinking: std::collections::BTreeMap<String, Option<String>>,
    /// Append native to the legacy single-runner policy when explicitly enabled.
    pub fallback_to_native: bool,
    /// How long the agent is left alone after it failed, so an outage does not slow every
    /// activation: doubled with each failure in a row, up to an hour; 0 tries it every time.
    pub fallback_cooldown_seconds: u64,
    /// The agent's own model, as it names it; what it chooses itself without one. Never `model`,
    /// which is NyPi's.
    pub acp_model: Option<String>,
    /// `provider/id` of NyPi's own loop, which is the fallback too; the worker's model without one.
    pub model: Option<String>,
    pub thinking: String,
    /// Activations that may wait; past this, the newest review (`P2`) is dropped.
    pub max_activations_queued: usize,
    /// Whether an owner's or an event's activation that ends having done nothing (no task
    /// touched, no store changed, nothing told the owner, no `conclude_activation`) is nudged
    /// once to dispose of it (decision D87): `auto` (scripted test models only with
    /// `always`), `always`, or `off`.
    pub enforce_disposition: ReviewMode,
}

impl Default for PrincipalSettings {
    fn default() -> Self {
        PrincipalSettings {
            runner: WorkerRunner::Acp("agy".into()),
            runner_order: None,
            runner_models: Default::default(),
            runner_thinking: Default::default(),
            fallback_to_native: false,
            fallback_cooldown_seconds: 300,
            acp_model: None,
            model: None,
            thinking: "high".into(),
            max_activations_queued: 32,
            enforce_disposition: ReviewMode::Auto,
        }
    }
}

impl PrincipalSettings {
    /// The ACP agent the Principal runs on, None for NyPi's own loop. `auto` is what tasks run on
    /// by default, and `agy` when that is left open too.
    pub fn runner_for(&self, tasks: &TaskSettings) -> Option<String> {
        match self.order(tasks).into_iter().next()? {
            WorkerRunner::Acp(name) => Some(name),
            _ => None,
        }
    }

    /// The fallback model in an older file belongs only to the agent that file named.
    pub fn model_for(&self, name: &str, tasks: &TaskSettings) -> Option<String> {
        self.runner_models
            .get(name)
            .cloned()
            .unwrap_or_else(|| (self.legacy_runner(tasks).name() == name).then(|| self.acp_model.clone()).flatten())
    }

    /// The level the user wrote for harness `name` on this plane, as written; None leaves it to
    /// `thinking`, the plane's own.
    pub fn thinking_for(&self, name: &str) -> Option<String> {
        let written = self.runner_thinking.get(name)?.as_deref()?.trim();
        (!written.is_empty()).then(|| written.to_string())
    }

    fn legacy_runner(&self, tasks: &TaskSettings) -> WorkerRunner {
        match &self.runner {
            // A Worker order belongs to that plane. Older automatic Principals inherited only
            // tasks.defaultRunner, including the harness namespace of their saved acpModel.
            WorkerRunner::Auto => tasks.legacy_executor(),
            runner => runner.clone(),
        }
    }

    /// Resolve a plane once at admission. Native participates only when the policy includes it.
    pub fn order(&self, tasks: &TaskSettings) -> Vec<WorkerRunner> {
        self.runner_order.clone().unwrap_or_else(|| legacy_order(self.legacy_runner(tasks), self.fallback_to_native))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewMode {
    #[default]
    Auto,
    Always,
    Off,
}

/// How many tasks run at once, and how often a settlement may be sent back (decision D78).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskSettings {
    /// Background tasks of one conversation working at the same time.
    pub max_concurrent: usize,
    /// How many times the principal may send a settled task back before reporting it as it is.
    pub max_review_rounds: u32,
    /// Whether a task with a workspace that ends Done or Blocked without a `report.md` citing
    /// its tool results is nudged once to write one (decision D87): `off` (the default since
    /// decision D105: the worker writes one when the work calls for it), `auto` (not for
    /// scripted test models), or `always`.
    pub require_report: ReviewMode,
    /// How long a `batch_unless_failed` task that settled Done waits for its siblings before
    /// it is reviewed anyway.
    pub batch_hold_seconds: u64,
    /// Where a task the Principal starts runs when its brief does not say (decision D109):
    /// `native`, or the name of an ACP agent (`agy`, `codex`, or one under `acpAgents`).
    pub default_runner: WorkerRunner,
    /// Allowed executors in admission order; an explicit task can only select a listed executor.
    #[serde(default, deserialize_with = "read_runner_order")]
    pub runner_order: Option<Vec<WorkerRunner>>,
    /// The Antigravity CLI, the ACP agent NyPi knows out of the box (decision D109).
    pub agy: AcpAgentSettings,
    /// Codex uses the app-server protocol on its device.
    pub codex: AcpAgentSettings,
    /// More agents that speak the Agent Client Protocol, by the name a brief's `runner` uses.
    pub acp_agents: std::collections::BTreeMap<String, AcpAgentSettings>,
    /// What NyPi's task-scoped Fabric MCP server offers an ACP agent (decision D110).
    pub fabric: FabricSettings,
}

/// `tasks.fabric`: the MCP server NyPi gives every ACP session (decision D110), through which an
/// agent on any device reaches the user's other devices, the vault (reading only), and brokered
/// `cred://` requests, each call judged by the hub. A safety setting: the user's own only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FabricSettings {
    pub enabled: bool,
    /// `nypi_devices`, and the file, shell, and device tools on any connected device.
    pub allow_devices: bool,
    /// `nypi_vault_search` and `nypi_vault_read`.
    pub allow_vault_read: bool,
    /// `nypi_http_request`, with `cred://` handles the hub fills in.
    pub allow_http_request: bool,
}

impl Default for FabricSettings {
    fn default() -> Self {
        FabricSettings { enabled: true, allow_devices: true, allow_vault_read: true, allow_http_request: true }
    }
}

impl Default for TaskSettings {
    fn default() -> Self {
        TaskSettings {
            max_concurrent: 32,
            max_review_rounds: 2,
            require_report: ReviewMode::Off,
            batch_hold_seconds: 900,
            default_runner: WorkerRunner::Acp("agy".into()),
            runner_order: None,
            agy: AcpAgentSettings::agy(),
            codex: AcpAgentSettings::codex(),
            acp_agents: Default::default(),
            fabric: FabricSettings::default(),
        }
    }
}

/// Reject ambiguous routes at the settings boundary, including directly edited files.
fn read_runner_order<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Vec<WorkerRunner>>, D::Error> {
    let order = Option::<Vec<WorkerRunner>>::deserialize(de)?;
    if let Some(items) = &order
        && (items.is_empty() || items.iter().enumerate().any(|(i, item)| item.is_auto() || items[..i].contains(item)))
    {
        return Err(serde::de::Error::custom("runnerOrder needs distinct, named executors"));
    }
    Ok(order)
}

/// An older single-runner configuration opts into native through its own explicit fallback switch.
fn legacy_order(runner: WorkerRunner, fallback: bool) -> Vec<WorkerRunner> {
    let mut order = vec![runner];
    if fallback && order[0] != WorkerRunner::Native {
        order.push(WorkerRunner::Native);
    }
    order
}

impl TaskSettings {
    /// First worker for an automatic brief, before availability checks.
    pub fn default_executor(&self) -> WorkerRunner {
        self.runner_order.as_ref().and_then(|order| order.first()).cloned().unwrap_or_else(|| self.legacy_executor())
    }

    /// Resolve the single-runner setting exactly as a home without an ordered Worker policy would.
    fn legacy_executor(&self) -> WorkerRunner {
        if self.default_runner.is_auto() { WorkerRunner::Acp("agy".into()) } else { self.default_runner.clone() }
    }

    /// A named brief starts at its place in the user's list. It cannot re-enable a removed executor.
    pub fn order(&self, wanted: &WorkerRunner) -> Result<Vec<WorkerRunner>, String> {
        if let Some(order) = &self.runner_order {
            let start = if wanted.is_auto() {
                0
            } else {
                order
                    .iter()
                    .position(|item| item == wanted)
                    .ok_or_else(|| format!("The {} executor is outside tasks.runnerOrder", wanted.name()))?
            };
            return Ok(order[start..].to_vec());
        }
        // A named request must not bypass the user's decision to keep the native API out.
        if wanted == &WorkerRunner::Native {
            let default = self.default_executor();
            if default != WorkerRunner::Native
                && !self.acp_agent(default.name()).is_some_and(|profile| profile.fallback_to_native)
            {
                return Err("Native execution is disabled; enable native in tasks.runnerOrder".into());
            }
        }
        let first = if wanted.is_auto() { self.default_executor() } else { wanted.clone() };
        let fallback = self.acp_agent(first.name()).is_some_and(|profile| profile.fallback_to_native);
        Ok(legacy_order(first, fallback))
    }

    /// A running task keeps its admitted order. Before starting a later candidate, intersect
    /// that admission with the user's current membership (including an older single-runner setup).
    pub(crate) fn allows_admitted(&self, wanted: &WorkerRunner, candidate: &WorkerRunner) -> bool {
        match &self.runner_order {
            Some(order) => order.contains(candidate),
            None => self.order(wanted).is_ok_and(|order| order.contains(candidate)),
        }
    }

    /// The ACP agent named `name`: `agy`, `codex`, or one the user set up under `acpAgents`.
    pub fn acp_agent(&self, name: &str) -> Option<&AcpAgentSettings> {
        match name {
            "agy" => Some(&self.agy),
            "codex" => self.acp_agents.get(name).or(Some(&self.codex)),
            other => self.acp_agents.get(other),
        }
    }

    /// The names a brief's `runner` may take besides `auto` and `native`.
    pub fn acp_agent_names(&self) -> Vec<String> {
        let mut names = vec!["agy".to_string(), "codex".to_string()];
        names.extend(self.acp_agents.keys().filter(|name| !matches!(name.as_str(), "agy" | "codex")).cloned());
        names
    }
}

/// What carries out a task (decision D109): NyPi's own worker, or a coding agent that speaks the
/// Agent Client Protocol (the Antigravity CLI by default), which spends that agent's own plan
/// rather than NyPi's API tokens. Written as a string: `auto`, `native`, or an agent's name.
///
/// A runtime on a scripted test model (`Api::Faux`) never starts a real agent: a task routed to
/// one there runs only on an ACP connection the test supplies (`RuntimeOptions::acp`), and
/// fails on that candidate without launching a program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkerRunner {
    /// The brief leaves it to `tasks.defaultRunner`.
    #[default]
    Auto,
    Native,
    /// An ACP agent, by name.
    Acp(String),
}

impl WorkerRunner {
    pub fn is_auto(&self) -> bool {
        *self == WorkerRunner::Auto
    }

    pub fn parse(text: &str) -> WorkerRunner {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => WorkerRunner::Auto,
            "native" | "nypi" => WorkerRunner::Native,
            name => WorkerRunner::Acp(name.to_string()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            WorkerRunner::Auto => "auto",
            WorkerRunner::Native => "native",
            WorkerRunner::Acp(name) => name,
        }
    }
}

impl Serialize for WorkerRunner {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for WorkerRunner {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(WorkerRunner::parse(&String::deserialize(deserializer)?))
    }
}

/// One coding agent spoken to over the Agent Client Protocol (decision D109). How it is started
/// is all here, so a new version of the agent, or another agent, needs a settings change rather
/// than code. Every field is a safety setting: read from the user's settings only, never a
/// project's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AcpAgentSettings {
    /// The protocol the executable speaks on stdio.
    pub protocol: HarnessProtocol,
    pub enabled: bool,
    /// The program: a name looked up on `PATH`, or a path.
    pub binary: String,
    /// What makes it speak ACP on stdin and stdout (`["acp", "--stdio"]` for agy).
    pub args: Vec<String>,
    /// Run it sandboxed: inside NyPi's own tool sandbox where the system has one, and with
    /// `sandboxFlag` where it does not (an agent's own sandbox cannot apply inside NyPi's). With
    /// NyPi's `sandbox` set `off`, neither (decision D159).
    pub sandbox: bool,
    pub sandbox_flag: Option<String>,
    /// Which of the agent's own profiles to use, given with `agentFlag`.
    pub agent: Option<String>,
    pub agent_flag: Option<String>,
    /// More flags. A flag that approves everything without asking (`--dangerously-skip-permissions`,
    /// `--yolo`) is taken out unless a task's agent may skip its questions (`skipPermissions`), and
    /// always from the Principal's (decision D159).
    pub extra_args: Vec<String>,
    /// A task's agent runs without asking permission for its own calls, as it would with NyPi's
    /// approvals off (`approval.mode` `off` has the same effect): `skipPermissionsFlag` is
    /// passed, and the flags above are kept. Never the Principal's (decision D137), and NyPi's
    /// sandbox, guard, and Fabric are unchanged (decision D159).
    pub skip_permissions: bool,
    pub skip_permissions_flag: Option<String>,
    /// Environment variables passed through even though they look like secrets. NyPi's own
    /// provider keys are never passed.
    pub pass_env: Vec<String>,
    /// When the agent cannot start or sign in, the task runs on NyPi's own worker instead, and
    /// the user is told.
    pub fallback_to_native: bool,
    pub startup_timeout_seconds: u64,
    /// How the agent reaches NyPi's Fabric MCP server (decision D110): `stdio`, which every ACP
    /// agent supports, or `http`, which agy does without a relay process.
    pub mcp_transport: nypi_node::proto::FabricTransport,
    /// The model a task's session is set to, by the agent's own id: a value of its `model` option
    /// (`gemini-4-neon`) or an id of its model list (`gemini-4-neon-xhigh`, which carries its
    /// level). What the agent chooses itself without one. The tasks' alone: the Principal's is
    /// `principal.acpModel`.
    pub model: Option<String>,
    /// The thinking level a task's session is set to (`low` to `max`), the nearest the agent offers;
    /// its own without one, and not changed when `model` names a level.
    pub thinking: Option<String>,
}

/// Custom agents speak ACP unless explicitly configured for the Codex protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessProtocol {
    #[default]
    Acp,
    Codex,
}

impl Default for AcpAgentSettings {
    fn default() -> Self {
        AcpAgentSettings {
            enabled: true,
            protocol: HarnessProtocol::Acp,
            binary: String::new(),
            args: Vec::new(),
            sandbox: true,
            sandbox_flag: None,
            agent: None,
            agent_flag: None,
            extra_args: Vec::new(),
            skip_permissions: false,
            skip_permissions_flag: None,
            pass_env: Vec::new(),
            fallback_to_native: false,
            startup_timeout_seconds: 30,
            mcp_transport: nypi_node::proto::FabricTransport::Stdio,
            model: None,
            thinking: None,
        }
    }
}

impl AcpAgentSettings {
    /// Codex exposes its local account and models through app-server over stdio.
    pub fn codex() -> Self {
        Self {
            binary: "codex".into(),
            args: vec!["app-server".into()],
            protocol: HarnessProtocol::Codex,
            mcp_transport: nypi_node::proto::FabricTransport::Http,
            ..Self::default()
        }
    }

    /// The Antigravity CLI as its version 1.5 is started (checked with `nypi acp check agy`).
    pub fn agy() -> AcpAgentSettings {
        AcpAgentSettings {
            binary: "agy".into(),
            args: vec!["acp".into(), "--stdio".into()],
            sandbox_flag: Some("--sandbox".into()),
            agent_flag: Some("--agent".into()),
            skip_permissions_flag: Some("--dangerously-skip-permissions".into()),
            // Streamable HTTP works on agy 1.5.13, with no relay process.
            mcp_transport: nypi_node::proto::FabricTransport::Http,
            ..AcpAgentSettings::default()
        }
    }
}

impl ReviewMode {
    /// Whether it applies to a run on `api`: a scripted test model only when asked by name.
    pub fn applies(self, api: nypi_ai::Api) -> bool {
        match self {
            ReviewMode::Off => false,
            ReviewMode::Always => true,
            ReviewMode::Auto => api != nypi_ai::Api::Faux,
        }
    }
}

impl Default for ChatSettings {
    fn default() -> Self {
        ChatSettings {
            model: None,
            thinking: "off".into(),
            history_messages: 80,
            review: ReviewMode::Auto,
            lookup_model: None,
            lookup_thinking: None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            agent_name: "Lucia".into(),
            user_name: None,
            default_model: None,
            default_thinking: "medium".into(),
            tools: crate::tools::DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect(),
            compaction: CompactionSettings::default(),
            retry: Default::default(),
            enabled_models: Vec::new(),
            steering_mode: Default::default(),
            follow_up_mode: Default::default(),
            env_files: vec!["~/.env".into()],
            skill_paths: Vec::new(),
            append_system_prompt: None,
            mcp_servers: Default::default(),
            enforce_status_line: false,
            max_continuations: 3,
            stuck_minutes: 30.0,
            sandbox: Default::default(),
            untrusted_project: Vec::new(),
            ignored_project: Vec::new(),
            unpinned_project: Vec::new(),
            approval: Default::default(),
            notify: NotifySettings::default(),
            command_tools: Default::default(),
            chat: ChatSettings::default(),
            principal: PrincipalSettings::default(),
            tasks: TaskSettings::default(),
            tui: false,
            watchdog: Default::default(),
            reflection: Default::default(),
            memory: Default::default(),
            portrait: Default::default(),
            global_review: Default::default(),
            thinking: Default::default(),
            hub: Default::default(),
            relay: Default::default(),
            update: Default::default(),
            entry: String::new(),
            vault: Default::default(),
            channels: Default::default(),
            board: Default::default(),
        }
    }
}

impl Settings {
    /// Global settings with what the project's `.nypi/settings.json` may set on top.
    ///
    /// The project's file is read only from a folder the user trusts (decision D61), and even
    /// then only for the keys `PROJECT_SETTINGS` names: it can add programs as tools and start
    /// MCP servers, ask more questions, and shape a run, never set what guards the user from the
    /// agent (decision D109) or what this machine runs. What it says beyond that is left out and
    /// named in `ignored_project`. From a folder not trusted it is left out whole, and
    /// `untrusted_project` says what was. The programs it names start only when the user said yes
    /// to exactly this folder and these bytes (decision D133); else they are left out, and
    /// `unpinned_project` names them.
    ///
    /// Only a file that is not there is the defaults (decision D156): one that cannot be read, is
    /// not JSON, or holds what is no setting is a `SettingsError`. What must go on regardless
    /// reads through `KeptSettings`.
    pub fn load(paths: &Paths, cwd: &Path) -> Result<Self, SettingsError> {
        let store = crate::trust::TrustStore::new(paths);
        let trust = store.resolve(cwd);
        let (defaults, mut merged) = global_values(read_settings_file(&paths.settings(), SettingsFile::Own)?);
        let (mut ignored, mut unpinned) = (Vec::new(), Vec::new());
        // In the user's home the project's file is the user's own (`~/.nypi/settings.json`),
        // already read as theirs.
        if trust.is_trusted()
            && let Some(file) = crate::trust::ProjectFile::read(cwd)
            && !same_file(&file.path, &paths.settings())
        {
            let mut value = file.parse()?;
            if !store.pinned(cwd, &file) {
                unpinned = project_programs(&value);
                if let Some(object) = value.as_object_mut() {
                    PROJECT_PROGRAMS.iter().for_each(|section| drop(object.remove(*section)));
                }
            }
            fold_daemon(&mut value);
            apply_project(&mut merged, bounded_project(value), &mut ignored);
        }
        let mut settings = settings_of(merged, &defaults)?;
        settings.bound_nonsense();
        settings.ignored_project = ignored;
        settings.unpinned_project = unpinned;
        if !trust.is_trusted() {
            settings.untrusted_project = store.found(cwd);
        }
        Ok(settings)
    }

    /// The user's own numbers are theirs; only what no run could mean (and arithmetic on it could
    /// not hold) is brought down to what is already as good as without a limit.
    fn bound_nonsense(&mut self) {
        const TOKENS: u64 = 100_000_000;
        const DAY_MS: u64 = 24 * 60 * 60 * 1000;
        let (compaction, retry) = (&mut self.compaction, &mut self.retry);
        compaction.reserve_tokens = compaction.reserve_tokens.min(TOKENS);
        compaction.keep_recent_tokens = compaction.keep_recent_tokens.min(TOKENS);
        retry.max_retries = retry.max_retries.min(1_000);
        retry.base_delay_ms = retry.base_delay_ms.min(DAY_MS);
        retry.max_agent_delay_ms = retry.max_agent_delay_ms.min(DAY_MS);
    }

    /// The entry this machine uses (decision D97): `NYPI_ENTRY` when set, else the settings', else
    /// the one built in, if any. None: the local network only. `--entry` on a command saves one.
    pub fn entry(&self) -> Option<String> {
        self.entry_with(std::env::var("NYPI_ENTRY").ok(), DEFAULT_ENTRY)
    }

    /// The entry, given what `NYPI_ENTRY` holds and what was built in.
    pub fn entry_with(&self, variable: Option<String>, built_in: Option<&str>) -> Option<String> {
        let given = |text: &str| Some(text.trim().to_string()).filter(|entry| !entry.is_empty());
        variable.as_deref().and_then(given).or_else(|| given(&self.entry)).or_else(|| built_in.and_then(given))
    }

    /// Name this home's env files for key lookups (`nypi_ai::auth::use_env_files`): its own
    /// `.env`, then `envFiles` in order. Each is read again when it changes (decision D126).
    pub fn use_env_files(&self, paths: &Paths) {
        let files = std::iter::once(paths.env_file()).chain(self.env_files.iter().map(|file| expand_home(file)));
        nypi_ai::auth::use_env_files(&paths.home, files);
    }

    /// Set one key, such as `["retry", "enabled"]`, in the global settings file and leave the
    /// rest of it as it is, as Pi's settings manager does for a toggle changed at runtime: the one
    /// way NyPi writes the user's settings (decision D156). A section on the way that is not an
    /// object becomes one. What waits on the settings in this process (the Principal's review
    /// clocks, decision D145) is told at once.
    pub fn save_global(paths: &Paths, key: &[&str], value: Value) -> anyhow::Result<()> {
        Self::write_global(paths, key, value, |_| Ok(None::<()>)).map(|_| ())
    }

    /// Save only when the condition accepts the effective global settings under the write lock.
    /// A refusal returns to the caller without rewriting the file or waking settings watchers.
    pub fn save_global_if<E>(
        paths: &Paths,
        key: &[&str],
        value: Value,
        refusal: impl FnOnce(&Settings) -> Option<E>,
    ) -> anyhow::Result<Option<E>> {
        Self::write_global(paths, key, value, |root| {
            let (defaults, merged) = global_values(Some(root.clone()));
            let mut settings = settings_of(merged, &defaults).map_err(std::io::Error::other)?;
            settings.bound_nonsense();
            Ok(refusal(&settings))
        })
    }

    /// Preserve unknown keys and evaluate any precondition against the same bytes that are edited.
    fn write_global<E>(
        paths: &Paths,
        key: &[&str],
        value: Value,
        refusal: impl FnOnce(&Value) -> std::io::Result<Option<E>>,
    ) -> anyhow::Result<Option<E>> {
        let file = paths.settings();
        let Some((last, parents)) = key.split_last() else { return Ok(None) };
        // Read and written under the file's lock, whole and through a draft of its own, so a
        // crash never leaves half a file and two changes made at once never lose one (D126).
        let refused = nypi_vault::atomic::update(&file, false, |before| {
            let mut root = match before {
                Some(bytes) => settings_json(&bytes, SettingsFile::Own).map_err(std::io::Error::other)?,
                None => Value::Object(Default::default()),
            };
            if !root.is_object() {
                return Err(std::io::Error::other("settings.json is not a JSON object"));
            }
            if let Some(reason) = refusal(&root)? {
                return Ok((None, Some(reason)));
            }
            let mut node = &mut root;
            for part in parents {
                if !node[*part].is_object() {
                    node[*part] = Value::Object(Default::default());
                }
                node = &mut node[*part];
            }
            node[*last] = value;
            let text = serde_json::to_string_pretty(&root).map_err(std::io::Error::other)?;
            Ok((Some(format!("{text}\n").into_bytes()), None))
        })?;
        if refused.is_none() {
            crate::shared::notify_settings_changed(&paths.home);
        }
        Ok(refused)
    }
}

/// Use the same defaults and legacy interpretation for a runtime and a conditional settings edit.
fn global_values(users: Option<Value>) -> (Value, Value) {
    let defaults = serde_json::to_value(Settings::default()).expect("the default settings are JSON");
    let mut merged = defaults.clone();
    if let Some(mut users) = users {
        fold_daemon(&mut users);
        fold_review(&mut users);
        merge(&mut merged, users);
    }
    (defaults, merged)
}

/// Whether `a` and `b` are one file, however each is spelled.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, overlay) => *base = overlay,
    }
}

/// Replace `${NAME}` with the value from the environment or env files. Unset names are errors,
/// so a missing token fails at startup instead of as a confusing 401 later.
pub fn expand_secrets(value: &str) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let name = &after[..end];
        out.push_str(&nypi_ai::auth::lookup_env(name).ok_or_else(|| anyhow::anyhow!("${{{name}}} is not set"))?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
