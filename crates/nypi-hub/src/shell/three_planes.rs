//! Chat, the Principal, and the task pool's workers behind the shell (decision D84): what
//! `chat::start` assembles, and what every conversation runs on (decision D152). Chat answers at
//! once; the Principal decides and starts tasks; the workers act. A message goes to chat, never
//! straight to a worker, so the user is answered while work is under way, and nothing here waits
//! for a task: the runtime's own commands and the user's shell commands run on the worker's
//! runtime once it is idle, off the shell's loop.
//!
//! On the wire: records from a module carry `"module": "chat"` or `"worker"`; `chat_settled` ends
//! a chat reply (`working` says whether more is to come of that very exchange, whatever else
//! runs), and each record of a piece of work carries its trace (decision D136); `chat_cancelled`
//! takes back a reply that had begun to show and was set aside for the user's message (decision
//! D101); `task_started` begins a worker task; `user_said` is a message of the user's as it was
//! taken, for interfaces that show what others said. A prompt that is not the user's words
//! (`"source"`) skips chat: a fired schedule's prompt and webhook material wake the Principal
//! (`P1`), a Global Duty Review asked for by hand is its `P2` activation (decision D145; the ones
//! that fall due by the clocks it starts itself), and the rest goes to a worker, after what runs.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use nypi_ai::Message;
use nypi_core::attachments::UserAttachment;
use nypi_core::chat::{self, ChatHandle, ChatOptions, ModuleEvent};
use nypi_core::inspector::{Alert, AlertLevel};
use nypi_core::ledger::TaskRecord;
use nypi_core::place::Focus;
use nypi_core::principal::handed::{self, Handed, Kind};
use nypi_core::pulse::{Delivery, PulseSource};
use nypi_core::runtime::{RunOutcome, Runtime};
use nypi_core::worker::{WorkerEvent, WorkerHandle};
use nypi_hub_proto::StreamingBehavior;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::records::{activation_finished, alert_record, event_record, settled, sourced_record};
use super::{CommandId, Planes, Ran, Records, Shell, bash_result};
use crate::commands::{self, CommandResult};
use crate::protocol::{RuntimeCommand, Sourced};
use crate::records::{
    ChatFailed, ChatSettled, Disposition, FromHub, HubRecord, Module, Outgoing, Review, Reviewed, RunEvent, Settled,
    Taken,
};

/// How often an idle conversation looks for reflections that have finished, to say what they
/// learned (the worker alone, behind `nypi rpc`, says it whenever it waits for a command).
const REFLECTIONS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Serve a conversation until its command stream closes. `interrupted` are the tasks its last
/// process left; the newest is resumed before anything else. When the planes cannot open (the
/// Principal's accepted work does not read), the conversation says so and ends at once. The
/// hub opens its conversation with `open` and `run` instead, so that its start fails then.
#[cfg(test)]
pub(crate) async fn serve(
    runtime: Runtime,
    commands: mpsc::UnboundedReceiver<impl Into<super::Input>>,
    out: mpsc::UnboundedSender<Outgoing>,
    channel: &str,
    interrupted: Vec<TaskRecord>,
    options: ChatOptions,
    pool: LivePool,
) -> Vec<String> {
    let alerts = out.clone();
    match open(runtime, out, channel, interrupted, options, pool) {
        Ok(opened) => run(opened, commands).await,
        Err(error) => {
            let alert = Alert::new(AlertLevel::Error, format!("The conversation could not open: {error}"));
            let _ = alerts.send(Outgoing::new(alert_record(&alert)));
            Vec::new()
        }
    }
}

/// A conversation whose planes are up, not yet taking commands.
pub(crate) struct Opened {
    shell: Shell,
    planes: ThreePlanes,
}

/// Open a conversation's planes (decision D84) on `runtime`, in the hub's own process: what the
/// Principal accepted before is restored as they open. An error when that cannot be read: a hub
/// must not run on with a Principal that never answers, so its start fails instead.
pub(crate) fn open(
    mut runtime: Runtime,
    out: mpsc::UnboundedSender<Outgoing>,
    channel: &str,
    interrupted: Vec<TaskRecord>,
    options: ChatOptions,
    pool: LivePool,
) -> std::io::Result<Opened> {
    let shell = Shell::open(&mut runtime, channel, out);
    let paths = runtime.paths.clone();
    let (chat, events) = chat::start_in_hub(runtime, options)?;
    let _ = pool.set(chat.pool().clone());
    if let Some(note) = nypi_core::worker::resume_interrupted(chat.worker(), &interrupted) {
        shell.records.emit(alert_record(&Alert::new(AlertLevel::Notice, note)));
    }
    let mut reflections = tokio::time::interval(REFLECTIONS_EVERY);
    reflections.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let planes = ThreePlanes { chat, events, paths, held: Held::default(), bash: Arc::default(), reflections };
    Ok(Opened { shell, planes })
}

/// Take commands on an opened conversation until its command stream closes.
pub(crate) async fn run(opened: Opened, commands: mpsc::UnboundedReceiver<impl Into<super::Input>>) -> Vec<String> {
    super::serve(opened.shell, opened.planes, commands).await
}

/// Where a conversation's task pool is handed out once its planes are up (decision D221): the
/// hub's commands stop a cancelled task's run through it, in process.
pub type LivePool = Arc<std::sync::OnceLock<nypi_core::task_pool::TaskPool>>;

pub(crate) struct ThreePlanes {
    chat: ChatHandle,
    events: mpsc::UnboundedReceiver<ModuleEvent>,
    paths: nypi_core::config::Paths,
    /// Reports of settled tasks the principal is reviewing, by task: shown only if chat, having
    /// accepted one, says nothing of its own.
    held: Held,
    /// The user's shell commands waiting for or running on the worker's runtime, each under
    /// its own number, for `abort_bash`.
    bash: Arc<Mutex<Bash>>,
    reflections: tokio::time::Interval,
}

// An event is made and handled at once, never kept, so the largest variant's size costs nothing.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Event {
    /// None when the modules have stopped.
    Module(Option<ModuleEvent>),
    Reflections,
}

/// The user's shell commands, each under its own number: an abort stops every one of them,
/// and one that ends takes away only its own.
#[derive(Default)]
struct Bash {
    next: u64,
    running: HashMap<u64, CancellationToken>,
}

