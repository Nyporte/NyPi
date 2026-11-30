//! The model settings as the settings files say now (decision D106). The hub runs for days, and
//! its planes were given their models when it started, so a model chosen on the board's
//! Settings page (or written into `settings.json` by hand) waited for a restart. Each plane now
//! asks here at the start of a turn, an activation, a task, or a one-shot call, and a choice the
//! files changed since the process started replaces the one it started with; one under way
//! finishes on the model it began with. A key the files never changed leaves what the process
//! was started with alone, so `--model` and the like keep working until the user changes that
//! setting itself.
//!
//! The files are read again only when one of them changed (its length or modification time),
//! so asking costs two `stat` calls.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::Value;

use crate::config::{Paths, Settings};

/// One model a part of NyPi runs on, as the Settings page lists them.
#[derive(Clone, Copy, Debug)]
pub struct ModelSlot {
    /// The settings key, as `chat.model`.
    pub key: &'static str,
    /// Its thinking level's key, for the planes that have one.
    pub thinking: Option<&'static str>,
    /// What the user calls it.
    pub title: &'static str,
    pub about: &'static str,
    /// What runs without one; None when one is needed.
    pub fallback: Option<&'static str>,
}

pub const MODEL_SLOTS: &[ModelSlot] = &[
    ModelSlot {
        key: "chat.model",
        thinking: Some("chat.thinking"),
        title: "Conversation",
        about: "Lucia when she talks with you. A fast model keeps replies quick. Applies from the next turn.",
        fallback: None,
    },
    ModelSlot {
        key: "chat.lookupModel",
        thinking: Some("chat.lookupThinking"),
        title: "Looking things up",
        about: "Lucia's quick read-only lookups after a first reply: tasks, NyPi's own state, notes, files, and web \
                pages. Applies from the next lookup.",
        fallback: Some("the Conversation model"),
    },
    ModelSlot {
        key: "principal.model",
        thinking: Some("principal.thinking"),
        title: "Planning",
        about: "Decides what to do, starts work, and reviews it: the strongest model you have. Applies from the next \
                planning step.",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        key: "defaultModel",
        thinking: Some("defaultThinking"),
        title: "Work",
        about: "Carries out tasks: reads, writes, runs commands. Applies from the next task.",
        fallback: None,
    },
    ModelSlot {
        key: "reflection.model",
        thinking: None,
        title: "Looking back",
        about: "Writes lessons after a finished task.",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        key: "portrait.model",
        thinking: None,
        title: "Learning about you",
        about: "Keeps the short portrait of your preferences.",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        key: "dmn.model",
        thinking: None,
        title: "Idle time",
        about: "Looks over goals and notes when nobody asked anything.",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        key: "thinking.model",
        thinking: None,
        title: "Watching work",
        about: "Watches a long task from outside and steers it when it goes wrong. Applies from the next task.",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        key: "approval.guardian.model",
        thinking: Some("approval.guardian.thinking"),
        title: "Approval reviewer",
        about: "Reviews approval requests from workers and agy first, letting plainly safe actions run and sending \
                risky or unclear ones to you. Applies from the next request.",
        fallback: Some("the Planning model"),
    },
];

pub fn slot(key: &str) -> Option<&'static ModelSlot> {
    MODEL_SLOTS.iter().find(|slot| slot.key == key)
}

/// Every key followed here: each slot's model and thinking level.
fn followed() -> impl Iterator<Item = &'static str> {
    MODEL_SLOTS.iter().flat_map(|slot| std::iter::once(slot.key).chain(slot.thinking))
}

/// A key's value in settings as JSON, as `chat.model` names it.
pub fn value_at<'a>(settings: &'a Value, key: &str) -> &'a Value {
    key.split('.').fold(settings, |node, part| &node[part])
}

type Stamp = Vec<Option<(SystemTime, u64)>>;

struct State {
    stamp: Stamp,
    /// What the files said when the process started.
    started: BTreeMap<&'static str, Value>,
    /// The keys the files changed since then, with what they say now.
    changed: BTreeMap<&'static str, Value>,
}

pub struct LiveSettings {
    paths: Paths,
    cwd: PathBuf,
    state: Mutex<State>,
}

impl LiveSettings {
    /// Followed from what `settings` (loaded from these files just now) says.
    pub fn new(paths: &Paths, cwd: &Path, settings: &Settings) -> LiveSettings {
        let files = Self::files_of(paths, cwd);
        let value = serde_json::to_value(settings).unwrap_or(Value::Null);
        let started = followed().map(|key| (key, value_at(&value, key).clone())).collect();
        LiveSettings {
            paths: paths.clone(),
            cwd: cwd.to_path_buf(),
            state: Mutex::new(State { stamp: stamp(&files), started, changed: BTreeMap::new() }),
        }
    }

    fn files_of(paths: &Paths, cwd: &Path) -> Vec<PathBuf> {
        vec![paths.settings(), cwd.join(".nypi").join("settings.json")]
    }

