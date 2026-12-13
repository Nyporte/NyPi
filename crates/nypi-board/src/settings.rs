//! The Settings page's side of the board (decision D106): what every model setting and every
//! prompt say now, who runs the Principal (decision D137), the Global Duty Review's one switch
//! (decision D145), and the actions that change them. A choice is written into `settings.json`
//! and a prompt into `~/.nypi/prompt/<name>.md`; the hub's planes read both again at the start of
//! their next turn, activation, or task (`LiveSettings`, `PromptBook`), so nothing needs a
//! restart. The board writes these as the user: it is the user's interface, and nothing the agent
//! can call reaches either file (`Protected`).
//!
//! A model's card goes out as facts (decision D148): which slot it is, the slot whose model runs
//! without one, and what a choice first applies to. The page has the words for each; nothing
//! here writes a title or a description for it.

#[cfg(test)]
use chrono::DateTime;
use chrono::Utc;
use nypi_board_proto::{
    ActionResult, AppliesFrom, GlobalReviewSetting, ModelChoice, ModelSetting, ModelSlot, Outcome, PromptSetting,
    RunnerProblem, RunnerRole, RunnerSettings, SettingsView,
};
use nypi_core::config::{Paths, Settings, TaskSettings, WorkerRunner};
use nypi_core::live_settings::{self, MODEL_SLOTS, SlotId, value_at};
use nypi_core::prompt_book::{PROMPTS, PromptBook};

use super::failure::ReadError;

/// The settings as the file says now (decision D135): the defaults only when there is no file.
/// One that is there and cannot be read, or holds what is no setting, is an error, never the
/// defaults, which a page would take for the user's and Save over them. `SettingsError`'s words
/// name no path and no value of the file (decision D156).
pub fn load(paths: &Paths) -> Result<Settings, ReadError> {
    Settings::load(paths, &paths.home).map_err(|error| ReadError::Failed(error.to_string()))
}

/// A slot, on the wire.
fn slot(id: SlotId) -> ModelSlot {
    match id {
        SlotId::Chat => ModelSlot::Chat,
        SlotId::Lookup => ModelSlot::Lookup,
        SlotId::Principal => ModelSlot::Principal,
        SlotId::Work => ModelSlot::Work,
        SlotId::Reflection => ModelSlot::Reflection,
        SlotId::Portrait => ModelSlot::Portrait,
        SlotId::Observer => ModelSlot::Observer,
        SlotId::Guardian => ModelSlot::Guardian,
    }
}

/// What a model chosen for `id` now first runs, as the settings stand.
fn applies_from(id: SlotId, settings: &Settings) -> AppliesFrom {
    match id.applies_from() {
        live_settings::AppliesFrom::Turn => AppliesFrom::Turn,
        live_settings::AppliesFrom::Lookup => AppliesFrom::Lookup,
        // While a coding agent runs the Principal, this model only stands in when that fails.
        live_settings::AppliesFrom::Activation if matches!(principal_head(settings), Some(WorkerRunner::Acp(_))) => {
            AppliesFrom::Takeover
        }
        live_settings::AppliesFrom::Activation => AppliesFrom::Activation,
        live_settings::AppliesFrom::Task => AppliesFrom::Task,
        live_settings::AppliesFrom::Request => AppliesFrom::Request,
        live_settings::AppliesFrom::Pass => AppliesFrom::Pass,
    }
}

fn registry(paths: &Paths) -> nypi_ai::models::ModelRegistry {
    nypi_ai::models::ModelRegistry::load(&paths.models()).unwrap_or_else(|_| nypi_ai::models::ModelRegistry::builtin())
}

/// What the page shows. Whether a model is ready is whether NyPi has a key for it; the key
/// itself never leaves this function.
pub fn view(paths: &Paths) -> Result<SettingsView, ReadError> {
    let settings = load(paths)?;
    settings.use_env_files(paths);
    let value = serde_json::to_value(&settings).unwrap_or_default();
    let text = |key: &str| value_at(&value, key).as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let models = MODEL_SLOTS
        .iter()
        .map(|known| ModelSetting {
            slot: slot(known.id),
            key: known.key.into(),
            model: text(known.key),
            fallback: known.id.falls_back_to().map(slot),
            applies_from: applies_from(known.id, &settings),
            thinking_key: known.thinking.map(str::to_string),
            thinking: known.thinking.and_then(text),
        })
        .collect();
    let auth = nypi_ai::auth::AuthSnapshot::read(&paths.auth());
    let mut catalog: Vec<ModelChoice> = registry(paths)
        .all()
        .iter()
        .map(|model| ModelChoice {
            reference: model.reference(),
            name: model.name.clone(),
            provider: model.provider.clone(),
            ready: auth.model_key(model).is_some(),
            reasoning: model.reasoning,
            context_window: model.context_window,
        })
        .collect();
    catalog.sort_by(|a, b| (!a.ready, &a.provider, &a.name).cmp(&(!b.ready, &b.provider, &b.name)));
    let book = PromptBook::new(paths);
    let prompts = PROMPTS
        .iter()
        .map(|prompt| PromptSetting {
            name: prompt.name.into(),
            reads: prompt.reads.into(),
            text: book.text(prompt),
            builtin: prompt.builtin_text().into(),
            edited: book.own(prompt.name).is_some(),
            placeholders: prompt.placeholders.iter().map(|p| p.to_string()).collect(),
        })
        .collect();
    let levels = nypi_ai::ThinkingLevel::ALL.iter().map(|level| level.as_str().to_string()).collect();
    let mut checks = nypi_core::acp_worker::HarnessCheck::latest(paths)?;
    let harnesses = settings
        .tasks
        .acp_agent_names()
        .into_iter()
        .filter_map(|name| {
            use nypi_board_proto::{HarnessCheck, HarnessHealth, HarnessReadiness};
            let profile = settings.tasks.acp_agent(&name)?;
            let readiness = if !profile.enabled {
                HarnessReadiness::Disabled
            } else if nypi_core::acp_worker::resolve_binary(&profile.binary).is_some() {
                HarnessReadiness::Installed
            } else {
                HarnessReadiness::Missing
            };
            let check = checks.remove(&name).map(|check| HarnessCheck {
                at: check.at,
                passed: check.passed,
                unavailable: check.unavailable.map(crate::records::unavailable),
            });
            Some(HarnessHealth { name, binary: profile.binary.clone(), readiness, check })
        })
        .collect();
    Ok(SettingsView {
        harnesses,
        models,
        catalog,
        levels,
        prompts,
        principal: runners(&settings, RunnerRole::Principal),
        worker: runners(&settings, RunnerRole::Worker),
        global_review: global_review(&settings),
    })
}

