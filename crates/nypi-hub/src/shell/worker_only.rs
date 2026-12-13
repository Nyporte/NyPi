//! The worker alone behind the shell: one runtime, which runs one job at a time and holds its
//! thread while it does (Pi's RPC mode, decision D16). It serves `nypi rpc`, which speaks Pi's
//! protocol to a program, and a job nobody is talking to; no conversation runs on it (decision
//! D152: every conversation is `three_planes`). Between runs the runtime is here; while a job or
//! the user's shell command runs, the run owns it and gives it back when it ends, so the shell's
//! one loop keeps taking commands, approvals, and alerts meanwhile.

use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;

use nypi_agent::AgentHandle;
use nypi_ai::Message;
use nypi_core::attachments::UserAttachment;
use nypi_core::place::Focus;
use nypi_core::runtime::{InputHandle, Job, RunOutcome, RunRequest, Runtime, RuntimeEvent};
use nypi_core::session::BashExecution;
use nypi_hub_proto::{Command, Prompt, StreamingBehavior};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::records::{event_record, settled_record, sourced_record};
use super::{CommandId, Planes, Ran, Shell, bash_result};
use crate::commands;
use crate::protocol::{RuntimeCommand, Sourced};
use crate::records::{Disposition, Outgoing};

/// How long reflections on the last tasks get to finish once the input has closed.
const REFLECTIONS_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Work that owns the runtime until it ends, and hands it back with its result.
type Owning<T> = Pin<Box<dyn Future<Output = (Box<Runtime>, T)> + Send>>;

/// Serve a thread with the worker alone, for the front end `channel`. `first` runs before any
/// command is taken: a thread's interrupted tasks, resumed before new work (principle B6).
pub(crate) async fn serve(
    mut runtime: Runtime,
    commands: mpsc::UnboundedReceiver<impl Into<super::Input>>,
    out: mpsc::UnboundedSender<Outgoing>,
    channel: &str,
    first: Vec<Job>,
) -> Vec<String> {
    let shell = Shell::open(&mut runtime, channel, out);
    let planes = WorkerOnly { state: State::Idle(Box::new(runtime)), first: first.into() };
    super::serve(shell, planes, commands).await
}

pub(crate) struct WorkerOnly {
    state: State,
    /// Jobs to run before the first command.
    first: std::collections::VecDeque<Job>,
}

enum State {
    Idle(Box<Runtime>),
    Running(Box<Run>),
    /// The user's shell command: nothing else is taken but `abort_bash` and drafts.
    Bash {
        work: Owning<anyhow::Result<BashExecution>>,
        cancel: CancellationToken,
        id: CommandId,
    },
    /// Only while one state turns into the next.
    Moving,
}

/// A job under way.
struct Run {
    work: Owning<anyhow::Result<RunOutcome>>,
    events: mpsc::UnboundedReceiver<RuntimeEvent>,
    /// What the run was asked, for `/task`.
    asked: String,
    handle: AgentHandle,
    input: InputHandle,
    /// `get_state` while it runs, as it was when it began.
    state: Value,
    /// `abort` commands, answered once the run has ended.
    aborts: Vec<CommandId>,
}

pub(crate) enum Event {
    Record(RuntimeEvent),
    Ran(Box<Runtime>, anyhow::Result<RunOutcome>),
    Bashed(Box<Runtime>, anyhow::Result<BashExecution>),
}

impl WorkerOnly {
    fn runtime(&mut self) -> Option<&mut Runtime> {
        match &mut self.state {
            State::Idle(runtime) => Some(runtime.as_mut()),
            _ => None,
        }
    }

    /// Start `job` on the idle runtime, as `request` says.
    fn start(&mut self, shell: &mut Shell, job: Job, request: RunRequest) {
        let State::Idle(mut runtime) = std::mem::replace(&mut self.state, State::Moving) else { return };
        let (handle, input, state) = (runtime.handle(), runtime.input(), state(&runtime, true));
        let (sink, events) = mpsc::unbounded_channel::<RuntimeEvent>();
        let asked = match &job {
            Job::Prompt(text) | Job::Sourced { text, .. } => text.clone(),
            Job::Resume(id) => format!("(resumed) {id}"),
        };
        shell.retry_waiting = false;
        let work: Owning<_> = Box::pin(async move {
            let result = runtime.run_job(&job, request, &sink).await;
            (runtime, result)
        });
        self.state = State::Running(Box::new(Run { work, events, asked, handle, input, state, aborts: Vec::new() }));
    }

    fn handle(&self) -> Option<AgentHandle> {
        match &self.state {
            State::Idle(runtime) => Some(runtime.handle()),
            State::Running(run) => Some(run.handle.clone()),
            _ => None,
        }
    }
}

