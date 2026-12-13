//! What a runtime's runs are carried out on, as status reports name it (decision D144): NyPi's
//! own loop on `provider/model` at a thinking level, or an ACP coding agent as `agent/model` once
//! its session named the model (the agent's name alone before that). The runtime sets it when a
//! run's model and level are fixed; whoever holds a copy (the worker's handle, the task pool)
//! reads it while the runtime works in a task of its own, so chat's `<runtime_status>` and
//! `inspect_task` can say what each task runs on without asking the runtime.

use std::sync::{Arc, Mutex};

use nypi_ai::ThinkingLevel;

/// The basis of a native worker's next selection, including file edits this runtime already saw.
/// Only credential presence leaves the runtime.
#[derive(Clone)]
struct WorkChoice {
    model: String,
    level: ThinkingLevel,
    has_key: bool,
    default_thinking: Option<ThinkingLevel>,
    cursor: crate::live_settings::LiveCursor,
}

impl WorkChoice {
    fn observed(runtime: &super::Runtime) -> Self {
        Self {
            model: runtime.model().reference(),
            level: runtime.thinking(),
            has_key: runtime.has_api_key(),
            default_thinking: ThinkingLevel::parse(&runtime.settings.default_thinking),
            cursor: runtime.live_cursor.clone(),
        }
    }
}

/// A connection can describe the next selection without borrowing a running agent or consuming its edits.
#[derive(Clone)]
pub struct ThreadModels {
    live: Arc<crate::live_settings::LiveSettings>,
    registry: nypi_ai::models::ModelRegistry,
    auth: std::path::PathBuf,
    initial_work: String,
    follows_work: bool,
    work: Arc<Mutex<WorkChoice>>,
    chat: Option<Arc<Mutex<String>>>,
}

impl super::Runtime {
    /// Let an interface follow this runtime's actual choices and the settings pending for its next run.
    pub fn observe_thread_models(&mut self, conversation: bool) -> ThreadModels {
        if let Some(view) = &self.thread_models {
            return view.clone();
        }
        let view = ThreadModels {
            live: self.live_settings(),
            registry: self.registry.clone(),
            auth: self.paths.auth(),
            initial_work: self.model().reference(),
            follows_work: self.follows_work_settings(),
            work: Arc::new(Mutex::new(WorkChoice::observed(self))),
            chat: conversation.then(|| Arc::new(Mutex::new(crate::chat::model_for(self).reference()))),
        };
        self.thread_models = Some(view.clone());
        view
    }
}

impl ThreadModels {
    /// Called when the owning runtime consumes a file edit or changes model, level or session.
    pub(super) fn observe_work(&self, runtime: &super::Runtime) {
        *self.work.lock().unwrap() = WorkChoice::observed(runtime);
    }

    /// Only Chat knows which previous model it kept after a bad setting.
    pub(crate) fn observe_chat(&self, reference: String) {
        if let Some(chat) = &self.chat {
            *chat.lock().unwrap() = reference;
        }
    }

    /// The native work model, its effective thinking level, and whether its credential is available.
    pub fn work(&self) -> (String, ThinkingLevel, bool) {
        let mut work = self.work.lock().unwrap().clone();
        if self.follows_work {
            let reference = work.cursor.model(&self.live, crate::live_settings::SlotId::Work.key()).flatten();
            let thinking = work.cursor.thinking(&self.live, "defaultThinking");
            // A known new model follows the runtime's switch rules. An unknown one leaves the selection intact.
            if let Some(reference) = reference.filter(|name| name != &work.model)
                && let Some(model) = self.registry.find(&reference)
            {
                work.has_key = nypi_ai::auth::resolve_model_key(model, &self.auth).is_some();
                work.level = model.clamp_thinking(work.default_thinking.unwrap_or(work.level));
                work.model = model.reference();
            }
            if let Some(level) = thinking
                && let Some(model) = self.registry.find(&work.model)
            {
                work.level = model.clamp_thinking(level);
            }
        }
        (work.model, work.level, work.has_key)
    }

    /// The next Chat model uses the same slot target as the turn, with its last actual model on error.
    pub fn chat(&self) -> Option<String> {
        let chat = self.chat.as_ref()?;
        let target = self.live.target(crate::live_settings::SlotId::Chat, &self.registry, &self.initial_work);
        Some(match target {
            Some(Ok(model)) => model.reference(),
            _ => chat.lock().unwrap().clone(),
        })
    }
}

/// A copy is the same cell: what the runtime sets, every holder reads.
#[derive(Clone, Default)]
pub struct RunsOn(Arc<Mutex<Carrier>>);

#[derive(Clone, Default)]
enum Carrier {
    #[default]
    Unknown,
    Model {
        reference: String,
        thinking: ThinkingLevel,
    },
    Acp(Arc<crate::acp_worker::AcpWorker>),
}

impl RunsOn {
    /// NyPi's own loop runs on `reference` (`provider/model`) at `thinking`.
    pub(crate) fn model(&self, reference: String, thinking: ThinkingLevel) {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Carrier::Model { reference, thinking };
    }

    /// The ACP agent `worker` carries the runs out: its model is read from it each time, since
    /// its session names it only once open.
    pub(crate) fn acp(&self, worker: Arc<crate::acp_worker::AcpWorker>) {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Carrier::Acp(worker);
    }

    /// The actual driver, including a switch during a pool task's first round.
    pub(crate) fn executor(&self) -> crate::config::WorkerRunner {
        match &*self.0.lock().unwrap() {
            Carrier::Acp(worker) => crate::config::WorkerRunner::Acp(worker.agent().into()),
            _ => crate::config::WorkerRunner::Native,
        }
    }

    /// The host on which this runtime's current coding agent actually opened its session.
    pub(crate) fn remote_account(&self) -> Option<crate::acp_worker::availability::RemoteAccount> {
        match &*self.0.lock().unwrap() {
            Carrier::Acp(worker) => worker.account(),
            _ => None,
        }
    }

    /// In a few words: `provider/model, thinking high`, `agy/gemini-4-neon-xhigh`, or `agy`
    /// while its session has not named a model. None before anything was set.
    pub fn describe(&self) -> Option<String> {
        let carrier = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        match carrier {
            Carrier::Unknown => None,
            Carrier::Model { reference, thinking } => Some(format!("{reference}, thinking {}", thinking.as_str())),
            Carrier::Acp(worker) => Some(agent_on(worker.agent(), &worker.model())),
        }
    }
}

/// An ACP agent and the model its session runs, as one name: `agy/gemini-4-neon-xhigh`, or the
/// agent's name alone when the model is not known (it is the agent's name until the session says).
pub(crate) fn agent_on(agent: &str, model: &str) -> String {
    let model = model.trim();
    if model.is_empty() || model == agent { agent.to_string() } else { format!("{agent}/{model}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_run_names_its_model_and_level_and_an_agent_its_session_model() {
        let runs_on = RunsOn::default();
        assert_eq!(runs_on.describe(), None);
        runs_on.clone().model("anthropic/claude-x".into(), ThinkingLevel::Low);
        assert_eq!(runs_on.describe().as_deref(), Some("anthropic/claude-x, thinking low"), "a copy is the same cell");
        assert_eq!(agent_on("agy", "agy"), "agy", "no model named yet");
        assert_eq!(agent_on("agy", " "), "agy");
        assert_eq!(agent_on("agy", "gemini-4-neon-xhigh"), "agy/gemini-4-neon-xhigh");
    }
}
