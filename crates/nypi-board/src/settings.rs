//! The Settings page's side of the board (decision D106): what every model setting and every
//! prompt say now, and the four actions that change them. A model choice is written into
//! `settings.json` and a prompt into `~/.nypi/prompt/<name>.md`; the hub's planes read both
//! again at the start of their next turn, planning step, or task (`LiveSettings`,
//! `PromptBook`), so nothing needs a restart. The board writes these as the user: it is the
//! user's interface, and nothing the agent can call reaches either file (`Protected`).

use nypi_board_proto::{ActionResult, ModelChoice, ModelSetting, PromptSetting, SettingsView};
use nypi_core::config::{Paths, Settings};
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
    Ok(SettingsView { models, catalog, levels, prompts })
}

fn done(message: &str) -> ActionResult {
    ActionResult { ok: true, message: message.into() }
}

fn refused(message: impl Into<String>) -> ActionResult {
    ActionResult { ok: false, message: message.into() }
}

fn save(paths: &Paths, key: &str, value: serde_json::Value, message: &str) -> ActionResult {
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
            assert_eq!(std::fs::read(paths.settings()).unwrap(), text, "left as it was");
        }
        // A setting of the wrong kind: its value stays out of the words too.
        std::fs::write(paths.settings(), r#"{ "watchdog": { "enabled": "sk-value" } }"#).unwrap();
        let why = load(&paths).unwrap_err().to_string();
        assert!(!why.contains("sk-"), "{why}");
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
}
