//! The protocol shell of a thread (decision D123): the one loop that takes an interface's commands,
//! typed where they arrived (decision D155), and writes the records every interface reads,
//! whatever runs behind it. It owns what does not depend on how many planes there are: a
//! command's response envelope,
//! the approvals waiting on the user (shown under the Inspector's id, answered from any
//! interface, closed everywhere), alerts and memory hints, the user's drafts (`typing`), join
//! answers, what reflections said, and the queue of prompts that are not the user's words. The
//! slash commands that act at once whatever runs (`/abort`, `/stop`, `/task`, `/quit`, a join
//! answer) are answered here (decision D136); the rest run on the runtime, and their outcome comes
//! back here (`Shell::command_ran`), off the loop or on it. What does depend on it sits behind
//! `Planes`: chat, the Principal, and the task pool's workers (`three_planes`, decision D84),
//! which is every conversation (decision D152), or the worker alone (`worker_only`: the RPC mode
//! of decision D16, and a job nobody is talking to). A command or a record is handled here once,
//! so the two can no longer drift apart.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::ops::ControlFlow;

use nypi_ai::{Message, text_of};
use nypi_core::attachments::UserAttachment;
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, Approval, ApprovalRequest};
use nypi_core::place::Focus;
use nypi_core::principal::handed::Kind;
use nypi_core::pulse::{PulseBus, PulseKind, PulsePayload, PulseSource, Subscription};
use nypi_core::runtime::{Runtime, RuntimeEvent};
use nypi_core::session::BashExecution;
use nypi_hub_proto::{Command, Prompt, Request, StreamingBehavior};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::commands::{self, CommandResult};
use crate::protocol::{self, RuntimeCommand, Sourced};
use crate::records::{Disposition, FromHub, Outgoing, Response, Taken};

pub mod records;
pub(crate) mod three_planes;
pub(crate) mod worker_only;

pub use records::recv_alert;
use records::{alert_record, hint_record};

/// A command's id as the interface sent it (any JSON value), repeated on its response.
pub(crate) type CommandId = Option<Value>;

/// Requests whose replies a channel will relay. The shell marks a dispatched request; the pump consumes its response.
pub(crate) type ChannelRequests = std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>;

/// An in-process shell delivery. An external channel can hold its provider cursor until the
/// shell has handled this command. Dropping an unread delivery also drops its receipt.
pub(crate) struct Input {
    pub(crate) request: Request,
    handled: Option<tokio::sync::oneshot::Sender<()>>,
    relays: Option<ChannelRequests>,
}

impl Input {
    /// Attach the port's provenance to the request before it enters the shared shell queue.
    pub(crate) fn channel(
        request: Request,
        relays: ChannelRequests,
        handled: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Self {
        Self { request, handled, relays: Some(relays) }
    }

    /// Receipt ownership ends with the channel. An abandoned prompt that has not been taken
    /// remains the provider's to redeliver, and cannot start an extra turn in the surviving hub.
    async fn dispatch<P: Planes>(self, shell: &mut Shell, planes: &mut P) {
        if self.handled.as_ref().is_some_and(tokio::sync::oneshot::Sender::is_closed) {
            return;
        }
        if let Some(relays) = self.relays
            && let Some(id) = self.request.id.as_ref().and_then(Value::as_str)
        {
            relays.lock().unwrap().insert(id.to_string());
        }
        shell.line(planes, self.request).await;
        if let Some(handled) = self.handled {
            let _ = handled.send(());
        }
    }
}

impl From<Request> for Input {
    fn from(request: Request) -> Self {
        Self { request, handled: None, relays: None }
    }
}

/// Where a thread's records go: the daemon's pump, or stdout in RPC mode. Cheap to clone, for
/// work that answers after the loop has moved on. Records go out typed (decision D128) and are
/// serialized once, where they leave the process.
#[derive(Clone)]
pub(crate) struct Records(mpsc::UnboundedSender<Outgoing>);

impl Records {
    pub(crate) fn emit(&self, record: impl Into<Outgoing>) {
        let _ = self.0.send(record.into());
    }

    /// The response to `command`: `data` only when there is some, `error` when it failed (Pi's
    /// RPC response records).
    pub(crate) fn respond(&self, id: &CommandId, command: &str, result: Result<Option<Value>, String>) {
        self.respond_in(id, command, result, None);
    }

    /// `respond`, naming the trace of what the command began or joined (decision D136), which
    /// every record of that work carries.
    pub(crate) fn respond_in(
        &self,
        id: &CommandId,
        command: &str,
        result: Result<Option<Value>, String>,
        trace: Option<String>,
    ) {
        let response = match result {
            Ok(data) => Response::ok(id.clone(), command, data),
            Err(error) => Response::failed(id.clone(), command, error),
        };
        self.emit(FromHub::Response(response).record().in_trace(trace));
    }

    /// The response to a prompt: how it was taken (decision D150), or why it was not; `trace`
    /// as in `respond_in`.
    pub(crate) fn taken(&self, id: &CommandId, command: &str, how: Result<Taken, String>, trace: Option<String>) {
        let response = match how {
            Ok(how) => Response::taken(id.clone(), command, how),
            Err(error) => Response::failed(id.clone(), command, error),
        };
        self.emit(FromHub::Response(response).record().in_trace(trace));
    }

    pub(crate) fn success(&self, id: &CommandId, command: &str, data: Option<Value>) {
        self.respond(id, command, Ok(data));
    }

    pub(crate) fn error(&self, id: &CommandId, command: &str, message: impl Into<String>) {
        self.respond(id, command, Err(message.into()));
    }

    /// A prompt answered without a run: a join answer, a slash command's output.
    pub(crate) fn handled(&self, id: &CommandId, output: impl Into<String>) {
        self.taken(id, "prompt", Ok(Taken::handled(output)), None);
    }