impl Planes for WorkerOnly {
    type Event = Event;

    async fn next_event(&mut self) -> Event {
        match &mut self.state {
            State::Running(run) => tokio::select! {
                (runtime, result) = &mut run.work => Event::Ran(runtime, result),
                Some(event) = run.events.recv() => Event::Record(event),
            },
            State::Bash { work, .. } => {
                let (runtime, result) = work.await;
                Event::Bashed(runtime, result)
            }
            State::Idle(_) | State::Moving => std::future::pending().await,
        }
    }

    async fn on_event(&mut self, shell: &mut Shell, event: Event) -> ControlFlow<()> {
        match event {
            Event::Record(event) => {
                shell.watch(&event);
                shell.records.emit(event_record(event));
            }
            Event::Ran(runtime, result) => {
                let State::Running(mut run) = std::mem::replace(&mut self.state, State::Moving) else {
                    self.state = State::Idle(runtime);
                    return ControlFlow::Continue(());
                };
                while let Ok(event) = run.events.try_recv() {
                    shell.records.emit(event_record(event));
                }
                let result = result.map_err(|error| format!("{error:#}"));
                shell.records.emit(settled_record(&result));
                for id in run.aborts {
                    shell.records.success(&id, "abort", None);
                }
                self.state = State::Idle(runtime);
            }
            Event::Bashed(runtime, result) => {
                if let State::Bash { id, .. } = std::mem::replace(&mut self.state, State::Idle(runtime)) {
                    shell.records.respond(&id, "bash", bash_result(result));
                }
            }
        }
        ControlFlow::Continue(())
    }

    async fn between(&mut self, shell: &mut Shell) {
        if !matches!(self.state, State::Idle(_)) {
            return;
        }
        if let Some(job) = self.first.pop_front() {
            return self.start(shell, job, RunRequest::default());
        }
        if let Some(runtime) = self.runtime() {
            shell.reflections(runtime.finished_reflections());
        }
        // What a schedule or a module sent while a run was under way goes first, in order.
        if let Some(sourced) = shell.later.pop_front() {
            self.start_sourced(shell, None, sourced).await;
        }
    }

    fn occupied(&self) -> bool {
        !matches!(self.state, State::Idle(_))
    }

    fn working(&self) -> bool {
        self.occupied()
    }

    fn refusal(&self, command: &Command, kind: &str) -> Option<String> {
        match (&self.state, command) {
            (State::Bash { .. }, Command::AbortBash | Command::Typing { .. }) => None,
            (State::Bash { .. }, _) => Some(format!("{kind} is not available while a bash command runs")),
            (State::Running(_), Command::Prompt(Prompt { streaming_behavior: None, source: None, .. })) => {
                Some("Agent is already running; set streamingBehavior to \"steer\" or \"followUp\" to queue".into())
            }
            (
                State::Running(_),
                Command::AbortBash | Command::Bash { .. } | Command::Runtime(_) | Command::Admin { .. },
            ) => Some(format!("{kind} is not available while a run is active")),
            _ => None,
        }
    }

    fn say(
        &mut self,
        shell: &mut Shell,
        id: CommandId,
        text: String,
        attachments: Vec<UserAttachment>,
        focus: Option<Focus>,
        reply_to: Option<String>,
    ) {
        if reply_to.is_some() {
            return shell.records.error(&id, "prompt", "A decision reply needs the conversation");
        }
        if self.runtime().is_none() {
            return shell.records.error(&id, "prompt", "Agent is already running");
        }
        // The run works where its sender is; nothing changes for a runtime with one place. What
        // the user attached goes with the run, which puts it before the model (decision D141).
        shell.records.started(&id, "prompt", None);
        self.start(shell, Job::Prompt(text), RunRequest { focus, attachments, ..Default::default() });
    }

    async fn command_line(&mut self, shell: &mut Shell, id: CommandId, line: String, focus: Option<Focus>) {
        let Some(runtime) = self.runtime() else {
            return shell.records.error(&id, "prompt", "Agent is already running");
        };
        let (output, result) = commands::run_command(runtime, &line, focus.clone()).await;
        shell.command_ran(self, Ran { id, output, result, focus });
    }

    fn expanded(&mut self, shell: &mut Shell, text: String, focus: Option<Focus>) -> Option<String> {
        self.start(shell, Job::Prompt(text), RunRequest { focus, ..Default::default() });
        None
    }

