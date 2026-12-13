//! The worker module: the full runtime (strong model, every tool, the Inspector's guard and
//! approvals) in a task of its own, so the chat module can keep talking while it works
//! (docs/architecture.md §4.2, principle A5). Other modules drive it through `WorkerHandle`;
//! each instruction is published as a pulse first (`delegated`, or `userMessage` when the user
//! drives the worker directly), so the run traces back to it.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::FutureExt;
use futures::future::BoxFuture;
use nypi_agent::{AgentEvent, AgentHandle};
use nypi_ai::Message;
use tokio::sync::{mpsc, oneshot};

use crate::ledger::{TaskId, TaskRecord};
use crate::pulse::{Delivery, PulseBus, PulseId, PulsePayload, PulseSource};
use crate::runtime::{Job, RunOutcome, RunRequest, Runtime, RuntimeEvent};

/// Recent tool calls kept for status reports.
const RECENT_TOOLS: usize = 8;
/// What a running tool's latest output is cut to for a status report: its last lines, and
/// characters.
const TAIL_LINES: usize = 3;
const TAIL_CHARS: usize = 400;

/// What a worker reports. `task` names the pool's task the worker carries out (decision D129):
/// None for the conversation's own worker, which runs what the pool did not start. A run begins
/// and ends in the trace it was started in (decision D136).
#[derive(Debug)]
pub enum WorkerEvent {
    Runtime {
        task: Option<TaskId>,
        event: RuntimeEvent,
    },
    Started {
        task: Option<TaskId>,
        text: String,
        pulse: PulseId,
        trace_id: Option<String>,
    },
    Settled {
        task: Option<TaskId>,
        text: String,
        pulse: PulseId,
        outcome: Result<RunOutcome, String>,
        trace_id: Option<String>,
    },
}

impl WorkerEvent {
    /// The pool's task the event is of, when it is one.
    pub fn task(&self) -> Option<&TaskId> {
        match self {
            WorkerEvent::Runtime { task, .. }
            | WorkerEvent::Started { task, .. }
            | WorkerEvent::Settled { task, .. } => task.as_ref(),
        }
    }
}

pub use crate::flight::ToolState;

/// The task the worker is running.
#[derive(Clone, Debug)]
pub struct TaskInfo {
    /// The scope the actor installs when it takes this command.
    cancel: tokio_util::sync::CancellationToken,
    /// The task's id in the ledger, when it was named before the run began.
    pub id: Option<crate::ledger::TaskId>,
    pub task: String,
    pub pulse: PulseId,
    /// The trace the run is of.
    pub trace_id: Option<String>,
    pub started: Instant,
    /// The run's reply and tool calls, as one tracker works them out for every plane (D127).
    pub flight: crate::flight::FlightTracker,
    /// Each running command's last lines, scrubbed, by its call.
    tails: std::collections::HashMap<String, String>,
    /// The last sign of progress: the run's start, or a tool call starting, printing, or ending.
    pub last_progress: Instant,
}

impl TaskInfo {
    fn new(id: Option<TaskId>, task: String, pulse: PulseId, trace_id: Option<String>) -> TaskInfo {
        let now = Instant::now();
        let flight = crate::flight::FlightTracker::new(
            crate::flight::FlightMeta::new(
                crate::flight::Plane::Worker,
                id.as_ref().map(|id| id.0.clone()).unwrap_or_default(),
            ),
            crate::flight::Keeping::CurrentReply,
        );
        TaskInfo {
            cancel: Default::default(),
            id,
            task,
            pulse,
            trace_id,
            started: now,
            flight,
            tails: Default::default(),
            last_progress: now,
        }
    }

    /// Its newest tool calls, oldest first.
    pub fn tools(&self) -> &[crate::flight::FlightTool] {
        let tools = &self.flight.flight().tools;
        &tools[tools.len().saturating_sub(RECENT_TOOLS)..]
    }

