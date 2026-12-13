//! Telegram as a channel inside the daemon (decision D66, step 1). A paired chat talks to the
//! same Lucia as every interface on the daemon's socket: the channel turns a chat's messages
//! into commands on the daemon's command stream and reads the same record stream back. It is
//! not a process and holds no runtime: it runs in the hub `nypi hub run` is, when its bot is set
//! up (decision D153).
//!
//! What a chat is sent: what came of its own messages, each followed to its end by its trace
//! (`ExchangeTracker`, decision D136): chat's replies, and the reports of the tasks the Principal
//! started for them; a task's steps on the way are not relayed (decision D152). What somebody else
//! began is not, and reaches the chat only as the notice everything gets when nobody watches. An
//! approval question of the conversation always goes to the paired chats, whoever started the run.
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
//! machine (`nypi status`), works once, is replaced after five wrong tries with an alert, and
//! pairing closes after fifteen until the daemon starts again.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use nypi_agent::AgentEvent;
use nypi_ai::{Message, StreamEvent};
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel};
use nypi_core::retry::RetryNotice;
use nypi_hub_proto::{Command, ExchangeTracker};
use serde_json::json;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::daemon::{CHANNEL_ID, Port, log};
use crate::records::{Disposition, FromHub, HubRecord, Response, RunEvent, said_of};
use api::{Access, Answer, Incoming, TelegramApi, TelegramFile, approval_answer, incoming};
use live::LiveReply;
use nypi_core::attachments::{self, UserAttachment};
use nypi_vault::secrets::LiveScrubber;

pub mod api;
mod live;

/// The name the channel has in the daemon's heartbeat and on the board's map.
pub const NAME: &str = "telegram";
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
    pub agent_name: String,
    /// The first pairing code; None makes one.
    pub code: Option<String>,
    /// The secret store's, as it reads now: a streamed reply is scrubbed piece by piece.
    pub scrubber: Arc<LiveScrubber>,
}

fn code_file(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("telegram.code")
}

/// The channel's setup when a bot token is set.
pub fn setup(paths: &Paths, settings: &nypi_core::config::Settings) -> Option<Setup> {
    let agent_name = &settings.agent_name;
    let api = match TelegramApi::from_settings(paths, settings) {
        Ok(api) => api?,
        Err(why) => {
            log(&format!("Telegram is off: {why}"));
            return None;
        }
    };
    Some(Setup {
        api,
        access_path: paths.telegram_access(),
        code_path: code_file(paths),
        agent_name: agent_name.to_string(),
        code: None,
        scrubber: nypi_core::shared::live_scrubber(&paths.home),
    })
}

/// Take away what a stopped channel left in the run folder.
pub fn remove(paths: &Paths) {
    let _ = std::fs::remove_file(code_file(paths));
}

