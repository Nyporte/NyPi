//! Interfaces (decisions D64, D66, and D67 part 2): what a terminal is. Each holds a link to the
//! hub's conversation and speaks the RPC protocol over it; none holds a runtime or drives a run.
//! The link goes to the hub's socket, whichever process holds it, or to the hub this machine is a
//! personal node of; where no hub runs, the terminal holds the hub itself while it is open
//! (`daemon::Hosted`, decision D153), so there is one way of talking to Lucia. `send` gives one
//! message and, unless told not to wait, prints the result when the run settles: `nypi -p`, and
//! `nypi send`. `attach` is a conversation: plain `nypi`, and `nypi attach`. Lines typed go to
//! Lucia (chat answers them, whatever works: decision D152) and everything she does is shown;
//! leaving leaves her running, unless this terminal held the hub, which then ends. The
//! full-screen UI (tui/) is the third interface on the same link. Both conversations read the
//! hub's typed records through one `Conversation` (decision D128).

use std::io::BufRead;

use nypi_agent::AgentEvent;
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel};
use nypi_core::runtime::RuntimeEvent;
use nypi_hub::link::MAX_RECORD;
use nypi_hub::records::{Disposition, FromHub, Hello, HubRecord, Response, RunEvent, Settled, Tone, Wording, said_of};
use nypi_hub_proto::{Command, ExchangeTracker, Hidden, Request};
use nypi_node::lines::read_line;
use tokio::sync::mpsc;

pub use nypi_hub::link::{Left, Link, ask_review, hub_session, message, new_id, to_daemon};
pub use nypi_hub::records::settled_note;

use crate::conversation::{Answering, Conversation, Typed};
use crate::render::Renderer;

/// Lines from stdin on a dedicated thread, so input is read even while a run is in progress.
pub fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut buffer = String::new();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            // A trailing backslash continues the message on the next line.
            if let Some(stripped) = line.strip_suffix('\\') {
                buffer.push_str(stripped);
                buffer.push('\n');
                continue;
            }
            buffer.push_str(&line);
            if tx.send(std::mem::take(&mut buffer)).is_err() {
                break;
            }
        }
    });
    rx
}

/// Where the hub took this interface to be, in a few words: the folder's name, and the device
/// when it is another.
pub fn focus_label(hello: &Hello) -> Option<String> {
    let focus = hello.focus.as_ref()?;
    let cwd = &focus.cwd;
    let folder = cwd.file_name().map_or_else(|| cwd.display().to_string(), |name| name.to_string_lossy().into_owned());
    Some(match &focus.device {
        Some(device) => format!("{folder} on {device}"),
        None => folder,
    })
}

fn greeting(hello: &Hello) -> String {
    let models = hello.models();
    let cwd = hello.cwd.as_deref().unwrap_or("?");
    let place = match &hello.device {
        Some(device) => format!("{cwd} on {device}"),
        None => cwd.to_string(),
    };
    // One conversation, whichever folder it is reached from: what is asked here is done here.
    let state = if hello.busy { "working on a task" } else { "idle" };
    format!("{} · {models} · you are at {place} · {state}", hello.agent())
}

/// A run's event as the terminal's renderer draws it; None for records that are the protocol's own.
pub(crate) fn runtime_event(record: &HubRecord) -> Option<RuntimeEvent> {
    Some(match &record.body {
        FromHub::Event(RunEvent::Agent(event)) => RuntimeEvent::Agent { event: event.clone() },
        FromHub::Event(RunEvent::Retry(notice)) => RuntimeEvent::Retry { notice: notice.clone() },
        FromHub::Alert(alert) => RuntimeEvent::Alert { alert: core_alert(alert) },
        FromHub::CompactionStart { reason } => RuntimeEvent::CompactionStart { reason: reason.clone() },
        FromHub::CompactionEnd { tokens_before, error } => {
            RuntimeEvent::CompactionEnd { tokens_before: *tokens_before, error: error.clone() }
        }
        _ => return None,
    })
}

/// An alert of the wire as the core's.
pub(crate) fn core_alert(alert: &nypi_hub::records::AlertRecord) -> Alert {
    use nypi_hub::records::AlertLevel as Wire;
    let level = match alert.level {
        Wire::Notice => AlertLevel::Notice,
        Wire::Error => AlertLevel::Error,
        Wire::Warning | Wire::Other => AlertLevel::Warning,
    };
    Alert { level, message: alert.message.clone(), at: alert.at.clone() }
}

/// Give the thread one message: exit 0 when it was taken (and, when waiting, the run did not fail).
pub async fn send(mut link: Link, text: &str, wait: bool) -> anyhow::Result<i32> {
    if text.trim().is_empty() {
        anyhow::bail!("a message is needed");
    }
    if !link.hello.has_key {
        eprintln!("warning: no API key found for {}", link.hello.model());
    }
    let code = send_over(&mut link, text, wait).await?;
    // A hub of this process ends here; what its last reflection learned is said before it goes.
    if let Left::Ended { reflections, .. } = link.leave().await {
        for summary in reflections {
            eprintln!("{summary}");
        }
    }
    Ok(code)
}

