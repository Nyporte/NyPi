//! How a runtime is put together (decision D124). Every runtime stands on the same harness:
//! its home and settings, its session, the model catalog and the model it starts on, the
//! Inspector with the guard and the sandbox, its thread on the pulse bus, the ledger and the
//! hooks that write tool intents and citations, and the place its device tools run at. On that
//! harness each engine is fitted along a path of its own:
//!
//! - NyPi's own model (`Engine::Model`) gets everything it is given: the skills index, command
//!   tools, Lucia's own tools (memory and its valve, the vault, assets, `http_request`,
//!   `web_fetch`, `schedule`), the specialists and `delegate`, and MCP servers once connected.
//! - An ACP coding agent (`Engine::Acp`, decisions D109 to D111) holds its own prompt, tools,
//!   and context, and reaches NyPi only through the task's fabric: its runtime makes only what
//!   the fabric offers (the device tools, `on_device`, the vault, `http_request`), connects no
//!   MCP server, loads no skills or specialists, never compacts, and reads the catalog of the
//!   runtime it was made beside instead of loading one.

use super::*;

/// What a runtime's turns run on, chosen when it is made (decision D124).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    /// NyPi's own agent loop on a model of the catalog.
    #[default]
    Model,
    /// An ACP coding agent (decisions D109, D110), installed with `Runtime::use_acp_agent`
    /// once the run's focus is known.
    Acp,
}

impl Engine {
    /// Whether a runtime of this engine makes the tool named `name` in `settings.tools`. An ACP
    /// agent reaches NyPi's tools only through the task's fabric, which offers the device tools
    /// (with `on_device`), the vault, and `http_request` (`fabric.rs`).
    fn makes(self, name: &str) -> bool {
        match self {
            Engine::Model => true,
            Engine::Acp => crate::place::DEVICE_TOOLS.contains(&name) || ["vault", "http_request"].contains(&name),
        }
    }
}

/// Memories embedded in the background when a runtime starts; `nypi memory reembed` does the rest.
const BACKFILL_PER_START: usize = 200;

/// The models `patterns` name, in order, each once, with the patterns that name none (Pi's
/// `resolveModelScopeFromModels`). A glob matches `provider/id` or the bare id, ignoring case;
/// a pattern without one names a model as `--model` does. A `:level` suffix sets the model's
/// thinking level.
pub(super) fn resolve_model_scope(
    patterns: &[String],
    registry: &ModelRegistry,
) -> (Vec<(Model, Option<ThinkingLevel>)>, Vec<String>) {
    let mut scope: Vec<(Model, Option<ThinkingLevel>)> = Vec::new();
    let mut unmatched = Vec::new();
    for pattern in patterns {
        let (base, level) = match pattern.rsplit_once(':') {
            Some((base, suffix)) if ThinkingLevel::parse(suffix).is_some() => (base, ThinkingLevel::parse(suffix)),
            _ => (pattern.as_str(), None),
        };
        let matches: Vec<Model> = if base.contains(['*', '?', '[']) && registry.find(base).is_none() {
            let Ok(glob) = globset::GlobBuilder::new(base).case_insensitive(true).build() else { continue };
            let glob = glob.compile_matcher();
            registry.all().iter().filter(|m| glob.is_match(m.reference()) || glob.is_match(&m.id)).cloned().collect()
        } else {
            registry.find(base).cloned().into_iter().collect()
        };
        if matches.is_empty() {
            unmatched.push(pattern.clone());
        }
        for model in matches {
            if !scope.iter().any(|(m, _)| m.provider == model.provider && m.id == model.id) {
                scope.push((model, level));
            }
        }
    }
    (scope, unmatched)
}

/// Gives every finished tool result its reference (`[t7]`), which the model cites.
struct CitationObserver {
    index: Arc<Mutex<crate::citations::CitationIndex>>,
}

#[async_trait]
impl ToolObserver for CitationObserver {
    async fn finished(&self, call: &ToolCall, arguments: &serde_json::Value, mut output: ToolOutput) -> ToolOutput {
        let summary = call_summary(&call.name, arguments);
        let reference = self.index.lock().unwrap().assign(&call.id, &call.name, summary, output.is_error);
        crate::citations::mark(&mut output.content, &reference);
        output
    }
}

/// Writes tool intents to the ledger after the Inspector allowed them and before they run, and
/// their completion after (decision D22).
struct TaskObserver {
    run: Arc<Mutex<RunState>>,
    ledger: Arc<Ledger>,
    task: Arc<Mutex<Option<TaskId>>>,
    inspector: Arc<Inspector>,
}

impl TaskObserver {
    fn write(&self, event: impl FnOnce(TaskId) -> LedgerEvent) {
        let Some(task) = self.task.lock().unwrap().clone() else { return };
        if let Err(error) = self.ledger.append(&event(task)) {
            self.inspector.alert(Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
        }
    }
}

#[async_trait]
impl ToolObserver for TaskObserver {
    async fn started(&self, call: &ToolCall, arguments: &serde_json::Value) {
        let summary: String = call_summary(&call.name, arguments).chars().take(200).collect();
        self.write(|task| LedgerEvent::ToolStarted {
            task,
            at: ledger::now(),
            call_id: call.id.clone(),
            tool: call.name.clone(),
            summary,
        });
    }