    pub(crate) fn started(&self, id: &CommandId, command: &str, trace: Option<String>) {
        self.taken(id, command, Ok(Disposition::Started.into()), trace);
    }
}

/// What runs behind the shell. A method gets the shell when it answers, records, or touches what
/// the shell keeps (the approvals, the queue of sourced prompts).
pub(crate) trait Planes: Send {
    /// What the planes have to say on their own: a record of a run, a run's end.
    type Event: Send;

    /// The next of those; pends while there is none.
    fn next_event(&mut self) -> impl Future<Output = Self::Event> + Send;

    /// Handle one; `Break` ends the thread (the planes have stopped).
    fn on_event(&mut self, shell: &mut Shell, event: Self::Event) -> impl Future<Output = ControlFlow<()>> + Send;

    /// Work due whenever the shell is about to wait again.
    fn between(&mut self, _shell: &mut Shell) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// A run holds the conversation: a prompt joins it (`streamingBehavior`) rather than
    /// starting one, and the thread outlives its input until the run ends.
    fn occupied(&self) -> bool;

    /// The conversation's own work is under way: a prompt that is not the user's waits its turn.
    fn working(&self) -> bool;

    /// Why `command` is not taken now, when it is not.
    fn refusal(&self, _command: &Command, _kind: &str) -> Option<String> {
        None
    }

    /// The user's words as these planes take them, or why not. `attached`: the message carries
    /// attachments, so it may have no words (decision D141).
    fn words(&self, text: String, _attached: bool) -> Result<String, String> {
        Ok(text)
    }

    /// The user's words, to answer, with what they attached, checked against the vault.
    fn say(
        &mut self,
        shell: &mut Shell,
        id: CommandId,
        text: String,
        attachments: Vec<UserAttachment>,
        focus: Option<Focus>,
        reply_to: Option<String>,
    );

    /// A slash or `!` command that needs the runtime. Its outcome comes back through
    /// `Shell::command_ran`, at once, or through `Shell::ran` when the planes ran it off the loop.
    fn command_line(
        &mut self,
        shell: &mut Shell,
        id: CommandId,
        line: String,
        focus: Option<Focus>,
    ) -> impl Future<Output = ()> + Send;

    /// A prompt a command expanded into (`/skill:name`, `/mcp:...`). It works at `focus`, where the
    /// command's sender is, as the words it stands for would. Returns its trace, when it has one,
    /// for the response.
    fn expanded(&mut self, shell: &mut Shell, text: String, focus: Option<Focus>) -> Option<String>;

    /// What a `!` command added to the model's context, for planes that must see it too.
    fn ran(&mut self, _context: Option<Box<Message>>) {}

    /// Whether a sourced prompt is the Principal's to decide (decision D85) rather than a task's.
    fn decides(&self, _sourced: &Sourced) -> bool {
        false
    }

    /// Hand such a prompt to the Principal as an activation; how it was taken, and the trace.
    fn wake(&mut self, _shell: &mut Shell, _sourced: Sourced) -> Result<(Taken, String), String> {
        Err("nothing here decides a sourced prompt".into())
    }

    /// Start a sourced prompt as a task named for its origin. `asked` is the command's id when
    /// one asked for it now, None when it waited its turn in the queue.
    fn start_sourced(
        &mut self,
        shell: &mut Shell,
        asked: Option<CommandId>,
        sourced: Sourced,
    ) -> impl Future<Output = ()> + Send;

    /// A steer or a follow-up (`kind` names the command answered).
    fn instruct(&mut self, shell: &mut Shell, id: CommandId, kind: &str, behavior: StreamingBehavior, text: String);

    /// Take the waiting steering and follow-up messages.
    fn clear_queue(&mut self) -> (Vec<Message>, Vec<Message>);

    /// `abort`: stop what runs; the planes say when.
    fn abort(&mut self, shell: &mut Shell, id: CommandId);

    /// Stop what works (`/abort`, `/stop`, `abort_retry` while a retry waits): the runs, the
    /// pool's tasks, the user's shell command. Whether anything did.
    fn stop(&mut self) -> bool;

    /// What works now, for the user (`/task`).
    fn describe(&self) -> String;

    /// Stop the user's shell command, if one runs.
    fn abort_bash(&mut self);

    /// The user's own shell command; its response is sent when it ends.
    fn bash(&mut self, shell: &mut Shell, id: CommandId, text: String, exclude: bool, focus: Option<Focus>);

    /// `get_state`'s data.
    fn state(&self) -> Value;

    /// One of the runtime's own commands; its response is sent when it is carried out.
    fn runtime_command(
        &mut self,
        shell: &mut Shell,
        id: CommandId,
        kind: String,
        command: RuntimeCommand,
    ) -> impl Future<Output = ()> + Send;

    /// Nobody is left to answer: stop what runs.
    fn input_closed(&mut self);