async fn send_over(link: &mut Link, text: &str, wait: bool) -> anyhow::Result<i32> {
    // A hub this process holds ends when it leaves: it waits for the result whatever it was told.
    let hosts = link.hosts();
    let mut answer = Answer::new(&link.hello);
    let id = new_id();
    answer.exchange.sent(id.clone(), ());
    link.send(&message(&id, text)).await?;
    while let Some(record) = link.next().await? {
        for said in answer.take(&record, wait || hosts) {
            match said {
                Said::Result(text) => println!("{text}"),
                Said::Note(text) => eprintln!("{text}"),
            }
        }
        if matches!(record.body, FromHub::ApprovalRequest(_)) {
            eprintln!("[nobody can answer from here; answer it with nypi attach, on the board, or on Telegram]");
        }
        if let Some(code) = answer.code {
            return Ok(code);
        }
    }
    eprintln!("The hub closed the connection before the run ended. Check: nypi status");
    Ok(1)
}

/// What `nypi send` says of a record: the result on stdout, what happens on the way on stderr.
#[derive(Debug, PartialEq)]
enum Said {
    Result(String),
    Note(String),
}

/// One message of `nypi send`, followed until it is over (decision D136): what other messages,
/// schedules, and tasks do meanwhile is neither printed nor taken for its end.
struct Answer {
    exchange: ExchangeTracker<()>,
    /// The exit code, once it is over.
    code: Option<i32>,
    /// What it comes to so far: whether the last result of its own failed.
    failed: bool,
}

impl Answer {
    fn new(hello: &Hello) -> Answer {
        let mut exchange = ExchangeTracker::new();
        exchange.greeted(hello);
        Answer { exchange, code: None, failed: false }
    }

    /// Take one record of the thread. Without `wait`, it is over once the hub took the message.
    fn take(&mut self, record: &HubRecord, wait: bool) -> Vec<Said> {
        let observed = self.exchange.observe(record);
        let over = !observed.ended.is_empty();
        let mut said = Vec::new();
        match &record.body {
            // Not of any one exchange: shown to whoever is there once the message was taken.
            FromHub::ApprovalRequest(_) | FromHub::Alert(_) if self.exchange.following() => {
                said.extend(said_of(record).map(noted));
            }
            FromHub::DaemonLagged { .. } if !self.exchange.following() => {
                said.extend(said_of(record).map(noted));
                said.push(Said::Note("The result may be among them. Check: nypi tasks".into()));
                self.code = Some(1);
                return said;
            }
            _ if observed.of.is_empty() => return said,
            FromHub::Response(response) => {
                self.taken(record, response, wait, &mut said);
                return said;
            }
            FromHub::ChatSettled(settled) => {
                // Nothing said: stopped, or told already (decision D133).
                let text = settled.reply.trim().to_string();
                if !text.is_empty() {
                    // A reply before work that follows is said on the way; what chat tells of the
                    // work is the result.
                    let result = over || settled.stimulus;
                    said.push(if result { Said::Result(text) } else { Said::Note(text) });
                }
            }
            FromHub::ChatFailed(_) => {
                said.extend(said_of(record).map(noted));
                self.failed = true;
            }
            FromHub::TaskReviewed(reviewed) if !reviewed.accepted => said.extend(said_of(record).map(noted)),
            // The Principal reviews this settlement first: its words, or the report it lets
            // stand, are the result.
            FromHub::AgentSettled(settled) if settled.under_review() => {}
            FromHub::AgentSettled(settled) | FromHub::TaskReport(settled) => {
                said.extend(settled_lines(settled));
                self.failed = settled.failed();
            }
            // Chat's own steps only answer, or hand work on; the worker's are the work. A task's
            // start and a review that let a report stand lead to the result, which is said itself.
            _ if record.is_chat() => {}
            FromHub::TaskStarted { .. } | FromHub::TaskReviewed(_) => {}
            _ => said.extend(said_of(record).map(noted)),
        }
        if over {
            self.code = Some(i32::from(self.failed));
        }
        said
    }

    fn taken(&mut self, record: &HubRecord, response: &Response, wait: bool, said: &mut Vec<Said>) {
        if !response.success {
            said.extend(said_of(record).map(noted));
            self.code = Some(1);
            return;
        }
        // A slash command: answered at once, no run.
        if response.disposition() == Some(Disposition::Handled) {
            said.push(Said::Result(response.output().unwrap_or_default().to_string()));
            self.code = Some(0);
            return;
        }
        // Nothing of it is to come here (it was put on the schedule), or nobody waits for it.
        if !wait || !self.exchange.following() {
            said.push(Said::Note("[taken; the result will reach you as a notice, or watch with: nypi attach]".into()));
            self.code = Some(0);
        }
    }
}

