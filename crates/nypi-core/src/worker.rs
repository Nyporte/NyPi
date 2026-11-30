//! The worker module: the full runtime (strong model, every tool, the Inspector's guard and
//! approvals) in a task of its own, so the chat module can keep talking while it works
//! (docs/architecture.md §4.2, principle A5). Other modules drive it through `WorkerHandle`;
//! each instruction is published as a pulse first (`delegated`, or `userMessage` when the user
//! drives the worker directly), so the run traces back to it.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::future::BoxFuture;
use nypi_agent::{AgentEvent, AgentHandle};
use nypi_ai::Message;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};

use crate::inspector::call_summary;
use crate::ledger::TaskRecord;
use crate::pulse::{Delivery, PulseBus, PulseId, PulsePayload, PulseSource};
use crate::runtime::{Job, RunOutcome, Runtime, RuntimeEvent};

/// Recent tool calls kept for status reports.
const RECENT_TOOLS: usize = 8;
/// What a running tool's latest output is cut to for a status report: its last lines, and
/// characters.
const TAIL_LINES: usize = 3;
const TAIL_CHARS: usize = 400;

#[derive(Debug)]
pub enum WorkerEvent {
    Runtime(RuntimeEvent),
    Started {
        task: String,
        pulse: PulseId,
    },
    Settled {
        task: String,
        pulse: PulseId,
        outcome: Result<RunOutcome, String>,
    },
    /// An event of a task that runs beside the conversation's own worker, in a runtime of its
    /// own (the task pool, decision D78); `task` is the id the task was started under.
    Beside {
        task: String,
        event: Box<WorkerEvent>,
    },
}

/// What a run is started with besides its text.
#[derive(Clone, Debug, Default)]
pub struct RunSetup {
    /// The id the run's task is recorded under in the ledger, when it was named beforehand.
    pub id: Option<crate::ledger::TaskId>,
    /// The task's workspace in the vault, pinned into the prompt while it runs.
    pub workspace: Option<String>,
    /// Where the run works, when not at the runtime's own place (decision D79).
    pub focus: Option<crate::place::Focus>,
    /// Begin a new session first: the run is for another project than the runtime's last one
    /// (decision D82), whose transcript would only mislead it.
    pub fresh_session: bool,
    /// The goal the run's task serves, and the Principal's activation that started it (D85).
    pub goal: Option<String>,
    pub activation: Option<String>,
    /// The causal trace the run's task is of (decision D121).
    pub trace_id: Option<String>,
    /// The thinking level the Principal chose for the task, for this run only (decision D113).
    pub thinking: Option<nypi_ai::ThinkingLevel>,
    /// A quick lookup: no workspace, and its answer goes to the user unreviewed. Without a
    /// chosen level, its run thinks at most at `LEAN_THINKING`.
    pub lean: bool,
    /// The task's name in lists, as its brief gives it (decision D116).
    pub title: Option<String>,
}

/// The most a lean task's run thinks when the Principal chose no level (decision D113): a
/// two-command lookup does not need the settings' default effort to summarize what it read.
pub const LEAN_THINKING: nypi_ai::ThinkingLevel = nypi_ai::ThinkingLevel::Low;

