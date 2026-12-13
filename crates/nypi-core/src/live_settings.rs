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
//!
//! Every model a part of NyPi runs on is a slot (`SlotId`), and which model a slot runs on now is
//! decided in one place, `LiveSettings::resolve` (decision D126): the slot's own setting as the
//! files say now (or as the process started), else the slot it falls back to, down its chain
//! (the lookup to the conversation, the approval reviewer to planning; the conversation,
//! planning, and the passes to work, decision D152). The planes, the reviewer, the observer, and
//! the one-shot passes all ask it. Only work needs a model of its own, so a home that names one
//! model runs every part of NyPi on it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::Value;

use crate::config::{Paths, Settings};

/// A model a part of NyPi runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SlotId {
    /// The conversation: chat's first reply.
    Chat,
    /// Chat's read-only lookups.
    Lookup,
    /// The Principal: planning, starting, and reviewing work.
    Principal,
    /// The workers: tasks, and a terminal's runs.
    Work,
    Reflection,
    Portrait,
    /// The observer of a long run (Thinking).
    Observer,
    /// The approval reviewer.
    Guardian,
}

impl SlotId {
    pub const ALL: [SlotId; 8] = [
        SlotId::Chat,
        SlotId::Lookup,
        SlotId::Principal,
        SlotId::Work,
        SlotId::Reflection,
        SlotId::Portrait,
        SlotId::Observer,
        SlotId::Guardian,
    ];

    pub fn slot(self) -> &'static ModelSlot {
        MODEL_SLOTS.iter().find(|slot| slot.id == self).expect("every slot is listed in MODEL_SLOTS")
    }

    /// The settings key of its model.
    pub fn key(self) -> &'static str {
        self.slot().key
    }

    /// The slot whose model runs when this one names none. Only the work needs one of its own
    /// (the runtime's own model when no setting names one): the conversation runs on it too
    /// unless a model is named for it (decision D152).
    pub fn falls_back_to(self) -> Option<SlotId> {
        match self {
            SlotId::Lookup => Some(SlotId::Chat),
            SlotId::Guardian => Some(SlotId::Principal),
            SlotId::Chat | SlotId::Principal | SlotId::Reflection | SlotId::Portrait | SlotId::Observer => {
                Some(SlotId::Work)
            }
            SlotId::Work => None,
        }
    }

    /// What a model chosen for it now first runs (decision D148): each part asks for its model as
    /// one of these begins, and one under way finishes on the model it began with.
    pub fn applies_from(self) -> AppliesFrom {
        match self {
            SlotId::Chat => AppliesFrom::Turn,
            SlotId::Lookup => AppliesFrom::Lookup,
            SlotId::Principal => AppliesFrom::Activation,
            // The look back on a task runs on what its run took as it began (`Runtime::refresh_live`).
            SlotId::Work | SlotId::Reflection => AppliesFrom::Task,
            SlotId::Guardian => AppliesFrom::Request,
            // Each picks its model at every call (`picker`).
            SlotId::Portrait | SlotId::Observer => AppliesFrom::Pass,
        }
    }
}

/// The unit of work a part of NyPi reads its model for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliesFrom {
    /// Chat's next turn.
    Turn,
    /// Chat's next lookup.
    Lookup,
    /// The Principal's next activation.
    Activation,
    /// The next task that starts, and the look back on it.
    Task,
    /// The next approval request the reviewer is given.
    Request,
    /// The next time the part runs.
    Pass,
}

/// One model a part of NyPi runs on. Its English name and fallback are what a model reads of it
/// (`inspect_system`) and what an action's answer says; the board's page has words of its own for
/// each slot (decision D148).
#[derive(Clone, Copy, Debug)]
pub struct ModelSlot {
    pub id: SlotId,
    /// The settings key, as `chat.model`.
    pub key: &'static str,
    /// Its thinking level's key, for the planes that have one.
    pub thinking: Option<&'static str>,
    pub title: &'static str,
    /// What runs without one; None when one is needed.
    pub fallback: Option<&'static str>,
}

