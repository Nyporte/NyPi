//! The worker alone behind the shell: one runtime, which runs one job at a time and holds the
//! conversation while it does (Pi's RPC mode, decision D16). It serves `nypi rpc`, a job nobody
//! is talking to, and a conversation with no chat model. Between runs the runtime is here; while
//! a job or the user's shell command runs, the run owns it and gives it back when it ends, so
//! the shell's one loop keeps taking commands, approvals, and alerts meanwhile.

use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;

use nypi_agent::AgentHandle;
use nypi_ai::Message;
use nypi_core::place::Focus;
use nypi_core::runtime::{InputHandle, Job, RunOutcome, Runtime, RuntimeEvent};
use nypi_core::session::BashExecution;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::records::{event_record, settled_record, sourced_record};
use super::{CommandId, Planes, Shell, bash_result};
use crate::commands;
use crate::protocol::{Behavior, HubCommand, RuntimeCommand, Sourced};
use crate::records::Outgoing;

/// How long reflections on the last tasks get to finish once the input has closed.
const REFLECTIONS_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Work that owns the runtime until it ends, and hands it back with its result.
type Owning<T> = Pin<Box<dyn Future<Output = (Box<Runtime>, T)> + Send>>;

/// Serve a thread with the worker alone, for the front end `channel`. `first` runs before any
/// command is taken: a thread's interrupted tasks, resumed before new work (principle B6).
pub(crate) async fn serve(
    mut runtime: Runtime,
    commands: mpsc::UnboundedReceiver<String>,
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
    handle: AgentHandle,
    input: InputHandle,
    /// `get_state` while it runs, as it was when it began.
    state: Value,
    /// `abort` commands, answered once the run has ended.
    aborts: Vec<CommandId>,
    /// The front end's name, given back as the ledger's origin when a sourced run ends.
    origin: Option<String>,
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

    /// Start `job` on the idle runtime.
    fn start(&mut self, shell: &mut Shell, job: Job, origin: Option<String>) {
        let State::Idle(mut runtime) = std::mem::replace(&mut self.state, State::Moving) else { return };
        let (handle, input, state) = (runtime.handle(), runtime.input(), state(&runtime, true));
        let (sink, events) = mpsc::unbounded_channel::<RuntimeEvent>();
        shell.retry_waiting = false;
        let work: Owning<_> = Box::pin(async move {
            let result = runtime.run_job(&job, &sink).await;
            (runtime, result)
        });
        self.state = State::Running(Box::new(Run { work, events, handle, input, state, aborts: Vec::new(), origin }));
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
            Event::Ran(mut runtime, result) => {
                let State::Running(mut run) = std::mem::replace(&mut self.state, State::Moving) else {
                    self.state = State::Idle(runtime);
                    return ControlFlow::Continue(());
                };
                while let Ok(event) = run.events.try_recv() {
                    shell.records.emit(event_record(event));
                }
                let result = result.map_err(|error| format!("{error:#}"));
                shell.records.emit(Outgoing::settled(settled_record(&result), result.ok()));
                for id in run.aborts {
                    shell.records.success(&id, "abort", None);
                }
                if let Some(front_end) = run.origin {
                    runtime.set_origin(front_end);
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
            return self.start(shell, job, None);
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

    fn refusal(&self, command: &HubCommand, kind: &str) -> Option<String> {
        match (&self.state, command) {
            (State::Bash { .. }, HubCommand::AbortBash | HubCommand::Typing(_)) => None,
            (State::Bash { .. }, _) => Some(format!("{kind} is not available while a bash command runs")),
            (State::Running(_), HubCommand::Prompt { behavior: None, .. }) => {
                Some("Agent is already running; set streamingBehavior to \"steer\" or \"followUp\" to queue".into())
            }
            (
                State::Running(_),
                HubCommand::AbortBash
                | HubCommand::Bash { .. }
                | HubCommand::Runtime(_)
                | HubCommand::Admin { .. }
                | HubCommand::Unknown,
            ) => Some(format!("{kind} is not available while a run is active")),
            _ => None,
        }
    }

    fn say(&mut self, shell: &mut Shell, id: CommandId, text: String, focus: Option<Focus>) {
        let Some(runtime) = self.runtime() else {
            return shell.records.error(&id, "prompt", "Agent is already running");
        };
        // The run works where its sender is; nothing changes for a runtime with one place.
        runtime.set_focus(focus);
        shell.records.started(&id, "prompt");
        self.start(shell, Job::Prompt(text), None);
    }

    async fn command_line(&mut self, shell: &mut Shell, id: CommandId, line: String, focus: Option<Focus>) {
        let Some(runtime) = self.runtime() else {
            return shell.records.error(&id, "prompt", "Agent is already running");
        };
        runtime.set_focus(focus);
        let (output, result) = commands::run_command(runtime, &line).await;
        shell.command_ran(self, id, output, result);
    }

    fn expanded(&mut self, shell: &mut Shell, text: String) {
        self.start(shell, Job::Prompt(text), None);
    }

    async fn start_sourced(&mut self, shell: &mut Shell, asked: Option<CommandId>, sourced: Sourced) {
        let Some(runtime) = self.runtime() else {
            if let Some(id) = &asked {
                shell.records.success(id, "prompt", Some(json!({ "disposition": "scheduled" })));
            }
            return shell.later.push_back(sourced);
        };
        if let Some(id) = &asked {
            shell.records.started(id, "prompt");
        }
        // Said before the run: interfaces show where it came from instead of its text, which is
        // nobody's words.
        shell.records.emit(sourced_record(&sourced));
        let front_end = runtime.channel().to_string();
        if let Some(origin) = &sourced.origin {
            runtime.set_origin(origin.clone());
        }
        runtime.set_focus(sourced.focus);
        let job = Job::Sourced { text: sourced.text, source: sourced.source, cause: sourced.cause };
        self.start(shell, job, Some(front_end));
    }

    fn instruct(&mut self, shell: &mut Shell, id: CommandId, kind: &str, behavior: Behavior, text: String) {
        let input = match &self.state {
            State::Idle(runtime) => runtime.input(),
            State::Running(run) => run.input.clone(),
            _ => return shell.records.error(&id, kind, format!("{kind} is not available while a bash command runs")),
        };
        match behavior {
            Behavior::Steer => input.steer(Message::user_text(text)),
            Behavior::FollowUp => input.follow_up(Message::user_text(text)),
        }
        shell.records.success(&id, kind, Some(json!({ "disposition": "queued" })));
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

    fn stop(&mut self) {
        if let State::Running(run) = &self.state {
            run.handle.abort();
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
        runtime.set_focus(focus);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let work: Owning<_> = Box::pin(async move {
            let result = runtime.run_user_bash(&text, exclude, stop).await;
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
        match &self.state {
            State::Running(run) => run.handle.abort(),
            State::Bash { cancel, .. } => cancel.cancel(),
            State::Idle(_) | State::Moving => {}
        }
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