/// Operational settings and today's metered API calls, using the same ledger as Economics.
pub fn overview(
    reads: &nypi_core::read_model::ReadCache,
    paths: &Paths,
    settings: &Settings,
) -> Result<nypi_board_proto::Overview, ReadError> {
    use nypi_core::live_settings::{LiveSettings, Resolution};
    let now = Utc::now();
    let usage = nypi_core::read_model::economics::spends(
        reads,
        paths,
        super::planes::midnight(now).timestamp_millis(),
        now.timestamp_millis() + 1,
    )?;
    let native: Vec<_> = usage.iter().filter(|call| !call.external).collect();
    use nypi_core::read_model::{Plane, economics::SpendSource};
    let api_planes_today = Plane::ALL
        .into_iter()
        .filter(|plane| native.iter().any(|s| s.source == SpendSource::Plane(*plane)))
        .map(|plane| match plane {
            Plane::Chat => nypi_board_proto::Plane::Chat,
            Plane::Principal => nypi_board_proto::Plane::Principal,
            Plane::Worker => nypi_board_proto::Plane::Worker,
        })
        .collect();
    let live = LiveSettings::new(paths, &paths.home, settings);
    let chat_model = match live.resolve(SlotId::Chat, &registry(paths)) {
        Resolution::Model { model, .. } => Some(model.reference()),
        Resolution::Unknown { reference, .. } => Some(reference),
        Resolution::Unnamed => None,
    };
    let (wechat_bound, wechat_last_inbound, wechat_push) = nypi_hub::channels::wechat::status(paths, settings, now)?;
    Ok(nypi_board_proto::Overview {
        chat_model,
        principal_order: runner_order(settings, RunnerRole::Principal),
        worker_order: runner_order(settings, RunnerRole::Worker),
        api_planes_today,
        api_cost_today: native.iter().map(|s| s.usage.cost).sum(),
        wechat_bound,
        wechat_last_inbound,
        wechat_push,
    })
}

/// The switch and the two clocks are available even while the separate review history cannot be read.
fn global_review(settings: &Settings) -> GlobalReviewSetting {
    use nypi_core::global_review::{PERIODIC, QUIET};
    GlobalReviewSetting {
        enabled: settings.global_review.enabled,
        quiet_minutes: (QUIET.as_secs() / 60) as u32,
        periodic_minutes: (PERIODIC.as_secs() / 60) as u32,
    }
}

/// Why the settings do not let the coding agent `name` run; None when they do.
fn agent_problem(tasks: &TaskSettings, name: &str) -> Option<RunnerProblem> {
    match tasks.acp_agent(name) {
        None => Some(RunnerProblem::NotSetUp),
        Some(profile) if !profile.enabled => Some(RunnerProblem::Off),
        Some(_) => None,
    }
}

/// Both settings and the fleet describe the routes the hub actually uses, including legacy settings.
fn runner_order(settings: &Settings, role: RunnerRole) -> Vec<String> {
    let tasks = &settings.tasks;
    let order = match role {
        RunnerRole::Principal => settings.principal.order(tasks),
        RunnerRole::Worker => tasks.order(&WorkerRunner::Auto).expect("auto selects the whole order"),
    };
    order.into_iter().map(|r| r.name().to_owned()).collect()
}

/// Models and levels of omitted executors stay visible so adding one back restores its choice.
fn runners(settings: &Settings, role: RunnerRole) -> RunnerSettings {
    let tasks = &settings.tasks;
    let names: Vec<String> = tasks
        .acp_agent_names()
        .into_iter()
        .filter(|name| WorkerRunner::parse(name) == WorkerRunner::Acp(name.clone()))
        .collect();
    let models = names
        .iter()
        .map(|name| {
            let model = match role {
                RunnerRole::Principal => settings.principal.model_for(name, tasks),
                RunnerRole::Worker => tasks.acp_agent(name).and_then(|profile| profile.model.clone()),
            };
            (name.clone(), model)
        })
        .collect();
    let thinking = names
        .iter()
        .map(|name| {
            let level = match role {
                RunnerRole::Principal => settings.principal.thinking_for(name),
                RunnerRole::Worker => tasks
                    .acp_agent(name)
                    .and_then(|profile| profile.thinking.as_deref().map(str::trim).map(str::to_string))
                    .filter(|level| !level.is_empty()),
            };
            (name.clone(), level)
        })
        .collect();
    RunnerSettings { order: runner_order(settings, role), models, thinking }
}

/// The executor an activation tries first (decisions D200, D205): the head of the Principal's
/// effective order, `runnerOrder` when the file has one, else the legacy single runner (an `auto`
/// Principal resolved against `tasks.defaultRunner`, never against the Worker's `runnerOrder`)
/// with native after it only when `fallbackToNative` says so. The one reading of it that the
/// Principal's card (`principal_model`), its slot's `applies_from`, and the fleet Overview's
/// `principal_order` (`runner_order`) share, so the three never disagree on what runs first.
fn principal_head(settings: &Settings) -> Option<WorkerRunner> {
    settings.principal.order(&settings.tasks).into_iter().next()
}