    /// The input has closed and nothing runs: let reflections on the last tasks finish, and
    /// hand back what they said.
    fn finish(self) -> impl Future<Output = Vec<String>> + Send;
}

/// What the shell keeps for a thread, whatever runs behind it.
pub(crate) struct Shell {
    pub(crate) records: Records,
    /// The front end the thread serves (`hub`, `rpc`, `cli`, a job's origin).
    pub(crate) channel: String,
    paths: Paths,
    bus: PulseBus,
    /// Memories recalled for the user's drafts (`typing`), sent as `memory_hint`.
    hints: Subscription,
    approvals: mpsc::UnboundedReceiver<Approval>,
    alerts: Option<mpsc::UnboundedReceiver<Alert>>,
    /// An id stays until the Inspector closes the wait. Its one local responder is consumed on use.
    pending: HashMap<String, Option<ApprovalRequest>>,
    /// Sourced prompts that arrived while the conversation's own work ran, in order.
    pub(crate) later: VecDeque<Sourced>,
    /// Between a retry's start and the retried run: `abort_retry` ends only this wait.
    pub(crate) retry_waiting: bool,
    /// Where a command run off the loop hands its outcome, and where the loop takes it.
    ran: mpsc::UnboundedSender<Ran>,
    came: mpsc::UnboundedReceiver<Ran>,
}

/// A slash or `!` command's outcome: whose it was, its text, what to do next, and where it was
/// sent from.
pub(crate) struct Ran {
    pub(crate) id: CommandId,
    pub(crate) output: String,
    pub(crate) result: CommandResult,
    pub(crate) focus: Option<Focus>,
}

impl Shell {
    /// Take what the shell keeps from `runtime`, which then serves `channel`.
    pub(crate) fn open(runtime: &mut Runtime, channel: &str, out: mpsc::UnboundedSender<Outgoing>) -> Shell {
        runtime.set_channel(channel);
        let bus = runtime.pulses().clone();
        if let Some(valve) = runtime.valve() {
            nypi_core::valve::spawn_typing_recall(&bus, valve);
        }
        let (ran, came) = mpsc::unbounded_channel();
        Shell {
            records: Records(out),
            channel: channel.to_string(),
            paths: runtime.paths.clone(),
            hints: bus.subscribe("rpc", &[PulseKind::MemoryHint]),
            bus,
            approvals: runtime.enable_approvals(),
            alerts: runtime.take_alerts(),
            pending: HashMap::new(),
            later: VecDeque::new(),
            retry_waiting: false,
            ran,
            came,
        }
    }

    /// Where a command run off the loop hands its outcome.
    pub(crate) fn ran(&self) -> mpsc::UnboundedSender<Ran> {
        self.ran.clone()
    }

    /// Note a record of a run that starts or ends a retry's wait.
    pub(crate) fn watch(&mut self, event: &RuntimeEvent) {
        use nypi_agent::AgentEvent;
        use nypi_core::retry::RetryNotice;
        match event {
            RuntimeEvent::Retry { notice: RetryNotice::AutoRetryStart { .. } } => self.retry_waiting = true,
            RuntimeEvent::Retry { notice: RetryNotice::AutoRetryEnd { .. } }
            | RuntimeEvent::Agent { event: AgentEvent::AgentStart } => self.retry_waiting = false,
            _ => {}
        }
    }

    /// What Lucia learned from finished tasks, once their reflections are through.
    pub(crate) fn reflections(&self, said: Vec<String>) {
        for summary in said {
            self.records.emit(FromHub::Reflection { summary });
        }
    }

    /// A request is shown under the Inspector's id; one closed elsewhere (on the board, by a
    /// timeout) is resolved for every interface still showing it. Nothing else forgets a
    /// request: tasks beside the conversation's own and background specialists ask through the
    /// same approver, so a run's end or an abort cannot tell whose questions are gone. The
    /// Inspector closes each wait however it ends (an answer, the timeout, its asker stopped),
    /// and that `Closed` is what takes a request away.
    fn approval(&mut self, approval: Approval) {
        match approval {
            Approval::Asked(request) => {
                self.records.emit(records::approval_record(&request));
                self.pending.insert(request.id.clone(), Some(request));
            }
            Approval::Closed { id, approved } => {
                if self.pending.remove(&id).is_some() {
                    self.records.emit(FromHub::ApprovalResolved { id, approved });
                }
            }
        }
    }

    fn answer(&mut self, id: &str, approved: bool, reason: Option<String>) {
        let Some(request) = self.pending.get_mut(id).and_then(Option::take) else { return };
        if approved {
            request.approve();
        } else {
            request.deny(reason);
        }
    }

    /// The user's current draft (decision D34): recall runs on it before it is sent.
    fn typing(&self, id: &CommandId, draft: String) {
        // A message is coming: have the connection to the model ready (D120).
        nypi_ai::warm();
        let chars = draft.chars().count();
        let source = PulseSource::UserTyping { channel: self.channel.clone() };
        self.bus.publish(source, None, PulsePayload::Typing { draft, chars });
        if id.is_some() {
            self.records.success(id, "typing", None);
        }
    }