    async fn finished(&self, call: &ToolCall, _arguments: &serde_json::Value, output: ToolOutput) -> ToolOutput {
        self.write(|task| LedgerEvent::ToolFinished {
            task,
            at: ledger::now(),
            call_id: call.id.clone(),
            is_error: output.is_error,
            schedule: (call.name == "schedule" && !output.is_error)
                .then(|| crate::tools::schedule::ScheduleTool::added(&output))
                .flatten()
                .map(|id| crate::ledger::CreatedSchedule {
                    round: self.run.lock().unwrap().request.round,
                    id: id.into(),
                }),
        });
        output
    }
}

/// What every runtime stands on, whatever its engine.
struct Harness {
    paths: Paths,
    cwd: PathBuf,
    settings: Settings,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    registry: ModelRegistry,
    session: SessionStore,
    restored: Vec<Message>,
    model: Model,
    thinking: ThinkingLevel,
    protected: Arc<crate::protected::Protected>,
    sandbox: crate::sandbox::Sandbox,
    inspector: Arc<Inspector>,
    alerts: mpsc::UnboundedReceiver<Alert>,
    bus: PulseBus,
    ledger: Arc<Ledger>,
    task: Arc<Mutex<Option<TaskId>>>,
    citations: Arc<Mutex<crate::citations::CitationIndex>>,
    /// The device the place is on, when it is not this computer.
    device: Option<String>,
    /// The hub's flag for a move, given in the options or the runtime's own.
    handing_over: HandingOver,
    /// The list its reflections, and those of the specialists it delegates to, are kept in.
    reflections: crate::reflection::Reflections,
}

/// What an engine is fitted with on the harness: its tools, where they run, and the parts of
/// Lucia's own it uses.
struct Fitting {
    skills: Vec<Skill>,
    tool_names: Vec<String>,
    tools: Vec<Arc<dyn nypi_agent::Tool>>,
    quiet_reads: Vec<Arc<dyn nypi_agent::Tool>>,
    place: Arc<crate::place::Place>,
    valve: Option<crate::valve::MemoryValve>,
    vault: Option<Arc<nypi_vault::store::VaultStore>>,
    specialists: Vec<crate::specialist::Specialist>,
    roster: Option<Arc<std::sync::RwLock<Vec<crate::specialist::Specialist>>>>,
    delegate_tool: Option<Arc<dyn nypi_agent::Tool>>,
}

/// A place, the agent's tools of it, and the device reads kept apart for chat.
type Placed = (Arc<crate::place::Place>, Vec<Arc<dyn nypi_agent::Tool>>, Vec<Arc<dyn nypi_agent::Tool>>);

/// The tools wanted of a place, by name, before they are made.
struct DeviceTools {
    /// What the agent is given, in order: device tools, command tools, and Lucia's own
    /// file-backed tools (`self_prompt`, `goals`).
    tool_names: Vec<String>,
    /// What `--tools` or the settings asked for, before the device tools of another device left.
    wanted: Vec<String>,
    /// The device reads the agent was not given, kept for chat's reads (decision D84).
    quiet: Vec<String>,
    /// The command tools this computer's node offers, by name (decision D129).
    command: std::collections::BTreeMap<String, crate::tools::command::CommandToolConfig>,
}

impl Runtime {
    pub fn new(options: RuntimeOptions) -> anyhow::Result<Self> {
        let harness = Harness::open(&options)?;
        let fitting = match options.engine {
            Engine::Model => Fitting::for_model(&harness, &options),
            Engine::Acp => Fitting::for_acp(&harness, &options),
        };
        Runtime::finish(harness, fitting, options)
    }

    /// The vault, opened once for all the runtimes of a process that use it (decision D120): each
    /// task's runtime opened its own, reading the whole index and hashing every note again, and kept
    /// its own copy of the index in memory. Kept while any runtime holds it, and let go with the
    /// last (decision D124).
    fn shared_vault(
        root: &std::path::Path,
        embeddings: Option<Arc<nypi_ai::embeddings::Embeddings>>,
    ) -> Result<Arc<nypi_vault::store::VaultStore>, nypi_vault::vault::VaultError> {
        // By the root's real path: two spellings of one vault are one store, never two indexes.
        let key = (nypi_vault::home::real_path(root), embeddings.is_some());
        OPEN_VAULTS.get_or_try_insert_with(key, || {
            nypi_vault::store::VaultStore::open(root, embeddings.as_ref().map(crate::embedding::for_stores))
        })
    }
}

/// The vaults runtimes of this process hold open, by root and whether they are embedded.
static OPEN_VAULTS: crate::shared::SharedByKey<(PathBuf, bool), nypi_vault::store::VaultStore> =
    crate::shared::SharedByKey::new();

/// Whether a runtime of this process holds the vault at `root` open now.
#[cfg(test)]
pub(super) fn vault_held(root: &std::path::Path, embedded: bool) -> bool {
    OPEN_VAULTS.holds(&(nypi_vault::home::real_path(root), embedded))
}

/// When the files that make a folder's configuration last changed: the trust store, the
/// settings, and the skill and specialist folders, NyPi's own and the folder's.
pub(super) fn folder_fingerprint(
    paths: &Paths,
    cwd: &std::path::Path,
) -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    [
        paths.home.join("trust.json"),
        paths.settings(),
        paths.skills(),
        paths.home.join("specialists"),
        cwd.join(".nypi").join("settings.json"),
        cwd.join(".nypi").join("skills"),
        cwd.join(".nypi").join("specialists"),
        cwd.join(".agents").join("skills"),
    ]
    .into_iter()
    .map(|path| {
        let changed = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        (path, changed)
    })
    .collect()
}

