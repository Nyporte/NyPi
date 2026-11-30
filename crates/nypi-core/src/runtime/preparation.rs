//! What a run's model is told, and when (decisions D40, D45, D47): the prompt's sources (the
//! settings, the folder's files, the tools, skills, and specialists, the task's workspace and
//! campaign), the transcript's leading system message and the updates that follow it with only
//! the sections that changed, and the hook that prepares each turn after the first: compacting
//! once the context crosses the threshold, then bringing the prompt's sections up to date.

use super::compactor::Compactor;
use super::*;

/// Where a conversation at another device works, as its prompt names it.
#[derive(Clone)]
pub(super) struct Shown {
    folder: PathBuf,
    device: String,
    /// That device's operating system, as its node reported it.
    system: String,
}

#[derive(Clone)]
pub(super) struct PromptSources {
    settings: Settings,
    paths: Paths,
    cwd: PathBuf,
    /// The folder and device the prompt names, when the place is on another device.
    shown: Option<Shown>,
    tool_names: Vec<String>,
    skills: Vec<Skill>,
    specialists: Vec<crate::specialist::Specialist>,
    /// Read once when a run starts, so the sections do not change between its turns.
    active_tasks: Option<String>,
    devices: Option<String>,
    /// The task's workspace in the vault, read again on every turn.
    vault: Option<Arc<nypi_vault::tools::VaultStore>>,
    workspace: Arc<Mutex<Option<String>>>,
    campaign: Arc<Mutex<(Option<String>, Option<String>)>>,
    /// What the folder of a run on another device says about itself, read there when the run began.
    place_context: Arc<Mutex<Option<nypi_node::proto::PlaceContext>>>,
}

impl PromptSources {
    /// The prompt's sections now: the self prompt, context files, and goals are read again.
    fn parts(&self) -> crate::prompt::PromptParts {
        // At a folder on another device: the user's own global file from here, and the folder's
        // files as its device read them. Otherwise the files on the way down to the folder.
        let context_files = match self.place_context.lock().unwrap().as_ref() {
            Some(context) => {
                let home = crate::protected::real_path(&self.paths.home);
                let mut files: Vec<crate::prompt::ContextFile> = load_context_files(&self.paths, &self.paths.home)
                    .into_iter()
                    .filter(|file| crate::protected::real_path(&file.path).starts_with(&home))
                    .collect();
                files.extend(context.context_files.iter().map(|file| crate::prompt::ContextFile {
                    path: PathBuf::from(&file.path),
                    content: file.content.clone(),
                }));
                files
            }
            None => load_context_files(&self.paths, &self.cwd),
        };
        let workspace = Runtime::workspace_view(self.vault.as_ref(), &self.workspace);
        // A task for a goal sees the goal's plan as it reads now; an errand carries nothing.
        let goal = self.campaign.lock().unwrap().0.clone();
        let plan = goal.and_then(|goal| crate::campaign::project_plan(&self.paths, &goal));
        crate::prompt::build_prompt_parts(&PromptInputs {
            workspace: workspace.as_ref(),
            project_plan: plan.as_ref(),
            settings: &self.settings,
            paths: &self.paths,
            cwd: self.shown.as_ref().map_or(&self.cwd, |shown| &shown.folder),
            device: self.shown.as_ref().map(|shown| (shown.device.as_str(), shown.system.as_str())),
            tools: &self.tool_names,
            context_files: &context_files,
            skills: &self.skills,
            specialists: &self.specialists,
            active_tasks: self.active_tasks.as_deref(),
            devices: self.devices.as_deref(),
        })
    }
}

/// The update that brings the transcript's system prompt to `parts`: only the sections that
/// changed (decision D40). None when nothing changed, or when the transcript carries no prompt.
pub(super) fn prompt_update(
    messages: &[Message],
    parts: &crate::prompt::PromptParts,
) -> Option<nypi_ai::SystemMessage> {
    if !nypi_ai::transcript::has_leading_system(messages) {
        return None;
    }
    let held = nypi_ai::transcript::current_system(messages).map(|s| s.sections).unwrap_or_default();
    let sections = nypi_ai::transcript::section_changes(&held, &parts.sections);
    (!sections.is_empty()).then(|| nypi_ai::SystemMessage {
        sections,
        timestamp: nypi_ai::now_ms(),
        ..Default::default()
    })
}

pub(super) fn record_prompt_update(inspector: &Inspector, update: &nypi_ai::SystemMessage) {
    let changed: Vec<&str> = update.sections.0.iter().map(|(n, _)| n.as_str()).collect();
    inspector.record("harness", json!({ "systemPrompt": { "sections": changed, "tools": update.tools_added.len() } }));
}

/// What a run's turn hook works with: where its events go, and what the prompt is built from.
#[derive(Clone)]
pub(super) struct TurnSettings {
    pub(super) sink: RuntimeSink,
    pub(super) prompt: PromptSources,
}

/// Prepares each turn after the first as Pi's `prepareNextTurn` does: compacts once the context
/// crosses the threshold (decision D45), so a long run of tool calls compacts instead of
/// overflowing, then brings the prompt's sections up to date (D47), so an edit made during the
/// run (the self prompt, goals, an AGENTS.md) reaches the next request.
pub(super) struct TurnPreparation {
    pub(super) compactor: Compactor,
    /// Set for each run by `run_agent_once`.
    pub(super) run: Arc<Mutex<Option<TurnSettings>>>,
}