/// Reports of settled tasks the Principal is reviewing, by task.
#[derive(Default)]
struct Held(HashMap<String, Settled>);

impl Held {
    fn hold(&mut self, key: String, settled: Settled) {
        self.0.insert(key, settled);
    }

    /// The Principal's verdict on `task`: which task's full report it is, and the report to
    /// show when it was accepted without words of chat's own. The entry goes either way: a task
    /// sent back is held anew when it settles under review again, and one that never does
    /// (cancelled meanwhile) would otherwise stay for the thread's whole life.
    fn verdict(&mut self, task: &str, accepted: bool, said: bool) -> (Option<String>, Option<Settled>) {
        let held = self.0.remove(task);
        let report = held.as_ref().and_then(|settled| settled.task.clone());
        (report, held.filter(|_| accepted && !said))
    }
}

/// Start a sourced prompt on the idle worker, as a task named for its origin: the run carries
/// that name in the ledger, and the worker's own front end is its name again once it ends.
async fn start_sourced(records: &Records, worker: &WorkerHandle, sourced: Sourced) -> Result<(), String> {
    records.emit(sourced_record(&sourced));
    let Sourced { text, source, origin, cause, focus, .. } = sourced;
    let request = nypi_core::runtime::RunRequest { focus, origin: origin.map(String::from), ..Default::default() };
    worker.start_with(&text, source, cause, request).map(|_| ())
}

impl ThreePlanes {
    /// Hand a sourced prompt to the Principal as an activation (decision D85): what it wakes
    /// with is the Principal's own policy (`principal::handed`).
    fn wake_principal(&mut self, records: &Records, sourced: Sourced) -> Result<(Taken, String), String> {
        let kind = sourced.handed().ok_or("nothing here decides a prompt from there")?;
        let Sourced { text, source, origin, cause, focus, note, .. } = sourced;
        // One Global Duty Review at a time (decision D145). The Principal lets a second one go
        // too; refused here, whoever asked hears why.
        if kind == Kind::Review && self.chat.principal().reviewing() {
            return Err("a Global Duty Review is already under way".into());
        }
        let handed = Handed { kind, text, source, focus, note };
        let trigger = handed::trigger(&self.paths, handed);
        let activation = trigger
            .occurrence()
            .map_or_else(nypi_core::principal::new_activation_id, |(id, number)| format!("a-{id}-{number}"));
        // What it begins is of the trace it continues, else of its own (decision D121).
        let trace = trigger.trace_id().unwrap_or(&activation).to_string();
        self.chat.principal().wake_caused(activation.clone(), trigger, cause).map_err(|error| error.to_string())?;
        let queued = FromHub::ActivationQueued { activation: activation.clone(), origin };
        records.emit(queued.record().in_trace(Some(trace.clone())));
        Ok((Taken::activation(activation), trace))
    }

    /// The record of a task's run that ended. One the principal is about to review says so
    /// (`"review": "pending"`, with the task's key): interfaces then hold the report back, and it
    /// is kept in `held` in case the principal accepts it without words of its own. `lane` marks
    /// a task that worked beside the conversation's own.
    fn settled(&mut self, outcome: Result<RunOutcome, String>, lane: Option<&str>, trace: Option<String>) -> HubRecord {
        let mut settled = settled(&outcome);
        if let Some(key) = self.chat.review_pending(&outcome) {
            settled.review = Some(Review::Pending);
            settled.key = Some(key.clone());
            self.held.hold(key, settled.clone());
        }
        let mut record = FromHub::AgentSettled(settled).record().in_trace(trace);
        record.lane = lane.map(str::to_string);
        record
    }

    async fn module_event(&mut self, shell: &mut Shell, event: ModuleEvent) {
        let records = shell.records.clone();
        match event {
            ModuleEvent::Chat { event, trace_id } => {
                let event = FromHub::Event(RunEvent::Agent(event)).record();
                records.emit(event.from_module(Module::Chat).in_trace(trace_id));
            }
            // `working`: more is to come of this exchange (the Principal was handed something, or
            // a lookup's reply follows this one, decision D114), whatever else runs: a task nobody
            // here asked for never keeps an answered interface waiting (decision D136).
            // `stimulus`: the Principal had chat tell the user this.
            ModuleEvent::Replied { text, pulse, signalled, lookup, stimulus, words, trace_id } => {
                let settled = ChatSettled {
                    reply: text,
                    pulse: Some(pulse.0),
                    working: signalled || lookup,
                    stimulus,
                    lookup,
                    words,
                };
                records.emit(FromHub::ChatSettled(settled).record().in_trace(trace_id));
            }
            // A reply that had begun to show was set aside for the user's message (D101).
            ModuleEvent::ChatCancelled => records.emit(FromHub::ChatCancelled),
            ModuleEvent::ChatFailed { error, delegated, trace_id } => {
                let failed = ChatFailed { error, delegated, working: delegated };
                records.emit(FromHub::ChatFailed(failed).record().in_trace(trace_id));
            }
            ModuleEvent::Retry { notice, trace_id } => {
                let notice = FromHub::Event(RunEvent::Retry(notice)).record();
                records.emit(notice.from_module(Module::Chat).in_trace(trace_id));
            }
            ModuleEvent::Worker(WorkerEvent::Started { task, text, pulse, trace_id }) => {
                let mut started = FromHub::TaskStarted { task: text, pulse: Some(pulse.0) }.record().in_trace(trace_id);
                // A task of the pool, beside the conversation's own worker: the same records,
                // marked with the task (`lane`), so nobody takes them for the main run's.
                started.lane = task.map(|task| task.0);
                records.emit(started);
            }
            ModuleEvent::Worker(WorkerEvent::Runtime { task: None, event }) => {
                shell.watch(&event);
                records.emit(event_record(event).from_module(Module::Worker));
            }
            ModuleEvent::Worker(WorkerEvent::Settled { task: None, outcome, trace_id, .. }) => {
                records.emit(self.settled(outcome, None, trace_id));
                // What a schedule or a module sent meanwhile goes next, in order.
                if let Some(sourced) = shell.later.pop_front() {
                    self.start_sourced(shell, None, sourced).await;
                }
            }
            ModuleEvent::Worker(WorkerEvent::Runtime { task: Some(task), event }) => {
                records.emit(event_record(event).from_module(Module::Worker).in_lane(&task.0));
            }
            ModuleEvent::Worker(WorkerEvent::Settled { task: Some(task), outcome, trace_id, .. }) => {
                records.emit(self.settled(outcome, Some(&task.0), trace_id))
            }
            // The principal's verdict on a settled task. Sent back, it is working again and the
            // user hears nothing. Accepted without words of chat's own, the worker's report is
            // the answer, as it was before reviews (decision D19).
            ModuleEvent::ActivationFinished { decision, working, words } => {
                let trace = decision.trace_id.clone();
                let finished = FromHub::ActivationFinished(activation_finished(decision, working, words));
                records.emit(finished.record().in_trace(trace));
            }
            ModuleEvent::Reviewed { task, accepted, said, round, words, trace_id } => {
                let (report, shown) = self.held.verdict(&task, accepted, said);
                let reviewed = Reviewed { key: task, task: report, accepted, said, round, words };
                records.emit(FromHub::TaskReviewed(reviewed).record().in_trace(trace_id.clone()));
                if let Some(shown) = shown {
                    records.emit(FromHub::TaskReport(shown).record().in_trace(trace_id));
                }
            }
        }
    }
}