/// Preferred executor on the board before the first live step reports the actual one: a harness
/// by name, with its own model for this plane when one is set (`runnerModels`, an explicit null
/// choosing the harness's default; else a legacy `acpModel` of the harness that file named), or
/// NyPi's own model when native runs first (`principal.model`, else `defaultModel`). A model that
/// is only blanks names none, and one written with blanks around it is shown without them.
pub fn principal_model(settings: &Settings) -> String {
    let named = |model: Option<&str>| model.map(str::trim).filter(|model| !model.is_empty()).map(str::to_string);
    match principal_head(settings) {
        Some(WorkerRunner::Acp(name)) => match named(settings.principal.model_for(&name, &settings.tasks).as_deref()) {
            Some(model) => format!("{name}/{model}"),
            None => name,
        },
        Some(WorkerRunner::Native) => named(settings.principal.model.as_deref())
            .or_else(|| named(settings.default_model.as_deref()))
            .unwrap_or_default(),
        // A loaded order is never empty and never `auto` (`read_runner_order`).
        Some(WorkerRunner::Auto) | None => String::new(),
    }
}

/// Write one key, through the one writer of the settings (decision D156), and answer `saved`. Only
/// into a file that reads as settings (decision D135): `save_global` itself refuses what is not
/// JSON, and would put an object in the place of a section that is not one. What waits on the
/// settings in this process (the Principal's review clocks) follows at once.
fn save(paths: &Paths, key: &str, value: serde_json::Value, saved: Outcome) -> ActionResult {
    if let Err(error) = load(paths) {
        return ActionResult::refused(Outcome::SettingsUnreadable).because(error.to_string());
    }
    let parts: Vec<&str> = key.split('.').collect();
    match Settings::save_global(paths, &parts, value) {
        Ok(()) => ActionResult::done(saved),
        Err(error) => ActionResult::refused(Outcome::NotSaved).because(format!("{error:#}")),
    }
}

/// Choose a model, or go back to what runs without one. When it applies is the card's
/// `applies_from`, which the page words.
pub fn set_model(paths: &Paths, key: &str, model: Option<&str>) -> ActionResult {
    let Some(found) = nypi_core::live_settings::slot(key) else {
        return ActionResult::refused(Outcome::NotAModelSetting);
    };
    let model = model.map(str::trim).filter(|model| !model.is_empty());
    match model {
        None if found.fallback.is_none() => ActionResult::refused(Outcome::NeedsModel { slot: slot(found.id) }),
        None => save(paths, key, serde_json::Value::Null, Outcome::ModelSaved { slot: slot(found.id), model: None }),
        Some(reference) => match registry(paths).find(reference) {
            None => ActionResult::refused(Outcome::UnknownModel { model: reference.into() }),
            Some(known) => {
                let reference = known.reference();
                let saved = Outcome::ModelSaved { slot: slot(found.id), model: Some(reference.clone()) };
                save(paths, key, serde_json::json!(reference), saved)
            }
        },
    }
}

pub fn set_thinking(paths: &Paths, key: &str, level: &str) -> ActionResult {
    let Some(found) = MODEL_SLOTS.iter().find(|slot| slot.thinking == Some(key)) else {
        return ActionResult::refused(Outcome::NotAThinkingSetting);
    };
    let Some(level) = nypi_ai::ThinkingLevel::parse(level.trim()) else {
        return ActionResult::refused(Outcome::UnknownThinking { level: level.into() });
    };
    let saved = Outcome::ThinkingSaved { slot: slot(found.id), level: level.as_str().into() };
    save(paths, key, serde_json::json!(level.as_str()), saved)
}

/// Replace the order only if it is the route the user edited on this board.
pub fn set_runner_order(paths: &Paths, role: RunnerRole, expected: &[String], order: &[String]) -> ActionResult {
    let section = match role {
        RunnerRole::Principal => "principal",
        RunnerRole::Worker => "tasks",
    };
    // Both the comparison and eligibility check see the version that the settings writer edits.
    let result = Settings::save_global_if(paths, &[section, "runnerOrder"], serde_json::json!(order), |settings| {
        let current = runners(settings, role);
        if current.order != expected {
            return Some(Outcome::RunnerOrderChanged);
        }
        if order.is_empty() || order.iter().enumerate().any(|(i, name)| order[..i].contains(name)) {
            return Some(Outcome::InvalidRunnerOrder);
        }
        // A disconnected or deconfigured member may stay in place while another row is edited.
        for name in order {
            if current.order.contains(name) || name == "native" {
                continue;
            }
            if WorkerRunner::parse(name) != WorkerRunner::Acp(name.clone()) || settings.tasks.acp_agent(name).is_none()
            {
                return Some(Outcome::UnknownRunner { runner: name.clone() });
            }
            if let Some(problem) = agent_problem(&settings.tasks, name) {
                return Some(Outcome::RunnerUnavailable { problem, agent: name.clone() });
            }
        }
        None
    });
    match result {
        Ok(None) => ActionResult::done(Outcome::ExecutorSaved),
        Ok(Some(reason)) => ActionResult::refused(reason),
        Err(error) => ActionResult::refused(Outcome::NotSaved).because(format!("{error:#}")),
    }
}

/// What a harness's model or level is on one plane: `model` or `thinking`, under the Principal's
/// per-harness maps or the Worker's agent profile. The harness name is one key even when it
/// contains a dot. None when `runner` names no coding agent; read from the file as it is now.
fn runner_key(paths: &Paths, role: RunnerRole, runner: &str, field: &str) -> Result<Vec<String>, ActionResult> {
    let settings = match load(paths) {
        Ok(settings) => settings,
        Err(error) => return Err(ActionResult::refused(Outcome::SettingsUnreadable).because(error.to_string())),
    };
    if WorkerRunner::parse(runner) != WorkerRunner::Acp(runner.into()) || settings.tasks.acp_agent(runner).is_none() {
        return Err(ActionResult::refused(Outcome::UnknownRunner { runner: runner.into() }));
    }
    let key: Vec<&str> = match (role, field) {
        (RunnerRole::Principal, "model") => vec!["principal", "runnerModels", runner],
        (RunnerRole::Principal, _) => vec!["principal", "runnerThinking", runner],
        (RunnerRole::Worker, _)
            if runner == "agy" || (runner == "codex" && !settings.tasks.acp_agents.contains_key(runner)) =>
        {
            vec!["tasks", runner, field]
        }
        (RunnerRole::Worker, _) => vec!["tasks", "acpAgents", runner, field],
    };
    Ok(key.into_iter().map(str::to_string).collect())
}