    /// The value the files gave `key` since the process started, when they changed it; JSON
    /// `null` when they took it out.
    pub fn changed(&self, key: &str) -> Option<Value> {
        let mut state = self.state.lock().unwrap();
        let now = stamp(&Self::files_of(&self.paths, &self.cwd));
        if now != state.stamp {
            // A file half written or not JSON is read again at its next change; until then
            // what was read last stands.
            if let Ok(settings) = Settings::load(&self.paths, &self.cwd) {
                state.stamp = now;
                let value = serde_json::to_value(&settings).unwrap_or(Value::Null);
                for key in followed() {
                    let current = value_at(&value, key).clone();
                    if state.changed.contains_key(key) || state.started.get(key) != Some(&current) {
                        state.changed.insert(key, current);
                    }
                }
            }
        }
        state.changed.get(key).cloned()
    }

    /// The model `key` names now, when the files changed it: `Some(None)` when they took it out.
    pub fn model(&self, key: &str) -> Option<Option<String>> {
        self.changed(key).map(|value| as_model(&value))
    }

    /// The thinking level `key` names now, when the files changed it to one.
    pub fn thinking(&self, key: &str) -> Option<nypi_ai::ThinkingLevel> {
        self.changed(key).and_then(|value| value.as_str().and_then(nypi_ai::ThinkingLevel::parse))
    }
}

/// What one plane has taken from `LiveSettings`, so it takes each change once: a model the user
/// then picks another way (`/model` in the terminal) is not put back at the next turn.
#[derive(Default)]
pub struct LiveCursor {
    seen: BTreeMap<String, Value>,
}

impl LiveCursor {
    /// The value the files gave `key`, when it is new to this plane.
    pub fn fresh(&mut self, live: &LiveSettings, key: &str) -> Option<Value> {
        let value = live.changed(key)?;
        if self.seen.get(key) == Some(&value) {
            return None;
        }
        self.seen.insert(key.to_string(), value.clone());
        Some(value)
    }

    /// A model `key` names, when that is new: `Some(None)` when it was taken out.
    pub fn model(&mut self, live: &LiveSettings, key: &str) -> Option<Option<String>> {
        self.fresh(live, key).map(|value| as_model(&value))
    }

    /// A thinking level `key` names, when that is new.
    pub fn thinking(&mut self, live: &LiveSettings, key: &str) -> Option<nypi_ai::ThinkingLevel> {
        self.fresh(live, key).and_then(|value| value.as_str().and_then(nypi_ai::ThinkingLevel::parse))
    }
}

/// Bring a plane's agent to what is new in the settings for it (chat's before a turn): the
/// model `model_key` names (taken out, the agent keeps its model) and the level `thinking_key`
/// names. Returns a warning when the model named is not one NyPi knows; the agent then stays on
/// its model.
pub fn follow(
    config: &mut nypi_agent::AgentConfig,
    live: &LiveSettings,
    cursor: &mut LiveCursor,
    models: &nypi_ai::models::ModelRegistry,
    auth: &Path,
    (model_key, thinking_key): (&str, &str),
) -> Option<String> {
    let mut warning = None;
    if let Some(Some(reference)) = cursor.model(live, model_key) {
        warning = switch(config, models, auth, &reference).err().map(|error| format!("{model_key}: {error}"));
    }
    if let Some(level) = cursor.thinking(live, thinking_key) {
        config.thinking = config.model.clamp_thinking(level);
    }
    warning
}

/// Put `config` on the model `reference` names, with its key, from the next request.
pub fn switch(
    config: &mut nypi_agent::AgentConfig,
    models: &nypi_ai::models::ModelRegistry,
    auth: &Path,
    reference: &str,
) -> Result<(), String> {
    let model = models
        .find(reference)
        .ok_or_else(|| format!("unknown model {reference}; staying on {}", config.model.reference()))?;
    if model.reference() != config.model.reference() {
        config.api_key = nypi_ai::auth::resolve_model_key(model, auth);
        config.thinking = model.clamp_thinking(config.thinking);
        config.model = model.clone();
    }
    Ok(())
}

/// The model a one-shot pass (the portrait's) runs on now, with its key: the one its key names
/// as the settings say now, else the work model as they say now. None when that is not a model
/// NyPi knows: the pass then keeps the one it was given.
pub type ModelPick = Arc<dyn Fn() -> Option<(nypi_ai::Model, Option<String>)> + Send + Sync>;

pub fn model_pick(
    live: Arc<LiveSettings>,
    models: nypi_ai::models::ModelRegistry,
    auth: PathBuf,
    key: &'static str,
    started: (Option<String>, String),
) -> ModelPick {
    Arc::new(move || {
        let own = live.model(key).unwrap_or_else(|| started.0.clone());
        let work = match live.model("defaultModel") {
            Some(Some(reference)) => reference,
            _ => started.1.clone(),
        };
        let model = models.find(&own.unwrap_or(work))?.clone();
        let api_key = nypi_ai::auth::resolve_model_key(&model, &auth);
        Some((model, api_key))
    })
}