/// A run's result as `nypi send` prints it.
fn settled_lines(settled: &Settled) -> Vec<Said> {
    let answer = settled.answer().map(|answer| Said::Result(answer.trim_end().to_string()));
    let sources = settled.sources.as_ref().map(|sources| Said::Result(format!("\n{sources}")));
    let note = settled_note(settled).map(noted);
    answer.into_iter().chain(sources).chain(note).collect()
}

/// A record's words as `nypi send` prints them on the way: a step marked, the rest in brackets.
fn noted(wording: Wording) -> Said {
    Said::Note(match wording.tone {
        Tone::Step => format!("· {}", wording.text),
        _ => format!("[{}]", wording.text),
    })
}

/// The colour the line-based terminal gives words of each weight.
fn colour(tone: Tone) -> &'static str {
    match tone {
        Tone::Step | Tone::Aside => "2",
        Tone::Asks => "1;33",
        Tone::Warns => "33",
        Tone::Fails => "31",
    }
}

/// Words in the line-based terminal's frame: in brackets, coloured by their weight.
fn bracketed(renderer: &mut Renderer, wording: &Wording) {
    renderer.note(colour(wording.tone), &format!("[{}]", wording.text));
}

/// What `record` says, in the line-based terminal's frame, when it says anything.
fn say(renderer: &mut Renderer, record: &HubRecord) {
    if let Some(wording) = said_of(record) {
        bracketed(renderer, &wording);
    }
}

/// Draw a record of the chat module: her reply as it is written. Chat's own tool calls only
/// hand work to the worker, which "[task started]" already shows.
fn draw_chat(renderer: &mut Renderer, record: &HubRecord) {
    match runtime_event(record) {
        Some(RuntimeEvent::Agent {
            event:
                AgentEvent::ToolExecutionStart { .. }
                | AgentEvent::ToolExecutionUpdate { .. }
                | AgentEvent::ToolExecutionEnd { .. }
                | AgentEvent::AgentEnd { .. },
        }) => {}
        Some(RuntimeEvent::Retry { notice }) => {
            if let Some(note) = crate::render::retry_note(&notice) {
                renderer.note("33", &format!("[chat: {note}]"));
            }
        }
        Some(event) => renderer.handle(&event),
        None => {}
    }
}

/// Draw a record of the conversation's own worker: its activity as compact lines. What it writes
/// stays back until its report, which is shown whole when the task settles.
fn draw_worker(renderer: &mut Renderer, record: &HubRecord) {
    match runtime_event(record) {
        Some(RuntimeEvent::Agent { .. }) => match said_of(record) {
            Some(Wording { tone: Tone::Step, text }) => renderer.note("2", &format!("  · task: {text}")),
            Some(Wording { tone, text }) => renderer.note(colour(tone), &format!("  ✗ task: {text}")),
            None => {}
        },
        None => {}
        Some(other) => renderer.handle(&other),
    }
}

/// What a terminal says when it opens a thread: who is there, how to use it, and what the user
/// was not told while no interface was open (decision D57).
fn open_lines(link: &Link) -> Vec<(&'static str, String)> {
    let hello = &link.hello;
    let mut lines = Vec::new();
    let help = match link.hosts() {
        true => {
            "Type to talk: she answers whatever works, and Ctrl-C stops what runs. /approve and /deny answer an \
             approval, /help lists the rest."
        }
        false => {
            "Type to talk: she answers whatever works, and Ctrl-C stops what runs. /approve and /deny answer an \
             approval, /detach leaves her running, /help lists the rest."
        }
    };
    lines.push(("2", help.to_string()));
    if !hello.has_key {
        lines.push(("33", format!("No API key found for {}.", hello.model())));
    }
    if let Some(channels) = hello.notifies.as_ref().filter(|channels| !channels.is_empty()) {
        let text = format!("Long runs, stalls, and pending approvals are also sent to: {}.", channels.join(", "));
        lines.push(("2", text));
    }
    if link.hosts() {
        let hint = "No hub was running, so this terminal holds it: schedules fire and tasks are watched only while \
                    it is open. To keep them going after you close it: nypi hub up";
        lines.push(("2", hint.to_string()));
    }
    lines
}