    /// A few lines for the chat module's prompt and the `task_status` tool.
    pub fn describe(&self) -> String {
        let mut text = format!("Running for {} s: {}", self.started.elapsed().as_secs(), self.task);
        if self.tools().is_empty() {
            text.push_str("\nNo tool calls yet (the worker is thinking).");
        } else {
            text.push_str("\nRecent tool calls, oldest first:");
            for tool in self.tools() {
                let state = match tool.state {
                    ToolState::Running => format!("running for {} s", tool.started.elapsed().as_secs()),
                    ToolState::Ok => "ok".into(),
                    ToolState::Failed => "failed".into(),
                };
                text.push_str(&format!("\n- {} {} ({state})", tool.name, tool.summary));
                if let Some(tail) = self.tails.get(&tool.call_id).filter(|tail| !tail.is_empty()) {
                    text.push_str(&format!("\n  latest output: {}", tail.replace('\n', "\n    ")));
                }
            }
        }
        text
    }
}

type WorkerJob = Box<dyn for<'a> FnOnce(&'a mut Runtime) -> BoxFuture<'a, ()> + Send>;

enum Command {
    Run {
        text: String,
        pulse: PulseId,
        request: Box<RunRequest>,
        slot: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    Resume {
        cancel: tokio_util::sync::CancellationToken,
        text: String,
        pulse: PulseId,
        id: TaskId,
        trace_id: Option<String>,
        slot: Option<tokio::sync::OwnedSemaphorePermit>,
    },
    With(WorkerJob),
}

#[derive(Clone)]
pub struct WorkerHandle {
    /// A conversation's primary worker and its pool share the same capacity.
    pool_slots: Arc<std::sync::OnceLock<Arc<tokio::sync::Semaphore>>>,
    commands: mpsc::UnboundedSender<Command>,
    state: Arc<Mutex<Option<TaskInfo>>>,
    agent: AgentHandle,
    bus: PulseBus,
    /// A job (`with`) is running, such as a user's shell command or a compaction.
    job_running: Arc<AtomicBool>,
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
    /// What the runtime's runs are carried out on (decision D144).
    runs_on: crate::runtime::RunsOn,
    /// The ledger task of the run under way, once accepted (decision D221).
    running_task: Arc<Mutex<Option<TaskId>>>,
}

impl crate::runtime::RuntimeOptions {
    /// Consult the target while deciding, before a task, a feedback round, or an in-turn fallback
    /// opens a session. The node owns the account and the binary installed there.
    pub(crate) fn check_worker_harness(
        &self,
        device: Option<&str>,
        name: &str,
        profile: Option<&crate::config::AcpAgentSettings>,
        outages: &crate::acp_worker::availability::Outages,
        cooldown: u64,
    ) -> Result<(), crate::task_pool::Unreachable> {
        use crate::task_pool::Unreachable::Missing;
        let account = if let Some(device) = device {
            let devices = self.devices.as_ref().map(|lookup| lookup.devices()).unwrap_or_default();
            let known = devices
                .iter()
                .find(|known| known.name == device)
                .ok_or_else(|| Missing(format!("no device named {device} is known")))?;
            if !known.connected {
                return Err(Missing(format!("{device} is not connected")));
            }
            let harness = known
                .harnesses
                .iter()
                .find(|harness| harness.name == name)
                .ok_or_else(|| Missing(format!("{device} does not host the coding agent {name}")))?;
            if !harness.available {
                return Err(Missing(format!("{device} has the coding agent {name}, but it cannot start there")));
            }
            let host = crate::acp_worker::availability::RemoteAccount {
                device: device.into(),
                peer_key: known.peer_key.clone(),
            };
            if let Some(report) = &harness.profile {
                outages.on_device_report(&host, name, report);
            }
            Some(host)
        } else {
            let profile = profile.ok_or_else(|| Missing(format!("No coding agent is named {name}")))?;
            self.check_local_harness(name, profile)?;
            None
        };
        if outages.cooling(account.as_ref(), name, cooldown) {
            return Err(Missing(format!("{name} is in account cooldown")));
        }
        Ok(())
    }

    /// Resolve an alert against the same authenticated peer as the current admission.
    pub(crate) fn outage_reported(
        &self,
        outages: &crate::acp_worker::availability::Outages,
        device: Option<&str>,
        agent: &str,
    ) -> bool {
        let account = device.map(|name| {
            let peer_key = self
                .devices
                .as_ref()
                .and_then(|lookup| lookup.devices().into_iter().find(|d| d.name == name))
                .and_then(|d| d.peer_key);
            crate::acp_worker::availability::RemoteAccount { device: name.into(), peer_key }
        });
        outages.reported(account.as_ref(), agent)
    }