    /// One command from an interface.
    async fn line<P: Planes>(&mut self, planes: &mut P, request: Request) {
        let Request { id, command } = request;
        let kind = command.kind().to_string();
        // Before the planes may refuse or queue it: these act whatever runs. One sent with
        // attachments is no command (decision D141), and is refused as a prompt.
        if let Command::Prompt(Prompt { message, source: None, attachments, reply_to: None, .. }) = &command
            && attachments.is_empty()
            && let Some(output) = self.at_once(planes, message.trim())
        {
            return self.records.handled(&id, output);
        }
        if let Some(refusal) = planes.refusal(&command, &kind) {
            return self.records.error(&id, &kind, refusal);
        }
        match command {
            Command::ApprovalResponse { id: answered, approved, reason } => self.answer(&answered, approved, reason),
            Command::Typing { text } => self.typing(&id, text),
            Command::Prompt(mut prompt) => match prompt.source.take() {
                Some(source) => self.sourced(planes, id, Sourced::read(prompt, source)).await,
                None => match prompt.streaming_behavior {
                    Some(behavior)
                        if planes.occupied() && prompt.reply_to.is_none() && prompt.attachments.is_empty() =>
                    {
                        planes.instruct(self, id, "prompt", behavior, prompt.message)
                    }
                    _ => {
                        let attachments = prompt.attachments.into_iter().map(protocol::attachment).collect();
                        self.prompt(
                            planes,
                            id,
                            prompt.message,
                            attachments,
                            prompt.focus.map(protocol::place),
                            prompt.reply_to,
                        )
                        .await
                    }
                },
            },
            Command::Steer { message } => planes.instruct(self, id, &kind, StreamingBehavior::Steer, message),
            Command::FollowUp { message } => planes.instruct(self, id, &kind, StreamingBehavior::FollowUp, message),
            Command::ClearQueue => {
                let texts = |queue: Vec<Message>| -> Vec<String> {
                    queue
                        .iter()
                        .map(|m| match m {
                            Message::User(user) => text_of(&user.content),
                            _ => String::new(),
                        })
                        .collect()
                };
                let (steering, follow_up) = planes.clear_queue();
                let data = json!({ "steering": texts(steering), "followUp": texts(follow_up) });
                self.records.success(&id, &kind, Some(data));
            }
            Command::Abort => planes.abort(self, id),
            Command::AbortRetry => {
                if self.retry_waiting {
                    planes.stop();
                }
                self.records.success(&id, &kind, None);
            }
            Command::AbortBash => {
                planes.abort_bash();
                self.records.success(&id, &kind, None);
            }
            Command::Bash { command: None, .. } => self.records.error(&id, &kind, "command is required"),
            Command::Bash { command: Some(text), exclude_from_context, focus } => {
                planes.bash(self, id, text, exclude_from_context, focus.map(protocol::place))
            }
            Command::GetState => self.records.success(&id, &kind, Some(planes.state())),
            // The hub's commands come on a link of their own (decision D96).
            Command::Admin { .. }
            | Command::WechatLogin
            | Command::WechatNotice { .. }
            | Command::NoticesDisplayed
            | Command::ReadMissedNotices
            | Command::NoticeDisplayed { .. } => {
                self.records.error(&id, &kind, "the hub's commands are not taken in a conversation")
            }
            // The runtime carries it out once nothing runs: having chat in front never takes a
            // command away (decision D72).
            Command::Runtime(line) => match serde_json::from_value::<RuntimeCommand>(line) {
                Ok(RuntimeCommand::Unknown) => self.records.error(&id, &kind, format!("Unknown command: {kind}")),
                Ok(command) => planes.runtime_command(self, id, kind, command).await,
                Err(error) => self.records.error(&id, &kind, format!("Failed to parse command: {error}")),
            },
        }
    }

    /// A prompt that is not the user's words, or why it may not run.
    async fn sourced<P: Planes>(&mut self, planes: &mut P, id: CommandId, sourced: Result<Sourced, String>) {
        match sourced {
            Err(error) => self.records.error(&id, "prompt", error),
            Ok(sourced) if planes.decides(&sourced) => {
                let (woken, trace) = match planes.wake(self, sourced) {
                    Ok((taken, trace)) => (Ok(taken), Some(trace)),
                    Err(error) => (Err(error), None),
                };
                self.records.taken(&id, "prompt", woken, trace);
            }
            // A Global Duty Review is the Principal's alone (decisions D145, D149): where there is
            // none, none runs. Whoever asked is told why, and the words handed in never run as a task.
            Ok(sourced) if sourced.handed() == Some(Kind::Review) => self.records.error(
                &id,
                "prompt",
                "no Principal is here to review: this thread is the worker alone, not a conversation",
            ),
            // Not the user's words: it waits its turn and never steers their run.
            Ok(sourced) if planes.working() => {
                self.later.push_back(sourced);
                self.records.taken(&id, "prompt", Ok(Disposition::Scheduled.into()), None);
            }
            Ok(sourced) => planes.start_sourced(self, Some(id), sourced).await,
        }
    }

    /// The slash commands that act at once, whatever runs and whatever is behind the shell: never
    /// steered into a run, never waiting for one. None for any other line.
    fn at_once<P: Planes>(&mut self, planes: &mut P, text: &str) -> Option<String> {
        // A join request's answer (decision D93).
        if let Some(output) = commands::join_command(&self.paths, text) {
            return Some(output);
        }
        match text.split_whitespace().next()? {
            "/abort" | "/stop" if text.split_whitespace().count() == 1 => {
                Some(if planes.stop() { "Stopping what runs." } else { "Nothing is running." }.into())
            }
            "/task" => Some(planes.describe()),
            "/quit" | "/exit" => Some("This conversation goes on; /detach leaves it.".into()),
            _ => None,
        }
    }

    /// The user's words, or a slash or `!` command. What they attached (decision D141) goes
    /// with words only, and only what is really in the vault's attachments: each is checked
    /// there again, whoever sent it, and a message naming anything else is refused whole.
    async fn prompt<P: Planes>(
        &mut self,
        planes: &mut P,
        id: CommandId,
        text: String,
        attachments: Vec<UserAttachment>,
        focus: Option<Focus>,
        reply_to: Option<String>,
    ) {
        let attachments = match attachments.is_empty() {
            true => attachments,
            false => {
                let command = text.trim_start();
                if reply_to.is_none() && (command.starts_with('/') || command.starts_with('!')) {
                    return self.records.error(&id, "prompt", "attachments go with a message, not a command");
                }
                match checked(&self.paths, attachments).await {
                    Ok(attachments) => attachments,
                    Err(error) => return self.records.error(&id, "prompt", format!("Not sent: {error}")),
                }
            }
        };
        let text = match planes.words(text, !attachments.is_empty()) {
            Ok(text) => text,
            Err(error) => return self.records.error(&id, "prompt", error),
        };
        if reply_to.is_none() && attachments.is_empty() && (text.starts_with('/') || text.starts_with('!')) {
            planes.command_line(self, id, text, focus).await;
        } else {
            planes.say(self, id, text, attachments, focus, reply_to);
        }
    }

