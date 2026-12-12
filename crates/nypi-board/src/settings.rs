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

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    ActionResult, AppliesFrom, GlobalReviewSetting, ModelChoice, ModelSetting, ModelSlot, Outcome, PrincipalSetting,
    PromptSetting, RunnerChoice, RunnerProblem, SettingsView,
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
        live_settings::AppliesFrom::Activation if settings.principal.runner_for(&settings.tasks).is_some() => {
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
            let check = checks.remove(&name).map(|check| HarnessCheck { at: check.at, passed: check.passed });
            Some(HarnessHealth { name, binary: profile.binary.clone(), readiness, check })
        })
        .collect();
    Ok(SettingsView {
        harnesses,
        models,
        catalog,
        levels,
        prompts,
        principal: principal(&settings),
        global_review: global_review(paths, &settings, Utc::now()),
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
    use nypi_core::read_model::Plane;
    let api_planes_today = Plane::ALL
        .into_iter()
        .filter(|plane| native.iter().any(|s| s.plane == *plane))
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
        worker_runner: match &settings.tasks.default_runner {
            WorkerRunner::Acp(agent) => agent.clone(),
            WorkerRunner::Auto | WorkerRunner::Native => "native".into(),
        },
        principal_fallback: settings.principal.fallback_to_native,
        principal_agent: settings.principal.runner_for(&settings.tasks),
        api_planes_today,
        api_cost_today: native.iter().map(|s| s.usage.cost).sum(),
        wechat_bound,
        wechat_last_inbound,
        wechat_push,
    })
}