/// A conversation over `link` until the user leaves; `first` is sent at once.
pub async fn attach(mut link: Link, first: Option<String>, show_thinking: bool) -> anyhow::Result<i32> {
    let mut renderer = Renderer::new(show_thinking);
    println!("{} {}", renderer.paint("1;35", "NyPi"), greeting(&link.hello));
    for (color, line) in open_lines(&link) {
        println!("{}", renderer.paint(color, &line));
    }
    // Outstanding notices come from the hub this terminal is actually attached to.
    link.send(&Request::new(None, Command::ReadMissedNotices)).await?;
    // Chat's replies are drawn as she writes them, a task as compact lines and its report.
    let hosts = link.hosts();
    let mut conversation = Conversation::new(&link.hello);
    let mut input = spawn_stdin_reader();
    let prompt = |renderer: &Renderer| {
        print!("{} ", renderer.paint("1;32", "›"));
        let _ = std::io::Write::flush(&mut std::io::stdout());
    };
    if let Some(text) = first.filter(|text| !text.trim().is_empty()) {
        let command = message(&new_id(), &text);
        conversation.sending(&command);
        link.send(&command).await?;
    } else if conversation.ready() {
        prompt(&renderer);
    }
    let code = loop {
        tokio::select! {
            record = link.next() => {
                let Some(record) = record? else {
                    let gone = match hosts {
                        true => "The hub this terminal held stopped unexpectedly.",
                        false => "The hub closed the connection. Check: nypi status",
                    };
                    renderer.note("31", gone);
                    break 1;
                };
                if let FromHub::MissedNotice(notice) = &record.body {
                    use std::io::Write as _;
                    let mut output = std::io::stdout();
                    writeln!(output, "{}", renderer.paint("33", &format!("[{}]", crate::notify::missed_line(notice))))?;
                    output.flush()?;
                    link.send(&Request::new(None, Command::NoticeDisplayed { notice: notice.id.clone() })).await?;
                    if conversation.ready() {
                        prompt(&renderer);
                    }
                    continue;
                }
                let observed = conversation.observe(&record);
                if draw(&mut renderer, &record, &observed) && conversation.ready() {
                    prompt(&renderer);
                }
            }
            line = input.recv() => {
                let Some(line) = line else { break 0 };
                let line = line.trim();
                if line.is_empty() {
                    if conversation.ready() {
                        prompt(&renderer);
                    }
                    continue;
                }
                // A message goes to chat, whatever works; a command waits for the task to end by itself.
                match conversation.typed(line, Answering::Bare) {
                    Typed::Leave => break 0,
                    Typed::Local(text) => renderer.note("2", &text),
                    Typed::Command(command) => {
                        conversation.sending(&command);
                        link.send(&command).await?;
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                // Ctrl-C stops what runs, a task of the pool's too, and leaves when nothing does. The
                // questions waiting go by their own close, which the hub sends as the run stops.
                if conversation.idle() {
                    break 0;
                }
                renderer.note("33", "[stopping what runs; Ctrl-C again when idle leaves]");
                link.send(&Request::new(Some(new_id()), Command::Abort)).await?;
            }
        }
    };
    for line in link.leave().await.lines() {
        renderer.note("2", &line);
    }
    Ok(code)
}

/// Draw one record in the line-based terminal. True when it ends something, so the prompt is
/// shown again once nothing more is coming. What a record says is worded once, by the hub
/// (`said_of`); this adds the brackets and the colour.
fn draw(renderer: &mut Renderer, record: &HubRecord, observed: &crate::conversation::Observed) -> bool {
    // A task of the pool: its start and its end are said; what several do on the way would only
    // interleave. True at its end, as below.
    if record.lane.is_some() {
        match &record.body {
            FromHub::TaskStarted { .. } => say(renderer, record),
            FromHub::AgentSettled(settled) => {
                if let Some(wording) = said_of(record) {
                    renderer.note("1;36", &format!("── {} ──", wording.text));
                }
                if let Some(answer) = settled.answer().filter(|_| !settled.under_review()) {
                    println!("{}", answer.trim_end());
                }
                return true;
            }
            _ => {}
        }
        return false;
    }
    if let Some(text) = &observed.said {
        // Somebody else's words (another terminal, a chat) are shown; one's own are not echoed.
        renderer.note("2", &format!("‹ {text}"));
    }
    for wording in observed.notes() {
        bracketed(renderer, &wording);
    }
    match &record.body {
        FromHub::TaskReport(settled) => {
            // Accepted without words of chat's own: the worker's report, whole (D19).
            if let Some(answer) = settled.answer() {
                println!("{}", answer.trim_end());
            }
            if let Some(sources) = &settled.sources {
                renderer.note("2", sources);
            }
            true
        }
        FromHub::ChatSettled(_) => {
            renderer.end_block();
            true
        }
        // A reply that had begun was set aside: to answer the user first (D101, D114), because
        // they stopped it, or because it failed half way and is told anew (D133).
        FromHub::ChatCancelled => {
            renderer.end_block();
            say(renderer, record);
            false
        }
        FromHub::ApprovalRequest(_) => {
            say(renderer, record);
            renderer.note("1;33", "  y approves, n denies (or /deny why not)");
            false
        }
        // The questions still waiting stay: a task beside this run may have asked them, and
        // each goes by its own `approval_resolved`.
        FromHub::AgentSettled(settled) => {
            renderer.end_block();
            let elapsed = observed.took.unwrap_or_default();
            let reviewing = settled.under_review();
            let review = if reviewing { " · under review" } else { "" };
            renderer.note("1;36", &format!("── task {} · {} s{review} ──", settled.kind(), elapsed.as_secs()));
            // The worker's report, whole and as she wrote it (decision D19), unless the Principal
            // reads it first (D78): then its words, or the report it lets stand, follow.
            if let Some(answer) = settled.answer().filter(|_| !reviewing) {
                println!("{}", answer.trim_end());
            }
            if let Some(sources) = settled.sources.as_ref().filter(|_| !reviewing) {
                renderer.note("2", sources);
            }
            if let Some(note) = settled_note(settled) {
                bracketed(renderer, &note);
            }
            true
        }
        FromHub::Response(response) if response.success && response.disposition() == Some(Disposition::Handled) => {
            renderer.note("2", response.output().unwrap_or_default());
            true
        }
        FromHub::Response(response) => {
            say(renderer, record);
            !response.success
        }
        FromHub::TaskReviewed(_) | FromHub::ChatFailed(_) => {
            say(renderer, record);
            true
        }
        // A machine or a browser asks to join (decision D93): answered here as anywhere.
        FromHub::TaskStarted { .. }
        | FromHub::JoinRequest(_)
        | FromHub::DaemonLagged { .. }
        | FromHub::Reflection { .. }
        | FromHub::SourcedPrompt(_)
        | FromHub::ApprovalResolved { .. }
        | FromHub::JoinResolved { .. } => {
            say(renderer, record);
            false
        }
        _ => {
            match record.module {
                Some(nypi_hub::records::Module::Chat) => draw_chat(renderer, record),
                Some(_) => draw_worker(renderer, record),
                None => {
                    if let Some(event) = runtime_event(record) {
                        renderer.handle(&event);
                    }
                }
            }
            false
        }
    }
}

/// This machine's hub socket, when a hub holds it (decision D153).
pub async fn hub_socket(paths: &Paths) -> Option<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(paths.hub_socket()).await.ok()
}

/// Run a command through a personal machine's talk link, delivering its text to `output`.
pub async fn admin(
    paths: &Paths,
    reach: &nypi_mesh::reach::Reach,
    argv: Vec<String>,
    input: Option<String>,
    output: &mut impl std::io::Write,
) -> anyhow::Result<i32> {
    let settings = nypi_hub::mesh::read(paths);
    let linked = nypi_mesh::reach::connect(paths, &settings, nypi_mesh::pairing::Purpose::Talk, reach).await?;
    carry(linked.read, linked.write, Command::Admin { argv, input: input.map(Hidden), cwd: None }, output).await
}

/// Run a command on this machine's hub socket, in the folder where it was typed.
pub async fn admin_over(
    socket: tokio::net::UnixStream,
    argv: Vec<String>,
    input: Option<String>,
    cwd: Option<&std::path::Path>,
    output: &mut impl std::io::Write,
) -> anyhow::Result<i32> {
    let (read, write) = socket.into_split();
    let command = Command::Admin { argv, input: input.map(Hidden), cwd: cwd.map(std::path::Path::to_path_buf) };
    carry(tokio::io::BufReader::new(read), write, command, output).await
}

/// Keep the authenticated link open until any requested display receipt has been committed by the hub.
async fn carry(
    mut read: impl tokio::io::AsyncBufRead + Unpin,
    mut write: impl tokio::io::AsyncWrite + Unpin,
    command: Command,
    output: &mut impl std::io::Write,
) -> anyhow::Result<i32> {
    async fn send(write: &mut (impl tokio::io::AsyncWrite + Unpin), command: Command) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt;
        let line = serde_json::to_string(&Request::new(None, command))?;
        write.write_all(format!("{line}\n").as_bytes()).await?;
        write.flush().await?;
        Ok(())
    }
    send(&mut write, command).await?;
    let (text, code, confirm) = admin_result(&mut read).await?;
    output.write_all(text.as_bytes())?;
    output.flush()?;
    if confirm {
        send(&mut write, Command::NoticesDisplayed).await?;
        let (diagnostic, receipt_code, _) = admin_result(&mut read).await?;
        if receipt_code != 0 {
            anyhow::bail!("{}", diagnostic.trim_end());
        }
    }
    Ok(code)
}

