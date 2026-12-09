//! The Settings page's side of the board (decision D106): what every model setting and every
//! prompt say now, who runs the Principal (decision D137), and the actions that change them. A
//! choice is written into `settings.json` and a prompt into `~/.nypi/prompt/<name>.md`; the hub's
//! planes read both again at the start of their next turn, planning step, or task
//! (`LiveSettings`, `PromptBook`), so nothing needs a restart. The board writes these as the user:
//! it is the user's interface, and nothing the agent can call reaches either file (`Protected`).

use nypi_board_proto::{
    ActionResult, AutopilotSetting, DmnSetting, GoalsSetting, ModelChoice, ModelSetting, PrincipalSetting,
    PromptSetting, RunnerChoice, SettingsView,
};
use nypi_core::config::{Paths, Settings, TaskSettings, WorkerRunner};
use nypi_core::live_settings::{MODEL_SLOTS, value_at};
use nypi_core::prompt_book::{PROMPTS, PromptBook};

use super::failure::ReadError;

/// The settings as the file says now (decision D135): the defaults only when there is no file.
/// One that is there and cannot be read, or holds what is no setting, is an error, never the
/// defaults, which a page would take for the user's and Save over them. The words name no value
/// of the file: it may hold one the user would not show.
pub fn load(paths: &Paths) -> Result<Settings, ReadError> {
    match std::fs::read(paths.settings()) {
        Ok(bytes) => {
            // As a whole value, so text that is not UTF-8 is an error here: `Settings::load` takes a
            // file it cannot read as text for none.
            if let Err(error) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let (line, column) = (error.line(), error.column());
                return Err(ReadError::Failed(format!("settings.json is not JSON at line {line}, column {column}")));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(ReadError::io("settings.json", &error)),
    }
    Settings::load(paths, &paths.home)
        .map_err(|_| ReadError::Failed("settings.json holds a value NyPi cannot read as a setting".into()))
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
        .map(|slot| ModelSetting {
            key: slot.key.into(),
            title: slot.title.into(),
            about: slot.about.into(),
            model: text(slot.key),
            fallback: slot.fallback.map(str::to_string),
            thinking_key: slot.thinking.map(str::to_string),
            thinking: slot.thinking.and_then(text),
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
            title: prompt.title.into(),
            reads: prompt.reads.into(),
            text: book.text(prompt),
            builtin: prompt.builtin_text().into(),
            edited: book.own(prompt.name).is_some(),
            placeholders: prompt.placeholders.iter().map(|p| p.to_string()).collect(),
        })
        .collect();
    let levels = nypi_ai::ThinkingLevel::ALL.iter().map(|level| level.as_str().to_string()).collect();
    let dmn = DmnSetting {
        enabled: settings.dmn.enabled,
        idle_minutes: settings.dmn.idle_minutes,
        min_interval_minutes: settings.dmn.min_interval_minutes(),
        every_hours: settings.dmn.every_hours,
        max_passes_per_day: u32::try_from(settings.dmn.max_passes_per_day).unwrap_or(u32::MAX),
        max_tokens_per_day: settings.dmn.daily_tokens,
    };
    let goals = GoalsSetting {
        review_every_hours: settings.goals.review_every_hours,
        max_reviews_per_day: u32::try_from(settings.goals.max_reviews_per_day).unwrap_or(u32::MAX),
        max_tokens_per_day: settings.goals.max_tokens_per_day,
    };
    let autopilot = AutopilotSetting {
        enabled: settings.autopilot.enabled,
        cooldown_secs: settings.autopilot.cooldown_secs,
        max_consecutive_passes: settings.autopilot.max_consecutive_passes,
        max_consecutive_noops: settings.autopilot.max_consecutive_noops,
        max_tokens_per_day: settings.autopilot.max_tokens_per_day,
    };
    Ok(SettingsView { models, catalog, levels, prompts, principal: principal(&settings), dmn, goals, autopilot })
}

/// Why the settings do not let the coding agent `name` run; None when they do.
fn agent_problem(tasks: &TaskSettings, name: &str) -> Option<String> {
    match tasks.acp_agent(name) {
        None => Some(format!("No coding agent named {name} is set up (tasks.acpAgents).")),
        Some(profile) if !profile.enabled => Some(format!("The coding agent {name} is turned off.")),
        Some(_) => None,
    }
}

/// Who runs the Principal as the settings say (decision D137), for the Settings page, the System
/// map, and the Principal's card alike.
pub fn principal(settings: &Settings) -> PrincipalSetting {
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

fn done(message: &str) -> ActionResult {
    ActionResult { ok: true, message: message.into() }
}

fn refused(message: impl Into<String>) -> ActionResult {
    ActionResult { ok: false, message: message.into() }
}

/// Write one key. Only into a file that reads as settings (decision D135): `save_global` itself
/// refuses what is not JSON, and would put an object in the place of a section that is not one.
fn save(paths: &Paths, key: &str, value: serde_json::Value, message: &str) -> ActionResult {
    if let Err(error) = load(paths) {
        return refused(format!("Could not save it: {error}."));
    }
    let parts: Vec<&str> = key.split('.').collect();
    match Settings::save_global(paths, &parts, value) {
        Ok(()) => done(message),
        Err(error) => refused(format!("Could not save it: {error:#}")),
    }
}

/// Choose a model, or go back to what runs without one.
pub fn set_model(paths: &Paths, key: &str, model: Option<&str>) -> ActionResult {
    let Some(slot) = nypi_core::live_settings::slot(key) else {
        return refused("That is not a model setting.");
    };
    let model = model.map(str::trim).filter(|model| !model.is_empty());
    match model {
        None if slot.fallback.is_none() => refused(format!("{} needs a model.", slot.title)),
        None => save(
            paths,
            key,
            serde_json::Value::Null,
            &format!("{} now uses {}.", slot.title, slot.fallback.unwrap_or("its default")),
        ),
        Some(reference) => match registry(paths).find(reference) {
            None => refused(format!("NyPi does not know the model {reference}.")),
            Some(found) => {
                let reference = found.reference();
                let when = match key {
                    "chat.model" => "from the next turn",
                    "principal.model"
                        if load(paths).is_ok_and(|now| now.principal.runner_for(&now.tasks).is_some()) =>
                    {
                        "when NyPi's own loop takes over from the coding agent"
                    }
                    "principal.model" => "from the next planning step",
                    _ => "from the next task",
                };
                save(paths, key, serde_json::json!(reference), &format!("{} uses {reference} {when}.", slot.title))
            }
        },
    }
}

pub fn set_thinking(paths: &Paths, key: &str, level: &str) -> ActionResult {
    let Some(slot) = MODEL_SLOTS.iter().find(|slot| slot.thinking == Some(key)) else {
        return refused("That is not a thinking setting.");
    };
    let Some(level) = nypi_ai::ThinkingLevel::parse(level.trim()) else {
        return refused(format!("There is no thinking level {level}."));
    };
    save(paths, key, serde_json::json!(level.as_str()), &format!("{} thinks at {}.", slot.title, level.as_str()))
}

/// Choose who runs the Principal (decision D137): a runner the Settings page offers, written
/// exactly so. The next activation reads it; one under way finishes as it began.
pub fn set_principal_runner(paths: &Paths, runner: &str) -> ActionResult {
    let settings = match load(paths) {
        Ok(settings) => settings,
        Err(error) => return refused(format!("Could not save it: {error}.")),
    };
    let runner = runner.trim();
    let choice = principal(&settings).choices.into_iter().find(|choice| choice.runner == runner);
    let problem = match &choice {
        Some(choice) => choice.agent.as_deref().and_then(|agent| agent_problem(&settings.tasks, agent)),
        None => Some(format!("There is no runner {runner:?} for the Principal.")),
    };
    if let Some(problem) = problem {
        return refused(problem);
    }
    let on = choice.and_then(|choice| choice.agent).unwrap_or_else(|| "NyPi's own loop".into());
    let message = format!("The Principal runs on {on} from the next planning step.");
    save(paths, "principal.runner", serde_json::json!(runner), &message)
}

/// Whether NyPi's own loop takes over when the Principal's coding agent fails (decision D137).
pub fn set_principal_fallback(paths: &Paths, enabled: bool) -> ActionResult {
    let message = if enabled {
        "When the coding agent fails, NyPi's own loop takes over."
    } else {
        "When the coding agent fails, the planning step fails, and you are told."
    };
    save(paths, "principal.fallbackToNative", serde_json::json!(enabled), message)
}

/// Atomically save a validated top-level settings section after verifying `settings.json` reads
/// cleanly (decision D135). Fires `notify_settings_changed` so hub loops hot-reload immediately.
fn save_section(
    paths: &Paths,
    section: &str,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
    message: &str,
) -> ActionResult {
    if let Err(error) = load(paths) {
        return refused(format!("Could not save it: {error}."));
    }
    match Settings::update_global_section(paths, section, edit) {
        Ok(()) => done(message),
        Err(error) => refused(format!("Could not save it: {error:#}")),
    }
}

/// Update DMN idle-pass settings (`dmn`, decision D142). Preserves untouched keys like `dmn.model`,
/// writes canonical `minGapHours` and `dailyTokens`, and removes legacy alias keys to avoid drift.
pub fn set_dmn(paths: &Paths, dmn: DmnSetting) -> ActionResult {
    if !(1..=10_080).contains(&dmn.idle_minutes) {
        return refused("DMN idle threshold must be between 1 and 10080 minutes.");
    }
    if !(1..=10_080).contains(&dmn.min_interval_minutes) {
        return refused("DMN minimum interval must be between 1 and 10080 minutes.");
    }
    if !dmn.every_hours.is_finite() || !(0.0..=720.0).contains(&dmn.every_hours) {
        return refused("DMN fallback interval must be between 0 and 720 hours.");
    }
    if !(1..=500).contains(&dmn.max_passes_per_day) {
        return refused("DMN max passes per day must be between 1 and 500.");
    }
    if !(1_000..=100_000_000).contains(&dmn.max_tokens_per_day) {
        return refused("DMN daily token budget must be between 1,000 and 100,000,000.");
    }
    // Round to 4 decimals so common minute values (30 -> 0.5, 45 -> 0.75, 120 -> 2.0) stay tidy.
    let min_gap_hours = ((dmn.min_interval_minutes as f64 / 60.0) * 10_000.0).round() / 10_000.0;
    let message = if dmn.enabled {
        "DMN settings saved and active from the next scheduler check."
    } else {
        "DMN turned off and saved."
    };
    save_section(
        paths,
        "dmn",
        |map| {
            map.insert("enabled".into(), serde_json::json!(dmn.enabled));
            map.insert("idleMinutes".into(), serde_json::json!(dmn.idle_minutes));
            map.insert("minGapHours".into(), serde_json::json!(min_gap_hours));
            map.insert("everyHours".into(), serde_json::json!(dmn.every_hours));
            map.insert("maxPassesPerDay".into(), serde_json::json!(dmn.max_passes_per_day));
            map.insert("dailyTokens".into(), serde_json::json!(dmn.max_tokens_per_day));
            map.remove("minIntervalMinutes");
            map.remove("maxTokensPerDay");
        },
        message,
    )
}

/// Update periodic GoalReview cadence and independent daily budget (`goals`, decision D142).
pub fn set_goals(paths: &Paths, goals: GoalsSetting) -> ActionResult {
    if !goals.review_every_hours.is_finite() || !(0.0..=720.0).contains(&goals.review_every_hours) {
        return refused("Goal review interval must be between 0 and 720 hours.");
    }
    if !(1..=500).contains(&goals.max_reviews_per_day) {
        return refused("Max goal reviews per day must be between 1 and 500.");
    }
    if !(1_000..=100_000_000).contains(&goals.max_tokens_per_day) {
        return refused("Goal review daily token budget must be between 1,000 and 100,000,000.");
    }
    let message = if goals.review_every_hours > 0.0 {
        "Goal review schedule and budget saved; active immediately."
    } else {
        "Periodic goal reviews disabled and budget saved."
    };
    save_section(
        paths,
        "goals",
        |map| {
            map.insert("reviewEveryHours".into(), serde_json::json!(goals.review_every_hours));
            map.insert("maxReviewsPerDay".into(), serde_json::json!(goals.max_reviews_per_day));
            map.insert("maxTokensPerDay".into(), serde_json::json!(goals.max_tokens_per_day));
        },
        message,
    )
}

/// Update Autopilot continuous progression settings (`autopilot`, decision D142).
pub fn set_autopilot(paths: &Paths, autopilot: AutopilotSetting) -> ActionResult {
    if !(5..=86_400).contains(&autopilot.cooldown_secs) {
        return refused("Autopilot cooldown must be between 5 and 86400 seconds.");
    }
    if !(1..=200).contains(&autopilot.max_consecutive_passes) {
        return refused("Autopilot max consecutive passes must be between 1 and 200.");
    }
    if !(1..=50).contains(&autopilot.max_consecutive_noops) {
        return refused("Autopilot no-op circuit breaker threshold must be between 1 and 50.");
    }
    if !(1_000..=100_000_000).contains(&autopilot.max_tokens_per_day) {
        return refused("Autopilot daily token budget must be between 1,000 and 100,000,000.");
    }
    let message = if autopilot.enabled {
        "Autopilot saved and active immediately."
    } else {
        "Autopilot turned off; any pending cooldown is cancelled."
    };
    save_section(
        paths,
        "autopilot",
        |map| {
            map.insert("enabled".into(), serde_json::json!(autopilot.enabled));
            map.insert("cooldownSecs".into(), serde_json::json!(autopilot.cooldown_secs));
            map.insert("maxConsecutivePasses".into(), serde_json::json!(autopilot.max_consecutive_passes));
            map.insert("maxConsecutiveNoops".into(), serde_json::json!(autopilot.max_consecutive_noops));
            map.insert("maxTokensPerDay".into(), serde_json::json!(autopilot.max_tokens_per_day));
        },
        message,
    )
}

pub fn save_prompt(paths: &Paths, name: &str, text: &str) -> ActionResult {
    match PromptBook::new(paths).save(name, text) {
        Ok(()) => done("Saved. It is used from the next time it is read."),
        Err(error) => refused(capitalized(&error)),
    }
}

pub fn reset_prompt(paths: &Paths, name: &str) -> ActionResult {
    match PromptBook::new(paths).reset(name) {
        Ok(()) => done("Back to the built-in text."),
        Err(error) => refused(capitalized(&error)),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str().trim_end_matches('.')),
        None => String::new(),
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
    }

    #[test]
    fn a_model_is_saved_only_when_known_and_other_settings_stay() {
        let (_dir, paths) = home();
        let known = registry(&paths).all()[0].reference();
        assert!(set_model(&paths, "principal.model", Some(&known)).ok);
        assert!(!set_model(&paths, "principal.model", Some("nobody/nothing")).ok);
        assert!(!set_model(&paths, "settings.entry", Some(&known)).ok, "only model keys");
        assert!(!set_model(&paths, "defaultModel", None).ok, "work needs a model");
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
        let plain = [("agy", true), ("native", true), ("auto", true)].map(|(runner, on)| (runner.to_string(), on));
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
            assert!(!answer.ok && !answer.message.is_empty(), "{refused:?}: {answer:?}");
        }
        assert_eq!(std::fs::read(paths.settings()).unwrap(), before, "a refusal writes nothing");
        assert!(set_principal_runner(&paths, "asleep").message.contains("turned off"));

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
        let expected = [("agy", true), ("asleep", false), ("other", true), ("native", true), ("auto", true)];
        assert_eq!(offered(&now), expected.map(|(runner, on)| (runner.to_string(), on)));

        let file: serde_json::Value = serde_json::from_slice(&std::fs::read(paths.settings()).unwrap()).unwrap();
        assert_eq!(file["entry"], "nypi.example.com:443");
        assert_eq!(file["principal"]["thinking"], "low", "the rest of the section is kept");
        assert_eq!(file["principal"]["fallbackToNative"], false);

        // The Planning model's answer says what it is for.
        let known = registry(&paths).all()[0].reference();
        assert!(set_model(&paths, "principal.model", Some(&known)).message.contains("takes over"));
        assert!(set_principal_runner(&paths, "native").ok);
        assert!(set_model(&paths, "principal.model", Some(&known)).message.contains("next planning step"));
    }

    /// A runner written by hand that names nobody is shown as it is, with what is wrong.
    #[test]
    fn a_runner_that_is_not_set_up_is_shown_with_its_problem() {
        let (_dir, paths) = home();
        std::fs::write(paths.settings(), r#"{ "principal": { "runner": "ghost" } }"#).unwrap();
        let now = view(&paths).unwrap().principal;
        assert_eq!((now.runner.as_str(), now.agent.as_deref()), ("ghost", Some("ghost")));
        assert!(now.problem.unwrap().contains("ghost"));
        assert_eq!(now.choices.last().map(|choice| (choice.runner.as_str(), choice.available)), Some(("ghost", false)));
        assert!(!set_principal_runner(&paths, "ghost").ok);
        // `auto` that leads to nobody is refused as that agent is.
        std::fs::write(paths.settings(), r#"{ "tasks": { "defaultRunner": "ghost" } }"#).unwrap();
        assert!(!set_principal_runner(&paths, "auto").ok);
        assert!(set_principal_runner(&paths, "agy").ok);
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
                assert!(!answer.ok && !answer.message.contains("sk-"), "{text:?}: {answer:?}");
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
                assert!(!answer.ok && !answer.message.contains("sk-"), "{answer:?}");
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
        assert!(!rejected.ok && rejected.message.contains("{{agent_name}}"), "{rejected:?}");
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

    /// Decision D142: DMN, Goals, and Autopilot settings round-trip through the board API,
    /// validate bounds, preserve untouched sibling keys (like `dmn.model`), refuse broken files,
    /// and hot-reload through `LiveSettings` with zero restart.
    #[test]
    fn dmn_goals_and_autopilot_settings_round_trip_validate_and_hot_reload() {
        let (_dir, paths) = home();
        std::fs::write(
            paths.settings(),
            r#"{ "entry": "nypi.example.com:443", "dmn": { "model": "anthropic/claude-haiku" } }"#,
        )
        .unwrap();
        let initial = load(&paths).unwrap();
        let live = nypi_core::live_settings::LiveSettings::new(&paths, &paths.home, &initial);

        let before = view(&paths).unwrap();
        assert!(!before.dmn.enabled);
        assert_eq!(before.dmn.min_interval_minutes, 120);
        assert_eq!(before.goals.review_every_hours, 0.0);
        assert_eq!(before.goals.max_reviews_per_day, 6);
        assert!(!before.autopilot.enabled);
        assert_eq!(before.autopilot.cooldown_secs, 60);

        // Invalid inputs are refused and leave the file untouched.
        let bytes = std::fs::read(paths.settings()).unwrap();
        assert!(!set_dmn(&paths, DmnSetting { idle_minutes: 0, ..before.dmn.clone() }).ok);
        assert!(!set_dmn(&paths, DmnSetting { max_tokens_per_day: 500, ..before.dmn.clone() }).ok);
        assert!(!set_goals(&paths, GoalsSetting { review_every_hours: -1.0, ..before.goals.clone() }).ok);
        assert!(!set_goals(&paths, GoalsSetting { max_reviews_per_day: 0, ..before.goals.clone() }).ok);
        assert!(!set_autopilot(&paths, AutopilotSetting { cooldown_secs: 2, ..before.autopilot.clone() }).ok);
        assert!(!set_autopilot(&paths, AutopilotSetting { max_consecutive_noops: 0, ..before.autopilot.clone() }).ok);
        assert_eq!(std::fs::read(paths.settings()).unwrap(), bytes);

        // Valid updates persist cleanly and are immediately visible through LiveSettings & view().
        let next_dmn = DmnSetting {
            enabled: true,
            idle_minutes: 20,
            min_interval_minutes: 45,
            every_hours: 8.0,
            max_passes_per_day: 10,
            max_tokens_per_day: 400_000,
        };
        assert!(set_dmn(&paths, next_dmn.clone()).ok);
        let next_goals = GoalsSetting { review_every_hours: 3.0, max_reviews_per_day: 8, max_tokens_per_day: 350_000 };
        assert!(set_goals(&paths, next_goals.clone()).ok);
        let next_auto = AutopilotSetting {
            enabled: true,
            cooldown_secs: 45,
            max_consecutive_passes: 6,
            max_consecutive_noops: 3,
            max_tokens_per_day: 600_000,
        };
        assert!(set_autopilot(&paths, next_auto.clone()).ok);

        let after = view(&paths).unwrap();
        assert_eq!(after.dmn, next_dmn);
        assert_eq!(after.goals, next_goals);
        assert_eq!(after.autopilot, next_auto);

        let reloaded = live.settings();
        assert!(reloaded.dmn.enabled);
        assert_eq!(reloaded.dmn.model.as_deref(), Some("anthropic/claude-haiku"), "untouched sibling preserved");
        assert_eq!(reloaded.dmn.min_interval_minutes(), 45);
        assert_eq!(reloaded.goals.review_every_hours, 3.0);
        assert_eq!(reloaded.goals.max_reviews_per_day, 8);
        assert!(reloaded.autopilot.enabled);
        assert_eq!(reloaded.autopilot.cooldown_secs, 45);
        assert_eq!(reloaded.autopilot.max_tokens_per_day, 600_000);

        // Broken settings.json is never overwritten (D135).
        std::fs::write(paths.settings(), "{ broken").unwrap();
        assert!(!set_dmn(&paths, next_dmn).ok);
        assert!(!set_goals(&paths, next_goals).ok);
        assert!(!set_autopilot(&paths, next_auto).ok);
        assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), "{ broken");
    }
}