pub const MODEL_SLOTS: &[ModelSlot] = &[
    ModelSlot {
        id: SlotId::Chat,
        key: "chat.model",
        thinking: Some("chat.thinking"),
        title: "Conversation",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        id: SlotId::Lookup,
        key: "chat.lookupModel",
        thinking: Some("chat.lookupThinking"),
        title: "Looking things up",
        fallback: Some("the Conversation model"),
    },
    ModelSlot {
        id: SlotId::Principal,
        key: "principal.model",
        thinking: Some("principal.thinking"),
        title: "Planning",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        id: SlotId::Work,
        key: "defaultModel",
        thinking: Some("defaultThinking"),
        title: "Work",
        fallback: None,
    },
    ModelSlot {
        id: SlotId::Reflection,
        key: "reflection.model",
        thinking: None,
        title: "Looking back",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        id: SlotId::Portrait,
        key: "portrait.model",
        thinking: None,
        title: "Learning about you",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        id: SlotId::Observer,
        key: "thinking.model",
        thinking: None,
        title: "Watching work",
        fallback: Some("the Work model"),
    },
    ModelSlot {
        id: SlotId::Guardian,
        key: "approval.guardian.model",
        thinking: Some("approval.guardian.thinking"),
        title: "Approval reviewer",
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

/// File identity for hot-reload change detection. Includes Unix `(dev, ino)` so atomic
/// write-and-rename updates (`Settings::save_global`) that preserve byte length within one
/// filesystem timestamp tick are still detected immediately (decision D142).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

type Stamp = Vec<Option<FileStamp>>;

struct State {
    stamp: Stamp,
    /// What the files said when the process started.
    started: BTreeMap<&'static str, Value>,
    /// The keys the files changed since then, with what they say now.
    changed: BTreeMap<&'static str, Value>,
    /// Everything the files said when they were last read.
    latest: Settings,
}

pub struct LiveSettings {
    pub(crate) outages: Arc<crate::acp_worker::availability::Outages>,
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
            outages: crate::acp_worker::availability::Outages::for_home(&paths.home),
            paths: paths.clone(),
            cwd: cwd.to_path_buf(),
            state: Mutex::new(State {
                stamp: stamp(&files),
                started,
                changed: BTreeMap::new(),
                latest: settings.clone(),
            }),
        }
    }

    fn files_of(paths: &Paths, cwd: &Path) -> Vec<PathBuf> {
        vec![paths.settings(), cwd.join(".nypi").join("settings.json")]
    }

    /// The value the files gave `key` since the process started, when they changed it; JSON
    /// `null` when they took it out.
    pub fn changed(&self, key: &str) -> Option<Value> {
        self.refresh().changed.get(key).cloned()
    }

    /// The settings as the files say them now, read again only when a file changed: for what a
    /// plane decides by a setting that is no model's (the Global Duty Review's switch).
    pub fn settings(&self) -> Settings {
        self.refresh().latest.clone()
    }

    fn refresh(&self) -> std::sync::MutexGuard<'_, State> {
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
                state.latest = settings;
            }
        }
        state
    }

    /// What `key` says now: the files' value since they changed it, else what the process
    /// started with (a flag given at start included).
    fn current(&self, key: &str) -> Value {
        match self.changed(key) {
            Some(value) => value,
            None => self.state.lock().unwrap().started.get(key).cloned().unwrap_or(Value::Null),
        }
    }

    /// The model `slot`'s own setting names now, if any.
    pub fn named(&self, slot: SlotId) -> Option<String> {
        as_model(&self.current(slot.key()))
    }

    /// The thinking level `slot`'s own setting names now, for a slot that has one.
    pub fn thinking_of(&self, slot: SlotId) -> Option<nypi_ai::ThinkingLevel> {
        let key = slot.slot().thinking?;
        self.current(key).as_str().and_then(nypi_ai::ThinkingLevel::parse)
    }

    /// The model `slot` runs on now (decision D126): the first slot down its chain whose setting
    /// names a model, and the thinking level the slot's own setting names, clamped to that model.
    pub fn resolve(&self, slot: SlotId, registry: &nypi_ai::models::ModelRegistry) -> Resolution {
        let mut at = Some(slot);
        while let Some(by) = at {
            if let Some(reference) = self.named(by) {
                return match registry.find(&reference) {
                    Some(model) => Resolution::Model {
                        by,
                        thinking: self.thinking_of(slot).map(|level| model.clamp_thinking(level)),
                        model: Box::new(model.clone()),
                    },
                    None => Resolution::Unknown { by, reference },
                };
            }
            at = by.falls_back_to();
        }
        Resolution::Unnamed
    }

    /// Resolve the model a plane would use, honoring the runtime's initial flag or session choice
    /// until the work setting changes. Used both at a turn and when an interface asks what will run.
    pub(crate) fn target(
        &self,
        slot: SlotId,
        models: &nypi_ai::models::ModelRegistry,
        work: &str,
    ) -> Option<Result<nypi_ai::Model, (SlotId, String)>> {
        let resolved = self.resolve(slot, models);
        let by_work = match &resolved {
            Resolution::Model { by, .. } | Resolution::Unknown { by, .. } => *by == SlotId::Work,
            Resolution::Unnamed => true,
        };
        match resolved {
            _ if by_work && self.changed(SlotId::Work.key()).is_none() => models.find(work).cloned().map(Ok),
            Resolution::Model { model, .. } => Some(Ok(*model)),
            Resolution::Unknown { by, reference } => Some(Err((by, reference))),
            Resolution::Unnamed => models.find(work).cloned().map(Ok),
        }
    }

    /// `resolve`, with the key the home has for the model; None when no setting names a model
    /// NyPi knows.
    pub fn pick(
        &self,
        slot: SlotId,
        registry: &nypi_ai::models::ModelRegistry,
    ) -> Option<(nypi_ai::Model, Option<String>)> {
        match self.resolve(slot, registry) {
            Resolution::Model { model, .. } => {
                let key = nypi_ai::auth::resolve_model_key(&model, &self.paths.auth());
                Some((*model, key))
            }
            Resolution::Unknown { .. } | Resolution::Unnamed => None,
        }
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

/// Which model a slot runs on now (`LiveSettings::resolve`).
#[derive(Clone, Debug, PartialEq)]
pub enum Resolution {
    /// The model the setting of slot `by` names, with the asked slot's own thinking level.
    Model { by: SlotId, model: Box<nypi_ai::Model>, thinking: Option<nypi_ai::ThinkingLevel> },
    /// Slot `by` names a model NyPi does not know.
    Unknown { by: SlotId, reference: String },
    /// No slot down the chain names a model: the caller keeps the one it has.
    Unnamed,
}

impl Resolution {
    /// Why the model named cannot be used, for a warning.
    pub fn problem(&self) -> Option<String> {
        match self {
            Resolution::Unknown { by, reference } => Some(format!("{}: unknown model {reference}", by.key())),
            _ => None,
        }
    }
}

/// The setting that names `slot`'s model, in `settings` as a process holds them: the one place
/// that knows where each slot is kept, so a runtime that follows the files misses none.
pub fn model_setting(settings: &mut Settings, slot: SlotId) -> &mut Option<String> {
    match slot {
        SlotId::Chat => &mut settings.chat.model,
        SlotId::Lookup => &mut settings.chat.lookup_model,
        SlotId::Principal => &mut settings.principal.model,
        SlotId::Work => &mut settings.default_model,
        SlotId::Reflection => &mut settings.reflection.model,
        SlotId::Portrait => &mut settings.portrait.model,
        SlotId::Observer => &mut settings.thinking.model,
        SlotId::Guardian => &mut settings.approval.guardian.model,
    }
}

/// Put the thinking level `text` names into `settings` for `slot`, when it has one.
pub fn set_thinking_setting(settings: &mut Settings, slot: SlotId, text: String) {
    match slot {
        SlotId::Chat => settings.chat.thinking = text,
        SlotId::Lookup => settings.chat.lookup_thinking = Some(text),
        SlotId::Principal => settings.principal.thinking = text,
        SlotId::Work => settings.default_thinking = text,
        SlotId::Guardian => settings.approval.guardian.thinking = Some(text),
        SlotId::Reflection | SlotId::Portrait | SlotId::Observer => {}
    }
}

/// What one plane has taken from `LiveSettings`, so it takes each change once: a model the user
/// then picks another way (`/model` in the terminal) is not put back at the next turn.
#[derive(Clone, Default)]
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

/// How a plane follows the model its slot runs on (decisions D106, D152), for chat and the
/// Principal alike: before each of its turns or activations it is put on the model its chain names
/// now, and on the thinking level its own setting names when that changed.
pub struct SlotLive {
    slot: SlotId,
    settings: Arc<LiveSettings>,
    models: nypi_ai::models::ModelRegistry,
    /// The model the runtime works on: the work model while the files name no other.
    work: String,
    /// The model it was last put on.
    on: String,
    cursor: LiveCursor,
}

impl SlotLive {
    /// `slot` as followed by an agent that starts on the model `on`, beside a runtime that works
    /// on `work`.
    pub fn new(
        slot: SlotId,
        settings: Arc<LiveSettings>,
        models: nypi_ai::models::ModelRegistry,
        work: String,
        on: String,
    ) -> SlotLive {
        SlotLive { slot, settings, models, work, on, cursor: LiveCursor::default() }
    }

    /// The settings it follows.
    pub fn settings(&self) -> &LiveSettings {
        &self.settings
    }

    /// Put `config` on what the settings say now. Returns a warning when the model named is not
    /// one NyPi knows; the agent then stays on its model.
    ///
    /// Where the chain comes down to work and the files have not changed `defaultModel` since
    /// the process started, the model is the runtime's own (`work`): what it started on may be
    /// a flag's, a session's, or the first model with a key, and none of those is in the files.
    pub fn follow(&mut self, config: &mut nypi_agent::AgentConfig, auth: &Path) -> Option<String> {
        let target = self.settings.target(self.slot, &self.models, &self.work);
        let reference = match &target {
            Some(Ok(model)) => model.reference(),
            Some(Err((_, reference))) => reference.clone(),
            None => self.on.clone(),
        };
        let mut warning = None;
        if reference != self.on {
            self.on = reference.clone();
            warning = match target {
                Some(Ok(_)) => switch(config, &self.models, auth, &reference)
                    .err()
                    .map(|error| format!("{}: {error}", self.slot.key())),
                Some(Err((by, reference))) => {
                    Some(format!("{}: unknown model {reference}; staying on {}", by.key(), config.model.reference()))
                }
                None => None,
            };
        }
        if let Some(key) = self.slot.slot().thinking
            && let Some(level) = self.cursor.thinking(&self.settings, key)
        {
            config.thinking = config.model.clamp_thinking(level);
        }
        warning
    }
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

/// The model a one-shot pass (the portrait's, the observer's) runs on now, with its key, as
/// `LiveSettings::pick` resolves its slot. None keeps the one the pass was given.
pub type ModelPick = Arc<dyn Fn() -> Option<(nypi_ai::Model, Option<String>)> + Send + Sync>;

/// `slot`'s pick, read again at every call.
pub fn picker(live: Arc<LiveSettings>, registry: nypi_ai::models::ModelRegistry, slot: SlotId) -> ModelPick {
    Arc::new(move || live.pick(slot, &registry))
}

fn as_model(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|reference| !reference.is_empty()).map(str::to_string)
}

fn stamp(files: &[PathBuf]) -> Stamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    files
        .iter()
        .map(|file| {
            std::fs::metadata(file).ok().map(|meta| FileStamp {
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                len: meta.len(),
                #[cfg(unix)]
                dev: meta.dev(),
                #[cfg(unix)]
                ino: meta.ino(),
            })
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

    /// Each slot runs on its own model, else down its chain, as the files say now (decision
    /// D126): the reviewer follows planning, planning and chat follow work, the lookup follows chat.
    #[test]
    fn a_slot_resolves_down_its_chain_as_the_files_say_now() {
        let (dir, paths) = home();
        let mut registry = nypi_ai::models::ModelRegistry::builtin();
        for id in ["work", "plan", "chat", "review"] {
            let mut model = nypi_ai::providers::faux::faux_model();
            model.id = id.into();
            registry.add(model);
        }
        write(&paths, r#"{"defaultModel": "faux/work"}"#);
        let live = LiveSettings::new(&paths, dir.path(), &Settings::load(&paths, dir.path()).unwrap());
        let on = |slot| match live.resolve(slot, &registry) {
            Resolution::Model { model, by, .. } => format!("{}<-{}", model.id, by.key()),
            other => format!("{other:?}"),
        };
        assert_eq!(on(SlotId::Guardian), "work<-defaultModel");
        assert_eq!(on(SlotId::Observer), "work<-defaultModel");
        // Decision D152: the conversation runs on the work model until one is named for it, and
        // the lookup follows the conversation.
        assert_eq!(on(SlotId::Chat), "work<-defaultModel");
        assert_eq!(on(SlotId::Lookup), "work<-defaultModel", "chat names none, so down to work");
        write(
            &paths,
            r#"{"defaultModel": "faux/work", "principal": {"model": "faux/plan"}, "chat": {"model": "faux/chat"}}"#,
        );
        assert_eq!(on(SlotId::Guardian), "plan<-principal.model", "the reviewer follows planning, live");
        assert_eq!(on(SlotId::Lookup), "chat<-chat.model");
        write(
            &paths,
            r#"{"defaultModel": "faux/work", "approval": {"guardian": {"model": "faux/review", "thinking": "high"}}}"#,
        );
        assert!(matches!(live.resolve(SlotId::Guardian, &registry), Resolution::Model { by: SlotId::Guardian, .. }));
        write(&paths, r#"{"defaultModel": "faux/none", "thinking": {"model": "faux/gone-too"}}"#);
        assert_eq!(
            live.resolve(SlotId::Observer, &registry).problem().as_deref(),
            Some("thinking.model: unknown model faux/gone-too")
        );
        assert!(live.pick(SlotId::Observer, &registry).is_none());
    }

    #[test]
    fn every_slot_is_listed_once_and_kept_somewhere() {
        for id in SlotId::ALL {
            assert_eq!(MODEL_SLOTS.iter().filter(|slot| slot.id == id).count(), 1, "{id:?}");
            assert_eq!(
                id.falls_back_to().is_some(),
                id.slot().fallback.is_some(),
                "{id:?}: the page says what it falls back to"
            );
            let mut settings = Settings::default();
            *model_setting(&mut settings, id) = Some("a/b".into());
            let value = serde_json::to_value(&settings).unwrap();
            assert_eq!(value_at(&value, id.key()), "a/b", "{id:?} is kept where its key says");
        }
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