fn save_runner(paths: &Paths, key: &[String], value: serde_json::Value) -> ActionResult {
    let key: Vec<&str> = key.iter().map(String::as_str).collect();
    match Settings::save_global(paths, &key, value) {
        Ok(()) => ActionResult::done(Outcome::ExecutorSaved),
        Err(error) => ActionResult::refused(Outcome::NotSaved).because(error.to_string()),
    }
}

/// Model ids are opaque harness data.
pub fn set_runner_model(paths: &Paths, role: RunnerRole, runner: &str, model: Option<String>) -> ActionResult {
    let key = match runner_key(paths, role, runner, "model") {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    let model = model.as_deref().map(str::trim).filter(|model| !model.is_empty());
    if model.is_some_and(|id| id.len() > 512 || id.chars().any(char::is_control)) {
        return ActionResult::refused(Outcome::NotSaved).because("invalid harness model id");
    }
    save_runner(paths, &key, serde_json::json!(model))
}

/// A harness's level on one plane (decision D219): one NyPi knows, which the session sets to the
/// nearest the harness offers; None clears it (the Principal's own level, or the harness's
/// default for tasks). Native's level is the plane's slot's, set by `set_thinking`.
pub fn set_runner_thinking(paths: &Paths, role: RunnerRole, runner: &str, level: Option<String>) -> ActionResult {
    let key = match runner_key(paths, role, runner, "thinking") {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    let level = match level.as_deref().map(str::trim).filter(|level| !level.is_empty()) {
        None => None,
        Some(written) => match nypi_ai::ThinkingLevel::parse(&written.to_ascii_lowercase()) {
            Some(level) => Some(level.as_str()),
            None => return ActionResult::refused(Outcome::UnknownThinking { level: written.into() }),
        },
    };
    save_runner(paths, &key, serde_json::json!(level))
}
/// Turn the Global Duty Review on or off (`globalReview.enabled`, decision D145), the one thing
/// there is to set of it. What the user says here is explicit, so it stands over whatever an
/// older file still says under `dmn`, `autopilot`, or `goals.reviewEveryHours`, which are left as
/// they are. The Principal follows it at once: turned on, its clocks run from that moment.
pub fn set_global_review(paths: &Paths, enabled: bool) -> ActionResult {
    save(paths, "globalReview.enabled", serde_json::json!(enabled), Outcome::ReviewSaved { enabled })
}

pub fn save_prompt(paths: &Paths, name: &str, text: &str) -> ActionResult {
    match PromptBook::new(paths).save(name, text) {
        Ok(()) => ActionResult::done(Outcome::PromptSaved),
        Err(error) => ActionResult::refused(Outcome::PromptRefused).because(error),
    }
}

pub fn reset_prompt(paths: &Paths, name: &str) -> ActionResult {
    match PromptBook::new(paths).reset(name) {
        Ok(()) => ActionResult::done(Outcome::PromptReset),
        Err(error) => ActionResult::refused(Outcome::PromptRefused).because(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        std::fs::write(paths.settings(), r#"{ "envFiles": [], "entry": "nypi.example.com:443" }"#).unwrap();
        (dir, paths)
    }

    #[test]
    fn the_view_lists_every_slot_and_prompt() {
        let (_dir, paths) = home();
        let view = view(&paths).unwrap();
        assert_eq!(view.models.len(), MODEL_SLOTS.len());
        assert_eq!(view.prompts.len(), PROMPTS.len());
        assert!(view.prompts.iter().all(|prompt| !prompt.edited && prompt.text == prompt.builtin));
        assert!(!view.catalog.is_empty());
        assert!(view.levels.contains(&"high".to_string()));
        let chat = view.models.iter().find(|slot| slot.key == "chat.model").unwrap();
        assert_eq!((chat.model.as_deref(), chat.thinking.as_deref()), (None, Some("off")));
        // Each card's facts, which the page has the words for (decision D148): which part it is,
        // whose model runs when it has none of its own, and what a model chosen now first runs.
        // Only the work needs a model of its own: chat runs on it until one is chosen for chat
        // (decision D152). A new home's Principal runs on a coding agent, so its model only stands
        // in.
        let facts: Vec<_> = view.models.iter().map(|slot| (slot.slot, slot.fallback, slot.applies_from)).collect();
        assert_eq!(
            facts,
            [
                (ModelSlot::Chat, Some(ModelSlot::Work), AppliesFrom::Turn),
                (ModelSlot::Lookup, Some(ModelSlot::Chat), AppliesFrom::Lookup),
                (ModelSlot::Principal, Some(ModelSlot::Work), AppliesFrom::Takeover),
                (ModelSlot::Work, None, AppliesFrom::Task),
                (ModelSlot::Reflection, Some(ModelSlot::Work), AppliesFrom::Task),
                (ModelSlot::Portrait, Some(ModelSlot::Work), AppliesFrom::Pass),
                (ModelSlot::Observer, Some(ModelSlot::Work), AppliesFrom::Pass),
                (ModelSlot::Guardian, Some(ModelSlot::Principal), AppliesFrom::Request),
            ]
        );
        // The same parts as the settings keep them, and a fallback only where core names one.
        for (card, known) in view.models.iter().zip(MODEL_SLOTS) {
            assert_eq!((card.key.as_str(), card.fallback.is_some()), (known.key, known.fallback.is_some()));
        }
        // No words for the page to show come with a card or a prompt: only what they are.
        let wire = serde_json::to_value(&view).unwrap();
        for field in ["title", "about"] {
            assert!(wire["models"][0].get(field).is_none() && wire["prompts"][0].get(field).is_none(), "{field}");
        }
    }

    #[test]
    fn a_model_is_saved_only_when_known_and_other_settings_stay() {
        let (_dir, paths) = home();
        let known = registry(&paths).all()[0].reference();
        assert!(set_model(&paths, "principal.model", Some(&known)).ok);
        assert!(!set_model(&paths, "principal.model", Some("nobody/nothing")).ok);
        assert!(!set_model(&paths, "settings.entry", Some(&known)).ok, "only model keys");
        assert!(!set_model(&paths, "defaultModel", None).ok, "work needs a model");
        // Chat's model is a choice like the Principal's (decision D152): set, and taken back, which
        // leaves chat on the work's model.
        assert!(set_model(&paths, "chat.model", Some(&known)).ok);
        let back = set_model(&paths, "chat.model", None);
        assert_eq!(back, ActionResult::done(Outcome::ModelSaved { slot: ModelSlot::Chat, model: None }));
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(paths.settings()).unwrap()).unwrap();
        assert_eq!(file["principal"]["model"], serde_json::json!(known));
        assert_eq!(file["entry"], "nypi.example.com:443", "the rest of the file is kept");
        assert!(set_model(&paths, "principal.model", None).ok);
        let view = view(&paths).unwrap();
        assert_eq!(view.models.iter().find(|slot| slot.key == "principal.model").unwrap().model, None);

        assert!(set_thinking(&paths, "principal.thinking", "low").ok);
        assert!(!set_thinking(&paths, "principal.model", "low").ok);
        assert!(!set_thinking(&paths, "chat.thinking", "loud").ok);
        assert_eq!(Settings::load(&paths, &paths.home).unwrap().principal.thinking, "low");
    }

    /// Each plane keeps its own policy and each harness its own opaque model namespace.
    /// A node's legacy profile flags cannot override the active hub's routing policy.
    #[test]
    fn fleet_and_settings_show_the_same_role_orders_with_conflicting_legacy_flags() {
        let (_dir, paths) = home();
        let reads = nypi_core::read_model::ReadCache::new();
        let principal = ["agy", "codex", "native"];
        for (worker, old) in [(vec!["codex", "agy"], true), (vec!["agy", "native", "codex"], false)] {
            let file = serde_json::json!({
                "principal": { "runnerOrder": principal },
                "tasks": { "runnerOrder": worker, "agy": { "fallbackToNative": old }, "codex": { "fallbackToNative": old } }
            });
            std::fs::write(paths.settings(), serde_json::to_vec(&file).unwrap()).unwrap();
            let setting = load(&paths).unwrap();
            let fleet = overview(&reads, &paths, &setting).unwrap();
            assert_eq!(fleet.principal_order, principal);
            assert_eq!(fleet.worker_order, worker);
            assert_eq!(fleet.principal_order, runners(&setting, RunnerRole::Principal).order);
            assert_eq!(fleet.worker_order, runners(&setting, RunnerRole::Worker).order);
        }
    }

    /// Decisions D200, D205, D219: the Principal's card, its model slot's `applies_from`, and the
    /// fleet Overview read one effective order, whatever older keys the file still holds beside
    /// `runnerOrder`, `runnerModels`, and `runnerThinking`; models are shown trimmed, and a blank
    /// one names none.
    #[test]
    fn the_principal_card_slot_and_overview_agree_on_the_order_head() {
        let (_dir, paths) = home();
        let reads = nypi_core::read_model::ReadCache::new();
        let cases = [
            // `runnerOrder` overrides the legacy runner, its acpModel, and its fallback switch.
            (
                serde_json::json!({ "principal": { "runner": "agy", "acpModel": "legacy-m", "fallbackToNative": false,
                    "runnerOrder": ["codex", "native"], "runnerThinking": { "codex": "high" } } }),
                "codex",
                vec!["codex", "native"],
            ),
            // An explicit null keeps the harness's own default over a legacy acpModel.
            (
                serde_json::json!({ "principal": { "runner": "agy", "acpModel": "legacy-m",
                    "runnerOrder": ["agy"], "runnerModels": { "agy": null } } }),
                "agy",
                vec!["agy"],
            ),
            // A legacy acpModel still names the model of the harness its file named.
            (
                serde_json::json!({ "principal": { "runner": "agy", "acpModel": " legacy-m " } }),
                "agy/legacy-m",
                vec!["agy"],
            ),
            // A harness model written with blanks is shown without them.
            (
                serde_json::json!({ "principal": { "runnerOrder": ["codex"], "runnerModels": { "codex": "  m1 " } } }),
                "codex/m1",
                vec!["codex"],
            ),
            // Native first: the Principal's own model, blanks naming none, then the default model.
            (
                serde_json::json!({ "defaultModel": " faux/work ", "principal": { "model": "   ",
                    "runnerOrder": ["native", "agy"], "runnerModels": { "agy": "a1" } } }),
                "faux/work",
                vec!["native", "agy"],
            ),
            (
                serde_json::json!({ "defaultModel": "faux/work", "principal": { "model": " faux/lead ",
                    "runnerOrder": ["native"] } }),
                "faux/lead",
                vec!["native"],
            ),
            (
                serde_json::json!({ "defaultModel": "  ", "principal": { "runnerOrder": ["native"] } }),
                "",
                vec!["native"],
            ),
            // An automatic legacy Principal takes `tasks.defaultRunner` and its acpModel; the
            // Worker's `runnerOrder` and its fallback do not move it (decision D205).
            (
                serde_json::json!({ "principal": { "runner": "auto", "acpModel": "cx-m" },
                    "tasks": { "defaultRunner": "codex", "runnerOrder": ["agy", "native"] } }),
                "codex/cx-m",
                vec!["codex"],
            ),
            // The legacy fallback puts native after the legacy runner only.
            (
                serde_json::json!({ "principal": { "runner": "agy", "fallbackToNative": true } }),
                "agy",
                vec!["agy", "native"],
            ),
        ];
        for (file, model, order) in cases {
            let mut file = file;
            file["envFiles"] = serde_json::json!([]);
            std::fs::write(paths.settings(), serde_json::to_vec(&file).unwrap()).unwrap();
            let settings = load(&paths).unwrap();
            let fleet = overview(&reads, &paths, &settings).unwrap();
            assert_eq!(fleet.principal_order, order, "{file}");
            assert_eq!(principal_model(&settings), model, "{file}");
            let head = &fleet.principal_order[0];
            let expected = if head == "native" { AppliesFrom::Activation } else { AppliesFrom::Takeover };
            assert_eq!(applies_from(SlotId::Principal, &settings), expected, "{file}");
            if head != "native" {
                assert!(principal_model(&settings).split('/').next() == Some(head.as_str()), "{file}");
            }
            assert_eq!(fleet.principal_order, runners(&settings, RunnerRole::Principal).order, "{file}");
        }
    }

    #[test]
    fn runner_orders_round_trip_without_overwriting_other_choices() {
        use RunnerRole::{Principal, Worker};
        let (_dir, paths) = home();
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let order = names(&["codex", "agy"]);
        let legacy = Settings::load(&paths, &paths.home).unwrap();
        let live = nypi_core::live_settings::LiveSettings::new(&paths, &paths.home, &legacy);
        assert!(set_runner_order(&paths, Principal, &runners(&legacy, Principal).order, &order).ok);
        assert!(set_runner_model(&paths, Principal, "codex", Some("model-p".into())).ok);
        assert!(set_runner_model(&paths, Worker, "codex", Some("model-w".into())).ok);
        assert_eq!(live.settings().principal.runner_for(&live.settings().tasks).as_deref(), Some("codex"));
        assert_eq!(principal_model(&live.settings()), "codex/model-p");
        let shown = view(&paths).unwrap();
        assert_eq!(shown.principal.order, order);
        assert_eq!(shown.worker.order, ["agy"]);
        assert_eq!(shown.worker.models["codex"].as_deref(), Some("model-w"));
        for invalid in [&[][..], &["codex", "codex"], &["auto"], &["unknown"], &["AGY"], &["nypi"]] {
            assert!(!set_runner_order(&paths, Principal, &order, &names(invalid)).ok);
        }
        assert!(set_runner_model(&paths, Principal, "codex", None).ok);
        assert_eq!(principal_model(&live.settings()), "codex");
        assert_eq!(live.settings().entry, "nypi.example.com:443");
    }

    /// Decision D219: each harness keeps its own level on each plane, written where its sessions
    /// read it; a level NyPi does not know and an executor that is no coding agent are refused,
    /// and clearing one leaves the plane's or the harness's default.
    #[test]
    fn a_harness_level_is_saved_per_plane_and_cleared_to_its_default() {
        use RunnerRole::{Principal, Worker};
        let (_dir, paths) = home();
        Settings::save_global(&paths, &["tasks", "acpAgents", "my.coder"], serde_json::json!({ "binary": "coder" }))
            .unwrap();
        assert!(set_runner_thinking(&paths, Principal, "codex", Some(" XHigh ".into())).ok);
        assert!(set_runner_thinking(&paths, Worker, "agy", Some("low".into())).ok);
        assert!(set_runner_thinking(&paths, Worker, "my.coder", Some("max".into())).ok);
        assert!(set_runner_model(&paths, Worker, "agy", Some("model-w".into())).ok);
        let settings = load(&paths).unwrap();
        assert_eq!(settings.principal.thinking_for("codex").as_deref(), Some("xhigh"));
        assert_eq!(settings.principal.thinking, "high", "the plane's own level stays");
        assert_eq!(settings.tasks.agy.thinking.as_deref(), Some("low"));
        assert_eq!(settings.tasks.agy.model.as_deref(), Some("model-w"), "the model beside it stays");
        assert_eq!(settings.tasks.acp_agents["my.coder"].thinking.as_deref(), Some("max"));
        let shown = view(&paths).unwrap();
        assert_eq!(shown.principal.thinking["codex"].as_deref(), Some("xhigh"));
        assert_eq!(shown.principal.thinking["agy"], None, "the Principal's own level");
        assert_eq!(shown.worker.thinking["agy"].as_deref(), Some("low"));
        assert_eq!(shown.worker.thinking["codex"], None, "the harness's default");

        let refused = set_runner_thinking(&paths, Worker, "agy", Some("loud".into()));
        assert!(matches!(refused.outcome, Outcome::UnknownThinking { ref level } if level == "loud"));
        for runner in ["native", "auto", "nobody"] {
            let refused = set_runner_thinking(&paths, Principal, runner, Some("low".into()));
            assert!(matches!(refused.outcome, Outcome::UnknownRunner { .. }), "{runner}");
        }
        assert!(set_runner_thinking(&paths, Principal, "codex", None).ok);
        assert!(set_runner_thinking(&paths, Worker, "agy", Some(" ".into())).ok);
        let shown = view(&paths).unwrap();
        assert_eq!(
            (shown.principal.thinking["codex"].as_deref(), shown.worker.thinking["agy"].as_deref()),
            (None, None)
        );
        assert_eq!(load(&paths).unwrap().entry, "nypi.example.com:443");
    }

    /// Two clients editing the same effective route cannot overwrite the first accepted edit.
    #[test]
    fn competing_runner_order_edits_accept_only_one_snapshot() {
        let (_dir, paths) = home();
        for role in [RunnerRole::Principal, RunnerRole::Worker] {
            let before = runners(&load(&paths).unwrap(), role).order;
            let barrier = std::sync::Barrier::new(2);
            let submit = |next: &[String]| {
                barrier.wait();
                set_runner_order(&paths, role, &before, next)
            };
            let a = vec!["codex".into(), "agy".into()];
            let b = vec!["native".into()];
            std::thread::scope(|threads| {
                let first = threads.spawn(|| submit(&a));
                let second = submit(&b);
                let first = first.join().unwrap();
                assert_ne!(first.ok, second.ok);
                let (saved, refused) = if first.ok { (&a, second) } else { (&b, first) };
                assert!(matches!(refused.outcome, Outcome::RunnerOrderChanged));
                assert_eq!(runners(&load(&paths).unwrap(), role).order, *saved);
                // A fresh edit can explicitly enable native or remove it again.
                assert!(set_runner_order(&paths, role, saved, &before).ok);
            });
        }
    }

    /// Decision D135: only a file that is not there is the defaults. One that is there and does not
    /// read is an error that names none of its content, and nothing is written over it.
    #[test]
    fn settings_that_do_not_read_are_an_error_and_stay_as_they_are() {
        let (_dir, paths) = home();
        let known = registry(&paths).all()[0].reference();
        let broken: [&[u8]; 4] =
            [b"{ \"chat\": { \"model\": \"sk-cut-off", b"", b"{ \"entry\": \"\xff\xfe\" }", b"[1, 2]"];
        for text in broken {
            std::fs::write(paths.settings(), text).unwrap();
            let Err(ReadError::Failed(why)) = load(&paths) else { panic!("{text:?} was read") };
            assert!(why.starts_with("settings.json ") && !why.contains("sk-"), "{why}");
            assert!(view(&paths).is_err());
            assert!(!set_model(&paths, "principal.model", Some(&known)).ok, "{text:?}");
            assert!(!set_thinking(&paths, "principal.thinking", "low").ok, "{text:?}");
            for answer in [
                set_runner_order(&paths, RunnerRole::Principal, &[], &["native".into()]),
                set_runner_model(&paths, RunnerRole::Worker, "codex", None),
                set_runner_thinking(&paths, RunnerRole::Principal, "agy", Some("low".into())),
            ] {
                assert!(!answer.ok && !answer.detail.contains("sk-"), "{text:?}: {answer:?}");
            }
            assert_eq!(std::fs::read(paths.settings()).unwrap(), text, "left as it was");
        }
        // A setting of the wrong kind: its value stays out of the words too.
        std::fs::write(paths.settings(), r#"{ "watchdog": { "enabled": "sk-value" } }"#).unwrap();
        let why = load(&paths).unwrap_err().to_string();
        assert!(!why.contains("sk-"), "{why}");
        // JSON, and no settings: a section that is not one is not replaced either.
        for text in [r#"{ "principal": "sk-value" }"#, r#"{ "watchdog": { "enabled": "sk-value" } }"#] {
            std::fs::write(paths.settings(), text).unwrap();
            for answer in [
                set_runner_order(&paths, RunnerRole::Principal, &[], &["native".into()]),
                set_runner_model(&paths, RunnerRole::Worker, "codex", None),
                set_runner_thinking(&paths, RunnerRole::Worker, "codex", None),
                set_thinking(&paths, "principal.thinking", "low"),
                set_model(&paths, "principal.model", Some(&known)),
            ] {
                assert!(!answer.ok && !answer.detail.contains("sk-"), "{answer:?}");
            }
            assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), text, "left as it was");
        }
        // There, and not a file to be read.
        std::fs::remove_file(paths.settings()).unwrap();
        std::fs::create_dir(paths.settings()).unwrap();
        assert!(load(&paths).is_err() && !set_thinking(&paths, "principal.thinking", "low").ok);
        std::fs::remove_dir(paths.settings()).unwrap();
        assert!(load(&paths).is_ok(), "no file is the defaults");
        assert!(set_thinking(&paths, "principal.thinking", "low").ok, "and one may be made");
    }

    #[test]
    fn a_prompt_is_saved_and_restored() {
        let (_dir, paths) = home();
        // Missing required placeholders is refused.
        let rejected = save_prompt(&paths, "chat", "Answer in one line.");
        assert!(!rejected.ok && rejected.detail.contains("{{agent_name}}"), "{rejected:?}");
        let custom = "Answer in one line, {{agent_name}}, helping {{user_ref}} work.";
        assert!(save_prompt(&paths, "chat", custom).ok);
        let chat = view(&paths).unwrap().prompts.into_iter().find(|prompt| prompt.name == "chat").unwrap();
        assert!(chat.edited);
        assert_eq!(chat.text, custom);
        assert!(!save_prompt(&paths, "chat", " ").ok);
        assert!(!save_prompt(&paths, "../settings", "x").ok, "only the prompts there are");
        assert!(reset_prompt(&paths, "chat").ok);
        assert!(!view(&paths).unwrap().prompts.iter().any(|prompt| prompt.edited));
    }

    fn pass(at: DateTime<Utc>, outcome: nypi_core::review_log::Outcome) -> nypi_core::review_log::Pass {
        use nypi_core::review_log::{Pass, Why};
        Pass { at: at.to_rfc3339(), tokens: 1_000, ..Pass::now(Why::Quiet, outcome) }
    }

    /// Decision D145: the review is on unless the user turned it off, there is one thing to set
    /// of it, and what is set is followed without a restart.
    #[test]
    fn the_global_review_is_on_by_default_and_its_one_switch_is_followed_at_once() {
        let (_dir, paths) = home();
        let initial = load(&paths).unwrap();
        let live = nypi_core::live_settings::LiveSettings::new(&paths, &paths.home, &initial);
        let shown = || view(&paths).unwrap().global_review;

        let fresh = shown();
        assert!(fresh.enabled, "a file that says nothing of it");
        assert_eq!((fresh.quiet_minutes, fresh.periodic_minutes), (10, 60));
        // The switch is all there is to say of it (decision D152): no model of chat's own stands
        // between a home and its reviews.
        let wire = serde_json::to_value(&fresh).unwrap();
        assert!(wire.get("standing").is_none(), "{wire}");

        // Whoever waits on the settings in this process is told the moment the switch is saved.
        let changed = nypi_core::shared::settings_changed(&paths.home);
        let told = changed.notified();
        tokio::pin!(told);
        told.as_mut().enable();
        let off = set_global_review(&paths, false);
        assert_eq!(off, ActionResult::done(Outcome::ReviewSaved { enabled: false }));
        assert!(
            futures::FutureExt::now_or_never(told.as_mut()).is_some(),
            "the save wakes what follows the settings (the Principal's review clocks)"
        );
        assert!(!shown().enabled);
        assert!(!live.settings().global_review.enabled, "read again with no restart");
        let file: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.settings()).unwrap()).unwrap();
        assert_eq!(file["globalReview"], serde_json::json!({ "enabled": false }));
        assert_eq!(file["entry"], "nypi.example.com:443", "the rest of the file is left as it was");

        let on = set_global_review(&paths, true);
        assert_eq!(on, ActionResult::done(Outcome::ReviewSaved { enabled: true }));
        assert!(shown().enabled && live.settings().global_review.enabled);

        // A file that cannot be read is never written over (decision D135).
        std::fs::write(paths.settings(), "{ broken").unwrap();
        assert!(!set_global_review(&paths, false).ok);
        assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), "{ broken");
    }

    /// What an older file says of the three engines is read as one switch, the board's switch
    /// stands over it, and the old keys are left where they are.
    #[test]
    fn an_older_files_engines_are_one_switch_and_the_boards_answer_stands_over_them() {
        let (_dir, paths) = home();
        let old = r#"{
            "dmn": { "enabled": false, "model": "provider/model-a", "idleMinutes": 30 },
            "autopilot": { "enabled": false, "cooldownSecs": 60 },
            "goals": { "reviewEveryHours": 0 }
        }"#;
        std::fs::write(paths.settings(), old).unwrap();
        let initial = load(&paths).unwrap();
        let live = nypi_core::live_settings::LiveSettings::new(&paths, &paths.home, &initial);
        assert!(!view(&paths).unwrap().global_review.enabled, "the user had turned the engines off");

        assert!(set_global_review(&paths, true).ok);
        assert!(view(&paths).unwrap().global_review.enabled);
        assert!(live.settings().global_review.enabled);
        // The model an older file names for a review by hand runs nothing since decision D149 (a
        // review is the Principal's alone), and stays in the file like the rest of what is old.
        let file: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.settings()).unwrap()).unwrap();
        assert_eq!(file["dmn"]["enabled"], false, "nothing of the old sections is rewritten");
        assert_eq!(file["dmn"]["model"], "provider/model-a");
        assert_eq!(file["autopilot"]["cooldownSecs"], 60);
        let cards = view(&paths).unwrap().models;
        assert!(cards.iter().all(|card| card.key != "globalReview.model" && card.key != "dmn.model"), "no card");
        assert!(!set_model(&paths, "globalReview.model", Some("provider/model-a")).ok, "and nothing sets one");

        // An older engine that was on means on, and a file with none of them does too.
        for text in [
            r#"{ "autopilot": { "enabled": true }, "dmn": { "enabled": false } }"#,
            r#"{ "goals": { "reviewEveryHours": 4 } }"#,
            r#"{ "dmn": { "idleMinutes": 45 } }"#,
            "{}",
        ] {
            std::fs::write(paths.settings(), text).unwrap();
            assert!(view(&paths).unwrap().global_review.enabled, "{text}");
        }
    }

    #[test]
    fn the_review_counts_every_pass_of_the_day_against_no_limit() {
        use nypi_core::review_log::{Outcome, PassLog};
        let (_dir, paths) = home();
        let settings = load(&paths).unwrap();
        // Noon of the local day, so the passes written around it are all of today.
        let now = chrono::Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .and_then(|noon| noon.and_local_timezone(chrono::Local).single())
            .map(|noon| noon.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        let minutes = chrono::Duration::minutes;
        assert!(global_review(&settings).enabled);

        let log = PassLog::new(paths.dmn_passes());
        // Lines of every age count: one from before D142 (no kind), one of each D142 engine.
        let older = now - minutes(90);
        std::fs::create_dir_all(paths.dmn_passes().parent().unwrap()).unwrap();
        let lines = [
            format!(r#"{{"at":"{}","why":"idle","outcome":"nothing","tokens":10,"cost":0.0}}"#, older.to_rfc3339()),
            format!(
                r#"{{"at":"{}","kind":"goalReview","why":"goalReview","outcome":"note","tokens":10,"cost":0.0}}"#,
                older.to_rfc3339()
            ),
            format!(
                r#"{{"at":"{}","kind":"autopilot","why":"autopilot","outcome":"nothing","tokens":10,"cost":0.0}}"#,
                older.to_rfc3339()
            ),
        ];
        std::fs::write(paths.dmn_passes(), format!("{}\n", lines.join("\n"))).unwrap();
        log.append(&pass(now - minutes(20), Outcome::Note)).unwrap();
        log.append(&pass(now - minutes(5), Outcome::Failed)).unwrap();
        // The settings card and history page both read the review endpoint for these figures.
        let reads = nypi_core::read_model::ReadCache::new();
        let history = || crate::brain::review(&reads, &paths, &settings, now).unwrap();
        let shown = history();
        assert_eq!(shown.used_today, 5);
        assert_eq!(shown.passes[0].at, (now - minutes(5)).to_rfc3339());
        assert_eq!(shown.passes[0].outcome, nypi_board_proto::ReviewOutcome::Failed);

        // No day's limit (decision D146): however many reviews and tokens the day holds, the
        // clocks run and the count is what it is.
        for _ in 0..200 {
            log.append(&nypi_core::review_log::Pass { tokens: 50_000, ..pass(now - minutes(1), Outcome::Nothing) })
                .unwrap();
        }
        let busy = history();
        assert_eq!((busy.enabled, busy.used_today), (true, 205));
    }

    /// A project's file never sets the switch (`USER_ONLY_SETTINGS`): only the user's own does.
    #[test]
    fn only_the_users_own_file_sets_the_switch() {
        assert!(nypi_core::config::USER_ONLY_SETTINGS.contains(&"globalReview"));
        assert!(!nypi_core::config::PROJECT_SETTINGS.contains(&"globalReview"));
    }
}