    /// What a slash or `!` command came to, answered the same way behind any planes. `focus` is
    /// where the command was sent from.
    pub(crate) fn command_ran<P: Planes>(&mut self, planes: &mut P, ran: Ran) {
        let Ran { id, output, result, focus } = ran;
        match result {
            CommandResult::Prompt(expanded) => {
                let trace = planes.expanded(self, expanded, focus);
                self.records.started(&id, "prompt", trace);
            }
            CommandResult::Ran(context) => {
                planes.ran(context);
                self.records.handled(&id, output);
            }
            CommandResult::Quit | CommandResult::Handled => self.records.handled(&id, output),
        }
    }
}

/// `attachments` as the vault has them (`attachments::check`), read off the async threads.
async fn checked(paths: &Paths, attachments: Vec<UserAttachment>) -> Result<Vec<UserAttachment>, String> {
    let vault = paths.vault();
    let checked = tokio::task::spawn_blocking(move || {
        let vault = nypi_core::attachments::vault_at(&vault).map_err(|error| error.to_string())?;
        nypi_core::attachments::check(&vault, &attachments)
    });
    checked.await.unwrap_or_else(|_| Err("the attachments could not be checked".into()))
}

/// What a record of the user's words says when they attached something (decision D141): their
/// words, and a line naming the files, or that line alone.
pub(crate) fn said_text(text: &str, attachments: &[UserAttachment]) -> String {
    let summary = nypi_core::attachments::summary(attachments);
    match (text.trim().is_empty(), summary.is_empty()) {
        (_, true) => text.to_string(),
        (true, false) => summary,
        (false, false) => format!("{text}\n{summary}"),
    }
}

/// A thread's record sink for a test, and what an interface would read from it: each record as
/// the line it leaves as, read back as JSON.
#[cfg(test)]
pub(crate) fn wire() -> (mpsc::UnboundedSender<Outgoing>, mpsc::UnboundedReceiver<Value>) {
    let (out, mut typed) = mpsc::unbounded_channel::<Outgoing>();
    let (lines, read) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(record) = typed.recv().await {
            if lines.send(serde_json::from_str(&record.line()).unwrap_or(Value::Null)).is_err() {
                break;
            }
        }
    });
    (out, read)
}

/// The command a line says, for a test that writes it as an interface would.
#[cfg(test)]
pub(crate) fn request_of(line: impl std::fmt::Display) -> Request {
    Request::read(&line.to_string()).expect("a command")
}

/// A user's shell command's response data, as Pi's RPC `bash` answers.
pub(crate) fn bash_result(ran: anyhow::Result<BashExecution>) -> Result<Option<Value>, String> {
    match ran {
        Ok(run) => Ok(Some(json!({
            "output": run.output, "exitCode": run.exit_code, "cancelled": run.cancelled,
            "truncated": run.truncated, "fullOutputPath": run.full_output_path,
        }))),
        Err(error) => Err(format!("{error:#}")),
    }
}