impl RunSetup {
    /// How the run sets its thinking level, if it does.
    pub fn run_thinking(&self) -> Option<crate::runtime::RunThinking> {
        match (self.thinking, self.lean) {
            (Some(level), _) => Some(crate::runtime::RunThinking::Set(level)),
            (None, true) => Some(crate::runtime::RunThinking::AtMost(LEAN_THINKING)),
            (None, false) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolState {
    #[default]
    Running,
    Ok,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ToolActivity {
    pub call_id: String,
    pub tool: String,
    pub summary: String,
    pub state: ToolState,
    /// When it began, so a status report can say how long it has been running.
    #[serde(skip)]
    pub started_at: Option<Instant>,
    /// How long it took, once it ended.
    pub duration_ms: Option<u64>,
    /// The last lines of what it printed so far, while it runs (scrubbed of secrets).
    pub live_tail: Option<String>,
}

/// The task the worker is running.
#[derive(Clone, Debug)]
pub struct TaskInfo {
    /// The task's id in the ledger, when it was named before the run began.
    pub id: Option<crate::ledger::TaskId>,
    pub task: String,
    pub pulse: PulseId,
    pub started: Instant,
    pub tools: Vec<ToolActivity>,
    /// The last sign of progress: the run's start, or a tool call starting, printing, or ending.
    pub last_progress: Instant,
}

impl TaskInfo {
    fn new(id: Option<crate::ledger::TaskId>, task: String, pulse: PulseId) -> TaskInfo {
        let now = Instant::now();
        TaskInfo { id, task, pulse, started: now, tools: Vec::new(), last_progress: now }
    }

    /// A few lines for the chat module's prompt and the `task_status` tool.
    pub fn describe(&self) -> String {
        let mut text = format!("Running for {} s: {}", self.started.elapsed().as_secs(), self.task);
        if self.tools.is_empty() {
            text.push_str("\nNo tool calls yet (the worker is thinking).");
        } else {
            text.push_str("\nRecent tool calls, oldest first:");
            for tool in &self.tools {
                let state = match (tool.state, tool.started_at) {
                    (ToolState::Running, Some(at)) => format!("running for {} s", at.elapsed().as_secs()),
                    (ToolState::Running, None) => "running".into(),
                    (ToolState::Ok, _) => "ok".into(),
                    (ToolState::Failed, _) => "failed".into(),
                };
                text.push_str(&format!("\n- {} {} ({state})", tool.tool, tool.summary));
                if let Some(tail) = tool.live_tail.as_deref().filter(|tail| !tail.is_empty()) {
                    text.push_str(&format!("\n  latest output: {}", tail.replace('\n', "\n    ")));
                }
            }
        }
        text
    }
}

type WorkerJob = Box<dyn for<'a> FnOnce(&'a mut Runtime) -> BoxFuture<'a, ()> + Send>;

enum Command {
    Run { task: String, pulse: PulseId, setup: RunSetup },
    Resume { task: String, pulse: PulseId, id: crate::ledger::TaskId },
    With(WorkerJob),
}

#[derive(Clone)]
pub struct WorkerHandle {
    commands: mpsc::UnboundedSender<Command>,
    state: Arc<Mutex<Option<TaskInfo>>>,
    agent: AgentHandle,
    bus: PulseBus,
    /// A job (`with`) is running, such as a user's shell command or a compaction.
    job_running: Arc<std::sync::atomic::AtomicBool>,
    /// The runtime's session, as of its last command: a new session or a switch changes it.
    session: Arc<Mutex<String>>,
    /// Where every event of the worker goes; the task pool adds the events of the runs beside it.
    events: mpsc::UnboundedSender<WorkerEvent>,
    /// The worker's Inspector: runs beside it ask the same approver and raise their alerts here.
    inspector: Arc<crate::inspector::Inspector>,
    /// What a runtime working beside this one is made from (`Runtime::beside`).
    template: Arc<crate::runtime::RuntimeOptions>,
    /// Where the runtime's runs come from (its channel) when it was moved into the worker: a
    /// run beside it is recorded as coming from the same place.
    origin: String,
}

impl WorkerHandle {
    /// The running task, or None when idle.
    pub fn current(&self) -> Option<TaskInfo> {
        self.state.lock().unwrap().clone()
    }

    pub fn describe(&self) -> String {
        self.current().map(|t| t.describe()).unwrap_or_else(|| "Idle.".into())
    }

    /// The id of the worker's session (the conversation the chat module's history belongs to).
    pub fn session_id(&self) -> String {
        self.session.lock().unwrap().clone()
    }

    /// The NyPi home paths this worker runs under.
    pub fn paths(&self) -> crate::config::Paths {
        self.template.paths.clone().unwrap_or_else(crate::config::Paths::discover)
    }

    /// The settings as the files say now (for routing a task, decision D109).
    pub fn settings_now(&self) -> crate::config::Settings {
        crate::config::Settings::load(&self.paths(), &self.template.cwd).unwrap_or_default()
    }

    /// Whether the ACP agent `name`, set up as `profile`, can carry out a task here: turned on and
    /// its program found, or a connection given (the tests). A runtime given a scripted stream
    /// or model starts no real agent, so tests never reach one by accident.
    pub fn acp_reachable(
        &self,
        name: &str,
        profile: &crate::config::AcpAgentSettings,
    ) -> Result<(), crate::task_pool::Unreachable> {
        use crate::task_pool::Unreachable;
        if !profile.enabled {
            return Err(Unreachable::Missing(format!("the coding agent {name} is turned off")));
        }
        if self.template.acp.is_some() {
            return Ok(());
        }
        let scripted = self.template.stream_fn.is_some()
            || self.template.model.as_deref().is_some_and(|model| model.starts_with("faux"));
        if scripted {
            return Err(Unreachable::Scripted);
        }
        crate::acp_worker::resolve_binary(&profile.binary).map(|_| ()).ok_or_else(|| {
            Unreachable::Missing(format!(
                "the coding agent {name}'s program ({}) was not found; install it or set tasks.defaultRunner",
                profile.binary
            ))
        })
    }

    /// Whether this worker's runtime knows the hub's devices (decision D79).
    pub fn knows_devices(&self) -> bool {
        self.template.devices.is_some()
    }

    /// Whether `device` names another device of the hub's than the one this worker's runtime
    /// works on by default (decision D110).
    pub fn is_other_device(&self, device: &str) -> bool {
        self.template.devices.as_ref().is_some_and(|devices| devices.devices().iter().any(|known| known.name == device))
    }

    /// Whether the device `device` can host the coding agent `name` now: connected, and
    /// declaring it available (decision D110). The device's own settings decide that.
    pub fn acp_reachable_on(&self, device: &str, name: &str) -> Result<(), crate::task_pool::Unreachable> {
        use crate::task_pool::Unreachable;
        let devices = self.template.devices.as_ref().map(|devices| devices.devices()).unwrap_or_default();
        let Some(known) = devices.iter().find(|known| known.name == device) else {
            return Err(Unreachable::Missing(format!("no device named {device} is known")));
        };
        if !known.connected {
            return Err(Unreachable::Missing(format!("{device} is not connected")));
        }
        match known.harnesses.iter().find(|harness| harness.name == name) {
            Some(harness) if harness.available => Ok(()),
            Some(_) => {
                Err(Unreachable::Missing(format!("{device} has the coding agent {name}, but it cannot start there")))
            }
            None => Err(Unreachable::Missing(format!("{device} does not host the coding agent {name}"))),
        }
    }

    /// Start a task. Fails when one is already running, so a second request is never silently
    /// merged into the first; the caller steers or queues instead.
    pub fn start(&self, task: &str, source: PulseSource, cause: Option<PulseId>) -> Result<PulseId, String> {
        self.start_with(task, source, cause, RunSetup::default())
    }

    /// `start`, with the task's id and workspace given (the task pool names both beforehand).
    pub fn start_with(
        &self,
        task: &str,
        source: PulseSource,
        cause: Option<PulseId>,
        setup: RunSetup,
    ) -> Result<PulseId, String> {
        let mut state = self.state.lock().unwrap();
        if let Some(current) = state.as_ref() {
            return Err(format!("The worker is busy: {}", current.describe()));
        }
        let pulse = self.bus.publish(source.clone(), cause, instruction(&source, Delivery::Prompt, task));
        *state = Some(TaskInfo::new(setup.id.clone(), task.to_string(), pulse.clone()));
        drop(state);
        if self.commands.send(Command::Run { task: task.to_string(), pulse: pulse.clone(), setup }).is_err() {
            *self.state.lock().unwrap() = None;
            return Err("The worker has stopped".into());
        }
        Ok(pulse)
    }

    /// Resume a task a dead process left unfinished (see `Runtime::resume_task`). Fails while
    /// another task runs.
    pub fn resume(&self, record: &TaskRecord) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if let Some(current) = state.as_ref() {
            return Err(format!("The worker is busy: {}", current.describe()));
        }
        // The resumed run traces back to the pulse that started the task.
        let pulse = record.pulse.clone().unwrap_or_else(|| PulseId(record.id.0.clone()));
        let task = format!("(resumed) {}", record.goal);
        *state = Some(TaskInfo::new(Some(record.id.clone()), task.clone(), pulse.clone()));
        drop(state);
        if self.commands.send(Command::Resume { task, pulse, id: record.id.clone() }).is_err() {
            *self.state.lock().unwrap() = None;
            return Err("The worker has stopped".into());
        }
        Ok(())
    }

    /// Add an instruction to the running task: `Steer` lands after the current step, `FollowUp`
    /// when the task would otherwise finish. Fails when idle.
    pub fn instruct(
        &self,
        text: &str,
        delivery: Delivery,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<PulseId, String> {
        if self.current().is_none() {
            return Err("No task is running; start one instead".into());
        }
        let pulse = self.bus.publish(source.clone(), cause, instruction(&source, delivery, text));
        let message = Message::user_text(text);
        match delivery {
            Delivery::FollowUp => self.agent.follow_up(message),
            _ => self.agent.steer(message),
        }
        Ok(pulse)
    }

    /// Steer the running task, and with `interrupt_tool` also stop the tool call it is carrying
    /// out, so the instruction is taken up at once rather than after a long command. Returns
    /// the pulse and whether a tool call was stopped; fails when idle.
    pub fn steer_interrupting(
        &self,
        text: &str,
        interrupt_tool: bool,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<(PulseId, bool), String> {
        // The steer is queued first, so the turn after the stopped call takes it up.
        let pulse = self.instruct(text, Delivery::Steer, source, cause)?;
        Ok((pulse, interrupt_tool && self.agent.interrupt_tool()))
    }

    /// Where the worker's events go, for whoever adds events of runs beside it.
    pub(crate) fn events(&self) -> &mpsc::UnboundedSender<WorkerEvent> {
        &self.events
    }

    pub(crate) fn inspector(&self) -> &Arc<crate::inspector::Inspector> {
        &self.inspector
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    /// The options a runtime beside this one is made from, on a bus thread of its own.
    pub(crate) fn beside(&self, thread: &str) -> crate::runtime::RuntimeOptions {
        crate::runtime::RuntimeOptions { pulses: Some(self.bus.root().scoped(thread)), ..(*self.template).clone() }
    }

    /// Take back the instructions waiting for the running task: (steering, follow-ups).
    pub fn clear_queue(&self) -> (Vec<Message>, Vec<Message>) {
        (self.agent.steering.take_all(), self.agent.follow_up.take_all())
    }

    /// Cancel the running task, or the running job (a user's shell command, a compaction);
    /// returns false when there was neither.
    pub fn abort(&self) -> bool {
        let running = self.current().is_some() || self.job_running.load(std::sync::atomic::Ordering::SeqCst);
        if running {
            self.agent.abort();
        }
        running
    }

    /// Run `job` on the runtime once the worker is idle (commands such as /model or /compact).
    /// None when the worker has stopped.
    pub async fn with<R: Send + 'static>(
        &self,
        job: impl for<'a> FnOnce(&'a mut Runtime) -> BoxFuture<'a, R> + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        let job: WorkerJob = Box::new(move |runtime| {
            Box::pin(async move {
                let _ = tx.send(job(runtime).await);
            })
        });
        self.commands.send(Command::With(job)).ok()?;
        rx.await.ok()
    }
}

/// A user typing straight to the worker is a user message; anything else is a delegation.
fn instruction(source: &PulseSource, delivery: Delivery, text: &str) -> PulsePayload {
    let text = text.to_string();
    match source {
        PulseSource::UserInput { .. } => PulsePayload::UserMessage { delivery, text },
        _ => PulsePayload::Delegated { delivery, text },
    }
}

/// Resume the newest task a dead process left in this session; returns a note for the user, or
/// None when nothing was interrupted. Older interrupted tasks stay listed in `nypi tasks`.
pub fn resume_interrupted(worker: &WorkerHandle, interrupted: &[TaskRecord]) -> Option<String> {
    let newest = interrupted.last()?;
    let older = interrupted.len() - 1;
    let more = if older > 0 { format!(" ({older} older interrupted task(s): nypi tasks)") } else { String::new() };
    Some(match worker.resume(newest) {
        Ok(()) => {
            format!("Resuming interrupted task {} (attempt {}): {}{more}", newest.id, newest.attempts + 1, newest.goal)
        }
        Err(error) => format!("Could not resume interrupted task {}: {error}", newest.id),
    })
}

/// Move the runtime into the worker task. Events of every run arrive on the returned receiver.
pub fn spawn(runtime: Runtime) -> (WorkerHandle, mpsc::UnboundedReceiver<WorkerEvent>) {
    spawn_then(runtime, |_| Box::pin(async {}))
}

/// `spawn`, with `first` done on the runtime in the worker's own task before any command:
/// what may take long (connecting MCP servers) without the caller waiting for it. Commands
/// sent meanwhile wait their turn behind it (decision D82).
pub fn spawn_then(
    runtime: Runtime,
    first: impl for<'a> FnOnce(&'a mut Runtime) -> BoxFuture<'a, ()> + Send + 'static,
) -> (WorkerHandle, mpsc::UnboundedReceiver<WorkerEvent>) {
    let (commands, mut inbox) = mpsc::unbounded_channel();
    let (events, receiver) = mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(None));
    let job_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session = Arc::new(Mutex::new(runtime.session_id()));
    // What a running tool prints is shown in status reports: scrubbed with the store as it
    // reads at the time, since a worker runs for days.
    let scrubber = Arc::new(nypi_vault::secrets::LiveScrubber::new(&runtime.paths.home));
    let handle = WorkerHandle {
        commands,
        state: state.clone(),
        agent: runtime.handle(),
        bus: runtime.pulses().clone(),
        job_running: job_running.clone(),
        session: session.clone(),
        events: events.clone(),
        inspector: runtime.inspector(),
        template: Arc::new(runtime.beside("")),
        origin: runtime.channel().to_string(),
    };
    tokio::spawn(async move {
        let mut runtime = runtime;
        job_running.store(true, std::sync::atomic::Ordering::SeqCst);
        first(&mut runtime).await;
        job_running.store(false, std::sync::atomic::Ordering::SeqCst);
        while let Some(command) = inbox.recv().await {
            match command {
                Command::Run { task, pulse, setup } => {
                    let thinking = setup.run_thinking();
                    if setup.fresh_session
                        && let Err(error) = runtime.new_session()
                    {
                        let note = format!("a fresh session for this task could not be begun: {error:#}");
                        runtime
                            .inspector()
                            .alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, note));
                    }
                    runtime.set_workspace(setup.workspace);
                    runtime.set_campaign(setup.goal, setup.activation);
                    runtime.set_trace(setup.trace_id);
                    runtime.set_run_thinking(thinking);
                    runtime.set_focus(setup.focus);
                    if let Some(id) = setup.id {
                        runtime.preassign_task(id);
                    }
                    runtime.preassign_title(setup.title);
                    let _ = events.send(WorkerEvent::Started { task: task.clone(), pulse: pulse.clone() });
                    let outcome = run(&mut runtime, Work::Task(&task, pulse.clone()), &state, &events, &scrubber).await;
                    runtime.set_run_thinking(None);
                    *state.lock().unwrap() = None;
                    let _ = events.send(WorkerEvent::Settled { task, pulse, outcome });
                }
                Command::Resume { task, pulse, id } => {
                    let _ = events.send(WorkerEvent::Started { task: task.clone(), pulse: pulse.clone() });
                    let outcome = run(&mut runtime, Work::Resume(&id), &state, &events, &scrubber).await;
                    *state.lock().unwrap() = None;
                    let _ = events.send(WorkerEvent::Settled { task, pulse, outcome });
                }
                Command::With(job) => {
                    job_running.store(true, std::sync::atomic::Ordering::SeqCst);
                    job(&mut runtime).await;
                    job_running.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            }
            *session.lock().unwrap() = runtime.session_id();
        }
    });
    (handle, receiver)
}