impl Harness {
    /// The settings, the session, the model, the Inspector, the bus, and the ledger.
    fn open(options: &RuntimeOptions) -> anyhow::Result<Harness> {
        let paths = options.paths.clone().unwrap_or_else(Paths::discover);
        let cwd = options.cwd.clone();
        let mut settings = Settings::load(&paths, &cwd)?;
        let live_settings = options
            .live_settings
            .clone()
            .unwrap_or_else(|| Arc::new(crate::live_settings::LiveSettings::new(&paths, &cwd, &settings)));
        if let Some(name) = &options.agent_name {
            settings.agent_name = name.clone();
        }
        if let Some(models) = &options.models {
            settings.enabled_models = models.clone();
        }
        if let Some(extra) = options.append_prompt.as_deref().filter(|s| !s.trim().is_empty()) {
            let joined = match settings.append_system_prompt.take() {
                Some(existing) if !existing.trim().is_empty() => format!("{existing}\n\n{extra}"),
                _ => extra.to_string(),
            };
            settings.append_system_prompt = Some(joined);
        }
        if options.engine == Engine::Acp {
            // The agent keeps its own context and uses its own tools and the fabric (D111).
            settings.compaction.enabled = false;
            settings.mcp_servers.clear();
        }
        settings.use_env_files(&paths);
        // The catalog of the runtime this one was made beside, when there is one: read once.
        let mut registry = match &options.registry {
            Some(registry) => registry.clone(),
            None => ModelRegistry::load(&paths.models())?,
        };
        if let Some(model) = options.extra_model.clone() {
            registry.ensure(model);
        }

        let mut session = match &options.session {
            SessionMode::New => SessionStore::create(&paths.sessions(), &cwd),
            SessionMode::Ephemeral => SessionStore::ephemeral(&cwd),
            SessionMode::Open(path) => SessionStore::open(path)?,
            SessionMode::Primary => SessionStore::primary(&paths.sessions(), &cwd)?,
            SessionMode::Continue => match SessionStore::most_recent(&paths.sessions(), &cwd) {
                Some(path) => SessionStore::open(&path)?,
                None => SessionStore::create(&paths.sessions(), &cwd),
            },
        };
        session.scrub_with(crate::shared::live_scrubber(&paths.home));
        let restored = session.context();

        // As in Pi, the user's new session without a chosen model starts in the scope: on the
        // default model when the scope holds it, else on the scope's first usable model. A
        // specialist or delegated runtime keeps the default model; the scope is for cycling.
        let own = options.agent_name.is_none() && options.parent_task.is_none();
        let scope_start = if own && options.model.is_none() && restored.model.is_none() {
            let auth = nypi_ai::auth::AuthSnapshot::read(&paths.auth());
            let (scope, _) = resolve_model_scope(&settings.enabled_models, &registry);
            let usable: Vec<_> = scope.into_iter().filter(|(m, _)| auth.model_key(m).is_some()).collect();
            let default = settings.default_model.as_deref().and_then(|r| registry.find(r));
            let in_scope = |m: &Model| default.is_some_and(|d| d.provider == m.provider && d.id == m.id);
            usable.iter().find(|(m, _)| in_scope(m)).or(usable.first()).cloned()
        } else {
            None
        };
        let model_ref = options
            .model
            .clone()
            .or(restored.model.clone())
            .or(scope_start.as_ref().map(|(m, _)| m.reference()))
            .or(settings.default_model.clone())
            .ok_or_else(|| {
                anyhow!(
                    "No model selected. Pass --model provider/id or set \"defaultModel\" in {}",
                    paths.settings().display()
                )
            })?;
        let model = registry.find(&model_ref).cloned().ok_or_else(|| anyhow!("Unknown model: {model_ref}"))?;
        let thinking = options
            .thinking
            .or_else(|| restored.thinking_level.as_deref().and_then(ThinkingLevel::parse))
            .or_else(|| scope_start.as_ref().and_then(|(_, level)| *level))
            .or_else(|| ThinkingLevel::parse(&settings.default_thinking))
            .map(|level| model.clamp_thinking(level))
            .unwrap_or_default();

        // What tools are kept away from, enforced twice: by the guard on tool arguments, and by
        // the operating system on every subprocess a tool starts (decision D62).
        let protected = Arc::new(crate::protected::Protected::new(&paths, &settings.env_files));
        let (sandbox, sandbox_problem) = crate::sandbox::Sandbox::detect(&settings.sandbox, &protected);
        // Where the sandbox mounts over what exists (Linux), this folder's own `.nypi` is covered too.
        let sandbox = sandbox.in_folder(&cwd);

        let (alert_tx, alerts) = mpsc::unbounded_channel();
        // The guard resolves a tool's paths against the folder the tools work in. At another
        // device that folder is the device's, and what is protected there is the device's own
        // guard's to say (its node's gate); this one still refuses what is never acceptable.
        let guarded = options.place.as_ref().map_or_else(|| cwd.clone(), |place| PathBuf::from(&place.folder));
        let mut guard =
            crate::inspector::Guard::new(&paths, &guarded, (*protected).clone(), sandbox.judges_every_path());
        if let Some(place) = &options.place {
            guard = guard.at_device(place.node.report().identity.home.map(PathBuf::from));
        }
        let inspector = Arc::new(Inspector::new(&paths, &session.header.id, &settings.approval, alert_tx, guard));
        if let Some(why) = sandbox_problem {
            let message = format!(
                "The tool sandbox is not available ({why}), so NyPi's own folders are protected only by checks on \
                 what commands say, which a shell can get around. Set \"sandbox\": \"off\" to silence this."
            );
            inspector.alert(Alert::new(AlertLevel::Warning, message));
        }
        if !settings.untrusted_project.is_empty() {
            let message = format!(
                "This folder's own NyPi configuration ({}) was not loaded, because you have not trusted the folder. \
                 It can add programs as tools and start MCP servers. To load it: nypi trust yes",
                settings.untrusted_project.join(", ")
            );
            inspector.alert(Alert::new(AlertLevel::Warning, message));
        }
        if !settings.unpinned_project.is_empty() {
            let message = super::unpinned_alert(&cwd, &settings.unpinned_project);
            inspector.alert(Alert::new(AlertLevel::Warning, message));
        }
        if !settings.ignored_project.is_empty() {
            let message = format!(
                "This folder's .nypi/settings.json sets what only your own settings may ({}); that was left out.",
                settings.ignored_project.join(", ")
            );
            inspector.alert(Alert::new(AlertLevel::Warning, message));
        }
        for pattern in resolve_model_scope(&settings.enabled_models, &registry).1 {
            inspector.alert(Alert::new(AlertLevel::Warning, format!("No models match pattern \"{pattern}\"")));
        }
        // One bus per hub, each thread on a handle of its own; a runtime nobody gave a handle
        // is a hub of one thread.
        // A root handle is the hub's, never a thread's: this runtime's end must not end the bus.
        let scope = options.cwd.display().to_string();
        let bus = match options.pulses.clone() {
            Some(bus) if bus.thread().is_some() => bus,
            Some(bus) => bus.scoped(&scope),
            None => PulseBus::new().scoped(&scope),
        };
        bus.tap(inspector.clone());
        let ledger = Arc::new(Ledger::new(paths.ledger()));
        let citations = Arc::new(Mutex::new(crate::citations::CitationIndex::from_messages(&restored.messages)));
        let device = options.place.as_ref().map(|place| place.node.report().identity.name);
        Ok(Harness {
            paths,
            cwd,
            settings,
            live_settings,
            registry,
            session,
            restored: restored.messages,
            model,
            thinking,
            protected,
            sandbox,
            inspector,
            alerts,
            bus,
            ledger,
            task: Arc::new(Mutex::new(None)),
            citations,
            device,
            handing_over: options.handing_over.clone().unwrap_or_default(),
            reflections: options.reflections.clone().unwrap_or_default(),
        })
    }

