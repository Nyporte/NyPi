//! Telegram as a channel inside the daemon (decision D66, step 1). A paired chat talks to the
//! same Lucia as every interface on the daemon's socket: the channel turns a chat's messages
//! into commands on the daemon's command stream and reads the same record stream back. It is
//! not a process and holds no runtime. Where no daemon runs, `nypi telegram` starts one in the
//! foreground with this channel on.
//!
//! What a chat is sent: what came of its own messages, each followed to its end by its trace
//! (`ExchangeTracker`, decision D136): chat's replies, the run the chat started or spoke into (tool
//! calls in batches, each reply, how it ended), and the Principal's tasks' reports. What somebody
//! else began is not, and reaches the chat only as the notice everything gets when nobody watches. An approval question always goes to the
//! paired chats, whoever started the run, and other NyPi processes' questions arrive here too
//! (the bridge socket).
//!
//! A paired chat's photo or document (decision D141) is fetched, bounded, kept in the vault's
//! `attachments/` (`nypi_core::attachments::store`), and said with its caption as one prompt that
//! names it; a chat nobody paired gets nothing fetched. A caption that starts with `/` is a
//! command, which takes no file: the file is not fetched and the chat is told so.
//!
//! Chat's reply streams into its message as it is written, edited at most once a second, and the
//! end is one last edit, never a second message (decision D101, `live.rs`).
//!
//! A paired chat speaks as the owner, so pairing is guarded: the code is shown only on the
//! machine (`nypi telegram`), works once, is replaced after five wrong tries with an alert, and
//! pairing closes after fifteen until the daemon starts again.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_agent::AgentEvent;
use nypi_ai::StreamEvent;
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel};
use nypi_core::retry::RetryNotice;
use nypi_hub_proto::ExchangeTracker;
use serde_json::json;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::bridge::{self, BridgeDecision, RemoteApproval};
use crate::daemon::{CHANNEL_ID, Port, log};
use crate::records::{Disposition, FromHub, HubRecord, Module, Response, RunEvent};
use api::{Access, Answer, Incoming, TelegramApi, TelegramFile, approval_answer, recv_remote, spawn_poller};
use live::LiveReply;
use nypi_core::attachments::{self, UserAttachment};
use nypi_vault::secrets::LiveScrubber;

pub mod api;
mod live;

/// The name the channel has in the daemon's heartbeat and on the board's map.
pub const NAME: &str = "telegram";
/// Tool calls gathered before they are sent as one message.
const TOOL_LOG_LINES: usize = 8;
/// Wrong codes before the code is replaced, and before pairing closes.
const TRIES_PER_CODE: u32 = 5;
const TRIES_IN_ALL: u32 = 15;
/// How long fetching one file a chat sent may take.
const DOWNLOAD_WAIT: Duration = Duration::from_secs(60);

/// What the channel needs besides its port.
pub struct Setup {
    pub api: TelegramApi,
    pub access_path: PathBuf,
    pub code_path: PathBuf,
    /// Approval requests from other NyPi processes.
    pub remote: Option<mpsc::UnboundedReceiver<RemoteApproval>>,
    pub agent_name: String,
    /// The first pairing code; None makes one.
    pub code: Option<String>,
    /// The secret store's, as it reads now: a streamed reply is scrubbed piece by piece.
    pub scrubber: Arc<LiveScrubber>,
}

fn code_file(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("telegram.code")
}

/// The channel's setup when a bot token is set and no bridge of its own is running. Must be
/// called inside the daemon's runtime: it starts listening for other processes' approvals.
pub fn setup(paths: &Paths, settings: &nypi_core::config::Settings) -> Option<Setup> {
    let agent_name = &settings.agent_name;
    let api = match TelegramApi::from_settings(paths, settings) {
        Ok(api) => api?,
        Err(why) => {
            log(&format!("Telegram is off: {why}"));
            return None;
        }
    };
    let remote = match bridge::listen(&paths.bridge_socket()) {
        Ok(remote) => remote,
        Err(error) => {
            log(&format!("Telegram stays with the bridge that is already running ({error:#})"));
            return None;
        }
    };
    Some(Setup {
        api,
        access_path: paths.telegram_access(),
        code_path: code_file(paths),
        remote: Some(remote),
        agent_name: agent_name.to_string(),
        code: None,
        scrubber: nypi_core::shared::live_scrubber(&paths.home),
    })
}

/// Take away what a stopped channel left in the run folder.
pub fn remove(paths: &Paths) {
    let _ = std::fs::remove_file(code_file(paths));
    let _ = std::fs::remove_file(paths.bridge_socket());
}

/// `nypi telegram` while the daemon runs the channel: how to pair a chat. None when it does not.
pub fn pairing_help(paths: &Paths) -> Option<String> {
    let beat = crate::daemon::heartbeat(paths).filter(|_| crate::daemon::alive(paths, chrono::Utc::now()))?;
    if !beat.channels.iter().any(|channel| channel == NAME) {
        return None;
    }
    let chats = Access::load(&paths.telegram_access()).allowed_chat_ids;
    let mut text = format!("Telegram is a channel of the running hub (pid {}).\n", beat.pid);
    text.push_str(&match chats.len() {
        0 => "No chat is paired yet.\n".to_string(),
        count => format!("Paired chats: {count}.\n"),
    });
    match std::fs::read_to_string(code_file(paths)).ok().filter(|code| !code.trim().is_empty()) {
        Some(code) => text.push_str(&format!("To pair a chat, send the bot:  /pair {}", code.trim())),
        None => text.push_str("Pairing is closed after too many wrong codes. It opens again when the hub restarts."),
    }
    Some(text)
}

fn new_code() -> String {
    format!("{:06}", uuid::Uuid::new_v4().as_u128() % 1_000_000)
}

/// What a `/pair` attempt came to.
#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Paired,
    Wrong,
    /// Wrong, and the code was replaced: the owner should hear.
    WrongAndReplaced,
    /// Wrong, and pairing is closed from now on.
    WrongAndClosed,
    Closed,
}

/// The pairing code and how many wrong tries it has seen.
struct Pairing {
    file: PathBuf,
    /// None once pairing is closed.
    code: Option<String>,
    wrong: u32,
}

impl Pairing {
    fn open(file: PathBuf, code: Option<String>) -> Self {
        let mut pairing = Pairing { file, code: None, wrong: 0 };
        pairing.set(code.unwrap_or_else(new_code));
        pairing
    }

    fn replace(&mut self) {
        self.set(new_code());
    }

    /// Take `code` as the current one, written where only the owner (and never a tool) can read it.
    fn set(&mut self, code: String) {
        if let Err(error) = nypi_vault::atomic::write_private(&self.file, code.as_bytes()) {
            log(&format!("Telegram pairing code not written: {error}"));
        }
        self.code = Some(code);
    }