    /// Scripted providers start only an explicitly supplied connector, even on fallback.
    fn check_local_harness(
        &self,
        name: &str,
        profile: &crate::config::AcpAgentSettings,
    ) -> Result<(), crate::task_pool::Unreachable> {
        use crate::task_pool::Unreachable;
        if !profile.enabled {
            return Err(Unreachable::Missing(format!("the coding agent {name} is turned off")));
        }
        if self.acp.is_some() {
            return Ok(());
        }
        let scripted = self.stream_fn.is_some() || self.model.as_deref().is_some_and(|model| model.starts_with("faux"));
        if scripted {
            return Err(Unreachable::Scripted);
        }
        crate::acp_worker::resolve_binary(&profile.binary).map(|_| ()).ok_or_else(|| {
            Unreachable::Missing(format!(
                "the coding agent {name}'s program ({}) was not found; install it or change tasks.runnerOrder",
                profile.binary
            ))
        })
    }
}

impl WorkerHandle {
    /// The running task, or None when idle.
    pub fn current(&self) -> Option<TaskInfo> {
        self.state.lock().unwrap().clone()
    }

    pub fn describe(&self) -> String {
        self.current().map(|t| t.describe()).unwrap_or_else(|| "Idle.".into())
    }

    /// What its runs are carried out on, in a few words (decision D144): `provider/model, thinking
    /// high`, or a coding agent as `agy/<model>`. None before its runtime said.
    pub(crate) fn executor(&self) -> crate::config::WorkerRunner {
        self.runs_on.executor()
    }

    /// A feedback round stays retryable if another paired computer now holds the worker's device name.
    pub(crate) fn check_review_host(&self) -> Result<(), String> {
        let Some(account) = self.runs_on.remote_account() else { return Ok(()) };
        // A directly supplied node without a hub register has its own stable connection.
        let Some(lookup) = &self.template.devices else { return Ok(()) };
        let current = lookup.devices().into_iter().find(|known| known.name == account.device && known.connected);
        let Some(host) = current else { return Err(format!("{} is not connected", account.device)) };
        if host.peer_key != account.peer_key {
            return Err(format!("{} is connected under a different pairing", account.device));
        }
        Ok(())
    }

    pub fn runs_on(&self) -> Option<String> {
        self.runs_on.describe()
    }

    /// Stop the run under way if it is of `task` (decision D221): the task its request named, or
    /// the one the ledger accepted it as. Whether it was.
    pub fn abort_task(&self, task: &TaskId) -> bool {
        let named = self.current().is_some_and(|run| run.id.as_ref() == Some(task));
        let accepted = self.running_task.lock().unwrap().as_ref() == Some(task);
        (named || accepted) && self.abort()
    }

    /// The id of the worker's session (the conversation the chat module's history belongs to).
    pub fn session_id(&self) -> String {
        self.session.lock().unwrap().clone()
    }

    /// The NyPi home paths this worker runs under.
    pub fn paths(&self) -> crate::config::Paths {
        self.template.paths.clone().unwrap_or_else(crate::config::Paths::discover)
    }

    /// The folder the conversation's runtime works in.
    pub fn cwd(&self) -> std::path::PathBuf {
        self.template.cwd.clone()
    }

    /// The settings as the files say now (for routing a task, decision D109): the conversation's
    /// `LiveSettings`, which keep the last good read while a file does not read (decision D156).
    pub fn settings_now(&self) -> crate::config::Settings {
        // The template is `Runtime::beside`'s, which always names them.
        self.template.live_settings.as_ref().map(|live| live.settings()).unwrap_or_default()
    }

    pub(crate) fn outage_reported(
        &self,
        outages: &crate::acp_worker::availability::Outages,
        device: Option<&str>,
        agent: &str,
    ) -> bool {
        self.template.outage_reported(outages, device, agent)
    }