impl TurnPreparation {
    async fn compacted(
        &self,
        run: &TurnSettings,
        config: &AgentConfig,
        messages: &[Message],
        cancel: &CancellationToken,
    ) -> Option<Vec<Message>> {
        let settings = &run.prompt.settings;
        let tokens = compaction::context_tokens(messages);
        if !compaction::should_compact(tokens, &config.model, &settings.compaction) {
            return None;
        }
        if !self.compactor.persisted(messages.last()?).await {
            return None;
        }
        let reason = "context nearly full";
        self.compactor
            .compact(config, &settings.compaction, &settings.retry, reason, &run.sink, cancel.clone())
            .await
            .ok()
    }
}

#[async_trait]
impl nypi_agent::TurnHooks for TurnPreparation {
    async fn before_next_turn(
        &self,
        config: &AgentConfig,
        messages: &[Message],
        cancel: &CancellationToken,
    ) -> nypi_agent::TurnUpdate {
        let Some(run) = self.run.lock().unwrap().clone() else { return Default::default() };
        let transcript = self.compacted(&run, config, messages, cancel).await;
        let current = transcript.as_deref().unwrap_or(messages);
        let update = prompt_update(current, &run.prompt.parts());
        if let Some(update) = &update {
            record_prompt_update(&self.compactor.inspector, update);
        }
        nypi_agent::TurnUpdate { transcript, messages: update.map(Message::System).into_iter().collect() }
    }
}

impl Runtime {
    /// The brief and findings of the workspace the runtime is on, as they read now.
    pub(super) fn workspace_view(
        vault: Option<&Arc<nypi_vault::tools::VaultStore>>,
        workspace: &Mutex<Option<String>>,
    ) -> Option<crate::prompt::TaskWorkspace> {
        let path = workspace.lock().unwrap().clone()?;
        let vault = vault?;
        let read = |name: &str| vault.read(&format!("{path}/{name}")).unwrap_or_default();
        Some(crate::prompt::TaskWorkspace {
            path: path.clone(),
            brief: read("brief.md"),
            findings: read("findings.md"),
        })
    }

    /// Bring the transcript's system prompt up to date (decision D40): a new session starts with
    /// a leading system message holding every section and tool; later, only sections that
    /// changed are appended as an update, so the cached head of the conversation stays the same.
    /// A session restored from before transcript prompts keeps the prompt in the request.
    pub(super) fn sync_transcript(&mut self) {
        let parts = self.prompt_parts.clone();
        let messages = &self.agent.messages;
        let update = if messages.is_empty() {
            Some(nypi_ai::SystemMessage {
                sections: nypi_ai::Sections(parts.sections.iter().map(|(n, t)| (n.clone(), Some(t.clone()))).collect()),
                tools_added: self.agent.config.tools.iter().map(|t| t.definition()).collect(),
                timestamp: nypi_ai::now_ms(),
                ..Default::default()
            })
        } else {
            prompt_update(messages, &parts)
        };
        let Some(update) = update else { return };
        record_prompt_update(&self.inspector, &update);
        let message = Message::System(update);
        if let Err(error) = self.session.lock().unwrap().append_message(message.clone()) {
            self.inspector.alert(Alert::new(AlertLevel::Error, format!("Session write failed: {error}")));
        }
        self.agent.messages.push(message);
    }

    pub fn refresh_system_prompt(&mut self) {
        if let Some(warning) = crate::prompt_book::PromptBook::new(&self.paths).own_error("worker") {
            self.inspector.alert(Alert::new(AlertLevel::Warning, warning));
        }
        self.prompt_parts = self.prompt_sources().parts();
        self.agent.config.system_prompt = self.prompt_parts.render();
    }

    pub(super) fn prompt_sources(&self) -> PromptSources {
        // The prompt names where the run works: the focus when there is one, else the place.
        let shown = match self.place.focus() {
            Some(crate::place::Focus { device: Some(device), folder }) => {
                let system = self.place.devices().into_iter().find(|known| known.name == device);
                Some(Shown {
                    folder: PathBuf::from(folder),
                    device,
                    system: system.map(|known| known.system).unwrap_or_default(),
                })
            }
            Some(_) => None,
            None => self.device.as_ref().map(|device| Shown {
                folder: PathBuf::from(self.place.folder()),
                device: device.clone(),
                system: self.place.report().identity.system,
            }),
        };
        PromptSources {
            settings: self.settings.clone(),
            paths: self.paths.clone(),
            cwd: self.working_folder(),
            shown,
            tool_names: self.tool_names.clone(),
            skills: self.skills.clone(),
            specialists: self.specialists.clone(),
            active_tasks: self.active_tasks.then(|| self.active_tasks_now()).flatten(),
            devices: self.devices_now(),
            vault: self.vault.clone(),
            workspace: self.workspace.clone(),
            campaign: self.campaign.clone(),
            place_context: self.place_context.clone(),
        }
    }

    /// The hub's other devices, for a runtime that can reach them.
    fn devices_now(&self) -> Option<String> {
        if !self.place.is_routed() {
            return None;
        }
        let this_computer = self.place.here_name().unwrap_or_else(|| "the hub's".to_string());
        crate::place::devices_section(&this_computer, &self.place.devices())
    }

    /// What else is being worked on at this moment, from the ledger.
    fn active_tasks_now(&self) -> Option<String> {
        let tasks: Vec<TaskRecord> = self.ledger.load().into_values().collect();
        crate::active_tasks::section(&tasks, &self.session_id(), chrono::Utc::now(), ledger::process_alive)
    }
}