    fn attempt(&mut self, given: &str) -> Attempt {
        let Some(code) = &self.code else { return Attempt::Closed };
        if given == code {
            // A code pairs one chat; the next chat needs the next code.
            self.replace();
            return Attempt::Paired;
        }
        self.wrong += 1;
        if self.wrong >= TRIES_IN_ALL {
            self.code = None;
            let _ = std::fs::remove_file(&self.file);
            Attempt::WrongAndClosed
        } else if self.wrong.is_multiple_of(TRIES_PER_CODE) {
            self.replace();
            Attempt::WrongAndReplaced
        } else {
            Attempt::Wrong
        }
    }
}

/// An approval question put to the chats.
enum Ask {
    /// One of the daemon's own, by its id in the record stream.
    Hub(String),
    /// Another NyPi process's.
    Remote(RemoteApproval),
}

struct Channel {
    port: Port,
    api: TelegramApi,
    access: Access,
    access_path: PathBuf,
    pairing: Pairing,
    agent_name: String,
    /// What each chat asked, followed to its end, and which tasks work.
    exchanges: ExchangeTracker<i64>,
    asks: Vec<(u64, Ask)>,
    next_ask: u64,
    /// Tool calls not sent yet, and the chats whose run they are of.
    tool_log: Vec<String>,
    log_to: Vec<i64>,
    /// The conversation's own run is under way.
    busy: bool,
    /// Chat's reply as it streams into the chats it answers (decision D101).
    live: Vec<LiveReply>,
    scrubber: Arc<LiveScrubber>,
}

impl Channel {
    /// Show the streaming reply when it is time to.
    async fn show_live(&mut self) {
        let now = std::time::Instant::now();
        for live in self.live.iter_mut().filter(|live| live.due(now)) {
            live.show(&self.api).await;
        }
    }

    /// The streaming reply is complete: its last edit.
    async fn finish_live(&mut self) {
        let scrubber = self.scrubber.current();
        for mut live in std::mem::take(&mut self.live) {
            live.finish(&self.api, &scrubber).await;
        }
    }

    /// Send a whole message, scrubbed as the secret store reads now: what the records carry
    /// (a tool's arguments, a report, an error) leaves the machine here, not piece by piece.
    async fn send(&self, chat: i64, text: &str) {
        let scrubbed = self.scrubber.scrub(text);
        self.api.send_text(chat, &scrubbed).await;
    }

    async fn everyone(&self, text: &str) {
        for chat in &self.access.allowed_chat_ids {
            self.send(*chat, text).await;
        }
    }

    async fn flush_log(&mut self) {
        let (lines, chats) = (std::mem::take(&mut self.tool_log), std::mem::take(&mut self.log_to));
        if !lines.is_empty() {
            self.to_each(&chats, &lines.join("\n")).await;
        }
    }

    async fn to_each(&self, chats: &[i64], text: &str) {
        for chat in chats {
            self.send(*chat, text).await;
        }
    }

    /// Whether anything is there to stop: the conversation's run, a task of the Principal's, or
    /// a reply some chat waits for.
    fn works(&self) -> bool {
        self.busy || self.exchanges.lanes_work() || self.exchanges.following()
    }

    /// Records went by too fast to read: what they said is not known, so nothing is followed that
    /// may be over, and what works is read afresh.
    fn lagged(&mut self) {
        self.exchanges.lagged();
        self.exchanges.greeted(&self.port.hello());
        self.busy = self.port.busy();
    }

    fn waiting(&self, ask: &Ask) -> bool {
        match ask {
            Ask::Hub(id) => self.port.approval_waiting(id),
            Ask::Remote(request) => request.is_waiting(),
        }
    }

    /// Put a question to every paired chat under the next number.
    async fn ask(&mut self, ask: Ask, body: String) {
        self.next_ask += 1;
        let id = self.next_ask;
        self.asks.push((id, ask));
        self.everyone(&format!(
            "Approval #{id} needed{body}\n\nReply /approve {id}, or /deny {id} with an optional reason."
        ))
        .await;
    }

    /// Apply an answer to the named question, or to the oldest one still waiting.
    fn answer(&mut self, answer: Answer) -> String {
        let asks = std::mem::take(&mut self.asks);
        self.asks = asks.into_iter().filter(|(_, ask)| self.waiting(ask)).collect();
        let index = match answer.id {
            Some(id) => self.asks.iter().position(|(item, _)| *item == id),
            None => (!self.asks.is_empty()).then_some(0),
        };
        let Some(index) = index else {
            return match answer.id {
                Some(id) => format!("#{id} is not waiting (already answered, timed out, or cancelled)."),
                None => "Nothing is waiting for approval.".into(),
            };
        };
        let (id, ask) = self.asks.remove(index);
        let delivered = match ask {
            Ask::Hub(approval) => self.port.send(json!({
                "type": "approval_response", "id": approval, "approved": answer.approve, "reason": answer.reason,
            })),
            Ask::Remote(request) => request.answer(BridgeDecision { approved: answer.approve, reason: answer.reason }),
        };
        match (delivered, answer.approve) {
            (false, _) => format!("#{id} stopped waiting before your answer arrived."),
            (true, true) => format!("Approved #{id}."),
            (true, false) => format!("Denied #{id}."),
        }
    }

    async fn unpaired(&mut self, message: &Incoming) {
        let inspector = self.port.inspector().clone();
        let Some(given) = message.text.trim().strip_prefix("/pair").map(str::trim) else {
            inspector.record(NAME, json!({ "rejected": message.chat_id, "from": message.from }));
            // Nothing about the agent is told to a chat that is not paired.
            let text = "This chat is not paired. Send /pair <code>; the machine NyPi runs on shows the code with: nypi telegram";
            self.send(message.chat_id, text).await;
            return;
        };
        let attempt = self.pairing.attempt(given);
        inspector
            .record(NAME, json!({ "pairing": format!("{attempt:?}"), "chat": message.chat_id, "from": message.from }));
        let said = match attempt {
            Attempt::Paired => {
                let first = self.access.allowed_chat_ids.is_empty();
                self.access.allowed_chat_ids.insert(message.chat_id);
                match self.access.save(&self.access_path) {
                    Ok(()) => {
                        if first {
                            self.port.asks_approvals(true);
                        }
                        log("a Telegram chat was paired");
                        format!("Paired. I'm {}; what should we work on?", self.agent_name)
                    }
                    Err(error) => {
                        self.access.allowed_chat_ids.remove(&message.chat_id);
                        format!("Pairing failed: {error}")
                    }
                }
            }
            Attempt::WrongAndReplaced => {
                let text = "Five wrong Telegram pairing codes were sent to your bot; the code was replaced (nypi telegram shows the new one).";
                inspector.alert(Alert::new(AlertLevel::Warning, text));
                "That code is not right.".into()
            }
            Attempt::WrongAndClosed => {
                let text = "Fifteen wrong Telegram pairing codes were sent to your bot; pairing is closed until the hub restarts.";
                inspector.alert(Alert::new(AlertLevel::Error, text));
                "That code is not right.".into()
            }
            Attempt::Wrong | Attempt::Closed => "That code is not right.".into(),
        };
        self.send(message.chat_id, &said).await;
    }