    /// Whether this computer's configured harness can accept a worker round now.
    pub fn acp_reachable(
        &self,
        name: &str,
        profile: &crate::config::AcpAgentSettings,
    ) -> Result<(), crate::task_pool::Unreachable> {
        self.worker_harness(None, name, Some(profile))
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

    /// Whether the target node can accept this harness and account now.
    pub fn acp_reachable_on(&self, device: &str, name: &str) -> Result<(), crate::task_pool::Unreachable> {
        self.worker_harness(Some(device), name, None)
    }

    /// A new task and a new round use the same check as a runtime switching executors.
    fn worker_harness(
        &self,
        device: Option<&str>,
        name: &str,
        profile: Option<&crate::config::AcpAgentSettings>,
    ) -> Result<(), crate::task_pool::Unreachable> {
        let outages = crate::acp_worker::availability::Outages::for_home(&self.paths().home);
        self.template.check_worker_harness(
            device,
            name,
            profile,
            &outages,
            self.settings_now().principal.fallback_cooldown_seconds,
        )
    }

    pub(crate) fn pool_slots(&self, max: usize) -> Arc<tokio::sync::Semaphore> {
        self.pool_slots
            .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(max.clamp(1, tokio::sync::Semaphore::MAX_PERMITS))))
            .clone()
    }

    /// A synchronous primary-worker command reports a full pool to its caller before acceptance.
    fn own_slot(&self) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, String> {
        self.pool_slots
            .get()
            .map(|slots| {
                slots.clone().try_acquire_owned().map_err(|_| "The worker pool is at tasks.maxConcurrent".to_owned())
            })
            .transpose()
    }

    /// Start a task. Fails when one is already running, so a second request is never silently
    /// merged into the first; the caller steers or queues instead.
    pub fn start(&self, task: &str, source: PulseSource, cause: Option<PulseId>) -> Result<PulseId, String> {
        self.start_with(task, source, cause, RunRequest::default())
    }

    /// `start`, as `request` says (the task pool names the task and its workspace beforehand).
    pub fn start_with(
        &self,
        text: &str,
        source: PulseSource,
        cause: Option<PulseId>,
        request: RunRequest,
    ) -> Result<PulseId, String> {
        self.start_in_slot(text, source, cause, request, self.own_slot()?)
    }