    async fn start_sourced(&mut self, shell: &mut Shell, asked: Option<CommandId>, sourced: Sourced) {
        if self.runtime().is_none() {
            if let Some(id) = &asked {
                shell.records.taken(id, "prompt", Ok(Disposition::Scheduled.into()), None);
            }
            return shell.later.push_back(sourced);
        }
        if let Some(id) = &asked {
            shell.records.started(id, "prompt", None);
        }
        // Said before the run: interfaces show where it came from instead of its text, which is
        // nobody's words.
        shell.records.emit(sourced_record(&sourced));
        // Named for its origin in the ledger for this run only, at its sender's focus.
        let origin = sourced.origin.map(String::from);
        let request = RunRequest { focus: sourced.focus, origin, ..Default::default() };
        let job = Job::Sourced { text: sourced.text, source: sourced.source, cause: sourced.cause };
        self.start(shell, job, request);
    }

    fn instruct(&mut self, shell: &mut Shell, id: CommandId, kind: &str, behavior: StreamingBehavior, text: String) {
        let input = match &self.state {
            State::Idle(runtime) => runtime.input(),
            State::Running(run) => run.input.clone(),
            _ => return shell.records.error(&id, kind, format!("{kind} is not available while a bash command runs")),
        };
        match behavior {
            StreamingBehavior::Steer => input.steer(Message::user_text(text)),
            StreamingBehavior::FollowUp => input.follow_up(Message::user_text(text)),
        }
        shell.records.taken(&id, kind, Ok(Disposition::Queued.into()), None);
    }

    fn clear_queue(&mut self) -> (Vec<Message>, Vec<Message>) {
        self.handle().map(|handle| (handle.steering.take_all(), handle.follow_up.take_all())).unwrap_or_default()
    }

    fn abort(&mut self, shell: &mut Shell, id: CommandId) {
        match &mut self.state {
            State::Running(run) => {
                run.handle.abort();
                run.aborts.push(id);
            }
            // Nothing runs to stop.
            _ => shell.records.success(&id, "abort", None),
        }
    }

    fn stop(&mut self) -> bool {
        match &self.state {
            State::Running(run) => run.handle.abort(),
            State::Bash { cancel, .. } => cancel.cancel(),
            State::Idle(_) | State::Moving => return false,
        }
        true
    }

    fn describe(&self) -> String {
        match &self.state {
            State::Running(run) => format!("Running: {}", run.asked),
            State::Bash { .. } => "Running your shell command.".into(),
            State::Idle(_) | State::Moving => "Idle.".into(),
        }
    }

    fn abort_bash(&mut self) {
        if let State::Bash { cancel, .. } = &self.state {
            cancel.cancel();
        }
    }

    fn bash(&mut self, shell: &mut Shell, id: CommandId, text: String, exclude: bool, focus: Option<Focus>) {
        if !matches!(self.state, State::Idle(_)) {
            return shell.records.error(&id, "bash", "bash is not available while a run is active");
        }
        let State::Idle(mut runtime) = std::mem::replace(&mut self.state, State::Moving) else { return };
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let work: Owning<_> = Box::pin(async move {
            let result = runtime.run_user_bash(&text, exclude, focus, stop).await;
            (runtime, result)
        });
        self.state = State::Bash { work, cancel, id };
    }

    fn state(&self) -> Value {
        match &self.state {
            State::Idle(runtime) => state(runtime, false),
            State::Running(run) => run.state.clone(),
            _ => Value::Null,
        }
    }

    async fn runtime_command(&mut self, shell: &mut Shell, id: CommandId, kind: String, command: RuntimeCommand) {
        let result = match self.runtime() {
            Some(runtime) => command.run(runtime).await,
            None => Err(format!("{kind} is not available while a run is active")),
        };
        shell.records.respond(&id, &kind, result);
    }

    fn input_closed(&mut self) {
        self.stop();
    }

    async fn finish(self) -> Vec<String> {
        let mut runtime = match self.state {
            State::Idle(runtime) => runtime,
            State::Running(run) => run.work.await.0,
            State::Bash { work, .. } => work.await.0,
            State::Moving => return Vec::new(),
        };
        // Input closed: let reflections on the last tasks finish saving what they learned.
        runtime.wait_reflections(REFLECTIONS_WAIT).await
    }
}

fn state(runtime: &Runtime, streaming: bool) -> Value {
    let handle = runtime.handle();
    json!({
        "model": runtime.model(),
        "thinkingLevel": runtime.agent.config.thinking.as_str(),
        "isStreaming": streaming,
        "isCompacting": false,
        "steeringMode": handle.steering.mode(),
        "followUpMode": handle.follow_up.mode(),
        "sessionFile": runtime.session_path(),
        "sessionId": runtime.session_id(),
        "sessionName": runtime.session_name(),
        "autoCompactionEnabled": runtime.settings.compaction.enabled,
        "messageCount": runtime.agent.messages.len(),
        "pendingMessageCount": handle.steering.len() + handle.follow_up.len(),
    })
}