    /// The device tools wanted of the tools `engine` makes, with the reads chat uses whatever the
    /// worker is given (decision D84).
    fn device_tools(&self, options: &RuntimeOptions, engine: Engine) -> DeviceTools {
        let mut tool_names = options.tools.clone().unwrap_or_else(|| self.settings.tools.clone());
        tool_names.retain(|name| engine.makes(name));
        // On another device, that device's node offers the device tools; none are made here.
        let wanted = tool_names.clone();
        if options.place.is_some() {
            tool_names.retain(|name| !crate::place::DEVICE_TOOLS.contains(&name.as_str()));
        }
        // Chat reads files on the devices whatever the worker is given (decision D84): the read
        // tools are always offered by the node, and those the worker was not given are kept apart.
        let quiet: Vec<String> = match &options.place {
            None => crate::introspect::DEVICE_READS
                .iter()
                .filter(|name| !tool_names.iter().any(|wanted| wanted == *name))
                .map(|name| name.to_string())
                .collect(),
            Some(_) => Vec::new(),
        };
        DeviceTools { tool_names, wanted, quiet, command: Default::default() }
    }

    /// This computer as a node (decision D129): one for the runtime's own folder and every other
    /// folder here, offering `tools` and `command`, judged by this machine's guard.
    fn local_node(
        &self,
        options: &RuntimeOptions,
        tools: Vec<String>,
        command: std::collections::BTreeMap<String, crate::tools::command::CommandToolConfig>,
    ) -> Arc<dyn nypi_node::NodeLink> {
        let (node, errors) = crate::device::local_node(crate::device::LocalNode {
            paths: self.paths.clone(),
            sandbox: self.sandbox.clone(),
            protected: self.protected.clone(),
            tools,
            command_tools: command,
            shape_folder: self.cwd.clone(),
            harnesses: options.harness_host.clone(),
            name: None,
        });
        for error in errors {
            self.inspector.alert(Alert::new(AlertLevel::Warning, error));
        }
        Arc::new(node)
    }