impl Planes for ThreePlanes {
    type Event = Event;

    async fn next_event(&mut self) -> Event {
        tokio::select! {
            event = self.events.recv() => Event::Module(event),
            _ = self.reflections.tick(), if self.chat.worker().current().is_none() => Event::Reflections,
        }
    }

    async fn on_event(&mut self, shell: &mut Shell, event: Event) -> ControlFlow<()> {
        match event {
            Event::Module(None) => return ControlFlow::Break(()),
            Event::Module(Some(event)) => self.module_event(shell, event).await,
            Event::Reflections => {
                // What Lucia learned from a finished task, once its reflection is through.
                let worker = self.chat.worker().clone();
                let records = shell.records.clone();
                tokio::spawn(async move {
                    let said = worker.with(|runtime| Box::pin(async move { runtime.finished_reflections() })).await;
                    for summary in said.unwrap_or_default() {
                        records.emit(FromHub::Reflection { summary });
                    }
                });
            }
        }
        ControlFlow::Continue(())
    }

    /// The user always talks to chat, whatever runs.
    fn occupied(&self) -> bool {
        false
    }

    fn working(&self) -> bool {
        self.chat.worker().current().is_some()
    }

    fn words(&self, text: String, attached: bool) -> Result<String, String> {
        let text = text.trim();
        match text.is_empty() && !attached {
            true => Err("message is required".into()),
            false => Ok(text.to_string()),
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
        // Said once, by the shell's side: the modules' own transcripts also hold notes that are
        // not the user's words.
        shell.records.emit(FromHub::UserSaid { text: super::said_text(&text, &attachments) });
        let trace = self.chat.say_to(text, focus, attachments, reply_to);
        shell.records.started(&id, "prompt", Some(trace));
    }

    async fn command_line(&mut self, shell: &mut Shell, id: CommandId, line: String, focus: Option<Focus>) {
        // On the worker's runtime, off the loop: it waits for a running task to end, and approvals
        // and output keep flowing meanwhile. It works where its sender is, as behind the worker
        // alone (a `!` command, a skill's prompt).
        let (worker, chat, ran) = (self.chat.worker().clone(), self.chat.clone(), shell.ran());
        let sent_from = focus.clone();
        tokio::spawn(async move {
            let done = worker
                .with(move |runtime| {
                    Box::pin(async move {
                        let before = runtime.session_id();
                        let done = commands::run_command(runtime, &line, focus).await;
                        // Another session (`/new`): chat moves to it, told by its id and only once
                        // there is one (decision D134).
                        let session = runtime.session_id();
                        if session != before {
                            chat.reset(session);
                        }
                        done
                    })
                })
                .await;
            let (output, result) = done.unwrap_or_else(|| ("The worker has stopped.".into(), CommandResult::Handled));
            let _ = ran.send(Ran { id, output, result, focus: sent_from });
        });
    }

    fn expanded(&mut self, _shell: &mut Shell, text: String, focus: Option<Focus>) -> Option<String> {
        Some(self.chat.say_from(text, focus))
    }

    /// The command ran in the worker's runtime; chat answers the next message with it in view.
    fn ran(&mut self, context: Option<Box<Message>>) {
        if let Some(message) = context {
            self.chat.add_context(*message);
        }
    }

    /// What is the Principal's to decide (decision D85): a fired schedule, material handed in,
    /// a Global Duty Review asked for by hand.
    fn decides(&self, sourced: &Sourced) -> bool {
        sourced.handed().is_some()
    }

    fn wake(&mut self, shell: &mut Shell, sourced: Sourced) -> Result<(Taken, String), String> {
        self.wake_principal(&shell.records, sourced)
    }

    async fn start_sourced(&mut self, shell: &mut Shell, asked: Option<CommandId>, sourced: Sourced) {
        let started = start_sourced(&shell.records, self.chat.worker(), sourced).await;
        match asked {
            Some(id) => shell.records.taken(&id, "prompt", started.map(|()| Disposition::Started.into()), None),
            None => {
                if let Err(error) = started {
                    let message = format!("A scheduled prompt could not start: {error}");
                    shell.records.emit(alert_record(&Alert::new(AlertLevel::Error, message)));
                }
            }
        }
    }

    fn instruct(&mut self, shell: &mut Shell, id: CommandId, kind: &str, behavior: StreamingBehavior, text: String) {
        // With nothing running, a steer or a follow-up is simply the next message.
        if self.chat.pool().running() == 0 {
            shell.records.emit(FromHub::UserSaid { text: text.clone() });
            let trace = self.chat.say(text);
            return shell.records.started(&id, kind, Some(trace));
        }
        let delivery = match behavior {
            StreamingBehavior::Steer => Delivery::Steer,
            StreamingBehavior::FollowUp => Delivery::FollowUp,
        };
        let source = PulseSource::UserInput { channel: shell.channel.clone() };
        // The one task that works; with several, the caller is told to name one to chat.
        let pool = self.chat.pool();
        // Its trace is the task's it joins: read before, since the task may end with it.
        let own = pool.own().current().and_then(|run| run.trace_id);
        let queued = pool.instruct(None, &text, delivery, source, None);
        let trace = queued.as_ref().ok().and_then(|task| pool.trace(task)).or(own);
        shell.records.taken(&id, kind, queued.map(|_| Disposition::Queued.into()), trace);
    }

    fn clear_queue(&mut self) -> (Vec<Message>, Vec<Message>) {
        self.chat.worker().clear_queue()
    }

    fn abort(&mut self, shell: &mut Shell, id: CommandId) {
        self.stop();
        shell.records.success(&id, "abort", None);
    }

    fn stop(&mut self) -> bool {
        // Chat's own turn too, though no task runs: an answer, a lookup, a stimulus.
        let busy = self.chat.is_busy() || !self.bash.lock().unwrap().running.is_empty();
        self.abort_bash();
        self.chat.abort() || busy
    }

    fn describe(&self) -> String {
        self.chat.pool().describe(None)
    }

    fn abort_bash(&mut self) {
        for bash in self.bash.lock().unwrap().running.values() {
            bash.cancel();
        }
    }

    /// On the worker's runtime once it is idle, off the loop.
    fn bash(&mut self, shell: &mut Shell, id: CommandId, text: String, exclude: bool, focus: Option<Focus>) {
        let (worker, running, records) = (self.chat.worker().clone(), self.bash.clone(), shell.records.clone());
        let cancel = CancellationToken::new();
        let number = {
            let mut bash = running.lock().unwrap();
            bash.next += 1;
            let number = bash.next;
            bash.running.insert(number, cancel.clone());
            number
        };
        tokio::spawn(async move {
            let ran = worker
                .with(move |runtime| {
                    Box::pin(async move { runtime.run_user_bash(&text, exclude, focus, cancel).await })
                })
                .await;
            running.lock().unwrap().running.remove(&number);
            let result = match ran {
                Some(ran) => bash_result(ran),
                None => Err("the worker has stopped".into()),
            };
            records.respond(&id, "bash", result);
        });
    }

    fn state(&self) -> Value {
        json!({ "isStreaming": self.chat.pool().running() > 0 })
    }

    /// On the worker once it is idle, off the loop. One that leaves the worker on another
    /// conversation starts chat afresh too.
    async fn runtime_command(&mut self, shell: &mut Shell, id: CommandId, kind: String, command: RuntimeCommand) {
        let (worker, chat, records) = (self.chat.worker().clone(), self.chat.clone(), shell.records.clone());
        tokio::spawn(async move {
            let changes = command.changes_conversation();
            let result = worker
                .with(move |runtime| {
                    Box::pin(async move {
                        let result = command.run(runtime).await;
                        if changes && result.is_ok() {
                            chat.reset(runtime.session_id());
                        }
                        result
                    })
                })
                .await;
            let result = result.unwrap_or_else(|| Err("the worker has stopped".into()));
            records.respond(&id, &kind, result);
        });
    }

    /// Nothing holds the conversation here, so the shell ends at once and `finish` stops it.
    fn input_closed(&mut self) {}

    async fn finish(mut self) -> Vec<String> {
        // Closed, not aborted: what the Principal asked chat to tell waits for the next start.
        self.chat.close();
        // A shell command of the user's still running would hold the worker, and the wait
        // below with it, until it ended by itself.
        self.abort_bash();
        // Input closed: let reflections on the last tasks finish saving what they learned.
        let waited = self
            .chat
            .worker()
            .with(|runtime| Box::pin(async move { runtime.wait_reflections(std::time::Duration::from_secs(30)).await }))
            .await;
        waited.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
    use nypi_core::config::Paths;
    use nypi_core::ledger::{Ledger, TaskState};
    use nypi_core::runtime::{RuntimeOptions, SessionMode};

    use super::*;

    /// Every record until the exchange the command `id` began is over, as an interface follows it.
    async fn exchange(records: &mut mpsc::UnboundedReceiver<Value>, id: &str) -> Vec<Value> {
        let mut tracker = nypi_hub_proto::ExchangeTracker::new();
        tracker.sent(id, ());
        let mut seen = Vec::new();
        loop {
            let record = next_of_any(records).await;
            let observed = tracker.observe(&crate::daemon::tests::typed(record.clone()).record);
            seen.push(record);
            if !observed.ended.is_empty() {
                return seen;
            }
        }
    }

    async fn next_of(records: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
        loop {
            let record = tokio::time::timeout(std::time::Duration::from_secs(20), records.recv())
                .await
                .unwrap_or_else(|_| panic!("no {kind} record"))
                .expect("the loop ended");
            if record["type"] == kind {
                return record;
            }
        }
    }

    /// A conversation's runtime, whose worker is scripted by `worker`; chat and the Principal
    /// get scripts of their own (`options`, `with_principal`).
    fn thread(home: &std::path::Path, work: &std::path::Path, worker: &FauxProvider) -> Runtime {
        crate::daemon::tests::native_planes(home);
        Runtime::new(RuntimeOptions {
            cwd: work.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(worker.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap()
    }

    fn options(chat: &FauxProvider) -> ChatOptions {
        ChatOptions { stream_fn: Some(chat.stream_fn()), ..Default::default() }
    }

    fn with_principal(chat: &FauxProvider, principal: &FauxProvider) -> ChatOptions {
        ChatOptions { principal_stream_fn: Some(principal.stream_fn()), ..options(chat) }
    }

    /// A first reply that promises a lookup settles as `working` (decision D114), so every
    /// interface waits for the second reply; the lookup's answer settles the turn.
    #[tokio::test]
    async fn a_lookup_settles_twice_the_first_still_working() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let chat = FauxProvider::answering(|ctx| {
            Some(if ctx.tools.is_empty() {
                FauxResponse::text("Let me check the task list.\n[[LOOKUP]]")
            } else if matches!(ctx.messages.last(), Some(nypi_ai::Message::ToolResult(_))) {
                FauxResponse::text("Nothing is running.")
            } else {
                FauxResponse::tool_call("l1", "inspect_task", json!({}))
            })
        });
        let worker = FauxProvider::new(vec![]);
        let runtime = thread(home.path(), work.path(), &worker);
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = with_principal(&chat, &FauxProvider::new(vec![]));
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });
        commands
            .send(crate::shell::request_of(json!({ "id": 1, "type": "prompt", "message": "is anything running?" })))
            .unwrap();
        let first = next_of(&mut records, "chat_settled").await;
        assert_eq!(
            (first["reply"].clone(), first["working"].clone(), first["lookup"].clone()),
            (json!("Let me check the task list."), json!(true), json!(true)),
            "the first reply says a lookup's reply follows"
        );
        let second = next_of(&mut records, "chat_settled").await;
        assert_eq!((second["reply"].clone(), second["working"].clone()), (json!("Nothing is running."), json!(false)));
        assert!(second.get("lookup").is_none(), "{second}");
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn chat_answers_at_once_hands_work_over_and_answers_again_while_it_runs() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let chat = FauxProvider::new(vec![
            FauxResponse::text("Hello! What shall we do?"),
            FauxResponse::text("On it; I'll tell you when it is pushed.\n[[PRINCIPAL]]"),
            FauxResponse::text("It is waiting for your approval to push."),
        ]);
        // The Principal starts the task chat signalled.
        let principal = FauxProvider::new(vec![
            FauxResponse::tool_call(
                "p1",
                "start_task",
                json!({ "instruction": "Push the release branch.", "include_conversation": true }),
            ),
            FauxResponse::text("Started the push."),
        ]);
        // The worker's first step waits for an approval, so chat can be asked meanwhile.
        let worker = FauxProvider::new(vec![
            FauxResponse::tool_call("w1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed the branch.\n\nDone: the release branch is pushed."),
        ]);
        let paths = Paths { home: home.path().to_path_buf() };
        let runtime = thread(home.path(), work.path(), &worker);
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = with_principal(&chat, &principal);
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();

        // Small talk is answered by chat alone: no task.
        send(json!({ "id": 1, "type": "prompt", "message": "hi Lucia" }));
        assert_eq!(next_of(&mut records, "response").await["data"]["disposition"], "started");
        let hello = next_of(&mut records, "chat_settled").await;
        assert_eq!(
            (hello["reply"].clone(), hello["working"].clone()),
            (json!("Hello! What shall we do?"), json!(false))
        );
        assert_eq!(worker.requests().len(), 0, "the strong model was not asked");

        // Work is handed up to the Principal, which starts it; chat's reply does not wait for it.
        send(json!({ "id": 2, "type": "prompt", "message": "push the release branch" }));
        // The three arrive over different paths, so in no fixed order.
        let (mut started, mut said, mut asked) = (None, None, None);
        while started.is_none() || said.is_none() || asked.is_none() {
            let record = next_of_any(&mut records).await;
            match record["type"].as_str().unwrap_or_default() {
                "task_started" => started = Some(record),
                "chat_settled" => said = Some(record),
                "approval_request" => asked = Some(record),
                _ => {}
            }
        }
        // The task carries the conversation, chat's reply included (the hand-over follows it).
        let (started, reply) = (started.unwrap(), said.as_ref().unwrap());
        assert_eq!((&started["trace_id"], reply["working"].clone()), (&reply["trace_id"], json!(true)), "{started}");
        let task = started["task"].as_str().unwrap().to_string();
        assert!(task.starts_with("Push the release branch.") && task.contains("You: On it; I'll tell you"), "{task}");
        let (said, asked) = (said.unwrap(), asked.unwrap());
        assert_eq!(said["reply"], "On it; I'll tell you when it is pushed.");
        assert_eq!(asked["summary"], "echo would git push");

        // While the worker waits, chat still answers.
        send(json!({ "id": 3, "type": "prompt", "message": "how is it going?" }));
        let status = next_of(&mut records, "chat_settled").await;
        assert_eq!(
            (status["reply"].clone(), status["working"].clone()),
            (json!("It is waiting for your approval to push."), json!(false)),
            "the answer is whole, whatever still works (decision D136)"
        );
        assert!(status["trace_id"].is_string() && status["trace_id"] != said["trace_id"], "a turn of its own");

        send(json!({ "type": "approval_response", "id": asked["id"], "approved": true }));
        let settled = next_of(&mut records, "agent_settled").await;
        assert_eq!(settled["status"]["text"], "the release branch is pushed.");
        assert!(settled["answer"].as_str().unwrap().starts_with("Pushed the branch."));
        let task = Ledger::new(paths.ledger()).load().into_values().next().unwrap();
        assert_eq!((task.state, task.owner.as_str(), task.origin.as_str()), (TaskState::Done, "worker", "hub"));

        send(json!({ "id": 4, "type": "get_state" }));
        assert_eq!(next_of(&mut records, "response").await["data"], json!({ "isStreaming": false }));
        // The session tree is the worker's runtime's: chat in front takes no command away.
        send(json!({ "id": 5, "type": "fork" }));
        assert_eq!(next_of(&mut records, "response").await["error"], "entryId is required");
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn records_say_which_module_they_come_from_and_a_schedule_goes_to_the_principal() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let chat = FauxProvider::new(vec![FauxResponse::text("Good morning.")]);
        let worker = FauxProvider::new(vec![FauxResponse::text("The build passed.\n\nDone: checked the build.")]);
        let paths = Paths { home: home.path().to_path_buf() };
        let runtime = thread(home.path(), work.path(), &worker);
        // A goal with a campaign in the vault, and a schedule set for it (decision D85).
        let goal = nypi_core::goals::GoalsFile::new(paths.goals())
            .add(nypi_core::goals::Term::Short, "Ship the release", &Default::default(), "test")
            .unwrap();
        let change = nypi_core::goals::Change { vault: Some("10-projects/release".into()), ..Default::default() };
        nypi_core::goals::GoalsFile::new(paths.goals()).update(&goal, &change, "test").unwrap();
        let plan = "# Release\n\n## Workstreams & Milestones\n- [~] green build on main\n";
        std::fs::create_dir_all(paths.vault().join("10-projects/release")).unwrap();
        std::fs::write(paths.vault().join("10-projects/release/plan.md"), plan).unwrap();
        let store = nypi_core::schedule::ScheduleStore::new(paths.schedules());
        let action = nypi_core::schedule::Action::Prompt { text: "Check whether the build finished.".into() };
        let trigger = nypi_core::schedule::Trigger::At { at: "2099-01-01 09:00".into() };
        let schedule = store.add(trigger, action, "Lucia", work.path(), false).unwrap();
        store.attribute(&schedule, Some(goal.clone()), Some("a-earlier".into())).unwrap();
        let principal = FauxProvider::answering(|ctx| {
            let opened = ctx.messages.iter().find_map(|m| match m {
                nypi_ai::Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            });
            let opened = opened.unwrap_or_default();
            let opened = nypi_core::principal::activation_text(&opened).to_string();
            Some(if matches!(ctx.messages.last(), Some(nypi_ai::Message::ToolResult(_))) {
                FauxResponse::text("Started the check for the release.")
            } else {
                let goal: String = opened
                    .split("serves goal ")
                    .nth(1)
                    .unwrap_or_default()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                FauxResponse::tool_call(
                    "p1",
                    "start_task",
                    json!({ "instruction": "Check whether the build finished.", "done_when": "the build's status is read", "goal": goal }),
                )
            })
        });
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = with_principal(&chat, &principal);
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });
        let fired = json!({
            "id": "s", "type": "prompt", "message": "Check whether the build finished.",
            "source": { "type": "timer", "schedule": schedule }, "origin": "timer",
        });
        commands.send(crate::shell::request_of(fired)).unwrap();
        let mut seen = Vec::new();
        let (mut settled, mut decided) = (None, None);
        while settled.is_none() || decided.is_none() {
            let record = next_of_any(&mut records).await;
            match record["type"].as_str().unwrap_or_default() {
                "agent_settled" => settled = Some(record),
                "activation_finished" => decided = Some(record),
                _ => seen.push(record),
            }
        }
        assert_eq!(settled.unwrap()["status"]["text"], "checked the build.");
        let response = seen.iter().find(|r| r["type"] == "response" && r["id"] == "s").unwrap();
        assert_eq!(response["data"]["disposition"], "activation");
        let activation = response["data"]["activation"].as_str().unwrap().to_string();
        let decided = decided.unwrap();
        assert_eq!(
            (decided["activationId"].as_str(), decided["priority"].as_str()),
            (Some(activation.as_str()), Some("P1 Event"))
        );
        assert_eq!(decided["goalsTouched"], json!([goal]));
        assert!(seen.iter().any(|r| r["type"] == "message_end" && r["module"] == "worker"), "{seen:?}");
        assert!(!seen.iter().any(|r| r["module"] == "chat"), "a schedule's words are not chat's to answer");
        assert_eq!((chat.requests().len(), worker.requests().len()), (0, 1), "chat was not asked");
        // The task serves the goal, was started by that activation, and saw the plan above its workspace.
        let task = Ledger::new(paths.ledger()).load().into_values().next().unwrap();
        assert_eq!(
            (task.goal_id.as_deref(), task.spawned_by_activation.as_deref()),
            (Some(goal.as_str()), Some(activation.as_str()))
        );
        let prompt = &worker.requests()[0].system_prompt;
        let (plan_at, workspace_at) =
            (prompt.rfind("<project_plan>").unwrap(), prompt.rfind("<task_workspace>").unwrap());
        assert!(plan_at < workspace_at && prompt.contains("- [~] green build on main"), "{prompt}");
        assert_eq!(store.get(&schedule).unwrap().goal.as_deref(), Some(goal.as_str()));

        // A reply of chat's own is marked as chat's.
        commands
            .send(crate::shell::request_of(json!({ "id": "u", "type": "prompt", "message": "good morning" })))
            .unwrap();
        let mut from_chat = false;
        loop {
            let record = next_of_any(&mut records).await;
            from_chat |= record["type"] == "message_end" && record["module"] == "chat";
            if record["type"] == "chat_settled" {
                assert_eq!(record["reply"], "Good morning.");
                break;
            }
        }
        assert!(from_chat);
        commands.send(crate::shell::request_of(json!({ "id": "t", "type": "prompt", "message": "/task" }))).unwrap();
        assert_eq!(next_of(&mut records, "response").await["data"]["output"], "Idle.");
        drop(commands);
        server.await.unwrap();
    }