    /// The pool's reservation travels with the command through preparation and execution.
    pub(crate) fn start_in_slot(
        &self,
        text: &str,
        source: PulseSource,
        cause: Option<PulseId>,
        request: RunRequest,
        slot: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<PulseId, String> {
        let mut state = self.state.lock().unwrap();
        if let Some(current) = state.as_ref() {
            return Err(format!("The worker is busy: {}", current.describe()));
        }
        let pulse = self.bus.publish(source.clone(), cause, instruction(&source, Delivery::Prompt, text));
        let mut info = TaskInfo::new(request.task.clone(), text.to_string(), pulse.clone(), request.trace_id.clone());
        let mut request = request;
        info.cancel = request.cancel.get_or_insert_default().clone();
        *state = Some(info);
        drop(state);
        if self
            .commands
            .send(Command::Run { text: text.to_string(), pulse: pulse.clone(), request: Box::new(request), slot })
            .is_err()
        {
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
        let slot = self.own_slot()?;
        // The resumed run traces back to the pulse that started the task.
        let pulse = record.pulse.clone().unwrap_or_else(|| PulseId(record.id.0.clone()));
        let text = format!("(resumed) {}", record.goal);
        let (id, trace_id) = (record.id.clone(), record.trace_id.clone());
        let info = TaskInfo::new(Some(id.clone()), text.clone(), pulse.clone(), trace_id.clone());
        let cancel = info.cancel.clone();
        *state = Some(info);
        drop(state);
        if self.commands.send(Command::Resume { cancel, text, pulse, id, trace_id, slot }).is_err() {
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
        let payload = instruction(&source, delivery, text);
        let pulse = self.inspector.delivering(|| self.bus.publish(source.clone(), cause, payload));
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
        let state = self.state.lock().unwrap();
        if let Some(info) = state.as_ref() {
            info.cancel.cancel();
        }
        let job = self.job_running.load(Ordering::SeqCst);
        if job {
            self.agent.abort();
        }
        state.is_some() || job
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
            format!("Resuming interrupted task {} (attempt {}): {}{more}", newest.id, newest.attempt() + 1, newest.goal)
        }
        Err(error) => format!("Could not resume interrupted task {}: {error}", newest.id),
    })
}

/// Move the runtime into the worker task: the conversation's own worker. Events of every run
/// arrive on the returned receiver.
pub fn spawn(runtime: Runtime) -> (WorkerHandle, mpsc::UnboundedReceiver<WorkerEvent>) {
    let (events, receiver) = mpsc::unbounded_channel();
    (spawn_then(runtime, None, events, |_| Box::pin(async {})), receiver)
}

/// `spawn`, for the pool's task `task` (None: the conversation's own worker), its events sent
/// to `events`, with `first` done on the runtime in the worker's own task before any command:
/// what may take long (connecting MCP servers) without the caller waiting for it. Commands
/// sent meanwhile wait their turn behind it (decision D82).
pub fn spawn_then(
    runtime: Runtime,
    task: Option<TaskId>,
    events: mpsc::UnboundedSender<WorkerEvent>,
    first: impl for<'a> FnOnce(&'a mut Runtime) -> BoxFuture<'a, ()> + Send + 'static,
) -> WorkerHandle {
    let (commands, mut inbox) = mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(None));
    let job_running = Arc::new(AtomicBool::new(false));
    let session = Arc::new(Mutex::new(runtime.session_id()));
    // What a running tool prints is shown in status reports: scrubbed with the store as it
    // reads at the time, since a worker runs for days.
    let scrubber = crate::shared::live_scrubber(&runtime.paths.home);
    let handle = WorkerHandle {
        pool_slots: Arc::default(),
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
        runs_on: runtime.runs_on(),
        running_task: runtime.running_task(),
    };
    let lane = task;
    tokio::spawn(async move {
        let mut runtime = runtime;
        let inspector = runtime.inspector();
        apart(&mut runtime, Box::new(first), &job_running, &inspector).await;
        while let Some(command) = inbox.recv().await {
            let (text, pulse, trace_id, work, slot) = match command {
                Command::Run { text, pulse, request, slot } => {
                    (text, pulse, request.trace_id.clone(), Work::Task(request), slot)
                }
                Command::Resume { cancel, text, pulse, id, trace_id, slot } => {
                    (text, pulse, trace_id, Work::Resume(id, cancel), slot)
                }
                Command::With(job) => {
                    apart(&mut runtime, job, &job_running, &inspector).await;
                    *session.lock().unwrap() = runtime.session_id();
                    continue;
                }
            };
            let mut reporting = Reporting {
                state: &state,
                events: &events,
                lane: &lane,
                text,
                pulse: pulse.clone(),
                trace_id: trace_id.clone(),
                outcome: None,
            };
            let text = reporting.text.clone();
            let (task, pulse_id) = (lane.clone(), pulse.clone());
            let _ = events.send(WorkerEvent::Started { task, text: text.clone(), pulse: pulse_id, trace_id });
            // A panic is this run's end, told like any other, and not the worker's: those waiting
            // for the task hear of it, its slot in the pool is free, and the next command is taken.
            let ran = run(&mut runtime, work, (&text, pulse), &state, &lane, &events, &scrubber);
            let outcome = AssertUnwindSafe(ran).catch_unwind().await;
            reporting.outcome =
                Some(outcome.unwrap_or_else(|panic| Err(format!("the run ended in a fault: {}", said(&*panic)))));
            drop(slot);
            drop(reporting);
            *session.lock().unwrap() = runtime.session_id();
        }
    });
    handle
}

/// A run the worker took up, told to have settled when this goes (decision D134): as it came out,
/// or, when the worker itself ends with the run in it, as one that did not get to its end. A task
/// nobody reports on would hold its place among `tasks.maxConcurrent` for good.
struct Reporting<'a> {
    state: &'a Mutex<Option<TaskInfo>>,
    events: &'a mpsc::UnboundedSender<WorkerEvent>,
    lane: &'a Option<TaskId>,
    text: String,
    pulse: PulseId,
    trace_id: Option<String>,
    outcome: Option<Result<RunOutcome, String>>,
}

impl Drop for Reporting<'_> {
    fn drop(&mut self) {
        *self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let outcome = self.outcome.take().unwrap_or_else(|| Err("the worker stopped before the run ended".into()));
        let (text, pulse) = (std::mem::take(&mut self.text), self.pulse.clone());
        let (task, trace_id) = (self.lane.clone(), self.trace_id.take());
        let _ = self.events.send(WorkerEvent::Settled { task, text, pulse, outcome, trace_id });
    }
}