    /// The place the device tools run at, and the agent's tools of it in the order `made`
    /// names them (with Lucia's own file-backed tools among them): this computer's node, or
    /// another device's, routed when the hub's devices are known. The read tools the worker was
    /// not given are returned apart, for chat alone.
    fn place(&self, options: &RuntimeOptions, made: &mut DeviceTools) -> Placed {
        let (paths, inspector, task) = (&self.paths, &self.inspector, &self.task);
        let own = crate::tools::create_own_tools(
            &made.tool_names,
            &paths.self_prompt(&self.settings.agent_name),
            &paths.goals(),
        );
        let in_order = |names: &[String], at_place: Vec<Arc<dyn nypi_agent::Tool>>| -> Vec<Arc<dyn nypi_agent::Tool>> {
            names
                .iter()
                .filter_map(|name| at_place.iter().chain(&own).find(|tool| tool.definition().name == *name).cloned())
                .collect()
        };
        // The device's tools are its node's; the agent calls them through the place (D67,
        // part 5). Lucia's own stay with the runtime.
        let (place, mut tools, quiet) = match options.place.clone() {
            None => {
                let device: Vec<String> = made
                    .tool_names
                    .iter()
                    .chain(&made.quiet)
                    .filter(|name| crate::place::DEVICE_TOOLS.contains(&name.as_str()))
                    .cloned()
                    .collect();
                let node = self.local_node(options, device, std::mem::take(&mut made.command));
                let place = crate::place::Place::local(&self.cwd, node, task.clone());
                let tools = in_order(&made.tool_names, place.tools(&made.tool_names));
                let quiet = place.tools(&made.quiet);
                (place, tools, quiet)
            }
            Some(remote) => {
                let (place, declared) = crate::place::Place::remote(remote.node, &remote.folder, task.clone());
                let mut offered = Vec::new();
                let mut quiet = Vec::new();
                for tool in declared {
                    // A computer's tools are offered as this machine's would be (settings,
                    // `--tools`); what only that device has (a phone's) is offered as declared.
                    let name = tool.definition().name;
                    let known = crate::place::DEVICE_TOOLS.contains(&name.as_str());
                    if !known || made.wanted.contains(&name) {
                        made.tool_names.push(name);
                        offered.push(tool);
                    } else if crate::introspect::DEVICE_READS.contains(&name.as_str()) {
                        // Kept for chat's reads, like a local node's.
                        quiet.push(tool);
                    }
                }
                let tools = in_order(&made.tool_names, offered);
                (place, tools, quiet)
            }
        };
        // With the hub's devices the place is routed (decision D79): it follows the focus of
        // each run, and a call may name another device. This computer is then a node for any
        // folder, under this machine's own rules.
        let place = match options.devices.clone() {
            None => place,
            Some(devices) => {
                // A place here is this computer's node already; one elsewhere gets it.
                let here = options.place.is_some().then(|| {
                    let device: Vec<String> = crate::place::DEVICE_TOOLS.iter().map(|name| name.to_string()).collect();
                    self.local_node(options, device, Default::default())
                });
                let given = tools.len();
                let mut all: Vec<Arc<dyn nypi_agent::Tool>> = tools.drain(..).chain(quiet).collect();
                let (place, on_device) = place.routed(&mut all, devices, here);
                let quiet = all.split_off(given);
                tools = all;
                if !made.tool_names.iter().any(|name| name == crate::place::ON_DEVICE) {
                    made.tool_names.push(crate::place::ON_DEVICE.to_string());
                    tools.push(on_device);
                }
                let judged = place.clone();
                inspector.set_router(Arc::new(move |focus, tool, arguments| judged.judged(focus, tool, arguments)));
                return (place, tools, quiet);
            }
        };
        (place, tools, quiet)
    }

    /// Lucia's own tools among those wanted (decision D77): memory and its valve, the vault,
    /// assets, `http_request`, `web_fetch`, and `schedule`. They are hers, not a device's: they
    /// stay with the runtime wherever the thread's place is.
    fn own_tools(
        &self,
        options: &RuntimeOptions,
        place: &Arc<crate::place::Place>,
        tool_names: &[String],
        tools: &mut Vec<Arc<dyn nypi_agent::Tool>>,
    ) -> (Option<crate::valve::MemoryValve>, Option<Arc<nypi_vault::store::VaultStore>>) {
        let (paths, settings, inspector) = (&self.paths, &self.settings, &self.inspector);
        let mut valve = None;
        let wants = |name: &str| tool_names.iter().any(|t| t == name);
        // One set of embedding sources for memory and the vault: the same model loaded once.
        let embeddings = if wants("memory") || wants("vault") {
            let (embeddings, skipped) = settings.memory.embeddings(paths);
            if !skipped.is_empty() {
                inspector.record("memory", json!({ "embeddingSourcesSkipped": skipped }));
            }
            embeddings.map(Arc::new)
        } else {
            None
        };
        if wants("memory") {
            let store = Arc::new(crate::memory::MemoryStore::new(paths.memory()));
            if let Some(embeddings) = &embeddings
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                // Cover memories that have no vector from the active source yet (decision D33).
                let (embeddings, store, inspector) = (embeddings.clone(), store.clone(), inspector.clone());
                handle.spawn(async move {
                    match store.backfill(&crate::embedding::StoreEmbeddings(embeddings), BACKFILL_PER_START).await {
                        Ok(0) => {}
                        Ok(count) => inspector.record("memory", json!({ "embedded": count })),
                        Err(error) => inspector.record("memory", json!({ "backfillError": format!("{error:#}") })),
                    }
                });
            }
            valve = Some(crate::valve::MemoryValve::new(
                store.clone(),
                embeddings.clone(),
                settings.memory.weights.clone(),
                settings.memory.valve.clone(),
            ));
            tools.push(Arc::new(crate::tools::memory::MemoryTool {
                store,
                embeddings: embeddings.clone(),
                weights: settings.memory.weights.clone(),
                agent: settings.agent_name.clone(),
                session: self.session.header.id.clone(),
                task: self.task.clone(),
            }));
        }
        let mut vault = None;
        if wants("vault") {
            match Runtime::shared_vault(&paths.vault(), embeddings.clone()) {
                Ok(store) => {
                    tools.extend(crate::tools::vault::vault_tools(&store, &self.protected, &self.cwd));
                    vault = Some(store);
                }
                Err(error) => {
                    inspector.alert(Alert::new(AlertLevel::Warning, format!("The vault could not be opened: {error}")));
                }
            }
        }
        if wants("assets") {
            let registry = Arc::new(nypi_vault::assets::AssetRegistry::new(paths.assets()));
            tools.push(Arc::new(crate::tools::assets::AssetTool { registry }));
        }
        if wants("http_request") {
            tools.push(Arc::new(crate::tools::http_request::HttpRequestTool::new(paths.home.clone(), None)));
        }
        if wants("web_fetch") {
            let scrubber = crate::shared::live_scrubber(&paths.home);
            tools.push(Arc::new(crate::tools::web_fetch::WebFetchTool::for_worker(scrubber)));
        }
        if wants("schedule") {
            tools.push(Arc::new(crate::tools::schedule::ScheduleTool {
                store: Arc::new(
                    crate::schedule::ScheduleStore::new(paths.schedules()).with_devices(options.devices.clone()),
                ),
                agent: settings.agent_name.clone(),
                cwd: self.cwd.clone(),
                remote: options.place.as_ref().map(|place| crate::place::DeviceFolder {
                    device: place.node.report().identity.name,
                    folder: place.folder.clone(),
                }),
                place: place.is_routed().then(|| place.clone()),
            }));
        }
        (valve, vault)
    }
}