    async fn message(&mut self, message: Incoming) {
        if !self.access.allowed_chat_ids.contains(&message.chat_id) {
            return self.unpaired(&message).await;
        }
        if !message.attachments.is_empty() {
            return self.files(message).await;
        }
        let chat = message.chat_id;
        let text = message.text.trim().to_string();
        self.port.inspector().record(NAME, json!({ "chat": chat, "from": message.from, "input": text }));
        if let Some(answer) = approval_answer(&text) {
            let reply = self.answer(answer);
            return self.send(chat, &reply).await;
        }
        // A join request's answer (decision D93): the file of paired chats is in the NyPi home.
        if let Some(reply) = crate::commands::join_command(&self.paths(), &text) {
            return self.send(chat, &reply).await;
        }
        let reply = match text.as_str() {
            "" => return,
            "/start" => format!("Hi, I'm {}. Send me a task or a question. /help lists commands.", self.agent_name),
            "/abort" | "/stop" if self.works() => {
                self.port
                    .send(json!({ "id": format!("{CHANNEL_ID}{}", uuid::Uuid::now_v7().simple()), "type": "abort" }));
                "Stopping.".into()
            }
            "/abort" | "/stop" => "Nothing is running.".into(),
            // Behind chat, a command waits for the task to end by itself.
            _ if text.starts_with('/') && self.busy && !self.port.chat() => {
                "Commands wait until the run ends; /abort stops it, plain text steers it.".into()
            }
            _ => match self.prompt(chat, &text, &[]) {
                true => return,
                false => "The hub is stopping; send that again in a moment.".into(),
            },
        };
        self.send(chat, &reply).await;
    }

    /// NyPi's home: the file of paired chats is in it.
    fn paths(&self) -> Paths {
        Paths { home: self.access_path.parent().map(std::path::Path::to_path_buf).unwrap_or_default() }
    }

    /// Say `text` and `attachments` as the user, for `chat` to follow: it starts a run when she is
    /// idle and steers the run when she is not. False when the hub is stopping.
    fn prompt(&mut self, chat: i64, text: &str, attachments: &[UserAttachment]) -> bool {
        let id = format!("{CHANNEL_ID}{}", uuid::Uuid::now_v7().simple());
        self.exchanges.sent(id.clone(), chat);
        if self.port.send(crate::link::message_with(&id, text, attachments)) {
            return true;
        }
        self.exchanges.unsent(&id);
        false
    }

    /// A paired chat's photo or document (decision D141): fetched, kept in the vault, and said with
    /// its caption as one message. What could not be fetched is told in a line, and the rest goes on.
    async fn files(&mut self, message: Incoming) {
        let chat = message.chat_id;
        let text = message.text.trim().to_string();
        // A command takes no file, and a file is never fetched for one.
        if text.starts_with('/') {
            self.port.inspector().record(NAME, json!({ "chat": chat, "from": message.from, "commandWithFile": text }));
            let reply = "A caption that starts with / is a command, which takes no file: send the file with a plain \
                         caption, or the command on its own.";
            return self.send(chat, reply).await;
        }
        let (attachments, failed) = self.fetch(&message.attachments).await;
        for line in &failed {
            self.send(chat, line).await;
        }
        let kept: Vec<_> = attachments
            .iter()
            .map(|kept| json!({ "path": kept.path, "mimeType": kept.mime_type, "bytes": kept.bytes }))
            .collect();
        self.port.inspector().record(
            NAME,
            json!({ "chat": chat, "from": message.from, "input": text, "attachments": kept, "notFetched": failed.len() }),
        );
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        if !self.prompt(chat, &text, &attachments) {
            self.send(chat, "The hub is stopping; send that again in a moment.").await;
        }
    }