/// The next typed result on this command's connection.
async fn admin_result(read: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> anyhow::Result<(String, i32, bool)> {
    while let Some(line) = read_line(read, MAX_RECORD).await? {
        match serde_json::from_str::<HubRecord>(&line)?.body {
            FromHub::AdminResult { output, code, confirm_display } => return Ok((output, code, confirm_display)),
            FromHub::HubRefused { reason } => anyhow::bail!("{reason}"),
            _ => {}
        }
    }
    anyhow::bail!("the hub closed the link without an answer")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse};
    use serde_json::json;

    #[test]
    fn the_greeting_says_where_and_what() {
        let hello: Hello = serde_json::from_value(
            json!({ "agent": "Lucia", "model": "faux/faux-1", "cwd": "/Users/x", "busy": true }),
        )
        .unwrap();
        assert_eq!(greeting(&hello), "Lucia · faux/faux-1 · you are at /Users/x · working on a task");
        // Chat's model is named beside the worker's only when it is another (decision D152).
        let same = Hello { chat: hello.model.clone(), ..hello.clone() };
        assert_eq!(greeting(&same), greeting(&hello));
        let fast = Hello { chat: Some("faux/fast".into()), busy: false, ..hello.clone() };
        assert_eq!(greeting(&fast), "Lucia · chat faux/fast, worker faux/faux-1 · you are at /Users/x · idle");
        let delta: HubRecord = serde_json::from_value(
            json!({ "type": "message_update", "event": { "type": "text_delta", "index": 0, "delta": "Hel" } }),
        )
        .unwrap();
        assert!(matches!(
            runtime_event(&delta),
            Some(RuntimeEvent::Agent { event: AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } })
                if delta == "Hel"
        ));
        let alert: HubRecord =
            serde_json::from_value(json!({ "type": "alert", "level": "warning", "message": "blocked rm" })).unwrap();
        assert!(matches!(runtime_event(&alert), Some(RuntimeEvent::Alert { alert }) if alert.message == "blocked rm"));
        let own: HubRecord = serde_json::from_value(json!({ "type": "daemon_lagged", "missed": 2 })).unwrap();
        assert!(runtime_event(&own).is_none(), "the protocol's own");
    }

    /// `nypi send` as it follows the message `c-1`, whose work carries the trace `a`.
    struct Sent(Answer);

    impl Sent {
        fn taken(hello: &Hello) -> Sent {
            let mut sent = Sent(Answer::new(hello));
            sent.0.exchange.sent("c-1", ());
            let taken = sent.take(json!({ "type": "response", "id": "c-1", "command": "prompt", "success": true,
                                          "data": { "disposition": "started" }, "trace_id": "a" }));
            assert!(taken.is_empty() && sent.0.code.is_none());
            sent
        }

        fn take(&mut self, line: serde_json::Value) -> Vec<Said> {
            self.0.take(&serde_json::from_value(line).unwrap(), true)
        }
    }

    /// With `chat.review: "off"`, the task this message led to is its result; those of a schedule
    /// or of another message, whenever they began, are not (decisions D132, D136).
    #[test]
    fn only_its_own_task_is_the_result() {
        let mut sent = Sent::taken(&Hello::default());
        let on_it = sent.take(json!({ "type": "chat_settled", "reply": "On it.", "working": true, "trace_id": "a" }));
        assert_eq!(on_it, [Said::Note("On it.".into())], "what is said on the way is no result");
        for (lane, trace) in [("t-0", "nightly"), ("t-1", "a")] {
            let started = json!({ "type": "task_started", "task": "x", "lane": lane, "trace_id": trace });
            assert!(sent.take(started).is_empty());
        }
        sent.take(json!({ "type": "activation_finished", "activationId": "x", "trace_id": "a" }));
        let other = sent.take(json!({ "type": "agent_settled", "lane": "t-0", "task": "t-0", "answer": "old",
                                      "trace_id": "nightly" }));
        assert!(other.is_empty() && sent.0.code.is_none(), "{other:?}");
        let own = sent.take(json!({ "type": "agent_settled", "lane": "t-1", "task": "t-1", "answer": "42 files",
                                    "trace_id": "a" }));
        assert_eq!((own, sent.0.code), (vec![Said::Result("42 files".into())], Some(0)));
    }

    /// A reviewed task ends `nypi send` with what chat tells of it, not with another's report.
    #[test]
    fn a_reviewed_task_ends_with_what_is_told_of_it() {
        let mut sent = Sent::taken(&Hello::default());
        sent.take(json!({ "type": "chat_settled", "reply": "On it.", "working": true, "trace_id": "a" }));
        sent.take(json!({ "type": "task_started", "task": "x", "lane": "t-1", "trace_id": "a" }));
        sent.take(json!({ "type": "activation_finished", "activationId": "x", "trace_id": "a" }));
        sent.take(json!({ "type": "agent_settled", "lane": "t-1", "task": "t-1", "key": "t-1", "review": "pending",
                          "answer": "draft", "trace_id": "a" }));
        let told = json!({ "type": "chat_settled", "reply": "Nightly is done.", "working": false, "stimulus": true,
                           "trace_id": "nightly" });
        assert!(sent.take(told).is_empty(), "another's");
        let verdict = json!({ "type": "task_reviewed", "key": "t-1", "task": "t-1", "accepted": true, "said": true,
                              "words": true, "trace_id": "a" });
        sent.take(verdict);
        assert_eq!(sent.0.code, None);
        let told = sent.take(json!({ "type": "chat_settled", "reply": "There are 42.", "working": false,
                                     "stimulus": true, "trace_id": "a" }));
        assert_eq!((told, sent.0.code), (vec![Said::Result("There are 42.".into())], Some(0)));
    }

    /// A chat reply that hands nothing on is the result at once, whatever else the pool does; a
    /// failure is one; and records that were missed end the wait rather than hang it.
    #[test]
    fn a_reply_a_failure_and_a_gap_each_end_it() {
        let lanes = vec![nypi_hub::records::LaneSummary { id: "t-0".into(), ..Default::default() }];
        let hello = Hello { busy: true, lanes, ..Default::default() };
        let mut sent = Sent::taken(&hello);
        let reply = sent.take(json!({ "type": "chat_settled", "reply": "Hi.", "working": false, "trace_id": "a" }));
        assert_eq!((reply, sent.0.code), (vec![Said::Result("Hi.".into())], Some(0)));

        let mut sent = Sent::taken(&hello);
        sent.take(json!({ "type": "chat_failed", "error": "no key", "working": false, "trace_id": "a" }));
        assert_eq!(sent.0.code, Some(1));

        let mut sent = Sent::taken(&hello);
        sent.take(json!({ "type": "daemon_lagged", "missed": 900 }));
        assert_eq!(sent.0.code, Some(1));
    }

    /// One scripted model for the three planes of a hub of this process, each answered in turn
    /// from a script of its own. All three run on the runtime's one model (decision D152), so who
    /// asks is told by what it is given: the Principal alone holds `stimulate_chat`, a worker has
    /// the shell, and the rest is chat.
    fn planes(chat: &[&str], instruction: &str, worker: Vec<FauxResponse>) -> FauxProvider {
        use std::collections::VecDeque;
        let chat: VecDeque<_> = chat.iter().map(|text| FauxResponse::text(text)).collect();
        let start = FauxResponse::tool_call("p0", "start_task", json!({ "instruction": instruction }));
        let principal = VecDeque::from([start, FauxResponse::text("Started.")]);
        let scripts = std::sync::Mutex::new([chat, principal, VecDeque::from(worker)]);
        FauxProvider::answering(move |request| scripts.lock().unwrap()[plane(request)].pop_front())
    }

    /// Which of `planes`' scripts a request is answered from: chat's, the Principal's, a worker's.
    fn plane(request: &nypi_ai::Context) -> usize {
        let has = |name: &str| request.tools.iter().any(|tool| tool.name == name);
        if has("stimulate_chat") {
            1
        } else if has("bash") {
            2
        } else {
            0
        }
    }

    /// A runtime on a scripted model, for a hub of this process.
    fn faux_runtime(
        home: &std::path::Path,
        work: &std::path::Path,
        faux: &FauxProvider,
    ) -> nypi_core::runtime::Runtime {
        // Both scripted planes run on the in-process faux provider.
        for plane in ["tasks", "principal"] {
            nypi_core::config::Settings::save_global(
                &Paths { home: home.into() },
                &[plane, "runnerOrder"],
                serde_json::json!(["native"]),
            )
            .unwrap();
        }
        nypi_core::runtime::Runtime::new(nypi_core::runtime::RuntimeOptions {
            cwd: work.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(nypi_ai::providers::faux::faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: nypi_core::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap()
    }

    async fn next_of(link: &mut Link, kind: &str) -> serde_json::Value {
        let wait = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let record = link.next().await.unwrap().expect("the thread closed");
                let record = serde_json::to_value(&record).unwrap();
                if record["type"] == kind {
                    return record;
                }
            }
        });
        wait.await.unwrap_or_else(|_| panic!("no {kind} record"))
    }

    /// Decision D153: with no hub running, the terminal holds the home's hub while it is open, on
    /// the hub's socket, and talks to it as to the daemon; leaving ends it, and takes away what
    /// says a hub is here.
    #[tokio::test]
    async fn without_a_hub_the_terminal_holds_it_and_talks_to_it_like_any_interface() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let worker = vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed.\n\nDone: pushed."),
        ];
        let faux = planes(&["On it.\n[[PRINCIPAL]]"], "Push it.", worker);
        let runtime = faux_runtime(home.path(), work.path(), &faux);
        let mut link = Link::hosted(runtime, true, crate::admin::for_hub()).await.unwrap();
        assert!(link.hosts());
        // The three planes on the one model a home names (decision D152): it is named once.
        assert_eq!(link.hello.chat.as_deref(), Some("faux/faux-1"));
        assert!(greeting(&link.hello).starts_with("Lucia · faux/faux-1 · you are at "), "{}", greeting(&link.hello));
        // It is the home's one hub: another interface reaches it, and no second one can start.
        let other = Link::hub(&paths, Some(work.path()), false).await.unwrap().expect("the hub's socket answers");
        drop(other);
        let second = faux_runtime(home.path(), work.path(), &faux);
        assert!(Link::hosted(second, true, nypi_hub::protocol::Admin::default()).await.is_err());
        // The hub's commands typed on its machine are carried to it, and work in the folder they
        // were typed in (decision D153).
        let socket = hub_socket(&paths).await.expect("the hub's socket answers");
        let argv = ["schedule", "add", "--every", "60", "--prompt", "look at it"].map(String::from).to_vec();
        let mut bytes = Vec::new();
        let code = admin_over(socket, argv, None, Some(work.path()), &mut bytes).await.unwrap();
        let said = String::from_utf8(bytes).unwrap();
        assert_eq!(code, 0, "{said}");
        let set = nypi_core::schedule::ScheduleStore::new(paths.schedules()).active();
        let folders: Vec<_> = set.iter().map(|schedule| std::fs::canonicalize(&schedule.cwd).unwrap()).collect();
        assert_eq!(folders, [std::fs::canonicalize(work.path()).unwrap()], "{said}");

        // The protocol is the daemon's: chat answers a message and hands the work on, the task's
        // question is put to this interface, and the answer is told to everyone showing it.
        link.send(&message("m1", "push it")).await.unwrap();
        assert_eq!(next_of(&mut link, "response").await["data"]["disposition"], "started");
        assert_eq!(next_of(&mut link, "chat_settled").await["reply"], "On it.");
        let asked = next_of(&mut link, "approval_request").await;
        assert_eq!(asked["summary"], "echo would git push");
        let id = asked["id"].as_str().unwrap().to_string();
        link.send(&Request::new(None, Command::ApprovalResponse { id, approved: true, reason: None })).await.unwrap();
        let resolved = next_of(&mut link, "approval_resolved").await;
        assert_eq!((resolved["id"].clone(), resolved["approved"].clone()), (asked["id"].clone(), json!(true)));
        assert_eq!(next_of(&mut link, "agent_settled").await["status"]["text"], "pushed.");

        // Leaving ends the hub this terminal held.
        let Left::Ended { reflections, session } = link.leave().await else { panic!("the hub was this process's") };
        assert!(reflections.is_empty() && session.is_none(), "nothing to reflect on, and no session file was kept");
        assert!(Link::hub(&paths, None, false).await.unwrap().is_none(), "no hub is left here");
        assert!(!paths.hub_status().exists(), "nor its heartbeat");
    }

    /// Decision D221: `nypi tasks cancel`, typed on the hub's machine while it runs, is carried to
    /// the hub, which records the cancel and stops the task's run in its pool; the run settles
    /// stopped, nothing reviews it, and the ledger keeps the cancel. With the hub gone, a cancel is
    /// the ledger's alone, and a settled task stays as it settled.
    #[tokio::test]
    async fn tasks_cancel_is_carried_to_the_hub_and_stops_the_run() {
        use nypi_ai::providers::faux::FauxStep;
        use nypi_core::ledger::{Ledger, TaskId, TaskState};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let hold = std::sync::Arc::new(tokio::sync::Notify::new());
        let held = FauxResponse { steps: vec![FauxStep::Hold(hold.clone())], ..FauxResponse::text("Done: counted.") };
        let faux = planes(&["On it.\n[[PRINCIPAL]]"], "Count the files.", vec![held]);
        let runtime = faux_runtime(home.path(), work.path(), &faux);
        let mut link = Link::hosted(runtime, true, crate::admin::for_hub()).await.unwrap();
        link.send(&message("m1", "count the files")).await.unwrap();
        let started = next_of(&mut link, "task_started").await;
        let task = started["lane"].as_str().expect("a task of the pool").to_string();
        let ledger = Ledger::new(paths.ledger());
        assert_eq!(ledger.get(&TaskId(task.clone())).unwrap().state, TaskState::Running);

        let cancel = |id: &str| ["tasks", "cancel", id].map(String::from).to_vec();
        let socket = hub_socket(&paths).await.expect("the hub's socket answers");
        let mut bytes = Vec::new();
        let code = admin_over(socket, cancel(&task), None, Some(work.path()), &mut bytes).await.unwrap();
        let said = String::from_utf8(bytes).unwrap();
        assert_eq!(
            (code, said.as_str()),
            (0, format!("Cancelled task {task}. The hub is stopping its run.\n").as_str())
        );
        let settled = next_of(&mut link, "agent_settled").await;
        assert_eq!(settled["status"]["kind"], "blocked", "{settled}");
        assert!(settled.get("review").is_none(), "a cancelled task is not reviewed: {settled}");
        let record = ledger.get(&TaskId(task.clone())).unwrap();
        assert_eq!((record.state, record.note.as_str()), (TaskState::Cancelled, "cancelled by the user"));
        // Let a stale hold go: nothing it finishes writes over the cancel.
        hold.notify_waiters();

        let socket = hub_socket(&paths).await.expect("the hub's socket answers");
        let mut bytes = Vec::new();
        assert_eq!(admin_over(socket, cancel(&task), None, None, &mut bytes).await.unwrap(), 0);
        assert_eq!(String::from_utf8(bytes).unwrap(), format!("Task {task} is already cancelled.\n"));
        let Left::Ended { .. } = link.leave().await else { panic!("the hub was this process's") };
        assert_eq!(ledger.get(&TaskId(task)).unwrap().state, TaskState::Cancelled);
    }
}