impl Fitting {
    /// NyPi's own model: every tool it is given, the skills, command tools, and specialists.
    fn for_model(harness: &Harness, options: &RuntimeOptions) -> Fitting {
        let (paths, settings, cwd, inspector) = (&harness.paths, &harness.settings, &harness.cwd, &harness.inspector);
        let extra_skill_dirs: Vec<PathBuf> = settings.skill_paths.iter().map(|p| expand_home(p)).collect();
        // A folder's own skills, like its settings, load only when the user trusts it (D61).
        let project = settings.untrusted_project.is_empty().then_some(cwd.as_path());
        let project = project.filter(|cwd| crate::trust::TrustStore::new(paths).resolve(cwd).is_trusted());
        // A skill is read with `read`, which at another device runs there, where this computer's
        // skill files are not: the index is offered only where the tools can open it.
        let skills = match &options.place {
            None => load_skills(&default_skill_dirs(&paths.skills(), project, &extra_skill_dirs)),
            Some(_) => Vec::new(),
        };
        let mut made = harness.device_tools(options, Engine::Model);
        // An explicit --tools list restricts command tools too (read-only runs stay read-only).
        // Command tools are this machine's settings, offered by its node: not at another device.
        if options.place.is_none() {
            for (name, config) in settings.command_tools.iter().filter(|(_, config)| !config.disabled) {
                if options.tools.as_ref().is_none_or(|only| only.contains(name)) {
                    if !made.tool_names.contains(name) {
                        made.tool_names.push(name.clone());
                    }
                    made.command.insert(name.clone(), config.clone());
                }
            }
        }
        let (place, mut tools, quiet_reads) = harness.place(options, &mut made);
        let mut tool_names = made.tool_names;
        // A command tool its node could not make is not offered.
        tool_names.retain(|name| {
            !settings.command_tools.contains_key(name) || tools.iter().any(|tool| tool.definition().name == *name)
        });
        let (valve, vault) = harness.own_tools(options, &place, &tool_names, &mut tools);
        let (specialists, specialist_errors) = crate::specialist::load_all(paths, cwd);
        for error in specialist_errors {
            inspector.alert(Alert::new(AlertLevel::Warning, format!("Specialist profile skipped: {error}")));
        }
        let wants_delegate = options.tools.as_ref().is_none_or(|only| only.iter().any(|t| t == "delegate"));
        let device = harness.device.as_ref();
        // A specialist would work in this machine's stand-in folder, not at the device: not offered there yet.
        let specialists =
            if options.no_delegation || !wants_delegate || device.is_some() { Vec::new() } else { specialists };
        let mut roster = None;
        let mut delegate_tool: Option<Arc<dyn nypi_agent::Tool>> = None;
        // A routed runtime may meet specialists at a folder of a device (decision D83): its
        // tool is made now, and offered whenever the roster has someone in it.
        let offers = !options.no_delegation && wants_delegate && device.is_none();
        if offers && (!specialists.is_empty() || place.is_routed()) {
            let shared = Arc::new(std::sync::RwLock::new(specialists.clone()));
            roster = Some(shared.clone());
            // What a specialist shares with this runtime, as a task's runtime shares it (decision D156).
            let beside = super::beside::Beside {
                model: harness.model.reference(),
                bus: harness.bus.clone(),
                live_settings: harness.live_settings.clone(),
                handing_over: harness.handing_over.clone(),
                registry: harness.registry.clone(),
                reflections: harness.reflections.clone(),
            };
            let made_from = RuntimeOptions { paths: Some(paths.clone()), ..options.clone() };
            let tool: Arc<dyn nypi_agent::Tool> = Arc::new(crate::delegate::DelegateTool {
                cwd: cwd.clone(),
                specialists: shared,
                task: harness.task.clone(),
                inspector: inspector.clone(),
                place: place.is_routed().then(|| place.clone()),
                beside: beside.template(&made_from, ""),
            });
            delegate_tool = Some(tool.clone());
            if !specialists.is_empty() {
                tools.push(tool);
                if !tool_names.iter().any(|t| t == "delegate") {
                    tool_names.push("delegate".into());
                }
            }
        }
        Fitting { skills, tool_names, tools, quiet_reads, place, valve, vault, specialists, roster, delegate_tool }
    }

    /// An ACP coding agent: what the task's fabric offers it, and nothing only NyPi's own model
    /// uses (decision D124).
    fn for_acp(harness: &Harness, options: &RuntimeOptions) -> Fitting {
        let mut made = harness.device_tools(options, Engine::Acp);
        let (place, mut tools, quiet_reads) = harness.place(options, &mut made);
        let tool_names = made.tool_names;
        let (valve, vault) = harness.own_tools(options, &place, &tool_names, &mut tools);
        Fitting {
            skills: Vec::new(),
            tool_names,
            tools,
            quiet_reads,
            place,
            valve,
            vault,
            specialists: Vec::new(),
            roster: None,
            delegate_tool: None,
        }
    }
}