    /// Fetch each of `files` (at most `attachments::MAX_PER_MESSAGE`, each within
    /// `attachments::MAX_UPLOAD_BYTES` and `DOWNLOAD_WAIT`) and keep it in the vault's attachments:
    /// what was kept, and a line for each that was not.
    async fn fetch(&self, files: &[TelegramFile]) -> (Vec<UserAttachment>, Vec<String>) {
        let mut kept = Vec::new();
        let mut failed = Vec::new();
        let vault_root = self.paths().vault();
        for file in files.iter().take(attachments::MAX_PER_MESSAGE) {
            let fetched =
                tokio::time::timeout(DOWNLOAD_WAIT, self.api.download(&file.file_id, attachments::MAX_UPLOAD_BYTES))
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("it took more than {} s", DOWNLOAD_WAIT.as_secs())));
            let bytes = match fetched {
                Ok(bytes) => bytes,
                Err(error) => {
                    failed.push(format!("{} could not be fetched: {error:#}", file.name));
                    continue;
                }
            };
            let (root, name) = (vault_root.clone(), file.name.clone());
            // The vault is written on disk: off the async threads.
            let stored = tokio::task::spawn_blocking(move || {
                let vault = nypi_vault::vault::Vault::open(&root)?;
                attachments::store(&vault, &name, &bytes)
            })
            .await;
            match stored {
                Ok(Ok(attachment)) => kept.push(attachment),
                Ok(Err(error)) => failed.push(format!("{} could not be kept: {error}", file.name)),
                Err(_) => failed.push(format!("{} could not be kept: the hub failed while keeping it", file.name)),
            }
        }
        if files.len() > attachments::MAX_PER_MESSAGE {
            failed.push(format!("Only the first {} files of a message are taken.", attachments::MAX_PER_MESSAGE));
        }
        (kept, failed)
    }

    /// How a run ended, to the chats it was for.
    async fn report(&mut self, chats: &[i64], settled: &crate::records::Settled) {
        // Behind chat the worker's words were held back; its report is shown whole (D19).
        if let (true, Some(answer)) = (self.port.chat(), settled.answer()) {
            self.to_each(chats, answer.trim()).await;
        }
        if let Some(sources) = &settled.sources {
            self.to_each(chats, sources).await;
        }
        if let Some(note) = crate::records::settled_note(settled) {
            self.to_each(chats, &note).await;
        }
    }

    /// The hub's answer to a message `chat` sent as a command.
    async fn response(&mut self, chat: i64, response: &Response) {
        if !response.success {
            let why = response.error.as_deref().unwrap_or("the hub gave no reason");
            return self.send(chat, &format!("Not taken: {why}")).await;
        }
        match response.disposition() {
            Some(Disposition::Handled) => {
                let output = response.output().unwrap_or_default();
                self.send(chat, if output.trim().is_empty() { "Done." } else { output }).await;
            }
            Some(Disposition::Queued) => {
                self.send(chat, "Got it. I'll take that into account right after the current step.").await;
            }
            _ => {}
        }
    }

    async fn record(&mut self, record: &HubRecord) {
        let chat_said = record.is_chat();
        // The chats it is for: those whose own messages it came of.
        let chats = self.exchanges.observe(record).of;
        match &record.body {
            FromHub::Response(response) => {
                for chat in chats {
                    self.response(chat, response).await;
                }
            }
            FromHub::Event(RunEvent::Agent(AgentEvent::AgentStart)) if !chat_said && record.lane.is_none() => {
                self.busy = true
            }
            FromHub::ChatSettled(settled) => {
                self.finish_live().await;
                if !settled.working {
                    self.flush_log().await;
                }
            }
            // Set aside for the user's message: what was shown of it goes (decision D101).
            FromHub::ChatCancelled => {
                for mut live in std::mem::take(&mut self.live) {
                    live.cancel(&self.api).await;
                }
            }
            // Chat's reply, as it is written, into the chats it answers.
            FromHub::Event(RunEvent::Agent(AgentEvent::MessageUpdate {
                event: StreamEvent::TextDelta { delta, .. },
            })) if chat_said => {
                let scrubber = self.scrubber.current();
                for chat in chats {
                    let at = self.live.iter().position(|live| live.chat() == chat).unwrap_or_else(|| {
                        self.live.push(LiveReply::new(chat));
                        self.live.len() - 1
                    });
                    self.live[at].push(&scrubber, delta);
                }
                self.show_live().await;
            }
            // A reply that streamed ends with its last edit, not a second message.
            FromHub::Event(RunEvent::Agent(AgentEvent::MessageEnd { .. })) if chat_said && !self.live.is_empty() => {
                self.flush_log().await;
                self.finish_live().await;
            }
            FromHub::ChatFailed(failed) => {
                let next = if failed.delegated { " Your message went on to the Principal as you said it." } else { "" };
                self.to_each(&chats, &format!("The chat model did not answer ({}).{next}", failed.error)).await;
            }
            FromHub::ApprovalRequest(asked) => {
                self.flush_log().await;
                let body = format!(".\n{}: {}\nWhy approval is needed: {}", asked.tool, asked.summary, asked.reason);
                self.ask(Ask::Hub(asked.id.clone()), body).await;
            }
            // A question goes by its own close (answered anywhere, timed out, its asker stopped),
            // never with a run's end: a task beside it may still be waiting on it.
            FromHub::ApprovalResolved { id, .. } => {
                self.asks.retain(|(_, ask)| !matches!(ask, Ask::Hub(asked) if asked == id));
            }
            // A pool task's end that nobody reviews (`chat.review` off) is what a reviewed one's
            // `task_report` is: the answer to the chats that asked for it. Its run was beside the
            // conversation's, which may be busy.
            FromHub::AgentSettled(settled) if record.lane.is_some() && settled.review.is_none() => {
                self.flush_log().await;
                self.report(&chats, settled).await;
            }
            FromHub::TaskReport(settled) => {
                self.flush_log().await;
                self.report(&chats, settled).await;
            }
            // A task beside the main one is the pool's; its steps are not relayed.
            _ if record.lane.is_some() => {}
            // The principal reads this report first: its words, or the report it lets stand
            // (`task_report`), are what the chat hears.
            FromHub::AgentSettled(settled) if settled.under_review() => {
                self.busy = false;
                self.flush_log().await;
            }
            FromHub::AgentSettled(settled) => {
                self.busy = false;
                self.flush_log().await;
                self.report(&chats, settled).await;
            }
            // Chat's own tool calls only hand work over; the worker's are the work.
            FromHub::Event(RunEvent::Agent(
                event @ (AgentEvent::ToolExecutionStart { .. } | AgentEvent::ToolExecutionEnd { .. }),
            )) if !chats.is_empty() && !chat_said => {
                if let Some(line) = crate::records::show(record, false) {
                    self.tool_log.push(line);
                    self.log_to = chats;
                }
                if matches!(event, AgentEvent::ToolExecutionStart { .. }) && self.tool_log.len() >= TOOL_LOG_LINES {
                    self.flush_log().await;
                }
            }
            // Behind chat, what the worker writes on the way waits for its report.
            FromHub::Event(RunEvent::Agent(AgentEvent::MessageEnd { .. })) if record.module == Some(Module::Worker) => {
            }
            FromHub::Event(RunEvent::Agent(AgentEvent::MessageEnd { .. }))
            | FromHub::Event(RunEvent::Retry(RetryNotice::AutoRetryStart { .. }))
            | FromHub::CompactionStart { .. } => {
                if let (false, Some(text)) = (chats.is_empty(), crate::records::show(record, true)) {
                    self.flush_log().await;
                    self.to_each(&chats, &text).await;
                }
            }
            _ => {}
        }
    }
}

/// What the hub asks of the channel while it runs (`channels::Channel`).
enum Request {
    Notice(String, tokio::sync::oneshot::Sender<bool>),
}

/// Telegram as one of the hub's channels (decision D81): the chats the owner paired talk to
/// the conversation, hear notices, and answer approvals.
pub struct TelegramChannel {
    setup: Mutex<Option<Setup>>,
    requests: mpsc::UnboundedSender<Request>,
    waiting: Mutex<Option<mpsc::UnboundedReceiver<Request>>>,
}

impl TelegramChannel {
    pub fn new(setup: Setup) -> TelegramChannel {
        let (requests, waiting) = mpsc::unbounded_channel();
        TelegramChannel { setup: Mutex::new(Some(setup)), requests, waiting: Mutex::new(Some(waiting)) }
    }

    /// Ask the running channel for something; false when it is not running or does not answer.
    async fn request(&self, make: impl FnOnce(tokio::sync::oneshot::Sender<bool>) -> Request) -> bool {
        // Not started: there is nobody to pass it on.
        if self.waiting.lock().unwrap().is_some() {
            return false;
        }
        let (answer, answered) = tokio::sync::oneshot::channel();
        if self.requests.send(make(answer)).is_err() {
            return false;
        }
        tokio::time::timeout(Duration::from_secs(20), answered).await.ok().and_then(Result::ok).unwrap_or(false)
    }
}

