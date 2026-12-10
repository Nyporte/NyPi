//! What a runtime's runs are carried out on, as status reports name it (decision D144): NyPi's
//! own loop on `provider/model` at a thinking level, or an ACP coding agent as `agent/model` once
//! its session named the model (the agent's name alone before that). The runtime sets it when a
//! run's model and level are fixed; whoever holds a copy (the worker's handle, the task pool)
//! reads it while the runtime works in a task of its own, so chat's `<runtime_status>` and
//! `inspect_task` can say what each task runs on without asking the runtime.

use std::sync::{Arc, Mutex};

use nypi_ai::ThinkingLevel;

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