impl Runtime {
    /// The agent on the harness and its fitting, the approval reviewer, the portrait, and the
    /// link to the board.
    fn finish(harness: Harness, fitting: Fitting, options: RuntimeOptions) -> anyhow::Result<Runtime> {
        let Harness {
            paths,
            cwd,
            settings,
            live_settings,
            registry,
            session,
            restored,
            model,
            thinking,
            sandbox,
            inspector,
            alerts,
            bus,
            ledger,
            task,
            citations,
            device,
            handing_over,
            reflections,
            ..
        } = harness;
        let run = Arc::default();
        let task_observer = Arc::new(TaskObserver {
            run: Arc::clone(&run),
            ledger: ledger.clone(),
            task: task.clone(),
            inspector: inspector.clone(),
        });
        let config = AgentConfig {
            api_key: resolve_model_key(&model, &paths.auth()),
            model,
            thinking,
            system_prompt: String::new(),
            tools: fitting.tools,
            // The Inspector decides; only calls it lets through are recorded as intents.
            gates: vec![inspector.clone() as Arc<dyn nypi_agent::ToolGate>],
            // It scrubs every result first, so the ledger, the citations, and whatever follows
            // see it scrubbed (decision D125).
            observers: vec![
                inspector.clone() as Arc<dyn ToolObserver>,
                task_observer,
                Arc::new(CitationObserver { index: citations.clone() }),
            ],
            // Installed once the runtime exists: it compacts the runtime's session.
            turn_hooks: None,
            stream_fn: options.stream_fn.clone().unwrap_or_else(default_stream_fn),
            tool_execution: ExecutionMode::Parallel,
            max_tokens: None,
            temperature: None,
            session_id: Some(session.header.id.clone()),
        };
        // The approval reviewer (decision D109) runs on its own model when one is named, else on
        // the Planning model, else on the Work model, as the settings say at each request
        // (decision D126); on the runtime's own model when no setting names one.
        {
            let (fallback, fallback_key) = (config.model.clone(), config.api_key.clone());
            inspector.set_guardian(Arc::new(crate::guardian::Guardian::new(crate::guardian::GuardianSetup {
                settings: settings.approval.guardian.clone(),
                registry: registry.clone(),
                stream_fn: config.stream_fn.clone(),
                paths: paths.clone(),
                live: live_settings.clone(),
                fallback,
                fallback_key,
                retry: settings.retry.clone(),
            })));
        }
        let parent_task = options
            .parent_task
            .clone()
            .or_else(|| std::env::var(crate::ledger::PARENT_TASK_ENV).ok().filter(|v| !v.is_empty()).map(TaskId));
        // The portrait is of the user, so only the agent the user talks to keeps it, not a
        // specialist working on a delegated task or a pool task's runtime beside it (each would
        // hear the user's messages on the bus and look at them again).
        let portrait = (parent_task.is_none()
            && options.agent_name.is_none()
            && !options.beside
            && settings.portrait.mode != crate::portrait::PortraitMode::Off)
            .then(|| {
                let model = settings
                    .portrait
                    .model
                    .as_deref()
                    .and_then(|r| registry.find(r).cloned())
                    .unwrap_or_else(|| config.model.clone());
                let api_key = if model == config.model {
                    config.api_key.clone()
                } else {
                    resolve_model_key(&model, &paths.auth())
                };
                Arc::new(crate::portrait::PortraitKeeper::new(
                    &bus,
                    crate::portrait::KeeperOptions {
                        portrait: Arc::new(crate::portrait::Portrait::new(paths.portrait())),
                        settings: settings.portrait.clone(),
                        model,
                        stream_fn: config.stream_fn.clone(),
                        api_key,
                        retry: settings.retry.clone(),
                        session: session.header.id.clone(),
                        inspector: inspector.clone(),
                        scrubber: crate::shared::live_scrubber(&paths.home),
                        prompts: crate::prompt_book::PromptBook::new(&paths),
                        pick: Some(crate::live_settings::picker(
                            live_settings.clone(),
                            registry.clone(),
                            crate::live_settings::SlotId::Portrait,
                        )),
                    },
                ))
            });
        let owner = settings.agent_name.to_lowercase();
        let folder_seen = folder_fingerprint(&paths, &cwd);
        let engine = options.engine;
        let mut runtime = Runtime {
            agent: Agent::new(config, restored),
            driver: Driver::Model,
            remaining_executors: Default::default(),
            paths,
            settings,
            cwd,
            registry,
            skills: fitting.skills,
            session: Arc::new(Mutex::new(session)),
            inspector,
            alerts: Some(alerts),
            tool_names: fitting.tool_names,
            mcp: Vec::new(),
            sandbox,
            mcp_prompts: Vec::new(),
            thread_end: ThreadEnd(bus.clone()),
            bus,
            place: fitting.place,
            quiet_reads: fitting.quiet_reads,
            channel: "cli".into(),
            owner,
            ledger,
            task,
            specialists: fitting.specialists,
            vault: fitting.vault,
            roster: fitting.roster,
            delegate_tool: fitting.delegate_tool,
            folder_seen,
            live_settings,
            live_cursor: Default::default(),
            thread_models: None,
            handing_over,
            citations,
            reflections,
            changed: RunChanges::default(),
            valve: fitting.valve,
            portrait,
            prompt_parts: Default::default(),
            retry: RetryState::default(),
            turn_run: Arc::default(),
            stuck: Arc::default(),
            board: None,
            parent_task,
            active_tasks: options.active_tasks,
            device,
            run,
            made_from: options,
            observing: false,
            engine,
            runs_on: RunsOn::default(),
        };
        runtime.note_runs_on();
        let handle = runtime.agent.handle();
        handle.steering.set_mode(runtime.settings.steering_mode);
        handle.follow_up.set_mode(runtime.settings.follow_up_mode);
        // A board this process hosts hears of the runtime (decision D127); without one, nothing.
        let board = crate::board_link::BoardLink::start(crate::board_link::LinkParts {
            home: runtime.paths.home.clone(),
            card: crate::board_link::RunCard {
                front_end: runtime.input().channel().to_string(),
                agent: runtime.settings.agent_name.clone(),
                model: runtime.agent.config.model.reference(),
                context_window: runtime.agent.config.model.context_window,
                cwd: runtime.cwd.display().to_string(),
                task: None,
            },
            agent: runtime.agent.handle(),
            input: runtime.input(),
            inspector: runtime.inspector.clone(),
        });
        if let Some(board) = &board {
            runtime.bus.tap(board.clone());
        }
        runtime.board = board;
        runtime.agent.config.turn_hooks =
            Some(Arc::new(TurnPreparation { compactor: runtime.compactor(), run: runtime.turn_run.clone() }));
        runtime.refresh_system_prompt();
        if runtime.session.lock().unwrap().context().model.is_none() {
            let model = runtime.agent.config.model.clone();
            runtime.session.lock().unwrap().append_model_change(&model.provider, &model.id)?;
        }
        Ok(runtime)
    }