enum Work<'a> {
    Task(&'a str, PulseId),
    Resume(&'a crate::ledger::TaskId),
}

async fn run(
    runtime: &mut Runtime,
    work: Work<'_>,
    state: &Mutex<Option<TaskInfo>>,
    events: &mpsc::UnboundedSender<WorkerEvent>,
    scrubber: &nypi_vault::secrets::LiveScrubber,
) -> Result<RunOutcome, String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let agent = runtime.handle();
    let run = async {
        match work {
            Work::Task(task, pulse) => runtime.prompt_caused(Message::user_text(task), pulse, &tx).await,
            Work::Resume(id) => runtime.run_job(&Job::Resume(id.clone()), &tx).await,
        }
    };
    tokio::pin!(run);
    let result = loop {
        tokio::select! {
            result = &mut run => break result,
            Some(event) = rx.recv() => {
                observe(state, &event, scrubber);
                let _ = events.send(WorkerEvent::Runtime(event));
            }
        }
    };
    while let Ok(event) = rx.try_recv() {
        let _ = events.send(WorkerEvent::Runtime(event));
    }
    // Queued instructions that never reached the run are reported, not lost silently.
    let dropped = agent.take_queued();
    result.map_err(|e| format!("{e:#}")).map(|mut outcome| {
        if !dropped.is_empty() {
            outcome.answer.push_str(&format!("\n\n[{} queued instruction(s) were not delivered]", dropped.len()));
        }
        outcome
    })
}