    /// A Global Duty Review asked for by hand is the Principal's (decisions D85, D145): the same
    /// `P2` activation its clocks start, needing no words of whoever asks, and recorded as a pass
    /// by the Principal itself. There is one at a time: one asked for meanwhile is refused, and
    /// the next is taken, with what was handed in after its opening line. The state it looks over
    /// is its radar's and its pack's (decision D149): the message carries none.
    #[tokio::test]
    async fn a_review_asked_for_by_hand_is_the_principals_one_at_a_time() {
        use nypi_core::review_log::{Outcome, PassKind, PassLog, Why};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let worker = FauxProvider::new(vec![]);
        let runtime = thread(home.path(), work.path(), &worker);
        let hold = Arc::new(tokio::sync::Notify::new());
        let held = FauxResponse {
            steps: vec![FauxStep::Hold(hold.clone()), FauxStep::Text("NOTHING".into())],
            stop_reason: nypi_ai::StopReason::Stop,
            error: None,
        };
        let principal = FauxProvider::new(vec![held, FauxResponse::text("NOTHING")]);
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = with_principal(&FauxProvider::new(vec![]), &principal);
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });
        let review = |id: &str, origin: &str, message: &str| {
            let source = json!({ "type": "dmn" });
            crate::shell::request_of(
                json!({ "id": id, "type": "prompt", "message": message, "source": source, "origin": origin }),
            )
        };
        let opened = |request: usize| {
            let first = match principal.requests()[request].messages[0].clone() {
                nypi_ai::Message::User(user) => nypi_ai::text_of(&user.content),
                other => panic!("{other:?}"),
            };
            nypi_core::principal::activation_text(&first).to_string()
        };

        // `nypi review run` hands in no words: the review has its own.
        commands.send(review("d1", "dmn", "")).unwrap();
        let taken = next_of(&mut records, "response").await;
        assert_eq!(
            (taken["success"].as_bool(), taken["data"]["disposition"].as_str()),
            (Some(true), Some("activation"))
        );
        for _ in 0..400 {
            if principal.requests().len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(principal.requests().len(), 1, "the review is under way");
        // One asked for while it runs is refused, and whoever asked hears why.
        commands.send(review("g1", "goals", "Review the goals first.")).unwrap();
        let refused = loop {
            let record = next_of(&mut records, "response").await;
            if record["id"] == "g1" {
                break record;
            }
        };
        assert!(refused["error"].as_str().unwrap().contains("already under way"), "{refused}");

        hold.notify_one();
        let decided = next_of(&mut records, "activation_finished").await;
        assert_eq!((decided["priority"].as_str(), decided["triggerKind"].as_str()), (Some("P2 Idle"), Some("idle")));
        let first = opened(0);
        let head = "[Global Duty Review (asked for by hand). There is no message to answer: this is your own executive \
                    reflection on your duties.]";
        assert!(first.starts_with(&format!("{head}\n\nStep back as the General Manager")), "{first}");
        assert!(!first.contains("Open goals:") && !first.contains("Recent tasks:"), "{first}");
        let log = PassLog::new(paths.dmn_passes());
        let passes = log.day(chrono::Utc::now()).unwrap().passes;
        assert_eq!(passes.len(), 1, "the review that ran, and not the one refused");
        assert_eq!(
            (passes[0].kind, passes[0].why, passes[0].outcome),
            (PassKind::GlobalReview, Why::Manual, Outcome::Nothing)
        );

        // `nypi goals review` hands its words in, and they follow the opening line.
        commands.send(review("g2", "goals", "Review the goals first.")).unwrap();
        next_of(&mut records, "activation_finished").await;
        let second = opened(1);
        assert!(
            second.starts_with(&format!("{head}\nReview the goals first.\n\nStep back as the General Manager")),
            "{second}"
        );
        assert_eq!(log.day(chrono::Utc::now()).unwrap().passes.len(), 2);
        assert_eq!(principal.requests().len(), 2);
        drop(commands);
        tokio::time::timeout(std::time::Duration::from_secs(15), server)
            .await
            .expect("the thread ends without waiting for the command")
            .unwrap();
    }

    /// A report under review is let go whatever the verdict, so a task sent back and then
    /// cancelled leaves nothing behind; accepted without chat's words, it is shown.
    #[test]
    fn a_held_report_goes_with_its_verdict() {
        let mut held = Held::default();
        let record =
            |task: &str| Settled { task: Some(task.into()), review: Some(Review::Pending), ..Settled::default() };
        held.hold("t1".into(), record("ledger-1"));
        held.hold("t2".into(), record("ledger-2"));
        let (report, shown) = held.verdict("t1", false, false);
        assert_eq!((report.as_deref(), shown), (Some("ledger-1"), None), "sent back: nothing shown yet");
        let (report, shown) = held.verdict("t2", true, false);
        assert_eq!(report.as_deref(), Some("ledger-2"));
        assert_eq!(shown.unwrap().task.as_deref(), Some("ledger-2"), "shown as the task's report");
        assert!(held.0.is_empty(), "no verdict leaves an entry");
        held.hold("t3".into(), record("ledger-3"));
        assert_eq!(held.verdict("t3", true, true), (Some("ledger-3".into()), None), "chat said it: nothing shown");
        assert_eq!(held.verdict("t3", true, false), (None, None));
    }

    async fn next_of_any(records: &mut mpsc::UnboundedReceiver<Value>) -> Value {
        tokio::time::timeout(std::time::Duration::from_secs(20), records.recv())
            .await
            .expect("a record in time")
            .expect("the loop ended")
    }

    /// A conversation takes the commands the worker alone takes (`nypi rpc`): the runtime's own
    /// commands run on the worker once it is idle, `bash` too, and a follow-up while idle is
    /// the next message (decision D72).
    #[tokio::test]
    async fn a_conversation_takes_every_command_the_worker_alone_takes() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let chat = FauxProvider::new(vec![FauxResponse::text("Noted.")]);
        let worker = FauxProvider::new(vec![]);
        let runtime = thread(home.path(), work.path(), &worker);
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = options(&chat);
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();

        send(json!({ "id": 1, "type": "set_session_name", "name": "Trip" }));
        let named = next_of(&mut records, "response").await;
        assert_eq!((named["command"].clone(), named["success"].clone()), (json!("set_session_name"), json!(true)));
        send(json!({ "id": 2, "type": "get_session_stats" }));
        let stats = next_of(&mut records, "response").await;
        assert_eq!(stats["success"], true, "{stats}");
        send(json!({ "id": 3, "type": "bash", "command": "echo from the shell" }));
        let ran = next_of(&mut records, "response").await;
        assert_eq!((ran["command"].clone(), ran["data"]["output"].clone()), (json!("bash"), json!("from the shell")));
        send(json!({ "id": 4, "type": "set_thinking_level", "level": "nonsense" }));
        assert_eq!(next_of(&mut records, "response").await["error"], "Unknown thinking level");
        send(json!({ "id": 5, "type": "no_such_command" }));
        assert_eq!(next_of(&mut records, "response").await["error"], "Unknown command: no_such_command");
        send(json!({ "id": 6, "type": "follow_up", "message": "and then the tests" }));
        let followed = next_of(&mut records, "response").await;
        assert_eq!(followed["data"]["disposition"], "started", "with nothing running it is the next message");
        assert_eq!(next_of(&mut records, "chat_settled").await["reply"], "Noted.");
        drop(commands);
        server.await.unwrap();
    }

    /// Chat's side of a conversation outlives the process holding it: opened again on the same
    /// session (after a restart of the hub, or a thread closed when idle), chat still has it.
    #[tokio::test]
    async fn chat_remembers_the_conversation_after_it_is_opened_again() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let chat = FauxProvider::new(vec![FauxResponse::text("Noted: blue."), FauxResponse::text("Blue.")]);
        let worker = FauxProvider::new(vec![]);
        let open = |session| {
            Runtime::new(RuntimeOptions {
                cwd: work.path().to_path_buf(),
                paths: Some(Paths { home: home.path().to_path_buf() }),
                model: Some("faux/faux-1".into()),
                extra_model: Some(faux_model()),
                stream_fn: Some(worker.stream_fn()),
                session,
                ..Default::default()
            })
            .unwrap()
        };
        for (session, said, reply) in [
            (SessionMode::New, "my favourite colour is blue", "Noted: blue."),
            (SessionMode::Continue, "what is my favourite colour?", "Blue."),
        ] {
            let runtime = open(session);
            let (commands, inbox) = mpsc::unbounded_channel();
            let (out, mut records) = crate::shell::wire();
            let chat_options = options(&chat);
            let server = tokio::spawn(async move {
                serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
            });
            commands.send(crate::shell::request_of(json!({ "id": 1, "type": "prompt", "message": said }))).unwrap();
            assert_eq!(next_of(&mut records, "chat_settled").await["reply"], reply);
            drop(commands);
            server.await.unwrap();
        }
        let asked = format!("{:?}", chat.requests()[1].messages);
        assert!(asked.contains("my favourite colour is blue"), "the earlier exchange was in view: {asked}");
    }

    /// A settlement the principal reviews is held back on the stream (decision D78): the
    /// record says a review is pending, what the Principal has chat say follows as a chat reply,
    /// and a report it accepts without a stimulus is shown as the worker wrote it.
    #[tokio::test]
    async fn a_report_under_review_is_held_and_then_told_or_shown() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let settings = json!({ "chat": { "review": "always" }, "principal":{"runnerOrder":["native"]}, "tasks":{"runnerOrder":["native"]} });
        std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
        let said = |ctx: &nypi_ai::Context| {
            ctx.messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    nypi_ai::Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                    _ => None,
                })
                .unwrap_or_default()
        };
        let chat = FauxProvider::answering(move |ctx| {
            let last = said(ctx);
            Some(if last.contains("[The Principal asks you") {
                FauxResponse::text("There are no files in the folder.")
            } else {
                FauxResponse::text("On it.\n[[PRINCIPAL]]")
            })
        });
        let opened = |ctx: &nypi_ai::Context| {
            let opening = ctx
                .messages
                .iter()
                .find_map(|m| match m {
                    nypi_ai::Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                    _ => None,
                })
                .unwrap_or_default();
            nypi_core::principal::activation_text(&opening).to_string()
        };
        let principal = FauxProvider::answering(move |ctx| {
            let first = opened(ctx);
            let mid_turn = matches!(ctx.messages.last(), Some(nypi_ai::Message::ToolResult(_)));
            Some(if mid_turn {
                FauxResponse::text("Done here.")
            } else if first.starts_with("[A task settled") {
                // The first task is told through chat; the second is let stand as reported.
                match first.contains("Count the files") {
                    true => FauxResponse::tool_call(
                        "p2",
                        "stimulate_chat",
                        json!({ "kind": "result", "headline": "Files", "must_convey": ["There are no files."] }),
                    ),
                    false => FauxResponse::text("Accepted as reported."),
                }
            } else {
                // Chat drafts no topic (decision D114): the user's words are in the conversation.
                let topic =
                    first.lines().rev().find_map(|line| line.strip_prefix("User: ")).unwrap_or_default().to_string();
                FauxResponse::tool_call("p1", "start_task", json!({ "instruction": topic, "done_when": "it is shown" }))
            })
        });
        let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Nothing is there.\n\nDone: looked.")));
        let runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(worker.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (commands, inbox) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let chat_options = with_principal(&chat, &principal);
        let server = tokio::spawn(async move {
            serve(runtime, inbox, out, "hub", Vec::new(), chat_options, Default::default()).await
        });

        // The Principal's verdict, and what it had chat say, as a chat reply with nothing more to
        // come: they come over different paths, so in no fixed order, and the exchange is over
        // with the last of them (decision D136).
        let of = |seen: &[Value], kind: &str| {
            seen.iter().rev().find(|record| record["type"] == kind).unwrap_or_else(|| panic!("no {kind}")).clone()
        };
        let lifecycle =
            ["response", "chat_settled", "activation_finished", "task_started", "agent_settled", "task_reviewed"];
        let one_trace = |seen: &[Value]| {
            let trace = of(seen, "response")["trace_id"].clone();
            assert!(trace.is_string());
            for record in seen.iter().filter(|r| lifecycle.contains(&r["type"].as_str().unwrap_or_default())) {
                assert_eq!(record["trace_id"], trace, "{record}");
            }
            trace
        };
        commands
            .send(crate::shell::request_of(json!({ "id": "one", "type": "prompt", "message": "Count the files" })))
            .unwrap();
        let seen = exchange(&mut records, "one").await;
        let first = one_trace(&seen);
        let settled = of(&seen, "agent_settled");
        assert_eq!(settled["review"], "pending", "{settled}");
        let (told, verdict) = (of(&seen, "chat_settled"), of(&seen, "task_reviewed"));
        assert_eq!(
            (told["reply"].clone(), told["working"].clone()),
            (json!("There are no files in the folder."), json!(false))
        );
        assert_eq!(
            (verdict["key"].clone(), verdict["accepted"].clone(), verdict["said"].clone()),
            (settled["key"].clone(), json!(true), json!(true))
        );
        assert_eq!(verdict["task"], settled["task"], "where the full report is");

        // Accepted without words: the worker's report is the answer, as before reviews.
        commands
            .send(crate::shell::request_of(json!({ "id": "two", "type": "prompt", "message": "Look again" })))
            .unwrap();
        let seen = exchange(&mut records, "two").await;
        assert_ne!(one_trace(&seen), first);
        assert_eq!(of(&seen, "agent_settled")["review"], "pending");
        let verdict = of(&seen, "task_reviewed");
        assert_eq!((verdict["accepted"].clone(), verdict["said"].clone()), (json!(true), json!(false)));
        let report = seen.last().unwrap();
        assert_eq!(
            (report["type"].clone(), report["trace_id"].clone()),
            (json!("task_report"), of(&seen, "response")["trace_id"].clone())
        );
        assert_eq!(report["answer"], "Nothing is there.\n\nDone: looked.");
        drop(commands);
        server.await.unwrap();
    }
}