/// Serve a thread until its input closes (and, for a run that holds the conversation, until
/// that run ends); then hand back what the last reflections said.
pub(crate) async fn serve<P: Planes>(
    mut shell: Shell,
    mut planes: P,
    mut commands: mpsc::UnboundedReceiver<impl Into<Input>>,
) -> Vec<String> {
    let mut input_open = true;
    loop {
        if !input_open && !planes.occupied() {
            break;
        }
        planes.between(&mut shell).await;
        tokio::select! {
            request = commands.recv(), if input_open => match request {
                Some(input) => input.into().dispatch(&mut shell, &mut planes).await,
                None => {
                    input_open = false;
                    planes.input_closed();
                }
            },
            event = planes.next_event() => {
                if planes.on_event(&mut shell, event).await.is_break() {
                    break;
                }
            }
            Some(ran) = shell.came.recv() => shell.command_ran(&mut planes, ran),
            // A specialist working in the background may ask while nothing of the
            // conversation's own runs.
            Some(approval) = shell.approvals.recv() => shell.approval(approval),
            Some(alert) = recv_alert(&mut shell.alerts) => shell.records.emit(alert_record(&alert)),
            Some(hint) = shell.hints.recv() => shell.records.emit(hint_record(&hint)),
        }
    }
    planes.finish().await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nypi_ai::providers::faux::{FauxProvider, faux_model};
    use nypi_core::chat::ChatOptions;
    use nypi_core::runtime::{RuntimeOptions, SessionMode};

    use super::*;

    /// Commands whose answer does not depend on what runs behind the shell.
    fn shared_commands() -> Vec<String> {
        let commands = [
            json!({ "id": 1, "type": "no_such_command" }),
            json!({ "id": 2, "type": "admin", "argv": ["tasks"] }),
            json!({ "id": 3, "type": "bash" }),
            json!({ "id": 4, "type": "typing", "text": "a draft" }),
            json!({ "id": 5, "type": "clear_queue" }),
            json!({ "id": 6, "type": "abort_retry" }),
            json!({ "id": 7, "type": "abort_bash" }),
            json!({ "id": 8, "type": "prompt", "message": "/admit" }),
            json!({ "id": 9, "type": "prompt", "message": "x", "source": { "type": "userInput", "channel": "cli" } }),
            json!({ "id": 10, "type": "set_session_name", "name": "  " }),
            json!({ "id": 11, "type": "abort" }),
            json!({ "id": 12, "type": "approval_response", "id": "a-gone", "approved": true }),
            json!({ "id": 13, "type": "prompt", "message": " /abort " }),
            json!({ "id": 14, "type": "prompt", "message": "/stop", "streamingBehavior": "steer" }),
            json!({ "id": 15, "type": "prompt", "message": "/task" }),
            json!({ "id": 16, "type": "prompt", "message": "/quit" }),
            json!({ "id": 17, "type": "prompt", "message": "/reset" }),
        ];
        commands.iter().map(Value::to_string).collect()
    }

    /// A channel may stop while its prompt is queued. Only the still-owned submission may
    /// reach the conversation or take responsibility for relaying a response.
    #[tokio::test]
    async fn a_withdrawn_channel_input_is_skipped_before_dispatch() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![]);
        let runtime = runtime(home.path(), work.path(), &faux);
        let (out, mut records) = wire();
        let (commands, inbox) = mpsc::unbounded_channel::<Input>();
        let relays = ChannelRequests::default();
        let (dropped, closed) = tokio::sync::oneshot::channel();
        drop(closed);
        let old = Request::new(Some("abandoned".into()), Command::Prompt(Prompt::said("obsolete input")));
        commands.send(Input::channel(old, relays.clone(), Some(dropped))).unwrap();
        let (handled, receipt) = tokio::sync::oneshot::channel();
        let current = Request::new(Some("current".into()), Command::GetState);
        commands.send(Input::channel(current, relays.clone(), Some(handled))).unwrap();
        drop(commands);
        let serving = tokio::spawn(three_planes::serve(
            runtime,
            inbox,
            out,
            "hub",
            Vec::new(),
            Default::default(),
            Default::default(),
        ));
        receipt.await.unwrap();
        serving.await.unwrap();
        // The state response follows every command already dispatched by this shell.
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while let Some(record) = records.recv().await {
                assert_ne!(record["type"], "user_said");
                if record["id"] == "current" && record["type"] == "response" {
                    return;
                }
            }
            panic!("the second channel input received no response");
        })
        .await
        .unwrap();
        assert_eq!(*relays.lock().unwrap(), ["current".into()].into());
        assert!(faux.requests().is_empty());
    }

    /// The first answer given to the Inspector is the one every interface must see.
    #[tokio::test]
    async fn a_late_terminal_approval_cannot_replace_the_boards_denial_on_the_stream() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
        let inspector = runtime.inspector();
        let (out, mut records) = wire();
        let mut shell = Shell::open(&mut runtime, "test", out);
        let check = crate::daemon::tests::harmless_approval(inspector.clone());
        let wait = std::time::Duration::from_secs(4);
        let asked = tokio::time::timeout(wait, shell.approvals.recv()).await.unwrap().unwrap();
        shell.approval(asked);
        let request = tokio::time::timeout(wait, records.recv()).await.unwrap().unwrap();
        assert_eq!(request["type"], "approval_request");
        let id = request["id"].as_str().unwrap();
        // The board and the terminal answer in opposite directions before the shell processes Closed.
        assert!(inspector.answer(id, false, Some("Declined on board".into())));
        assert!(tokio::time::timeout(wait, check).await.unwrap().unwrap());
        shell.answer(id, true, None);
        let closed = tokio::time::timeout(wait, shell.approvals.recv()).await.unwrap().unwrap();
        shell.approval(closed);
        let resolved = tokio::time::timeout(wait, records.recv()).await.unwrap().unwrap();
        assert_eq!(resolved["type"], "approval_resolved");
        assert_eq!(resolved["id"], id);
        assert_eq!(resolved["approved"], false, "the Inspector denied this call");
    }

    /// Every response to `lines`, by id, once all have come.
    async fn answers(mut records: mpsc::UnboundedReceiver<Value>, expected: usize) -> BTreeMap<String, Value> {
        let mut answered = BTreeMap::new();
        while answered.len() < expected {
            let record = tokio::time::timeout(std::time::Duration::from_secs(10), records.recv())
                .await
                .expect("every answer in time")
                .expect("the loop ended");
            assert_ne!(record["type"], "approval_resolved", "an approval nobody asked is not resolved");
            if record["type"] == "response" {
                let key = record.get("id").map_or("parse".to_string(), Value::to_string);
                answered.insert(key, record);
            }
        }
        answered
    }

    fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
        crate::daemon::tests::native_planes(home);
        Runtime::new(RuntimeOptions {
            cwd: work.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap()
    }

    /// The worker alone and the three planes answer what the shell owns in the same words
    /// (decision D123), so a protocol change made once reaches both.
    #[tokio::test]
    async fn both_kinds_of_planes_answer_the_shells_commands_alike() {
        let lines = shared_commands();
        // Every line is answered but the approval nobody asked.
        let expected = lines.len() - 1;
        let mut heard = Vec::new();
        for three in [false, true] {
            let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let faux = FauxProvider::new(vec![]);
            let runtime = runtime(home.path(), work.path(), &faux);
            let (commands, input) = mpsc::unbounded_channel();
            let (out, records) = wire();
            let server = match three {
                false => tokio::spawn(worker_only::serve(runtime, input, out, "hub", Vec::new())),
                true => {
                    let options = ChatOptions { stream_fn: Some(faux.stream_fn()), ..Default::default() };
                    tokio::spawn(three_planes::serve(
                        runtime,
                        input,
                        out,
                        "hub",
                        Vec::new(),
                        options,
                        Default::default(),
                    ))
                }
            };
            for line in &lines {
                commands.send(crate::shell::request_of(line)).unwrap();
            }
            heard.push(answers(records, expected).await);
            drop(commands);
            server.await.unwrap();
        }
        let (alone, three) = (&heard[0], &heard[1]);
        assert_eq!(alone, three);
        assert_eq!(alone["1"]["error"], "Unknown command: no_such_command");
        assert_eq!(alone["2"]["error"], "the hub's commands are not taken in a conversation");
        assert_eq!(alone["3"]["error"], "command is required");
        assert_eq!(alone["5"]["data"], json!({ "steering": [], "followUp": [] }));
        assert!(alone["8"]["data"]["output"].as_str().unwrap().starts_with("/admit needs"), "{}", alone["8"]);
        assert_eq!(alone["9"]["error"], "a sourced prompt cannot claim to be the user's");
        assert_eq!(alone["10"]["error"], "Session name cannot be empty");
        assert_eq!((alone["11"]["command"].clone(), alone["11"].get("data")), (json!("abort"), None));
        let output = |id: &str| alone[id]["data"]["output"].as_str().unwrap().to_string();
        assert_eq!((output("13"), output("14")), ("Nothing is running.".into(), "Nothing is running.".into()));
        assert_eq!((output("15"), output("17")), ("Idle.".into(), "Started a new session.".into()));
        assert!(output("16").contains("/detach"));
    }

    /// A Global Duty Review asked for by hand is the Principal's alone (decisions D145, D149):
    /// behind the three planes it is taken as an activation, needing no words; behind the worker
    /// alone it is refused, with words or without, so whoever asked hears why and nothing handed
    /// in runs as a task.
    #[tokio::test]
    async fn a_review_is_taken_only_where_a_principal_is() {
        use nypi_ai::providers::faux::FauxResponse;
        let review = |id: u64, origin: &str, message: &str| {
            let source = json!({ "type": "dmn" });
            crate::shell::request_of(
                json!({ "id": id, "type": "prompt", "message": message, "source": source, "origin": origin }),
            )
        };
        for three in [false, true] {
            let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let faux = FauxProvider::new(vec![]);
            let runtime = runtime(home.path(), work.path(), &faux);
            let (commands, input) = mpsc::unbounded_channel();
            let (out, records) = wire();
            match three {
                false => {
                    let server = tokio::spawn(worker_only::serve(runtime, input, out, "hub", Vec::new()));
                    commands.send(review(1, "dmn", "")).unwrap();
                    commands.send(review(2, "goals", "Take the goals first.")).unwrap();
                    let answered = answers(records, 2).await;
                    for id in ["1", "2"] {
                        let refused = answered[id]["error"].as_str().unwrap_or_default();
                        assert!(refused.starts_with("no Principal is here to review"), "{}", answered[id]);
                    }
                    drop(commands);
                    server.await.unwrap();
                    assert!(faux.requests().is_empty(), "nothing ran as a task");
                }
                true => {
                    let principal = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
                    let options = ChatOptions {
                        stream_fn: Some(faux.stream_fn()),
                        principal_stream_fn: Some(principal.stream_fn()),
                        ..Default::default()
                    };
                    let server = tokio::spawn(three_planes::serve(
                        runtime,
                        input,
                        out,
                        "hub",
                        Vec::new(),
                        options,
                        Default::default(),
                    ));
                    commands.send(review(1, "dmn", "")).unwrap();
                    let answered = answers(records, 1).await;
                    assert_eq!(answered["1"]["success"], true, "{}", answered["1"]);
                    assert_eq!(answered["1"]["data"]["disposition"], "activation");
                    drop(commands);
                    server.await.unwrap();
                    assert!(faux.requests().is_empty(), "the worker is not asked to review");
                }
            }
        }
    }

    /// What the user attaches goes with their words, only from the vault's attachments, checked
    /// again by the shell whoever sent it, behind either kind of planes (decision D141): a message
    /// of attachments alone is said, one naming any other file is refused whole, and a command
    /// takes none.
    #[tokio::test]
    async fn attachments_are_checked_again_and_may_stand_alone() {
        for three in [false, true] {
            let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let vault = nypi_vault::vault::Vault::open(&home.path().join("vault")).unwrap();
            let shot = nypi_core::attachments::store(&vault, "shot.png", b"\x89PNG\r\n\x1a\nrest").unwrap();
            vault.write("00-inbox/private.md", "private", nypi_vault::vault::WriteMode::Replace).unwrap();
            let faux = FauxProvider::new(vec![]);
            let runtime = runtime(home.path(), work.path(), &faux);
            let (commands, input) = mpsc::unbounded_channel();
            let (out, mut records) = wire();
            let server = match three {
                false => tokio::spawn(worker_only::serve(runtime, input, out, "hub", Vec::new())),
                true => {
                    let options = ChatOptions { stream_fn: Some(faux.stream_fn()), ..Default::default() };
                    tokio::spawn(three_planes::serve(
                        runtime,
                        input,
                        out,
                        "hub",
                        Vec::new(),
                        options,
                        Default::default(),
                    ))
                }
            };
            let named = |path: &str| json!([{ "path": path, "name": "x.png" }]);
            let lines = [
                json!({ "id": "inbox", "type": "prompt", "message": "look", "attachments": named("attachments/../00-inbox/private.md") }),
                json!({ "id": "etc", "type": "prompt", "message": "look", "attachments": named("/etc/passwd") }),
                json!({ "id": "command", "type": "prompt", "message": "/task", "attachments": [shot] }),
                // Alone first: worker-only planes take an empty prompt as a run of its own.
                json!({ "id": "alone", "type": "prompt", "message": "", "attachments": [shot] }),
                json!({ "id": "empty", "type": "prompt", "message": "  " }),
            ];
            for line in &lines {
                commands.send(crate::shell::request_of(line)).unwrap();
            }
            let (mut answered, mut said) = (BTreeMap::new(), Vec::new());
            while answered.len() < lines.len() || (three && said.is_empty()) {
                let wait = std::time::Duration::from_secs(10);
                let record = tokio::time::timeout(wait, records.recv()).await.expect("in time").unwrap();
                match record["type"].as_str() {
                    Some("response") => {
                        answered.insert(record["id"].as_str().unwrap().to_string(), record);
                    }
                    Some("user_said") => said.push(record["text"].as_str().unwrap_or_default().to_string()),
                    _ => {}
                }
            }
            let error = |id: &str| answered[id]["error"].as_str().unwrap_or_default().to_string();
            assert!(error("inbox").starts_with("Not sent:"), "three planes: {three}: {answered:?}");
            assert!(error("etc").starts_with("Not sent:"), "three planes: {three}: {answered:?}");
            assert_eq!(error("command"), "attachments go with a message, not a command");
            assert_eq!(answered["alone"]["success"], true, "three planes: {three}: {answered:?}");
            if three {
                assert_eq!(error("empty"), "message is required");
                assert_eq!(said, ["[Attached shot.png]"], "only the message with what it attached was said");
            }
            drop(commands);
            server.abort();
        }
    }

    /// The commands that act at once do so while something runs, behind either kind of planes
    /// (decision D136): never refused, steered into the run, or left waiting for it.
    #[tokio::test]
    async fn stopping_and_asking_what_works_never_wait() {
        for three in [false, true] {
            let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let faux = FauxProvider::new(vec![]);
            let runtime = runtime(home.path(), work.path(), &faux);
            let (commands, input) = mpsc::unbounded_channel();
            let (out, mut records) = wire();
            let server = match three {
                false => tokio::spawn(worker_only::serve(runtime, input, out, "hub", Vec::new())),
                true => {
                    let options = ChatOptions { stream_fn: Some(faux.stream_fn()), ..Default::default() };
                    tokio::spawn(three_planes::serve(
                        runtime,
                        input,
                        out,
                        "hub",
                        Vec::new(),
                        options,
                        Default::default(),
                    ))
                }
            };
            let started = work.path().join("started");
            let command = format!("touch {}; sleep 60", started.display());
            commands.send(crate::shell::request_of(json!({ "id": "b", "type": "bash", "command": command }))).unwrap();
            while !started.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            commands
                .send(crate::shell::request_of(json!({ "id": "t", "type": "prompt", "message": "/task" })))
                .unwrap();
            commands
                .send(crate::shell::request_of(json!({ "id": "s", "type": "prompt", "message": "/stop" })))
                .unwrap();
            let mut answered = BTreeMap::new();
            while answered.len() < 3 {
                let wait = std::time::Duration::from_secs(20);
                let record = tokio::time::timeout(wait, records.recv()).await.expect("in time").unwrap();
                if record["type"] == "response" {
                    answered.insert(record["id"].as_str().unwrap().to_string(), record);
                }
            }
            assert_eq!(answered["t"]["success"], true, "three planes: {three}: {answered:?}");
            assert_eq!(answered["s"]["data"]["output"], "Stopping what runs.", "three planes: {three}");
            assert_eq!(answered["b"]["data"]["cancelled"], true, "three planes: {three}: {answered:?}");
            drop(commands);
            server.await.unwrap();
        }
    }

    /// A prompt a command expands into (`/skill:name`) works where the command's sender is, as
    /// the words it stands for would, behind either kind of planes (decision D132).
    #[tokio::test]
    async fn an_expanded_command_works_where_its_sender_is() {
        use nypi_ai::providers::faux::FauxResponse;
        for three in [false, true] {
            let (home, work, elsewhere) =
                (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let skill = home.path().join("skills").join("where");
            std::fs::create_dir_all(&skill).unwrap();
            std::fs::write(skill.join("SKILL.md"), "---\nname: where\ndescription: says where\n---\nRun pwd.\n")
                .unwrap();
            // Behind the worker alone it runs `pwd -P` at the run's place; behind chat, chat takes
            // the skill's prompt, and its turn says the focus it was given.
            let worker = FauxProvider::answering(|ctx| {
                Some(match ctx.messages.last() {
                    Some(Message::ToolResult(_)) => FauxResponse::text("there."),
                    _ => FauxResponse::tool_call("c1", "bash", json!({ "command": "pwd -P" })),
                })
            });
            let nodes = crate::nodes::Nodes::open(&Paths { home: home.path().to_path_buf() });
            let runtime = crate::daemon::tests::routed(home.path(), work.path(), &worker, &nodes);
            let (commands, input) = mpsc::unbounded_channel();
            let (out, mut records) = wire();
            let there = elsewhere.path().canonicalize().unwrap();
            let server = match three {
                false => tokio::spawn(worker_only::serve(runtime, input, out, "hub", Vec::new())),
                true => {
                    let chat = FauxProvider::answering(|_| Some(FauxResponse::text("Done.")));
                    let options = ChatOptions { stream_fn: Some(chat.stream_fn()), ..Default::default() };
                    tokio::spawn(three_planes::serve(
                        runtime,
                        input,
                        out,
                        "hub",
                        Vec::new(),
                        options,
                        Default::default(),
                    ))
                }
            };
            let line = json!({ "id": 1, "type": "prompt", "message": "/skill:where", "focus": { "cwd": there } });
            commands.send(crate::shell::request_of(line)).unwrap();
            loop {
                let record = tokio::time::timeout(std::time::Duration::from_secs(10), records.recv())
                    .await
                    .expect("in time")
                    .expect("the loop ended");
                if !three && record["type"] == "tool_execution_end" {
                    let output = record["output"].to_string();
                    assert!(output.contains(there.to_str().unwrap()), "ran at the sender's focus: {output}");
                }
                let ended = if three { "chat_settled" } else { "agent_settled" };
                if record["type"] == ended {
                    break;
                }
            }
            if three {
                // Chat's turn keeps the focus it answered at (`chat/turns.jsonl`).
                let turns = home.path().join("chat").join("turns.jsonl");
                let place = there.to_str().unwrap();
                let mut kept = String::new();
                for _ in 0..100 {
                    kept = std::fs::read_to_string(&turns).unwrap_or_default();
                    if kept.contains(place) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                assert!(kept.contains(place), "chat answered at the sender's focus: {kept}");
            }
            drop(commands);
            server.await.unwrap();
        }
    }
}