/// What `nypi status` says of the channel while the hub runs it: how to pair a chat. None when it
/// does not.
pub fn pairing_help(paths: &Paths) -> Option<String> {
    let beat = crate::daemon::heartbeat(paths).filter(|_| crate::daemon::alive(paths, chrono::Utc::now()))?;
    if !beat.channels.iter().any(|channel| channel == NAME) {
        return None;
    }
    let chats = match Access::load(&paths.telegram_access()) {
        Ok(access) => access.allowed_chat_ids,
        Err(error) => return Some(format!("Telegram pairing data could not be read: {error}")),
    };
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
    /// The code matched, but the new binding did not reach disk.
    NotSaved,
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

    fn attempt(&mut self, given: &str, save: impl FnOnce() -> bool) -> Attempt {
        let Some(code) = &self.code else { return Attempt::Closed };
        if given == code {
            // Only a durable binding spends the code; the same chat can retry a failed save.
            if !save() {
                return Attempt::NotSaved;
            }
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

/// The Inspector id survives a receiver restart. A bare answer selects an approval this chat actually saw.
struct Question {
    request: String,
    shown_to: std::collections::BTreeSet<i64>,
    answered_from: Option<i64>,
}

struct Channel {
    port: Port,
    /// Membership and approval delivery live exactly as long as this Telegram loop.
    registration: crate::daemon::RunningChannel,
    api: TelegramApi,
    access: Access,
    access_path: PathBuf,
    pairing: Pairing,
    agent_name: String,
    /// What each chat asked, followed to its end, and which tasks work.
    exchanges: ExchangeTracker<i64>,
    /// Questions the channel has shown, until the Inspector reports each result.
    asks: Vec<Question>,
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

    async fn to_each(&self, chats: &[i64], text: &str) {
        for chat in chats {
            self.send(*chat, text).await;
        }
    }

    /// Whether anything is there to stop: the conversation's run, a task of the Principal's, or
    /// a reply some chat waits for.
    fn works(&self) -> bool {
        self.exchanges.own_run() || self.exchanges.lanes_work() || self.exchanges.following()
    }

    /// Records went by too fast to read: what they said is not known, so nothing is followed that
    /// may be over, and what works is read afresh.
    async fn lagged(&mut self) {
        self.exchanges.lagged();
        self.exchanges.greeted(&self.port.hello());
        // A lost close cannot establish its verdict. Keep open questions and tell waiting chats.
        for question in std::mem::take(&mut self.asks) {
            if self.port.approval_waiting(&question.request) {
                self.asks.push(question);
            } else if let Some(chat) = question.answered_from {
                self.send(
                    chat,
                    &format!(
                        "Approval {} closed. Its result was missed on Telegram.",
                        nypi_core::inspector::ApprovalRequest::reference(&question.request)
                    ),
                )
                .await;
            }
        }
        self.replay_approvals().await;
    }

    /// Subscribe first, then read the hub's open questions. Duplicate live records skip confirmed recipients.
    async fn replay_approvals(&mut self) {
        for asked in self.port.waiting_approvals() {
            self.ask(&asked).await;
        }
    }

    /// Show the stable reference to each paired chat that has yet to receive this question.
    async fn ask(&mut self, asked: &nypi_hub_proto::ApprovalAsked) {
        if self.access.allowed_chat_ids.is_empty() || !self.port.approval_waiting(&asked.id) {
            return;
        }
        let index = self.asks.iter().position(|question| question.request == asked.id).unwrap_or_else(|| {
            self.asks.push(Question { request: asked.id.clone(), shown_to: Default::default(), answered_from: None });
            self.asks.len() - 1
        });
        let question = &mut self.asks[index];
        let reference = nypi_core::inspector::ApprovalRequest::reference(&asked.id);
        let text = self.scrubber.scrub(&format!(
            "Approval {reference} needed.\n{}: {}\nWhy approval is needed: {}\n\nReply /approve {reference}, or /deny {reference} with an optional reason.",
            asked.tool, asked.summary, asked.reason
        ));
        for &chat in &self.access.allowed_chat_ids {
            if !question.shown_to.contains(&chat) && self.port.approval_waiting(&asked.id) {
                match self.api.try_send_text(chat, &text).await {
                    Ok(()) => {
                        question.shown_to.insert(chat);
                        self.registration.presented(&asked.id);
                    }
                    Err(error) => log(&format!("Telegram did not accept an approval question: {error:#}")),
                }
            }
        }
    }

    /// Submit an answer to the named question or the oldest open one. The Inspector's close
    /// will tell the answering chat what actually happened, including an answer given elsewhere.
    async fn answer(&mut self, chat: i64, answer: Answer) -> bool {
        let Answer::Submit { approve, id, reason } = answer else {
            self.send(chat, "Use the approval reference shown in the question.").await;
            return true;
        };
        let question = self.asks.iter_mut().find(|q| {
            q.answered_from.is_none()
                && id.as_deref().map_or_else(|| q.shown_to.contains(&chat), |id| id == q.request)
                && self.port.approval_waiting(&q.request)
        });
        let Some(question) = question else {
            let text = match id {
                Some(id) => {
                    format!(
                        "{} is not waiting (already answered, timed out, or cancelled).",
                        nypi_core::inspector::ApprovalRequest::reference(&id)
                    )
                }
                None => "Nothing is waiting for approval.".into(),
            };
            self.send(chat, &text).await;
            return true;
        };
        let command = Command::ApprovalResponse { id: question.request.clone(), approved: approve, reason };
        if !self.port.submit(nypi_hub_proto::Request::new(None, command)).await {
            return false;
        }
        question.answered_from = Some(chat);
        true
    }

    async fn unpaired(&mut self, message: &Incoming) {
        let inspector = self.port.inspector().clone();
        let Some(given) = message.text.trim().strip_prefix("/pair").map(str::trim) else {
            inspector.record(NAME, json!({ "rejected": message.chat_id, "from": message.from }));
            // Nothing about the agent is told to a chat that is not paired.
            let text =
                "This chat is not paired. Send /pair <code>; the machine NyPi runs on shows the code with: nypi status";
            self.send(message.chat_id, text).await;
            return;
        };
        let attempt = self.pairing.attempt(given, || match Access::pair(&self.access_path, message.chat_id) {
            Ok(access) => {
                self.access = access;
                true
            }
            Err(error) => {
                log(&format!("Telegram pairing could not be saved: {error}"));
                false
            }
        });
        inspector
            .record(NAME, json!({ "pairing": format!("{attempt:?}"), "chat": message.chat_id, "from": message.from }));
        let said = match attempt {
            Attempt::Paired => {
                self.registration.accepts_approvals();
                log("a Telegram chat was paired");
                format!("Paired. I'm {}; what should we work on?", self.agent_name)
            }
            Attempt::NotSaved => "Pairing could not be saved. Check the hub log, then retry the same code.".into(),
            Attempt::WrongAndReplaced => {
                let text = "Five wrong Telegram pairing codes were sent to your bot; the code was replaced (nypi status shows the new one).";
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
        if self.access.allowed_chat_ids.contains(&message.chat_id) {
            self.replay_approvals().await;
        }
    }

    /// Whether the channel handled this update or handed it to the hub. An unavailable
    /// command receiver leaves the update at Telegram for the next hub.
    async fn message(&mut self, message: Incoming) -> bool {
        if !self.access.allowed_chat_ids.contains(&message.chat_id) {
            self.unpaired(&message).await;
            return true;
        }
        if !message.attachments.is_empty() {
            return self.files(message).await;
        }
        let chat = message.chat_id;
        let text = message.text.trim().to_string();
        self.port.inspector().record(NAME, json!({ "chat": chat, "from": message.from, "input": text }));
        if let Some(answer) = approval_answer(&text) {
            return self.answer(chat, answer).await;
        }
        let reply = if let Some(reply) = crate::commands::join_command(&self.paths(), &text) {
            reply
        } else {
            match text.as_str() {
                "" => return true,
                "/start" => format!("Hi, I'm {}. Send me a task or a question. /help lists commands.", self.agent_name),
                "/abort" | "/stop" if self.works() => {
                    let id = format!("{CHANNEL_ID}{}", uuid::Uuid::now_v7().simple());
                    if !self.port.send(nypi_hub_proto::Request::new(Some(id), Command::Abort)) {
                        return false;
                    }
                    "Stopping.".into()
                }
                "/abort" | "/stop" => "Nothing is running.".into(),
                _ => return self.prompt(chat, &text, &[]).await,
            }
        };
        self.send(chat, &reply).await;
        true
    }

    /// NyPi's home: the file of paired chats is in it.
    fn paths(&self) -> Paths {
        Paths { home: self.access_path.parent().map(std::path::Path::to_path_buf).unwrap_or_default() }
    }

    /// Say `text` and `attachments` as the user, for `chat` to follow: Lucia's chat answers it,
    /// whatever works. False when the hub is stopping.
    async fn prompt(&mut self, chat: i64, text: &str, attachments: &[UserAttachment]) -> bool {
        super::prompt(&self.port, &mut self.exchanges, chat, text, attachments).await
    }

    /// A paired chat's photo or document (decision D141): fetched, kept in the vault, and said with
    /// its caption as one message. What could not be fetched is told in a line, and the rest goes on.
    async fn files(&mut self, message: Incoming) -> bool {
        let chat = message.chat_id;
        let text = message.text.trim().to_string();
        // A command takes no file, and a file is never fetched for one.
        if text.starts_with('/') {
            self.port.inspector().record(NAME, json!({ "chat": chat, "from": message.from, "commandWithFile": text }));
            let reply = "A caption that starts with / is a command, which takes no file: send the file with a plain \
                         caption, or the command on its own.";
            self.send(chat, reply).await;
            return true;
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
        (text.is_empty() && attachments.is_empty()) || self.prompt(chat, &text, &attachments).await
    }

    /// Fetch each of `files` (at most `attachments::MAX_PER_MESSAGE`, each within
    /// `attachments::MAX_UPLOAD_BYTES` and `DOWNLOAD_WAIT`) and keep it in the vault's attachments:
    /// what was kept, and a line for each that was not.
    async fn fetch(&self, files: &[TelegramFile]) -> (Vec<UserAttachment>, Vec<String>) {
        let mut kept = Vec::new();
        let mut failed = Vec::new();
        let paths = self.paths();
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
            match super::store_attachment(&paths, file.name.clone(), bytes).await {
                Ok(attachment) => kept.push(attachment),
                Err(error) => failed.push(format!("{} could not be kept: {error}", file.name)),
            }
        }
        if files.len() > attachments::MAX_PER_MESSAGE {
            failed.push(format!("Only the first {} files of a message are taken.", attachments::MAX_PER_MESSAGE));
        }
        (kept, failed)
    }

    /// How a task ended, to the chats it was for: its report, whole (decision D19).
    async fn report(&mut self, chats: &[i64], settled: &crate::records::Settled) {
        for line in super::report_lines(settled) {
            self.to_each(chats, &line).await;
        }
    }

    /// The hub's answer to a message `chat` sent as a command, when the record does not say it in
    /// the shared wording.
    async fn response(&mut self, chat: i64, response: &Response) {
        // A command's output; a message's answer is chat's reply, which follows.
        if response.disposition() == Some(Disposition::Handled) {
            let output = response.output().unwrap_or_default();
            self.send(chat, if output.trim().is_empty() { "Done." } else { output }).await;
        }
    }

    /// What `record` says, in the wording every front end shares, to `chats`.
    async fn say_to(&mut self, chats: &[i64], record: &HubRecord) {
        if let Some(wording) = said_of(record) {
            self.to_each(chats, &wording.sentence()).await;
        }
    }

    async fn record(&mut self, record: &HubRecord) {
        let chat_said = record.is_chat();
        // The chats it is for: those whose own messages it came of.
        let chats = self.exchanges.observe(record).of;
        match &record.body {
            FromHub::Response(response) if !response.success => self.say_to(&chats, record).await,
            FromHub::ChatFailed(_) => self.say_to(&chats, record).await,
            FromHub::Response(response) => {
                for chat in chats {
                    self.response(chat, response).await;
                }
            }
            FromHub::ChatSettled(_) => self.finish_live().await,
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
                self.finish_live().await;
            }
            FromHub::ApprovalRequest(asked) => self.ask(asked).await,
            // A question goes by its own close (answered anywhere, timed out, its asker stopped),
            // never with a run's end: a task beside it may still be waiting on it.
            FromHub::ApprovalResolved { id, approved } => {
                if let Some(index) = self.asks.iter().position(|q| &q.request == id) {
                    let question = self.asks.remove(index);
                    if let Some(chat) = question.answered_from {
                        let verdict = if *approved { "Approved" } else { "Denied" };
                        self.send(
                            chat,
                            &format!(
                                "{verdict} {}.",
                                nypi_core::inspector::ApprovalRequest::reference(&question.request)
                            ),
                        )
                        .await;
                    }
                }
            }
            // A pool task's end that nobody reviews (`chat.review` off) is what a reviewed one's
            // `task_report` is: the answer to the chats that asked for it.
            FromHub::AgentSettled(settled) if record.lane.is_some() && settled.review.is_none() => {
                self.report(&chats, settled).await;
            }
            FromHub::TaskReport(settled) => self.report(&chats, settled).await,
            // What a worker does and writes on the way waits for its report.
            _ if !chat_said => {}
            // A reply of chat's that did not stream.
            FromHub::Event(RunEvent::Agent(AgentEvent::MessageEnd { message: Message::Assistant(reply) })) => {
                let text = reply.text();
                if !text.trim().is_empty() {
                    self.to_each(&chats, text.trim()).await;
                }
            }
            // A retry that holds one up.
            FromHub::Event(RunEvent::Retry(RetryNotice::AutoRetryStart { .. })) => self.say_to(&chats, record).await,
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
    let Setup { api, access_path, code_path, agent_name, code, scrubber } = setup;
    match api.call("getMe", json!({})).await {
        Ok(me) => log(&format!("Telegram bot @{} answers", me["username"].as_str().unwrap_or("?"))),
        Err(error) => {
            // Without the bot there is no channel; everything else in the daemon goes on.
            return log(&format!("Telegram is off: the bot did not answer ({error:#}); check TELEGRAM_BOT_TOKEN"));
        }
    }
    let access = match Access::load(&access_path) {
        Ok(access) => access,
        Err(error) => return log(&format!("Telegram is off: {error}")),
    };
    let registration = port.joined(NAME, !access.allowed_chat_ids.is_empty());
    let mut records = port.records();
    let mut incoming = Box::pin(incoming(api.clone()));
    let mut exchanges = ExchangeTracker::new();
    exchanges.greeted(&port.hello());
    let mut channel = Channel {
        port,
        registration,
        api,
        access,
        access_path,
        pairing: Pairing::open(code_path, code),
        agent_name,
        exchanges,
        asks: Vec::new(),
        live: Vec::new(),
        scrubber,
    };
    tokio::select! {
        _ = shutdown.cancelled() => return,
        () = channel.replay_approvals() => {}
    }
    // Notices on their way out, held here so none outlives the channel.
    let mut sending = tokio::task::JoinSet::new();
    let mut typing = tokio::time::interval(Duration::from_secs(4));
    // A streaming reply's next edit is due when the second is over, even if no piece came.
    let mut edits = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            message = incoming.next() => {
                let Some(message) = message else { break };
                // Cancellation also drops an unfinished download without confirming the update.
                let handled = tokio::select! {
                    _ = shutdown.cancelled() => break,
                    handled = channel.message(message) => handled,
                };
                if !handled { break; }
            }
            record = records.recv() => match record {
                Ok(out) => channel.record(&out.record).await,
                // Fell behind: what was missed is in the session; go on from here.
                Err(broadcast::error::RecvError::Lagged(_)) => channel.lagged().await,
                Err(broadcast::error::RecvError::Closed) => break,
            },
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
    use crate::records::Module;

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

        assert_eq!(pairing.attempt(&first, || false), Attempt::NotSaved);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first, "a storage error does not spend the code");
        assert_eq!(pairing.attempt(&first, || true), Attempt::Paired);
        let second = pairing.code.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), second, "the next chat needs the next code");
        if first != second {
            assert_eq!(
                pairing.attempt(&first, || panic!("stale code must not save")),
                Attempt::Wrong,
                "a used code is dead"
            );
        } else {
            pairing.wrong = 1;
        }

        let wrong = |pairing: &mut Pairing| pairing.attempt("not it", || panic!("wrong code must not save"));
        for _ in 0..3 {
            assert_eq!(wrong(&mut pairing), Attempt::Wrong);
        }
        assert_eq!(wrong(&mut pairing), Attempt::WrongAndReplaced, "the fifth wrong try");
        for _ in 0..9 {
            assert_ne!(wrong(&mut pairing), Attempt::Paired);
        }
        assert_eq!(wrong(&mut pairing), Attempt::WrongAndClosed, "the fifteenth");
        assert!(!file.exists(), "no code to read once pairing is closed");
        assert_eq!(pairing.attempt("123456", || panic!("closed pairing must not save")), Attempt::Closed);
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

        assert_eq!(channels.deliver_notice("The backup finished.", false).await, ["telegram"]);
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
        let faux = FauxProvider::new(vec![FauxResponse::text("Hello from Lucia.")]);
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
        // Her reply streamed into the chat, so it is not also reported as a notice.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut terminal = Client::attach(&socket).await;
        assert_eq!(terminal.next_of("daemon_hello").await["channels"], json!(["telegram"]));
        let code = home.path().join("run/telegram.code");
        assert_ne!(std::fs::read_to_string(&code).unwrap(), "123456", "the code worked once");
        shutdown.cancel();
        daemon.await.unwrap();
        assert!(!code.exists(), "the pairing code went with the hub that ran the channel");

        let sent = sent.lock().unwrap().clone();
        let to =
            |chat: i64| sent.iter().filter(|(to, _)| *to == chat).map(|(_, text)| text.as_str()).collect::<Vec<_>>();
        assert!(to(666)[0].starts_with("This chat is not paired"), "{sent:?}");
        assert_eq!(to(666)[1], "That code is not right.");
        assert!(!to(666).iter().any(|text| text.contains("Lucia")), "a stranger learns nothing: {sent:?}");
        let mine = to(42);
        assert_eq!(mine[0], "Paired. I'm Lucia; what should we work on?");
        assert_eq!(mine[1].trim_end_matches(" ▍"), "Hello from Lucia.", "chat's reply, in the chat that asked");
        assert_eq!(mine.len(), 2, "and nothing else: {sent:?}");
        assert_eq!(
            Access::load(&home.path().join("telegram.json")).unwrap().allowed_chat_ids.into_iter().collect::<Vec<_>>(),
            [42]
        );
        let paths = Paths { home: home.path().to_path_buf() };
        assert!(Outbox::new(paths.outbox()).load().is_empty(), "relayed, so not reported twice");
        assert_eq!(faux.requests().len(), 1, "chat answered, and the strangers' words reached no model");
    }

    #[tokio::test]
    async fn an_approval_for_a_run_started_elsewhere_is_answered_from_the_chat() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = crate::daemon::tests::working(
            &["Push it."],
            vec![
                FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
                FauxResponse::text("Pushed.\n\nDone: pushed after approval."),
            ],
        );
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let updates = vec![
            ("Approval #id-", update(1, 42, "/deny #id-ffffffffffff")),
            ("#id-ffffffffffff is not waiting", update(2, 42, "/approve #oops")),
            ("Use the approval reference", update(3, 42, "/approve")),
            ("Approved #id-", update(4, 42, "/approve")),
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
        // Exercise a live request here; the restart case below covers a request from before registration.
        for _ in 0..50 {
            if terminal.next_of("daemon_hello").await["channels"] == json!(["telegram"]) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            terminal = Client::attach(&socket).await;
        }
        terminal.send(json!({ "id": "p", "type": "prompt", "message": "push it" })).await;
        let asked = terminal.next_of("approval_request").await;
        let reference = format!("#id-{}", asked["id"].as_str().unwrap());
        let settled = terminal.next_of("agent_settled").await;
        assert_eq!(settled["status"]["text"], "pushed after approval.");
        until(&sent, "Nothing is waiting").await;
        shutdown.cancel();
        daemon.await.unwrap();

        let sent: Vec<String> = sent.lock().unwrap().iter().map(|(_, text)| text.clone()).collect();
        assert!(
            sent[0].starts_with(&format!(
                "Approval {reference} needed.\nbash: echo would git push\nWhy approval is needed:"
            )),
            "{sent:?}"
        );
        assert!(
            sent[0].ends_with(&format!("Reply /approve {reference}, or /deny {reference} with an optional reason."))
        );
        assert_eq!(
            sent[1..],
            [
                "#id-ffffffffffff is not waiting (already answered, timed out, or cancelled).".to_string(),
                "Use the approval reference shown in the question.".to_string(),
                format!("Approved {reference}."),
                "Nothing is waiting for approval.".to_string(),
            ]
        );
        assert!(
            !sent.iter().any(|text| text.contains("Pushed.") || text.contains("On it.")),
            "what was asked at the terminal is not relayed: {sent:?}"
        );
    }

    /// Wait until the polling channel has registered with the live hub before a fixture asks.
    async fn wait_for_telegram(port: &Port) {
        tokio::time::timeout(Duration::from_secs(4), async {
            while !port.hello().channels.iter().any(|name| name == NAME) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    /// Read the Inspector id the same hub has made visible to its other interfaces.
    async fn next_question(records: &mut tokio::sync::broadcast::Receiver<Arc<crate::records::Outgoing>>) -> String {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let FromHub::ApprovalRequest(asked) = &records.recv().await.unwrap().record.body {
                    break asked.id.clone();
                }
            }
        })
        .await
        .unwrap()
    }

    /// An answer to a question shown before reconnect cannot authorize an unrelated call.
    #[tokio::test]
    async fn an_old_telegram_question_number_cannot_authorize_a_new_request_after_restart() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = FauxProvider::new(vec![]);
        let old = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let port = old.thread().port();
        let mut records = port.records();
        let sent: Sent = Arc::default();
        let base = mock_bot_api(vec![], sent.clone()).await;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(serve(port.clone(), setup_for(home.path(), &base, "123456"), stop.clone()));
        wait_for_telegram(&port).await;
        let first = crate::daemon::tests::harmless_approval(port.inspector().clone());
        let id = next_question(&mut records).await;
        until(&sent, "Approval #").await;
        let shown = sent.lock().unwrap()[0].1.split_whitespace().nth(1).unwrap().to_owned();
        assert!(port.inspector().answer(&id, false, None));
        assert!(first.await.unwrap());
        stop.cancel();
        serving.await.unwrap();
        drop(old);
        drop(port);

        // The operator replies using exactly what Telegram displayed before the restart.
        let again = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let port = again.thread().port();
        let mut records = port.records();
        let sent: Sent = Arc::default();
        let updates =
            vec![("Approval #", update(1, 42, &format!("/approve {shown}"))), ("Approval #", update(2, 42, "/start"))];
        let base = mock_bot_api(updates, sent.clone()).await;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(serve(port.clone(), setup_for(home.path(), &base, "123456"), stop.clone()));
        wait_for_telegram(&port).await;
        let second = crate::daemon::tests::harmless_approval(port.inspector().clone());
        let new_id = next_question(&mut records).await;
        assert_ne!(new_id, id);
        until(&sent, "Send me a task").await;
        assert!(
            port.inspector().answer(&new_id, false, None),
            "the old Telegram reference already decided a different request"
        );
        assert!(second.await.unwrap());
        stop.cancel();
        serving.await.unwrap();
    }

    /// A paired receiver starting after a question was posted still offers that actual question.
    #[tokio::test]
    async fn a_telegram_receiver_coming_online_shows_a_question_the_hub_already_holds() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let port = primary.thread().port();
        let mut records = port.records();
        let first = crate::daemon::tests::harmless_approval(port.inspector().clone());
        let id = next_question(&mut records).await;
        assert!(port.approval_waiting(&id));
        let sent: Sent = Arc::default();
        // A newly paired chat also receives this exact question before submitting a named answer.
        let updates = vec![
            ("Approval #id-", update(1, 77, "/pair 123456")),
            ("Paired.", update(2, 77, &format!("/approve #id-{id}"))),
        ];
        let base = mock_bot_api(updates, sent.clone()).await;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(serve(port.clone(), setup_for(home.path(), &base, "123456"), stop.clone()));
        until(&sent, &format!("Approved #id-{id}.")).await;
        assert!(!first.await.unwrap());
        let recipients: Vec<_> = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, text)| text.starts_with(&format!("Approval #id-{id} needed.")))
            .map(|(chat, _)| *chat)
            .collect();
        assert_eq!(recipients, [42, 77]);
        stop.cancel();
        serving.await.unwrap();
    }

    /// A paired chat's bare confirmation cannot act on a question its provider refused.
    #[tokio::test]
    async fn an_undelivered_telegram_question_is_not_selected_by_a_bare_approval() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let port = primary.thread().port();
        let mut records = port.records();
        let check = crate::daemon::tests::harmless_approval(port.inspector().clone());
        let id = next_question(&mut records).await;
        let sent: Sent = Arc::default();
        // The first send during startup is the replayed question. Reject only that send.
        let limits = Arc::new(Mutex::new(vec![("sendMessage", 1)]));
        let base = mock_bot_api_with(vec![("", update(1, 42, "/approve"))], sent.clone(), Arc::default(), limits).await;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(serve(port.clone(), setup_for(home.path(), &base, "123456"), stop.clone()));
        until(&sent, "Nothing is waiting").await;
        assert!(port.inspector().answer(&id, false, None), "an unseen question must remain answerable elsewhere");
        assert!(check.await.unwrap());
        stop.cancel();
        serving.await.unwrap();
    }

    /// The Bot API must hear the effective verdict when the board acts before Telegram's command.
    #[tokio::test]
    async fn telegram_reports_the_boards_denial_when_its_approval_loses_the_race() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let live = primary.thread().port();
        let (paused, _sender, mut held) = crate::daemon::tests::paused_input(live.clone());
        let sent: Sent = Arc::default();
        let base = mock_bot_api(vec![("Approval #id-", update(1, 42, "/approve"))], sent.clone()).await;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(serve(paused, setup_for(home.path(), &base, "123456"), stop.clone()));
        let wait = Duration::from_secs(4);
        tokio::time::timeout(wait, async {
            while !live.hello().channels.iter().any(|name| name == NAME) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let check = crate::daemon::tests::harmless_approval(live.inspector().clone());
        let input = tokio::time::timeout(wait, held.recv()).await.unwrap().unwrap();
        let Command::ApprovalResponse { id, approved: true, .. } = &input.request.command else {
            panic!("expected Telegram's approval")
        };
        // The board's decision reaches the same Inspector while Telegram's answer is still queued.
        assert!(live.inspector().answer(id, false, Some("Declined on board".into())));
        assert!(tokio::time::timeout(wait, check).await.unwrap().unwrap());
        let denied = format!("Denied #id-{id}.");
        let approved = format!("Approved #id-{id}.");
        crate::daemon::tests::resume_input(&live, input);
        until(&sent, &denied).await;
        stop.cancel();
        serving.await.unwrap();
        let messages = sent.lock().unwrap();
        assert_eq!(messages.iter().filter(|(_, text)| text == &denied).count(), 1);
        assert!(!messages.iter().any(|(_, text)| text == &approved));
    }

    /// Cancelling a paired channel must remove it from a live hub's greeting.
    #[tokio::test]
    async fn an_aborted_paired_telegram_channel_leaves_the_running_hub() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = FauxProvider::new(vec![]);
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let port = primary.thread().port();
        let base = mock_bot_api(vec![], Arc::default()).await;
        let serving =
            tokio::spawn(serve(port.clone(), setup_for(home.path(), &base, "123456"), CancellationToken::new()));
        // Let the real handler complete registration before aborting its poll.
        tokio::time::timeout(Duration::from_secs(4), async {
            while !port.hello().channels.iter().any(|name| name == NAME) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        serving.abort();
        assert!(serving.await.unwrap_err().is_cancelled());
        assert!(port.hello().channels.is_empty(), "the live hub still advertises a stopped channel");
    }

    /// A paired chat can recover an update whose first shell stopped before dispatch.
    #[tokio::test]
    async fn an_undispatched_prompt_remains_at_telegram_for_the_next_hub() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("Read the draft.")]);
        let sent: Sent = Arc::default();
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let base = mock_bot_api_with(
            vec![("", update(17, 42, "Check the draft"))],
            sent.clone(),
            calls.clone(),
            Arc::default(),
        )
        .await;
        let hub = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let (port, _sender, mut held) = crate::daemon::tests::paused_input(hub.thread().port());
        let first = tokio::spawn(serve(port, setup_for(home.path(), &base, "123456"), CancellationToken::new()));
        // The shell disappears with an input still in its receiver. No higher offset may be polled.
        let input = tokio::time::timeout(Duration::from_secs(4), held.recv()).await.unwrap().unwrap();
        assert!(matches!(input.request.command, nypi_hub_proto::Command::Prompt(_)));
        drop(input);
        tokio::time::timeout(Duration::from_secs(4), first).await.unwrap().unwrap();
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(name, _)| name == "getUpdates")
                .all(|(_, body)| body["offset"].as_i64().unwrap_or(0) <= 17)
        );
        assert!(faux.requests().is_empty());
        drop(hub);

        // A fresh hub reads the same update from the provider and replies through the real channel.
        let hub = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let stop = CancellationToken::new();
        let second = tokio::spawn(serve(hub.thread().port(), setup_for(home.path(), &base, "123456"), stop.clone()));
        until(&sent, "Read the draft").await;
        stop.cancel();
        second.await.unwrap();
        assert_eq!(faux.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_chat_gets_her_reply_once_as_she_writes_it_and_no_notice() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("telegram.json"), r#"{"allowedChatIds":[42]}"#).unwrap();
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
    fn nypi_status_says_how_to_pair_when_the_hub_runs_the_channel() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        assert_eq!(pairing_help(&paths), None, "no hub, no channel");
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
        let port = primary.thread().port();
        Channel {
            registration: port.joined(NAME, true),
            port,
            api,
            access: Access { allowed_chat_ids: [42].into() },
            access_path,
            pairing: Pairing::open(code_path, code),
            agent_name,
            exchanges: ExchangeTracker::new(),
            asks: Vec::new(),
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
        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent, [(42, "Error: the model went away".to_string())]);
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
        let stop = || Incoming { chat_id: 42, from: "the user".into(), text: "/stop".into(), attachments: Vec::new() };
        assert!(channel.message(stop()).await);
        channel.record(&typed(json!({ "type": "task_started", "task": "x", "lane": "t-1", "trace_id": "a-9" }))).await;
        // The fixture's original hub is gone. A closed port cannot claim to have taken a stop.
        assert!(!channel.message(stop()).await);
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        channel.port = primary.thread().port();
        assert!(channel.message(stop()).await);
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
        let line = serde_json::to_value(crate::link::message_with("tg-1", "", std::slice::from_ref(&attachment), None))
            .unwrap();
        assert_eq!((line["type"].as_str(), line["message"].as_str()), (Some("prompt"), Some("")));
        assert_eq!(line["attachments"][0]["path"], "attachments/photo-big.jpg");
        let words = serde_json::to_value(crate::link::message_with("tg-2", "hi", &[], None)).unwrap();
        assert!(words.get("attachments").is_none());
    }
}