#[async_trait::async_trait]
impl crate::channels::Channel for TelegramChannel {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn run(self: Arc<Self>, port: Port, shutdown: CancellationToken) {
        let (setup, requests) = (self.setup.lock().unwrap().take(), self.waiting.lock().unwrap().take());
        if let (Some(setup), Some(requests)) = (setup, requests) {
            serve_with(port, setup, shutdown, requests).await;
        }
    }

    async fn deliver_notice(&self, text: &str) -> bool {
        self.request(|answer| Request::Notice(text.to_string(), answer)).await
    }
}

/// Run the channel until `shutdown`.
pub async fn serve(port: Port, setup: Setup, shutdown: CancellationToken) {
    // Nobody asks this one for anything: the sender is kept so the stream stays open.
    let (_requests, none) = mpsc::unbounded_channel();
    serve_with(port, setup, shutdown, none).await
}

async fn serve_with(
    port: Port,
    setup: Setup,
    shutdown: CancellationToken,
    mut requests: mpsc::UnboundedReceiver<Request>,
) {
    let Setup { api, access_path, code_path, mut remote, agent_name, code, scrubber } = setup;
    match api.call("getMe", json!({})).await {
        Ok(me) => log(&format!("Telegram bot @{} answers", me["username"].as_str().unwrap_or("?"))),
        Err(error) => {
            // Without the bot there is no channel; everything else in the daemon goes on.
            return log(&format!("Telegram is off: the bot did not answer ({error:#}); check TELEGRAM_BOT_TOKEN"));
        }
    }
    let access = Access::load(&access_path);
    port.joined(NAME);
    if !access.allowed_chat_ids.is_empty() {
        port.asks_approvals(true);
    }
    let mut records = port.records();
    let mut incoming = spawn_poller(api.clone(), shutdown.clone());
    let busy = port.busy();
    let mut exchanges = ExchangeTracker::new(port.chat());
    exchanges.greeted(&port.hello());
    let mut channel = Channel {
        port,
        api,
        access,
        access_path,
        pairing: Pairing::open(code_path, code),
        agent_name,
        exchanges,
        asks: Vec::new(),
        next_ask: 0,
        tool_log: Vec::new(),
        log_to: Vec::new(),
        busy,
        live: Vec::new(),
        scrubber,
    };
    // Notices on their way out, held here so none outlives the channel.
    let mut sending = tokio::task::JoinSet::new();
    let mut typing = tokio::time::interval(Duration::from_secs(4));
    // A streaming reply's next edit is due when the second is over, even if no piece came.
    let mut edits = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            message = incoming.recv() => match message {
                Some(message) => channel.message(message).await,
                None => break,
            },
            record = records.recv() => match record {
                Ok(out) => channel.record(&out.record).await,
                // Fell behind: what was missed is in the session; go on from here.
                Err(broadcast::error::RecvError::Lagged(_)) => channel.lagged(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            Some(request) = recv_remote(&mut remote) => {
                let body = format!(
                    " (from {}).\n{}: {}\nWhy approval is needed: {}",
                    request.origin, request.tool, request.summary, request.reason
                );
                channel.ask(Ask::Remote(request), body).await;
            }
            Some(request) = requests.recv() => {
                // Only to chats the owner paired; with none there is nobody to tell. Sent off this
                // loop, so a slow Bot API never holds up the conversation's records, and told as
                // delivered only once Telegram took it: a notice no chat took stays in the
                // outbox, to be sent again.
                let Request::Notice(text, answer) = request;
                let chats: Vec<i64> = channel.access.allowed_chat_ids.iter().copied().collect();
                let (api, text) = (channel.api.clone(), channel.scrubber.scrub(&text));
                sending.spawn(async move {
                    let mut reached = false;
                    for chat in chats {
                        match api.try_send_text(chat, &text).await {
                            Ok(()) => reached = true,
                            Err(error) => log(&format!("Telegram did not take a notice: {error:#}")),
                        }
                    }
                    let _ = answer.send(reached);
                });
            }
            Some(_) = sending.join_next(), if !sending.is_empty() => {}
            _ = edits.tick(), if !channel.live.is_empty() => channel.show_live().await,
            _ = typing.tick() => {
                for chat in channel.exchanges.keys() {
                    channel.api.call_quiet("sendChatAction", json!({ "chat_id": chat, "action": "typing" })).await;
                }
            }
        }
    }
    if !channel.access.allowed_chat_ids.is_empty() {
        channel.port.asks_approvals(false);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use nypi_ai::providers::faux::{FauxProvider, FauxResponse};
    use nypi_core::outbox::Outbox;
    use tokio::net::UnixListener;

    use serde_json::Value;

    use super::api::tests::{Files, mock_bot_api, mock_bot_api_files, mock_bot_api_with, update};
    use super::*;
    use crate::daemon::tests::{Client, runtime};

    type Sent = Arc<Mutex<Vec<(i64, String)>>>;

    fn write_code(file: &Path, code: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, code).unwrap();
    }

    async fn until(sent: &Sent, what: &str) {
        for _ in 0..100 {
            if sent.lock().unwrap().iter().any(|(_, text)| text.contains(what)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("Telegram never got {what:?}: {:?}", sent.lock().unwrap());
    }

    fn setup_for(home: &Path, base: &str, code: &str) -> Setup {
        Setup {
            api: TelegramApi::new(base, "T"),
            access_path: home.join("telegram.json"),
            code_path: home.join("run/telegram.code"),
            remote: None,
            agent_name: "Lucia".into(),
            code: Some(code.into()),
            scrubber: Arc::new(LiveScrubber::new(home)),
        }
    }

    #[test]
    fn a_code_pairs_once_is_replaced_after_five_wrong_tries_and_pairing_closes_after_fifteen() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run/telegram.code");
        let mut pairing = Pairing::open(file.clone(), None);
        let first = pairing.code.clone().unwrap();
        assert_eq!((first.len(), std::fs::read_to_string(&file).unwrap()), (6, first.clone()));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "a code pairs a chat as the user: theirs alone to read (decision D136)");

        assert_eq!(pairing.attempt(&first), Attempt::Paired);
        let second = pairing.code.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), second, "the next chat needs the next code");
        if first != second {
            assert_eq!(pairing.attempt(&first), Attempt::Wrong, "a used code is dead");
        } else {
            pairing.wrong = 1;
        }

        let wrong = |pairing: &mut Pairing| pairing.attempt("not it");
        for _ in 0..3 {
            assert_eq!(wrong(&mut pairing), Attempt::Wrong);
        }
        assert_eq!(wrong(&mut pairing), Attempt::WrongAndReplaced, "the fifth wrong try");
        for _ in 0..9 {
            assert_ne!(wrong(&mut pairing), Attempt::Paired);
        }
        assert_eq!(wrong(&mut pairing), Attempt::WrongAndClosed, "the fifteenth");
        assert!(!file.exists(), "no code to read once pairing is closed");
        assert_eq!(pairing.attempt("123456"), Attempt::Closed);
    }

    /// Behind the trait, the hub can tell the owner something on Telegram without knowing it is
    /// Telegram; a chat nobody paired hears nothing.
    #[tokio::test]
    async fn as_a_channel_it_carries_a_notice_to_paired_chats_only() {
        use crate::channels::{Channel, Channels};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![]);
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let base = mock_bot_api(vec![("", update(1, 42, "/pair 123456"))], sent.clone()).await;
        let channel = Arc::new(TelegramChannel::new(setup_for(home.path(), &base, "123456")));
        assert_eq!(channel.name(), "telegram");
        assert!(!channel.deliver_notice("too early").await, "not running: nobody to tell");

        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let shutdown = CancellationToken::new();
        let channels = Channels::of(vec![channel.clone()]);
        let running = channels.spawn(&primary.thread().port(), &shutdown);
        until(&sent, "Paired").await;

        assert_eq!(channels.deliver_notice("The backup finished.").await, ["telegram"]);
        until(&sent, "The backup finished.").await;
        let sent = sent.lock().unwrap().clone();
        assert!(sent.iter().any(|(chat, text)| *chat == 42 && text == "The backup finished."), "{sent:?}");
        assert!(sent.iter().all(|(chat, _)| *chat == 42), "only the paired chat: {sent:?}");
        shutdown.cancel();
        for task in running {
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_paired_chat_talks_to_the_daemons_lucia_and_a_stranger_learns_nothing() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo hi" })),
            FauxResponse::text("Hello from Lucia.\n\nDone: greeted you."),
        ]);
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let updates = vec![
            ("", update(1, 666, "hello?")),
            ("", update(2, 666, "/pair 000000")),
            ("", update(3, 42, "/pair 123456")),
            ("Paired", update(4, 42, "hi Lucia")),
        ];
        let base = mock_bot_api(updates, sent.clone()).await;
        let socket = home.path().join("d.sock");
        let shutdown = CancellationToken::new();
        let daemon = tokio::spawn(crate::daemon::serve(
            runtime(home.path(), work.path(), &faux),
            UnixListener::bind(&socket).unwrap(),
            shutdown.clone(),
            Some(setup_for(home.path(), &base, "123456")),
        ));
        until(&sent, "Hello from Lucia").await;
        // The run was relayed to the chat, so it is not also reported as a notice.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut terminal = Client::attach(&socket).await;
        assert_eq!(terminal.next_of("daemon_hello").await["channels"], json!(["telegram"]));
        shutdown.cancel();
        daemon.await.unwrap();

        let sent = sent.lock().unwrap().clone();
        let to =
            |chat: i64| sent.iter().filter(|(to, _)| *to == chat).map(|(_, text)| text.as_str()).collect::<Vec<_>>();
        assert!(to(666)[0].starts_with("This chat is not paired"), "{sent:?}");
        assert_eq!(to(666)[1], "That code is not right.");
        assert!(!to(666).iter().any(|text| text.contains("Lucia")), "a stranger learns nothing: {sent:?}");
        let mine = to(42);
        assert_eq!(mine[0], "Paired. I'm Lucia; what should we work on?");
        assert_eq!(mine[1], "· bash echo hi", "tool calls reach the chat that started the run");
        assert_eq!(mine[2], "Hello from Lucia.\n\nDone: greeted you.");
        assert_eq!(
            Access::load(&home.path().join("telegram.json")).allowed_chat_ids.into_iter().collect::<Vec<_>>(),
            [42]
        );
        assert_ne!(
            std::fs::read_to_string(home.path().join("run/telegram.code")).unwrap(),
            "123456",
            "the code worked once"
        );
        let paths = Paths { home: home.path().to_path_buf() };
        assert!(Outbox::new(paths.outbox()).load().is_empty(), "relayed, so not reported twice");
        assert_eq!(faux.requests().len(), 2);
    }

    #[tokio::test]
    async fn an_approval_for_a_run_started_elsewhere_is_answered_from_the_chat() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed.\n\nDone: pushed after approval."),
        ]);
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let updates = vec![
            ("Approval #1 needed", update(1, 42, "/deny 7")),
            ("#7 is not waiting", update(2, 42, "/approve")),
            ("Approved #1", update(3, 42, "/approve")),
        ];
        let base = mock_bot_api(updates, sent.clone()).await;
        let socket = home.path().join("d.sock");
        let shutdown = CancellationToken::new();
        let daemon = tokio::spawn(crate::daemon::serve(
            runtime(home.path(), work.path(), &faux),
            UnixListener::bind(&socket).unwrap(),
            shutdown.clone(),
            Some(setup_for(home.path(), &base, "123456")),
        ));
        let mut terminal = Client::attach(&socket).await;
        // The channel is up before the run starts, or it would miss the question.
        for _ in 0..50 {
            if terminal.next_of("daemon_hello").await["channels"] == json!(["telegram"]) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            terminal = Client::attach(&socket).await;
        }
        terminal.send(json!({ "id": "p", "type": "prompt", "message": "push it" })).await;
        let settled = terminal.next_of("agent_settled").await;
        assert_eq!(settled["status"]["text"], "pushed after approval.");
        until(&sent, "Nothing is waiting").await;
        shutdown.cancel();
        daemon.await.unwrap();

        let sent: Vec<String> = sent.lock().unwrap().iter().map(|(_, text)| text.clone()).collect();
        assert!(
            sent[0].starts_with("Approval #1 needed.\nbash: echo would git push\nWhy approval is needed:"),
            "{sent:?}"
        );
        assert!(sent[0].ends_with("Reply /approve 1, or /deny 1 with an optional reason."));
        assert_eq!(
            sent[1..],
            [
                "#7 is not waiting (already answered, timed out, or cancelled).",
                "Approved #1.",
                "Nothing is waiting for approval."
            ]
        );
        assert!(
            !sent.iter().any(|text| text.contains("Pushed.")),
            "a run started at the terminal is not relayed: {sent:?}"
        );
    }

    #[tokio::test]
    async fn with_the_chat_module_a_chat_gets_her_reply_and_no_notice() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        std::fs::write(home.path().join("settings.json"), r#"{ "chat": { "model": "faux/faux-1" } }"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("Nothing is running; the last task ended at noon.")]);
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let updates = vec![("", update(1, 42, "anything running?"))];
        let base = mock_bot_api_with(updates, sent.clone(), calls.clone(), Arc::default()).await;
        let socket = home.path().join("d.sock");
        let shutdown = CancellationToken::new();
        let daemon = tokio::spawn(crate::daemon::serve(
            runtime(home.path(), work.path(), &faux),
            UnixListener::bind(&socket).unwrap(),
            shutdown.clone(),
            Some(setup_for(home.path(), &base, "123456")),
        ));
        until(&sent, "Nothing is running").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        shutdown.cancel();
        daemon.await.unwrap();
        // Streamed (decision D101): one message, its last edit the whole reply without the cursor.
        let reply = "Nothing is running; the last task ended at noon.";
        let sent: Vec<String> = sent.lock().unwrap().iter().map(|(_, text)| text.clone()).collect();
        assert_eq!(sent.len(), 1, "her reply, once, and nothing else: {sent:?}");
        assert!(reply.starts_with(sent[0].trim_end_matches(" ▍")), "{sent:?}");
        let last = calls.lock().unwrap().iter().rev().find(|(method, _)| method == "editMessageText").cloned();
        let shown = last.map_or(sent[0].clone(), |(_, body)| body["text"].as_str().unwrap_or_default().to_string());
        assert_eq!(shown, reply);
        let paths = Paths { home: home.path().to_path_buf() };
        assert!(Outbox::new(paths.outbox()).load().is_empty(), "relayed, so not reported twice");
    }

    #[test]
    fn nypi_telegram_says_how_to_pair_when_the_daemon_runs_the_channel() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        assert_eq!(pairing_help(&paths), None, "no hub: nypi telegram runs the bridge itself");
        let beat = |channels: Value| {
            let now = chrono::Utc::now().to_rfc3339();
            let beat = json!({ "pid": std::process::id(), "started": now, "beat": now, "clients": 0, "busy": false,
                               "cwd": "/", "channels": channels });
            std::fs::create_dir_all(home.path().join("run")).unwrap();
            std::fs::write(home.path().join("run/hub.json"), beat.to_string()).unwrap();
        };
        beat(json!([]));
        assert_eq!(pairing_help(&paths), None, "a hub without the channel");
        beat(json!(["telegram"]));
        write_code(&code_file(&paths), "654321");
        let help = pairing_help(&paths).unwrap();
        assert!(help.contains("No chat is paired yet.") && help.ends_with("/pair 654321"), "{help}");
        std::fs::remove_file(code_file(&paths)).unwrap();
        assert!(pairing_help(&paths).unwrap().contains("Pairing is closed"));
    }

    /// Decision D132: a notice counts as delivered only once Telegram took it, so one it refused
    /// stays in the outbox to be sent again; what it sends is scrubbed.
    #[tokio::test]
    async fn a_notice_telegram_refuses_is_not_taken_as_delivered() {
        use crate::channels::Channel as _;
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let secret = "sk-telegram-notice-0123456789abcdef";
        let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
        store.set(&nypi_vault::secrets::Handle::parse("cred://notify/key").unwrap(), secret).unwrap();
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let limits: Arc<Mutex<Vec<(&'static str, u64)>>> = Arc::new(Mutex::new(vec![("sendMessage", 1)]));
        let base = mock_bot_api_with(vec![], sent.clone(), Arc::default(), limits.clone()).await;
        let channel = Arc::new(TelegramChannel::new(setup_for(home.path(), &base, "123456")));
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let shutdown = CancellationToken::new();
        let running = tokio::spawn(channel.clone().run(primary.thread().port(), shutdown.clone()));
        for _ in 0..100 {
            if channel.waiting.lock().unwrap().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!channel.deliver_notice("The backup failed.").await, "Telegram refused it: not delivered");
        assert!(limits.lock().unwrap().is_empty(), "the refusal was Telegram's");
        assert!(channel.deliver_notice(&format!("The key {secret} was rotated.")).await);
        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].1.starts_with("The key ") && !sent[0].1.contains(secret), "{sent:?}");
        shutdown.cancel();
        running.await.unwrap();
    }

    /// A channel whose chat 42 is paired, with nobody behind its port: the test feeds it records.
    async fn channel(home: &Path, work: &Path, sent: &Sent) -> Channel {
        let base = mock_bot_api(vec![], sent.clone()).await;
        let primary = crate::daemon::tests::primary(runtime(home, work, &FauxProvider::new(vec![])));
        let Setup { api, access_path, code_path, agent_name, code, scrubber, .. } = setup_for(home, &base, "123456");
        Channel {
            port: primary.thread().port(),
            api,
            access: Access { allowed_chat_ids: [42].into() },
            access_path,
            pairing: Pairing::open(code_path, code),
            agent_name,
            exchanges: ExchangeTracker::new(true),
            asks: Vec::new(),
            next_ask: 0,
            tool_log: Vec::new(),
            log_to: Vec::new(),
            busy: true,
            live: Vec::new(),
            scrubber,
        }
    }

    /// Chats 42 and 7 each asked something, in traces of their own.
    async fn two_ask(channel: &mut Channel) {
        for (id, chat, trace) in [("a", 42, "c-1"), ("b", 7, "c-2")] {
            channel.exchanges.sent(id, chat);
            let response = json!({ "type": "response", "id": id, "command": "prompt", "success": true,
                                   "data": { "disposition": "started" }, "trace_id": trace });
            channel.record(&typed(response)).await;
        }
    }

    fn typed(value: Value) -> HubRecord {
        serde_json::from_value(value).unwrap()
    }

    /// Decision D132: with reviews off (`chat.review: "off"`), a pool task's end is the report the
    /// chat that asked for it is shown, and the end of what it follows (or the typing never
    /// stops). One under review is not its end, and a task of another trace is neither shown nor
    /// an end (decision D136).
    #[tokio::test]
    async fn a_pool_task_ends_only_what_the_chat_that_asked_for_it_follows() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let mut channel = channel(home.path(), work.path(), &sent).await;
        two_ask(&mut channel).await;
        let mut feed = async |value: Value| channel.record(&typed(value)).await;
        for trace in ["c-1", "c-2"] {
            feed(json!({ "type": "chat_settled", "reply": "On it.", "working": true, "trace_id": trace })).await;
            let lane = format!("t-{trace}");
            feed(json!({ "type": "task_started", "task": "file it", "lane": lane, "trace_id": trace })).await;
            feed(json!({ "type": "activation_finished", "activationId": "a", "trace_id": trace })).await;
        }
        // Somebody else's: nobody here hears of it.
        feed(json!({ "type": "task_started", "task": "back up", "lane": "t-9", "trace_id": "a-9" })).await;
        feed(json!({ "type": "agent_settled", "lane": "t-9", "error": "the disk is full", "trace_id": "a-9" })).await;
        feed(
            json!({ "type": "agent_settled", "lane": "t-c-2", "review": "pending", "key": "t-c-2", "trace_id": "c-2" }),
        )
        .await;
        feed(json!({ "type": "agent_settled", "lane": "t-c-1", "error": "the model went away", "trace_id": "c-1" }))
            .await;
        assert_eq!(channel.exchanges.keys(), [7], "under review: the Principal's words come later");
        assert!(channel.busy, "a pool task's end is not the conversation's run's");
        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent, [(42, "error: the model went away".to_string())]);
    }

    /// Chat's reply streams into the chat it answers, and no other (decision D136).
    #[tokio::test]
    async fn a_reply_reaches_the_chat_that_asked() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let mut channel = channel(home.path(), work.path(), &sent).await;
        two_ask(&mut channel).await;
        for (trace, text) in [("c-2", "Noon."), ("a-9", "Not for a chat."), ("c-1", "Seven.")] {
            let event = AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index: 0, delta: text.into() } };
            let event = FromHub::Event(RunEvent::Agent(event)).record().from_module(Module::Chat);
            channel.record(&event.in_trace(Some(trace.into()))).await;
            let settled = json!({ "type": "chat_settled", "reply": text, "working": false, "trace_id": trace });
            channel.record(&typed(settled)).await;
        }
        assert!(channel.exchanges.keys().is_empty() && channel.live.is_empty());
        let sent = sent.lock().unwrap().clone();
        let first = |chat: i64| sent.iter().find(|(to, _)| *to == chat).map(|(_, text)| text.trim_end_matches(" ▍"));
        assert_eq!((first(7), first(42), sent.len()), (Some("Noon."), Some("Seven."), 2), "{sent:?}");
    }

    /// `/stop` reaches a task the Principal started, though the conversation's own run is idle
    /// and no chat waits for anything (decision D136).
    #[tokio::test]
    async fn stop_stops_a_task_of_the_principals() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let mut channel = channel(home.path(), work.path(), &sent).await;
        channel.busy = false;
        let stop = || Incoming { chat_id: 42, from: "the user".into(), text: "/stop".into(), attachments: Vec::new() };
        channel.message(stop()).await;
        channel.record(&typed(json!({ "type": "task_started", "task": "x", "lane": "t-1", "trace_id": "a-9" }))).await;
        channel.message(stop()).await;
        let sent: Vec<String> = sent.lock().unwrap().iter().map(|(_, text)| text.clone()).collect();
        assert_eq!(sent, ["Nothing is running.", "Stopping."]);
    }

    /// Every line the home's audit log holds.
    fn audit_lines(home: &Path) -> Vec<String> {
        let mut lines = Vec::new();
        let mut pending = vec![Paths { home: home.to_path_buf() }.audit()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    lines.extend(text.lines().map(str::to_string));
                }
            }
        }
        lines
    }

    fn photo(id: i64, chat: i64, caption: &str) -> Value {
        json!({ "update_id": id, "message": { "chat": { "id": chat }, "from": { "username": "u" }, "caption": caption,
            "photo": [{ "file_id": "p-small", "file_unique_id": "s", "file_size": 3, "width": 9, "height": 9 },
                      { "file_id": "p-large", "file_unique_id": "big", "file_size": 26, "width": 90, "height": 90 }] } })
    }

    /// Decision D141: a paired chat's photo is fetched, kept in the vault's attachments, and said
    /// with its caption as one message, which the audit log names by its path; a stranger's photo
    /// is never fetched, and a command's is not either.
    #[tokio::test]
    async fn a_paired_chats_photo_reaches_the_hub_and_a_strangers_is_never_fetched() {
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-tiny";
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("A red light.\n\nDone: looked.")]);
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let files: Files = Arc::default();
        files.lock().unwrap().insert("p-large".into(), (Some(PNG.len() as u64), PNG.to_vec()));
        files.lock().unwrap().insert("p-small".into(), (Some(3), b"tiny".to_vec()));
        let updates = vec![
            ("", photo(1, 666, "look")),
            ("not paired", photo(2, 42, "/approve")),
            ("takes no file", photo(3, 42, "why is this red?")),
        ];
        let base = mock_bot_api_files(updates, sent.clone(), calls.clone(), Arc::default(), files).await;
        let socket = home.path().join("d.sock");
        let shutdown = CancellationToken::new();
        let daemon = tokio::spawn(crate::daemon::serve(
            runtime(home.path(), work.path(), &faux),
            UnixListener::bind(&socket).unwrap(),
            shutdown.clone(),
            Some(setup_for(home.path(), &base, "123456")),
        ));
        until(&sent, "A red light.").await;
        shutdown.cancel();
        daemon.await.unwrap();

        let fetched: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "getFile" || method == "download")
            .map(|(method, body)| format!("{method} {}", body.as_str().or(body["file_id"].as_str()).unwrap_or("?")))
            .collect();
        assert_eq!(fetched, ["getFile p-large", "download p-large"], "only the paired chat's plain message's largest");
        let kept = home.path().join("vault/attachments/photo-big.jpg");
        assert_eq!(std::fs::read(&kept).unwrap(), PNG);
        let audit = audit_lines(home.path());
        let named = audit.iter().find(|line| line.contains("\"attachments\"") && line.contains("why is this red?"));
        let named = named.unwrap_or_else(|| panic!("{audit:#?}"));
        assert!(named.contains("attachments/photo-big.jpg") && named.contains("image/png"), "{named}");
        assert!(!named.contains("iVBOR"), "the channel's record names the file, never its bytes: {named}");
        // The caption reached the conversation as the user's words.
        let asked = format!("{:?}", faux.requests().first().map(|request| request.messages.clone()));
        assert!(asked.contains("why is this red?"), "{asked}");
        let sent = sent.lock().unwrap().clone();
        assert!(sent.iter().any(|(chat, text)| *chat == 666 && text.starts_with("This chat is not paired")));
        assert!(sent.iter().any(|(chat, text)| *chat == 42 && text.contains("takes no file")), "{sent:?}");
    }

    /// The line a chat's message is said with names its attachments, also with no words.
    #[test]
    fn a_prompt_line_carries_the_attachments() {
        let attachment = UserAttachment {
            path: "attachments/photo-big.jpg".into(),
            name: "photo-big.jpg".into(),
            mime_type: "image/png".into(),
            bytes: 26,
        };
        let line = crate::link::message_with("tg-1", "", std::slice::from_ref(&attachment));
        assert_eq!((line["type"].as_str(), line["message"].as_str()), (Some("prompt"), Some("")));
        assert_eq!(line["attachments"][0]["path"], "attachments/photo-big.jpg");
        assert!(crate::link::message_with("tg-2", "hi", &[]).get("attachments").is_none());
    }
}