/// Do a job on the runtime between its runs, marked as running for as long as it takes. One that
/// panics ends there: its caller is told the job gave no answer, and the worker goes on.
async fn apart(runtime: &mut Runtime, job: WorkerJob, running: &AtomicBool, inspector: &crate::inspector::Inspector) {
    running.store(true, Ordering::SeqCst);
    let done = AssertUnwindSafe(async { job(runtime).await }).catch_unwind().await;
    running.store(false, Ordering::SeqCst);
    if let Err(panic) = done {
        let message = format!("A job on the worker ended in a fault: {}", said(&*panic));
        inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Error, message));
    }
}

/// What a panic said.
fn said(panic: &(dyn std::any::Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
    text.unwrap_or("a panic")
}

enum Work {
    Task(Box<RunRequest>),
    Resume(TaskId, tokio_util::sync::CancellationToken),
}

async fn run(
    runtime: &mut Runtime,
    work: Work,
    (text, pulse): (&str, PulseId),
    state: &Mutex<Option<TaskInfo>>,
    lane: &Option<TaskId>,
    events: &mpsc::UnboundedSender<WorkerEvent>,
    scrubber: &nypi_vault::secrets::LiveScrubber,
) -> Result<RunOutcome, String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let agent = runtime.handle();
    let run = async {
        match work {
            Work::Task(request) => runtime.prompt_caused(Message::user_text(text), pulse, *request, &tx).await,
            Work::Resume(id, cancel) => {
                runtime.run_job(&Job::Resume(id), RunRequest { cancel: Some(cancel), ..Default::default() }, &tx).await
            }
        }
    };
    tokio::pin!(run);
    let result = loop {
        tokio::select! {
            result = &mut run => break result,
            Some(event) = rx.recv() => {
                observe(state, &event, scrubber);
                let _ = events.send(WorkerEvent::Runtime { task: lane.clone(), event });
            }
        }
    };
    while let Ok(event) = rx.try_recv() {
        let _ = events.send(WorkerEvent::Runtime { task: lane.clone(), event });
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
    if matches!(
        event,
        AgentEvent::ToolExecutionStart { .. }
            | AgentEvent::ToolExecutionUpdate { .. }
            | AgentEvent::ToolExecutionEnd { .. }
    ) {
        task.last_progress = Instant::now();
    }
    let changed = task.flight.observe(event);
    // A running command's output as the tracker keeps it, held here short and scrubbed: a
    // status report goes into chat's prompt.
    let tool = match (&changed, event) {
        (Some(crate::flight::FlightChange::Tool(tool)), _) => Some(tool.clone()),
        (None, AgentEvent::ToolExecutionUpdate { call_id, .. }) => {
            task.flight.flight().tools.iter().find(|tool| tool.call_id == *call_id).cloned()
        }
        _ => None,
    };
    if let Some(tool) = tool {
        match tool.state {
            ToolState::Running if !tool.output_tail.is_empty() => {
                task.tails.insert(tool.call_id.clone(), scrubber.scrub(&output_tail(&tool.output_tail)));
            }
            ToolState::Running => {}
            _ => {
                task.tails.remove(&tool.call_id);
            }
        }
    }
}

/// The last few lines of what a tool printed so far, for a status report.
fn output_tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let chars = tail.chars().count();
    if chars <= TAIL_CHARS { tail } else { format!("…{}", tail.chars().skip(chars - TAIL_CHARS).collect::<String>()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_agent::ToolOutput;

    fn agent(event: AgentEvent) -> RuntimeEvent {
        RuntimeEvent::Agent { event }
    }

    #[test]
    fn a_running_tool_shows_its_time_and_its_latest_lines() {
        let state = Mutex::new(Some(TaskInfo::new(None, "transcribe the talk".into(), PulseId("p-1".into()), None)));
        let scrubber = nypi_vault::secrets::LiveScrubber::fixed(nypi_vault::secrets::SecretScrubber::default());
        let start = AgentEvent::ToolExecutionStart {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            arguments: serde_json::json!({ "command": "whisper talk.mp3" }),
        };
        observe(&state, &agent(start), &scrubber);
        let mut tracked = state.lock().unwrap().as_ref().unwrap().flight.clone();
        tracked.backdate_tools(std::time::Duration::from_secs(42));
        state.lock().unwrap().as_mut().unwrap().flight = tracked;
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
        assert_eq!((info.tools()[0].state, info.tools()[0].duration_ms), (ToolState::Ok, Some(42_000)));
        assert!(info.tails.is_empty() && !info.describe().contains("latest output"));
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