fn observe(state: &Mutex<Option<TaskInfo>>, event: &RuntimeEvent, scrubber: &nypi_vault::secrets::LiveScrubber) {
    let RuntimeEvent::Agent { event } = event else { return };
    let mut state = state.lock().unwrap();
    let Some(task) = state.as_mut() else { return };
    match event {
        AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
            task.last_progress = Instant::now();
            task.tools.push(ToolActivity {
                call_id: call_id.clone(),
                tool: tool_name.clone(),
                summary: call_summary(tool_name, arguments).chars().take(120).collect(),
                state: ToolState::Running,
                started_at: Some(Instant::now()),
                ..Default::default()
            });
            if task.tools.len() > RECENT_TOOLS {
                task.tools.remove(0);
            }
        }
        AgentEvent::ToolExecutionUpdate { call_id, partial, .. } => {
            task.last_progress = Instant::now();
            if let Some(tool) = task.tools.iter_mut().find(|t| &t.call_id == call_id && t.state == ToolState::Running) {
                let tail = output_tail(&nypi_ai::text_of(&partial.content));
                tool.live_tail = (!tail.is_empty()).then(|| scrubber.scrub(&tail));
            }
        }
        AgentEvent::ToolExecutionEnd { call_id, output, duration_ms, .. } => {
            task.last_progress = Instant::now();
            if let Some(tool) = task.tools.iter_mut().find(|t| &t.call_id == call_id) {
                tool.state = if output.is_error { ToolState::Failed } else { ToolState::Ok };
                tool.duration_ms = duration_ms.or_else(|| tool.started_at.map(|at| at.elapsed().as_millis() as u64));
                tool.live_tail = None;
            }
        }
        _ => {}
    }
}

