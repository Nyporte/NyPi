//! A runtime made beside another (decision D156): a pool task's (decision D78) and a delegated
//! specialist's alike. What every runtime of a home shares with the one it is made beside is said
//! here once, in `Beside`, and a specialist's profile is put on it by `RuntimeOptions::with_profile`
//! alone, so a thing the runtimes come to share is added in one place and no copy can miss it.

use std::sync::Arc;

use nypi_ai::ModelRegistry;

use super::{Engine, HandingOver, RuntimeOptions, SessionMode};
use crate::live_settings::LiveSettings;
use crate::pulse::PulseBus;

/// What a runtime shares with every runtime made beside it, beyond its own options: the model it
/// works on, the hub's pulse bus, the settings as the files say now, the hub's flag for a move, the
/// model catalog, and the list its reflections are waited for in (decision D134).
pub(crate) struct Beside {
    pub(crate) model: String,
    pub(crate) bus: PulseBus,
    pub(crate) live_settings: Arc<LiveSettings>,
    pub(crate) handing_over: HandingOver,
    pub(crate) registry: ModelRegistry,
    pub(crate) reflections: crate::reflection::Reflections,
}

impl Beside {
    /// The options of a runtime beside the one made from `made_from`: the same home, folder,
    /// place, and tools, what is shared, a new session, and a thread of its own, named `thread`,
    /// on the same pulse bus.
    pub(crate) fn template(self, made_from: &RuntimeOptions, thread: &str) -> RuntimeOptions {
        RuntimeOptions {
            session: SessionMode::New,
            model: Some(self.model),
            pulses: Some(self.bus.root().scoped(thread)),
            parent_task: None,
            live_settings: Some(self.live_settings),
            handing_over: Some(self.handing_over),
            engine: Engine::Model,
            registry: Some(self.registry),
            reflections: Some(self.reflections),
            beside: true,
            ..made_from.clone()
        }
    }
}

impl RuntimeOptions {
    /// A specialist's runtime beside the one these options are the `Beside::template` of, on the
    /// bus thread `thread`: the profile's own options (`own`: its folder, model, thinking level,
    /// tools, name, briefing, and parent task) on what the home's runtimes share. Without a model
    /// of its own it works on the work model the settings name now, as a task started now does.
    pub fn with_profile(&self, own: RuntimeOptions, thread: &str) -> RuntimeOptions {
        let model = own.model.clone().or_else(|| self.work_model_now());
        RuntimeOptions {
            paths: self.paths.clone(),
            pulses: self.pulses.as_ref().map(|bus| bus.root().scoped(thread)),
            stream_fn: self.stream_fn.clone(),
            extra_model: self.extra_model.clone(),
            devices: self.devices.clone(),
            live_settings: self.live_settings.clone(),
            handing_over: self.handing_over.clone(),
            harness_host: self.harness_host.clone(),
            registry: self.registry.clone(),
            reflections: self.reflections.clone(),
            session: SessionMode::New,
            model,
            ..own
        }
    }

    /// The work model the settings name now, when the catalog knows it; else these options' own.
    fn work_model_now(&self) -> Option<String> {
        let named = match (&self.live_settings, &self.registry) {
            (Some(live), Some(registry)) => named_work_model(live, registry),
            _ => None,
        };
        named.or_else(|| self.model.clone())
    }
}

/// The work model the settings chose since the process started, when the catalog knows it.
pub(super) fn named_work_model(live: &LiveSettings, registry: &ModelRegistry) -> Option<String> {
    live.model("defaultModel").flatten().filter(|reference| registry.find(reference).is_some())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::{Paths, Settings};

    /// Decision D156: a pool task's specialist and a delegated one are put on the template the same
    /// way. They share what the home's runtimes share (the settings as the files say now, the
    /// hub's flag for a move, the catalog), keep their profile's own, and without a model of their
    /// own work on the work model the settings name now, not the one named when the template was
    /// made.
    #[test]
    fn a_profile_beside_shares_the_homes_state_and_works_on_the_model_named_now() {
        let (dir, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: dir.path().to_path_buf() };
        let mut registry = ModelRegistry::builtin();
        for id in ["work", "later"] {
            let mut model = nypi_ai::providers::faux::faux_model();
            model.id = id.into();
            registry.add(model);
        }
        Settings::save_global(&paths, &["defaultModel"], json!("faux/work")).unwrap();
        let live = Arc::new(LiveSettings::new(&paths, &paths.home, &Settings::load(&paths, &paths.home).unwrap()));
        let moving = HandingOver::default();
        let made_from = RuntimeOptions { cwd: paths.home.clone(), paths: Some(paths.clone()), ..Default::default() };
        let template = Beside {
            model: "faux/work".into(),
            bus: PulseBus::new(),
            live_settings: live.clone(),
            handing_over: moving.clone(),
            registry,
            reflections: Default::default(),
        }
        .template(&made_from, "");
        let profile = RuntimeOptions {
            cwd: work.path().to_path_buf(),
            agent_name: Some("analyst".into()),
            no_delegation: true,
            ..Default::default()
        };

        let specialist = template.with_profile(profile.clone(), "task:t-1");
        assert!(Arc::ptr_eq(specialist.live_settings.as_ref().unwrap(), &live), "the same settings");
        assert_eq!(specialist.paths.map(|given| given.home), Some(paths.home.clone()));
        assert!(specialist.registry.as_ref().is_some_and(|known| known.find("faux/later").is_some()));
        assert_eq!((specialist.cwd.as_path(), specialist.agent_name.as_deref()), (work.path(), Some("analyst")));
        assert!(specialist.no_delegation && !specialist.beside && matches!(specialist.session, SessionMode::New));
        assert_eq!(specialist.model.as_deref(), Some("faux/work"));
        moving.set(true);
        assert!(specialist.handing_over.as_ref().is_some_and(HandingOver::is_on), "the hub's own flag");

        Settings::save_global(&paths, &["defaultModel"], json!("faux/later")).unwrap();
        let later = template.with_profile(profile.clone(), "delegate:here");
        assert_eq!(later.model.as_deref(), Some("faux/later"), "the work model named now");
        let own = RuntimeOptions { model: Some("faux/its-own".into()), ..profile.clone() };
        assert_eq!(template.with_profile(own, "task:t-2").model.as_deref(), Some("faux/its-own"), "its own stands");
        Settings::save_global(&paths, &["defaultModel"], json!("nobody/knows")).unwrap();
        let unknown = template.with_profile(profile, "task:t-3");
        assert_eq!(unknown.model.as_deref(), Some("faux/work"), "one the catalog does not know is passed over");
    }
}