fn as_model(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|reference| !reference.is_empty()).map(str::to_string)
}

fn stamp(files: &[PathBuf]) -> Stamp {
    files
        .iter()
        .map(|file| {
            std::fs::metadata(file).ok().map(|meta| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().join("home") };
        std::fs::create_dir_all(&paths.home).unwrap();
        (dir, paths)
    }

    fn write(paths: &Paths, text: &str) {
        // A different length each time, so the change is seen even within one clock tick.
        std::fs::write(paths.settings(), text).unwrap();
    }

    #[test]
    fn a_key_the_file_changed_replaces_the_start_and_others_are_left_alone() {
        let (dir, paths) = home();
        write(&paths, r#"{"defaultModel": "a/one", "chat": {"model": "a/fast"}}"#);
        let mut settings = Settings::load(&paths, dir.path()).unwrap();
        // As a flag given at start would.
        settings.default_model = Some("a/flag".into());
        let live = LiveSettings::new(&paths, dir.path(), &settings);
        assert_eq!(live.model("defaultModel"), None, "the flag stands while the file has not changed");
        write(&paths, r#"{"defaultModel": "a/two", "chat": {"model": "a/fast"}}"#);
        assert_eq!(live.model("defaultModel"), Some(Some("a/two".into())), "then the file's choice");
        assert_eq!(live.model("chat.model"), None, "unchanged since start");

        let live = LiveSettings::new(&paths, dir.path(), &Settings::load(&paths, dir.path()).unwrap());
        assert_eq!(live.model("defaultModel"), None);
        write(&paths, r#"{"defaultModel": "a/two", "chat": {"model": "b/faster", "thinking": "low"}}"#);
        assert_eq!(live.model("chat.model"), Some(Some("b/faster".into())));
        assert_eq!(live.thinking("chat.thinking"), Some(nypi_ai::ThinkingLevel::Low));
        assert_eq!(live.model("defaultModel"), None, "a key the file did not change");
        assert_eq!(live.model("principal.model"), None);

        // Changed back, it is still the file's to say.
        write(&paths, r#"{"defaultModel": "a/two", "chat": {"model": "a/fast"}}"#);
        assert_eq!(live.model("chat.model"), Some(Some("a/fast".into())));
        write(&paths, r#"{"defaultModel": "a/two", "principal": {"model": "c/strong"}}"#);
        assert_eq!(live.model("principal.model"), Some(Some("c/strong".into())));
        assert_eq!(live.model("chat.model"), Some(None), "taken out");
    }

    #[test]
    fn a_cursor_takes_each_change_once() {
        let (dir, paths) = home();
        write(&paths, r#"{"defaultModel": "a/one"}"#);
        let live = LiveSettings::new(&paths, dir.path(), &Settings::load(&paths, dir.path()).unwrap());
        let mut cursor = LiveCursor::default();
        assert_eq!(cursor.model(&live, "defaultModel"), None);
        write(&paths, r#"{"defaultModel": "a/two"}"#);
        assert_eq!(cursor.model(&live, "defaultModel"), Some(Some("a/two".into())));
        assert_eq!(cursor.model(&live, "defaultModel"), None, "taken already");
        let mut other = LiveCursor::default();
        assert_eq!(other.model(&live, "defaultModel"), Some(Some("a/two".into())), "each plane takes it");
        write(&paths, r#"{"defaultModel": "a/three"}"#);
        assert_eq!(cursor.model(&live, "defaultModel"), Some(Some("a/three".into())));
    }

    #[test]
    fn a_broken_file_keeps_what_was_read_last() {
        let (dir, paths) = home();
        write(&paths, r#"{"defaultModel": "a/one"}"#);
        let live = LiveSettings::new(&paths, dir.path(), &Settings::load(&paths, dir.path()).unwrap());
        write(&paths, r#"{"defaultModel": "a/two"}"#);
        assert_eq!(live.model("defaultModel"), Some(Some("a/two".into())));
        write(&paths, r#"{"defaultModel": "#);
        assert_eq!(live.model("defaultModel"), Some(Some("a/two".into())));
        write(&paths, r#"{"defaultModel": "a/three"}"#);
        assert_eq!(live.model("defaultModel"), Some(Some("a/three".into())));
    }

    #[test]
    fn every_slot_names_a_key_settings_have() {
        let value = serde_json::to_value(Settings::default()).unwrap();
        for key in followed() {
            let parent = key.rsplit_once('.').map(|(parent, _)| value_at(&value, parent)).unwrap_or(&value);
            let last = key.rsplit('.').next().unwrap();
            assert!(parent.as_object().is_some_and(|object| object.contains_key(last)), "{key}");
        }
    }
}