/// The last few lines of what a tool printed so far. A progress bar redraws its line with
/// `\r`, so of each line only what was drawn last counts.
fn output_tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split('\r').rev().map(str::trim_end).find(|part| !part.trim().is_empty()))
        .collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let chars = tail.chars().count();
    if chars <= TAIL_CHARS { tail } else { format!("…{}", tail.chars().skip(chars - TAIL_CHARS).collect::<String>()) }
}

#[cfg(test)]
mod tests {
    use crate::runtime::RunThinking;
    use nypi_ai::ThinkingLevel;

    /// A quick lookup thinks at most low unless the Principal chose a level; a chosen level
    /// always wins, and other tasks keep the settings' (decision D113).
    #[test]
    fn a_lean_task_is_capped_unless_a_level_was_chosen() {
        let setup = |thinking, lean| RunSetup { thinking, lean, ..Default::default() };
        assert_eq!(setup(None, true).run_thinking(), Some(RunThinking::AtMost(ThinkingLevel::Low)));
        assert_eq!(setup(Some(ThinkingLevel::High), true).run_thinking(), Some(RunThinking::Set(ThinkingLevel::High)));
        assert_eq!(setup(Some(ThinkingLevel::Off), false).run_thinking(), Some(RunThinking::Set(ThinkingLevel::Off)));
        assert_eq!(setup(None, false).run_thinking(), None);
    }