    /// What this runtime's turns run on.
    pub fn engine(&self) -> Engine {
        self.engine
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home whose settings start an MCP server and give the worker its usual tools (the vault
    /// and `http_request` among them), with a skill to index.
    fn home() -> (tempfile::TempDir, tempfile::TempDir) {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let settings = json!({
            "tools": crate::tools::DEFAULT_TOOLS,
            "mcpServers": { "absent": { "command": "/nonexistent/nypi-test-mcp-server" } },
            "embeddings": [],
        });
        std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
        let skill = home.path().join("skills/notes");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: notes\ndescription: Keep notes.\n---\nWrite them down.\n")
            .unwrap();
        (home, work)
    }

    fn options(home: &std::path::Path, work: &std::path::Path) -> RuntimeOptions {
        RuntimeOptions {
            cwd: work.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(nypi_ai::providers::faux::faux_model()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        }
    }

    /// An ACP agent's runtime stands on the same harness as a model's, but is fitted only with
    /// what the task's fabric offers: it reads the catalog of the runtime it was made beside,
    /// starts no MCP server, loads no skills or specialists, and never compacts (decision D124).
    #[tokio::test]
    async fn an_acp_runtime_is_fitted_with_the_fabric_alone() {
        let (home, work) = home();
        let mut model = Runtime::new(options(home.path(), work.path())).unwrap();
        assert_eq!(model.engine(), Engine::Model);
        let beside = model.beside("task:t-1");
        assert!(beside.registry.as_ref().is_some_and(|registry| registry.shares_catalog(&model.registry)));
        let mut acp = Runtime::new(RuntimeOptions { engine: Engine::Acp, ..beside.clone() }).unwrap();
        assert_eq!(acp.engine(), Engine::Acp);
        assert!(acp.registry.shares_catalog(&model.registry), "no catalog of its own is read");

        // NyPi's own model gets everything it is given; the agent what the fabric offers.
        let made = |runtime: &Runtime| -> Vec<String> {
            runtime.agent.config.tools.iter().map(|tool| tool.definition().name).collect()
        };
        let given = made(&model);
        for name in ["memory", "schedule", "asset_manage", "web_fetch", "self_prompt", "goals", "vault_search", "bash"]
        {
            assert!(given.iter().any(|n| n == name), "{name}: {given:?}");
        }
        let offered = made(&acp);
        for name in ["bash", "read", "write", "vault_search", "vault_read", "http_request"] {
            assert!(offered.iter().any(|n| n == name), "the fabric offers {name}: {offered:?}");
        }
        for name in ["memory", "schedule", "asset_manage", "web_fetch", "self_prompt", "goals", "delegate"] {
            assert!(!offered.iter().any(|n| n == name), "{name} is NyPi's model's alone: {offered:?}");
        }
        assert!(acp.valve().is_none() && acp.skills.is_empty() && !model.skills.is_empty());
        assert!(!acp.settings.compaction.enabled && model.settings.compaction.enabled);

        // The model's runtime starts the hub's MCP servers; the agent's starts none.
        assert!(acp.connect_mcp().await.is_empty(), "no server is started for an agent");
        assert_eq!(model.connect_mcp().await.len(), 1, "the model's runtime tries the configured server");

        // A task's model runtime is the model's whole fitting, on the same shared catalog; the
        // portrait stays the conversation's.
        let task = Runtime::new(beside).unwrap();
        assert_eq!(task.engine(), Engine::Model);
        assert!(task.registry.shares_catalog(&model.registry));
        assert!(model.portrait.is_some(), "the conversation's runtime keeps the portrait");
        assert!(task.portrait.is_none() && acp.portrait.is_none(), "a pool task's keeps none");
        assert!(made(&task).iter().any(|name| name == "memory"));
    }

    /// Runtimes of one process share the vault they open while any of them holds it, and let
    /// it go with the last (decisions D120, D124).
    #[test]
    fn the_vault_is_shared_while_held_and_let_go_after() {
        let (home, work) = home();
        let vault = Paths { home: home.path().to_path_buf() }.vault();
        let first = Runtime::new(options(home.path(), work.path())).unwrap();
        let second = Runtime::new(options(home.path(), work.path())).unwrap();
        let (a, b) = (first.vault().unwrap().clone(), second.vault().unwrap().clone());
        assert!(Arc::ptr_eq(&a, &b), "one open vault");
        assert!(vault_held(&vault, false));
        drop((a, b, first));
        assert!(vault_held(&vault, false), "the second runtime still holds it");
        drop(second);
        assert!(!vault_held(&vault, false), "nobody holds it any more");
    }
}