/// The Global Duty Review as the settings and its pass log say at `now` (decision D145): the
/// switch, and what comes of it. The two clocks are `nypi-core`'s own (`global_review`), read
/// here and never set, and the day's reviews are counted, never held to a limit (decision D146).
pub fn global_review(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> GlobalReviewSetting {
    use nypi_core::global_review::{PERIODIC, QUIET};
    let log = nypi_core::review_log::PassLog::new(paths.dmn_passes());
    let passes = log.passes();
    let last = passes.last();
    GlobalReviewSetting {
        enabled: settings.global_review.enabled,
        quiet_minutes: (QUIET.as_secs() / 60) as u32,
        periodic_minutes: (PERIODIC.as_secs() / 60) as u32,
        reviews_today: u32::try_from(log.today(now).0).unwrap_or(u32::MAX),
        last_at: last.map(|pass| pass.at.clone()),
        last_outcome: last.map(|pass| super::brain::outcome(pass.outcome)),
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

/// Who runs the Principal as the settings say (decision D137), for the Settings page and the
/// Principal's card alike.
fn principal(settings: &Settings) -> PrincipalSetting {
    let (principal, tasks) = (&settings.principal, &settings.tasks);
    let choice = |runner: WorkerRunner| {
        let would = nypi_core::config::PrincipalSettings { runner, ..principal.clone() };
        let agent = would.runner_for(tasks);
        let available = agent.as_deref().is_none_or(|agent| agent_problem(tasks, agent).is_none());
        RunnerChoice { runner: would.runner.name().into(), agent, available }
    };
    let named = tasks.acp_agent_names().into_iter().map(WorkerRunner::Acp);
    // A name a setting cannot say (`WorkerRunner::parse` reads lowercase, and two words of its own)
    // would be saved as one thing and read as another.
    let named = named.filter(|runner| WorkerRunner::parse(runner.name()) == *runner);
    let mut choices: Vec<RunnerChoice> = named.chain([WorkerRunner::Native, WorkerRunner::Auto]).map(choice).collect();
    if !choices.iter().any(|choice| choice.runner == principal.runner.name()) {
        choices.push(choice(principal.runner.clone()));
    }
    let agent = principal.runner_for(tasks);
    // An empty name is none, as the planes read it.
    let named = |model: &Option<String>| model.clone().filter(|model| !model.trim().is_empty());
    PrincipalSetting {
        runner: principal.runner.name().into(),
        choices,
        problem: agent.as_deref().and_then(|agent| agent_problem(tasks, agent)),
        agent_model: named(&principal.acp_model).filter(|_| agent.is_some()),
        agent,
        fallback_to_native: principal.fallback_to_native,
        native_model: named(&principal.model).or_else(|| named(&settings.default_model)),
    }
}

/// What the Principal is set to run on, as a model's name is shown: `agy`, `agy/<its model>`, or
/// NyPi's own `provider/id`.
pub fn principal_model(settings: &Settings) -> String {
    let principal = principal(settings);
    match (principal.agent, principal.agent_model) {
        (Some(agent), Some(model)) => format!("{agent}/{model}"),
        (Some(agent), None) => agent,
        (None, _) => principal.native_model.unwrap_or_default(),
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

/// Choose who runs the Principal (decision D137): a runner the Settings page offers, written
/// exactly so. The next activation reads it; one under way finishes as it began.
pub fn set_principal_runner(paths: &Paths, runner: &str) -> ActionResult {
    let settings = match load(paths) {
        Ok(settings) => settings,
        Err(error) => return ActionResult::refused(Outcome::SettingsUnreadable).because(error.to_string()),
    };
    let runner = runner.trim();
    let Some(choice) = principal(&settings).choices.into_iter().find(|choice| choice.runner == runner) else {
        return ActionResult::refused(Outcome::UnknownRunner { runner: runner.into() });
    };
    if let Some(agent) = choice.agent.as_deref()
        && let Some(problem) = agent_problem(&settings.tasks, agent)
    {
        return ActionResult::refused(Outcome::RunnerUnavailable { problem, agent: agent.into() });
    }
    save(paths, "principal.runner", serde_json::json!(runner), Outcome::RunnerSaved { agent: choice.agent })
}

/// Whether NyPi's own loop takes over when the Principal's coding agent fails (decision D137).
pub fn set_principal_fallback(paths: &Paths, enabled: bool) -> ActionResult {
    save(paths, "principal.fallbackToNative", serde_json::json!(enabled), Outcome::FallbackSaved { enabled })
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

    /// Decision D137: the Principal's runner is one the settings know and let run, written alone.
    #[test]
    fn the_principals_runner_is_one_there_is_and_is_read_again_by_the_planes() {
        let (_dir, paths) = home();
        let own = view(&paths).unwrap().principal;
        assert_eq!((own.runner.as_str(), own.agent.as_deref()), ("agy", Some("agy")));
        assert!(own.fallback_to_native && own.problem.is_none());
        let offered = |own: &PrincipalSetting| -> Vec<(String, bool)> {
            own.choices.iter().map(|choice| (choice.runner.clone(), choice.available)).collect()
        };
        let plain = [("agy", true), ("codex", true), ("native", true), ("auto", true)]
            .map(|(runner, on)| (runner.to_string(), on));
        assert_eq!(offered(&own), plain);

        std::fs::write(
            paths.settings(),
            r#"{ "entry": "nypi.example.com:443", "defaultModel": "a/work",
                 "principal": { "acpModel": "theirs", "thinking": "low" },
                 "tasks": { "defaultRunner": "other", "acpAgents": {
                   "other": { "binary": "other" }, "asleep": { "enabled": false }, "Upper": {}, "native": {} } } }"#,
        )
        .unwrap();
        // The planes follow the file the board writes, with no restart.
        let started = Settings::load(&paths, &paths.home).unwrap();
        let live = nypi_core::live_settings::LiveSettings::new(&paths, &paths.home, &started);
        let runs_on = |live: &nypi_core::live_settings::LiveSettings| {
            let now = live.settings();
            (now.principal.runner_for(&now.tasks), now.principal.fallback_to_native)
        };
        assert_eq!(runs_on(&live), (Some("agy".into()), true));

        let before = std::fs::read(paths.settings()).unwrap();
        for refused in ["nobody", "", "AGY", "nypi", "Upper", "upper", "asleep", "../agy", "agy --yolo"] {
            let answer = set_principal_runner(&paths, refused);
            assert!(!answer.ok && answer.detail.is_empty(), "{refused:?}: {answer:?}");
        }
        assert_eq!(std::fs::read(paths.settings()).unwrap(), before, "a refusal writes nothing");
        assert_eq!(
            set_principal_runner(&paths, "asleep").outcome,
            Outcome::RunnerUnavailable { problem: RunnerProblem::Off, agent: "asleep".into() }
        );

        assert!(set_principal_runner(&paths, "other").ok);
        assert_eq!(runs_on(&live), (Some("other".into()), true));
        assert!(set_principal_runner(&paths, "native").ok);
        assert_eq!(runs_on(&live), (None, true));
        let now = view(&paths).unwrap().principal;
        assert_eq!((now.agent, now.agent_model, now.native_model.as_deref()), (None, None, Some("a/work")));
        assert_eq!(principal_model(&load(&paths).unwrap()), "a/work");
        assert!(set_principal_fallback(&paths, false).ok);
        assert!(set_principal_runner(&paths, "auto").ok);
        assert_eq!(runs_on(&live), (Some("other".into()), false), "auto is what tasks run on");
        let now = view(&paths).unwrap().principal;
        assert_eq!((now.runner.as_str(), now.agent.as_deref()), ("auto", Some("other")));
        assert_eq!((now.agent_model.as_deref(), now.fallback_to_native), (Some("theirs"), false));
        assert_eq!(principal_model(&load(&paths).unwrap()), "other/theirs");
        let expected =
            [("agy", true), ("codex", true), ("asleep", false), ("other", true), ("native", true), ("auto", true)];
        assert_eq!(offered(&now), expected.map(|(runner, on)| (runner.to_string(), on)));

        let file: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.settings()).unwrap()).unwrap();
        assert_eq!(file["entry"], "nypi.example.com:443");
        assert_eq!(file["principal"]["thinking"], "low", "the rest of the section is kept");
        assert_eq!(file["principal"]["fallbackToNative"], false);

        // The Principal's card says what a model chosen now first runs: under a coding agent only
        // what NyPi's own loop takes over, and in NyPi's own loop the next activation.
        let applies = || {
            let view = view(&paths).unwrap();
            view.models.iter().find(|slot| slot.key == "principal.model").unwrap().applies_from
        };
        assert_eq!(applies(), AppliesFrom::Takeover);
        assert!(set_principal_runner(&paths, "native").ok);
        assert_eq!(applies(), AppliesFrom::Activation);
    }

    /// A runner written by hand that names nobody is shown as it is, with what is wrong.
    #[test]
    fn a_runner_that_is_not_set_up_is_shown_with_its_problem() {
        let (_dir, paths) = home();
        std::fs::write(paths.settings(), r#"{ "principal": { "runner": "ghost" } }"#).unwrap();
        let now = view(&paths).unwrap().principal;
        assert_eq!((now.runner.as_str(), now.agent.as_deref()), ("ghost", Some("ghost")));
        assert_eq!(now.problem, Some(RunnerProblem::NotSetUp));
        assert_eq!(now.choices.last().map(|choice| (choice.runner.as_str(), choice.available)), Some(("ghost", false)));
        assert!(!set_principal_runner(&paths, "ghost").ok);
        // `auto` that leads to nobody is refused as that agent is.
        std::fs::write(paths.settings(), r#"{ "tasks": { "defaultRunner": "ghost" } }"#).unwrap();
        assert!(!set_principal_runner(&paths, "auto").ok);
        assert!(set_principal_runner(&paths, "agy").ok);
        // One that is set up and turned off is that fact, which the page words.
        let asleep =
            r#"{ "principal": { "runner": "asleep" }, "tasks": { "acpAgents": { "asleep": { "enabled": false } } } }"#;
        std::fs::write(paths.settings(), asleep).unwrap();
        assert_eq!(view(&paths).unwrap().principal.problem, Some(RunnerProblem::Off));
        // A model named by nothing is none.
        let empty = r#"{ "defaultModel": "a/work", "principal": { "model": " ", "acpModel": "" } }"#;
        std::fs::write(paths.settings(), empty).unwrap();
        let now = view(&paths).unwrap().principal;
        assert_eq!((now.native_model.as_deref(), now.agent_model), (Some("a/work"), None));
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
            for answer in [set_principal_runner(&paths, "native"), set_principal_fallback(&paths, false)] {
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
                set_principal_runner(&paths, "native"),
                set_principal_fallback(&paths, false),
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
        assert_eq!((fresh.reviews_today, fresh.last_at.as_deref(), fresh.last_outcome), (0, None, None));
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
        assert!(global_review(&paths, &settings, now).enabled);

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
        let shown = global_review(&paths, &settings, now);
        assert_eq!(shown.reviews_today, 5);
        assert_eq!(shown.last_at.as_deref(), Some((now - minutes(5)).to_rfc3339().as_str()));
        assert_eq!(shown.last_outcome, Some(nypi_board_proto::ReviewOutcome::Failed));

        // No day's limit (decision D146): however many reviews and tokens the day holds, the
        // clocks run and the count is what it is.
        for _ in 0..200 {
            log.append(&nypi_core::review_log::Pass { tokens: 50_000, ..pass(now - minutes(1), Outcome::Nothing) })
                .unwrap();
        }
        let busy = global_review(&paths, &settings, now);
        assert_eq!((busy.enabled, busy.reviews_today), (true, 205));
    }

    /// A project's file never sets the switch (`USER_ONLY_SETTINGS`): only the user's own does.
    #[test]
    fn only_the_users_own_file_sets_the_switch() {
        assert!(nypi_core::config::USER_ONLY_SETTINGS.contains(&"globalReview"));
        assert!(!nypi_core::config::PROJECT_SETTINGS.contains(&"globalReview"));
    }
}