    use super::*;
    use nypi_agent::ToolOutput;

    fn agent(event: AgentEvent) -> RuntimeEvent {
        RuntimeEvent::Agent { event }
    }

    #[test]
    fn a_running_tool_shows_its_time_and_its_latest_lines() {
        let state = Mutex::new(Some(TaskInfo::new(None, "transcribe the talk".into(), PulseId("p-1".into()))));
        let scrubber = nypi_vault::secrets::LiveScrubber::fixed(nypi_vault::secrets::SecretScrubber::default());
        let start = AgentEvent::ToolExecutionStart {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            arguments: serde_json::json!({ "command": "whisper talk.mp3" }),
        };
        observe(&state, &agent(start), &scrubber);
        state.lock().unwrap().as_mut().unwrap().tools[0].started_at =
            Some(Instant::now() - std::time::Duration::from_secs(42));
        let printed = "loading model\n\ndecoding  10%\rdecoding  55%\rdecoding  80%\r\nchunk 3 of 9 written\n";
        let update = AgentEvent::ToolExecutionUpdate {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            partial: ToolOutput::text(printed),
        };
        observe(&state, &agent(update), &scrubber);
        let described = state.lock().unwrap().as_ref().unwrap().describe();
        assert!(described.contains("- bash whisper talk.mp3 (running for 42 s)"), "{described}");
        assert!(
            described.contains("latest output: loading model\n    decoding  80%\n    chunk 3 of 9 written"),
            "{described}"
        );
        assert!(!described.contains("10%") && !described.contains("55%"), "only what the bar drew last: {described}");

        let end = AgentEvent::ToolExecutionEnd {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            output: ToolOutput::text("done"),
            duration_ms: Some(42_000),
        };
        observe(&state, &agent(end), &scrubber);
        let info = state.lock().unwrap().clone().unwrap();
        assert_eq!((info.tools[0].state, info.tools[0].duration_ms), (ToolState::Ok, Some(42_000)));
        assert!(info.tools[0].live_tail.is_none() && !info.describe().contains("latest output"));
    }

    #[test]
    fn a_long_tail_keeps_its_end() {
        let long = format!("{}\n", "x".repeat(1000));
        let tail = output_tail(&long);
        assert_eq!(tail.chars().count(), TAIL_CHARS + 1);
        assert!(tail.starts_with('…'));
        assert_eq!(output_tail("a\nb\nc\nd\n"), "b\nc\nd");
    }
}
