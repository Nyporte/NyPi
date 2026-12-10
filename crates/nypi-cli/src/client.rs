//! Interfaces (decisions D64, D66, and D67 part 2): what a terminal is. Each holds a link to one
//! thread of the hub and speaks the RPC protocol over it; none holds a runtime or drives a run.
//! The link goes to the hub's socket when the hub runs here, to the hub this machine is a
//! personal node of, and otherwise to a hub this process runs for itself (`daemon::Local`), so
//! there is one way of talking to Lucia and it behaves the same in all three. `send` gives one
//! message and, unless told not to wait, prints the result when the run settles: `nypi -p` in a
//! folder, `nypi send` to the home thread. `attach` is a conversation: plain `nypi` in a folder,
//! `nypi attach` to the home thread. Lines typed go to Lucia (they steer her when she is
//! working) and everything she does is shown; leaving a hub's thread leaves her running,
//! leaving one's own ends it. The full-screen UI (tui/) is the third interface on the same link.
//! Both conversations read the hub's typed records through one `Conversation` (decision D128).

use std::io::BufRead;
use std::time::Duration;

use nypi_agent::AgentEvent;
use nypi_core::config::{Paths, Settings};
use nypi_core::inspector::{Alert, AlertLevel, call_summary};
use nypi_core::runtime::RuntimeEvent;
use nypi_hub::link::MAX_RECORD;
use nypi_hub::records::{Disposition, FromHub, Hello, HubRecord, Response, RunEvent, Settled};
use nypi_hub_proto::ExchangeTracker;
use nypi_node::lines::read_line;
use serde_json::json;
use tokio::sync::mpsc;

pub use nypi_hub::link::{Left, Link, ask_review, hub_running, message, new_id, thread_session, to_daemon};
pub use nypi_hub::records::{settled_note, show};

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
/// when it is another. None for a session of the terminal's own, which has one place.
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
    let models = match &hello.chat {
        Some(chat) => format!("chat {chat}, worker {}", hello.model()),
        None => hello.model().to_string(),
    };
    if hello.local {
        // A session of this terminal's own: nothing was under way before it.
        let thinking = hello.thinking.as_deref().unwrap_or("off");
        return format!("{} · {models} · thinking {thinking}", hello.agent());
    }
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
    let local = link.is_local();
    let mut answer = Answer::new(&link.hello);
    let id = new_id();
    answer.exchange.sent(id.clone(), ());
    link.send(message(&id, text)).await?;
    while let Some(record) = link.next().await? {
        for said in answer.take(&record, wait || local) {
            match said {
                Said::Result(text) => println!("{text}"),
                Said::Note(text) => eprintln!("{text}"),
            }
        }
        if matches!(record.body, FromHub::ApprovalRequest(_)) && !local {
            eprintln!("[nobody can answer from here; answer it in a terminal attached to this folder, or on Telegram]");
        }
        if let Some(code) = answer.code {
            return Ok(code);
        }
    }
    match local {
        true => eprintln!("The run stopped before it settled."),
        false => eprintln!("The hub closed the connection before the run ended. Check: nypi status"),
    }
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
        let mut exchange = ExchangeTracker::new(false);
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
                said.extend(show(record, false).map(Said::Note));
            }
            FromHub::DaemonLagged { .. } if !self.exchange.following() => {
                said.extend(show(record, false).map(Said::Note));
                said.push(Said::Note("The result may be among them. Check: nypi tasks".into()));
                self.code = Some(1);
                return said;
            }
            _ if observed.of.is_empty() => return said,
            FromHub::Response(response) => {
                self.taken(response, wait, &mut said);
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
            FromHub::ChatFailed(failed) => {
                said.push(Said::Note(format!("The chat model did not answer: {}", failed.error)));
                self.failed = true;
            }
            FromHub::TaskReviewed(reviewed) if !reviewed.accepted => {
                let round = reviewed.round;
                said.push(Said::Note(format!("[the report fell short; sent back to the worker (round {round})]")));
            }
            // The Principal reviews this settlement first: its words, or the report it lets
            // stand, are the result.
            FromHub::AgentSettled(settled) if settled.under_review() => {}
            FromHub::AgentSettled(settled) | FromHub::TaskReport(settled) => {
                said.extend(settled_lines(settled));
                self.failed = settled.failed();
            }
            // Chat's own steps only answer, or hand work on; the worker's are the work.
            _ if record.is_chat() => {}
            _ => said.extend(show(record, false).map(Said::Note)),
        }
        if over {
            self.code = Some(i32::from(self.failed));
        }
        said
    }

    fn taken(&mut self, response: &Response, wait: bool, said: &mut Vec<Said>) {
        if !response.success {
            let why = response.error.as_deref().unwrap_or("no reason was given");
            said.push(Said::Note(format!("Not taken: {why}")));
            self.code = Some(1);
            return;
        }
        match response.disposition() {
            // A slash command: answered at once, no run.
            Some(Disposition::Handled) => {
                said.push(Said::Result(response.output().unwrap_or_default().to_string()));
                self.code = Some(0);
                return;
            }
            Some(Disposition::Queued) => {
                said.push(Said::Note("[Lucia is working; your message goes into the task she is on]".into()));
            }
            _ => {}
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
    let note = settled_note(settled).map(Said::Note);
    answer.into_iter().chain(sources).chain(note).collect()
}

pub(crate) fn excerpt(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > limit { format!("{}…", line.chars().take(limit).collect::<String>()) } else { line }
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

/// Draw a record of the worker behind chat: its activity as compact lines. What it writes stays
/// back until its report, which is shown whole when the task settles.
fn draw_worker(renderer: &mut Renderer, record: &HubRecord) {
    match runtime_event(record) {
        Some(RuntimeEvent::Agent { event: AgentEvent::ToolExecutionStart { tool_name, arguments, .. } }) => {
            let summary = excerpt(&call_summary(&tool_name, &arguments), 140);
            renderer.note("2", &format!("  · task: {tool_name} {summary}"));
        }
        Some(RuntimeEvent::Agent { event: AgentEvent::ToolExecutionEnd { tool_name, output, .. } })
            if output.is_error =>
        {
            renderer.note("33", &format!("  ✗ task: {tool_name} failed"));
        }
        Some(RuntimeEvent::Agent { .. }) | None => {}
        Some(other) => renderer.handle(&other),
    }
}

/// What a terminal says when it opens a thread: who is there, how to use it, and what the user
/// was not told while no interface was open (decision D57).
fn open_lines(link: &Link, paths: &Paths, front_end: &str) -> Vec<(&'static str, String)> {
    let hello = &link.hello;
    let mut lines = Vec::new();
    let help = match link.is_local() {
        true => "Type to talk, /help for commands. While she works, what you type steers her and Ctrl-C stops the run.",
        false => {
            "Type to talk; while she works, what you type steers her and Ctrl-C stops the run. /approve and /deny \
             answer an approval, /detach leaves her running, /help lists the rest."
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
    if link.is_local() && !crate::supervisor::alive(paths, chrono::Utc::now()) {
        let hint = "Tasks and schedules are only watched while NyPi is open. To keep watching after you close it: \
                    nypi hub up";
        lines.push(("2", hint.to_string()));
    }
    for notice in crate::notify::missed(paths, front_end) {
        lines.push(("33", format!("[{}]", crate::notify::missed_line(&notice))));
    }
    lines
}

/// A conversation over `link` until the user leaves; `first` is sent at once.
pub async fn attach(mut link: Link, paths: &Paths, first: Option<String>, show_thinking: bool) -> anyhow::Result<i32> {
    let mut renderer = Renderer::new(show_thinking);
    println!("{} {}", renderer.paint("1;35", "NyPi"), greeting(&link.hello));
    for (color, line) in open_lines(&link, paths, "the terminal") {
        println!("{}", renderer.paint(color, &line));
    }
    // A run long enough to be reported is work worth a verdict (decision D63).
    let cwd = link.hello.cwd.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| "/".into());
    let worth_rating = Settings::load(paths, &cwd)
        .map(|settings| Duration::from_secs(settings.notify.after_seconds))
        .unwrap_or(Duration::from_secs(120));
    // With the chat module in front, chat's replies are drawn as she writes them and the
    // worker's task as compact lines and a report.
    let local = link.is_local();
    let mut conversation = Conversation::new(&link.hello);
    let mut input = spawn_stdin_reader();
    let prompt = |renderer: &Renderer| {
        print!("{} ", renderer.paint("1;32", "›"));
        let _ = std::io::Write::flush(&mut std::io::stdout());
    };
    if let Some(text) = first.filter(|text| !text.trim().is_empty()) {
        let command = message(&new_id(), &text);
        conversation.sending(&command);
        link.send(command).await?;
    } else if conversation.ready() {
        prompt(&renderer);
    }
    let code = loop {
        tokio::select! {
            record = link.next() => {
                let Some(record) = record? else {
                    let gone = match local {
                        true => "This conversation stopped unexpectedly.",
                        false => "The hub closed the connection. Check: nypi status",
                    };
                    renderer.note("31", gone);
                    break 1;
                };
                let observed = conversation.observe(&record);
                if draw(&mut renderer, &record, &observed, &conversation, worth_rating) && conversation.ready() {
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
                // Behind chat, a command waits for the task to end by itself; a message goes to chat.
                match conversation.typed(line, Answering::Bare) {
                    Typed::Leave => break 0,
                    Typed::Local(text) => renderer.note("2", &text),
                    Typed::Command(command) => {
                        conversation.sending(&command);
                        link.send(command).await?;
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                // Ctrl-C stops what runs, a task of the pool's too, and leaves when nothing does. The questions waiting go by
                // their own close, which the hub sends as the run stops.
                if conversation.idle() {
                    break 0;
                }
                renderer.note("33", "[stopping what runs; Ctrl-C again when idle leaves]");
                link.send(json!({ "id": new_id(), "type": "abort" })).await?;
            }
        }
    };
    for line in link.leave().await.lines() {
        renderer.note("2", &line);
    }
    Ok(code)
}

/// Draw one record in the line-based terminal. True when it ends something, so the prompt is
/// shown again once nothing more is coming.
fn draw(
    renderer: &mut Renderer,
    record: &HubRecord,
    observed: &crate::conversation::Observed,
    conversation: &Conversation,
    worth_rating: Duration,
) -> bool {
    // A task of the pool: its start and its end are said; what several do on the way would only
    // interleave. True at its end, as below.
    if let Some(lane) = &record.lane {
        match &record.body {
            FromHub::TaskStarted { task, .. } => {
                renderer.note("2", &format!("[task {lane} started] {}", excerpt(task, 120)));
            }
            FromHub::AgentSettled(settled) => {
                let review = if settled.under_review() { " · under review" } else { "" };
                renderer.note("1;36", &format!("── task {lane} {}{review} ──", settled.kind()));
                if let Some(answer) = settled.answer().filter(|_| review.is_empty()) {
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
    match &record.body {
        FromHub::TaskReviewed(reviewed) => {
            if !reviewed.accepted {
                let round = reviewed.round;
                renderer.note("2", &format!("[the report fell short; sent back to the worker (round {round})]"));
            } else if let Some(task) = reviewed.task.as_ref().filter(|_| reviewed.said) {
                renderer.note("2", &format!("[full report: nypi tasks show {task}]"));
            }
            true
        }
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
        FromHub::TaskStarted { task, .. } => {
            renderer.note("2", &format!("[task started] {}", excerpt(task, 160)));
            false
        }
        FromHub::ChatSettled(_) => {
            renderer.end_block();
            true
        }
        // A reply that had begun was set aside: to answer the user first (D101, D114), because
        // they stopped it, or because it failed half way and is told anew (D133).
        FromHub::ChatCancelled => {
            renderer.end_block();
            renderer.note("2", "[that reply was set aside]");
            false
        }
        FromHub::ChatFailed(failed) => {
            renderer.note("31", &format!("[chat model failed: {}]", failed.error));
            let next = if failed.delegated {
                "[passed your message straight to the worker]"
            } else {
                "[the worker is busy; say it again once the chat model is back, or /abort the task]"
            };
            renderer.note("33", next);
            true
        }
        FromHub::ApprovalRequest(_) => {
            if let Some(line) = show(record, true) {
                renderer.note("1;33", &line);
                renderer.note("1;33", "  y approves, n denies (or /deny why not)");
            }
            false
        }
        FromHub::ApprovalResolved { .. } => {
            if let Some(approved) = observed.elsewhere {
                let verdict = if approved { "approved" } else { "denied" };
                renderer.note("33", &format!("[{verdict} elsewhere]"));
            }
            false
        }
        // The questions still waiting stay: a task beside this run may have asked them, and
        // each goes by its own `approval_resolved`.
        FromHub::AgentSettled(settled) => {
            renderer.end_block();
            let elapsed = observed.took.unwrap_or_default();
            let reviewing = settled.under_review();
            if conversation.chat() {
                let review = if reviewing { " · under review" } else { "" };
                renderer.note("1;36", &format!("── task {} · {} s{review} ──", settled.kind(), elapsed.as_secs()));
                // The worker's report, whole and as she wrote it (decision D19), unless the
                // principal reads it first (D78): then its words, or the report it lets stand,
                // follow.
                if let Some(answer) = settled.answer().filter(|_| !reviewing) {
                    println!("{}", answer.trim_end());
                }
            }
            if let Some(sources) = settled.sources.as_ref().filter(|_| !reviewing) {
                renderer.note("2", sources);
            }
            if let Some(note) = settled_note(settled) {
                renderer.note("33", &note);
            }
            if elapsed >= worth_rating && settled.task.is_some() {
                renderer.note("2", &format!("[{}]", crate::rate::hint()));
            }
            true
        }
        FromHub::Response(response) if !response.success => {
            renderer.note("33", &format!("[{}]", response.error.as_deref().unwrap_or("refused")));
            true
        }
        FromHub::Response(response) => match response.disposition() {
            Some(nypi_hub::records::Disposition::Handled) => {
                renderer.note("2", response.output().unwrap_or_default());
                true
            }
            Some(nypi_hub::records::Disposition::Queued) => {
                renderer.note("2", "[queued: goes in after the current step]");
                false
            }
            _ => false,
        },
        // A machine or a browser asks to join (decision D93): answered here as anywhere.
        FromHub::JoinRequest(_) => {
            if let Some(line) = show(record, true) {
                renderer.note("1;33", &line);
            }
            false
        }
        FromHub::JoinResolved { .. } => {
            if let Some(name) = &observed.join_gone {
                renderer.note("2", &format!("[the join request of {name} was answered, or expired]"));
            }
            false
        }
        FromHub::DaemonLagged { .. } | FromHub::Reflection { .. } | FromHub::SourcedPrompt(_) => {
            if let Some(line) = show(record, true) {
                renderer.note("2", &line);
            }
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

/// One of the hub's commands from this personal machine (decision D96): carried to the hub on a
/// talk link, run there, its text printed here and its exit code the hub's. `input` is the value
/// of a `secrets set`, read here unseen by the caller and sent over the link; a `rate`
/// walk-through asks here and sends each verdict.
pub async fn hub_command_here(
    paths: &Paths,
    rate_walk: Option<i64>,
    argv: Vec<String>,
    input: Option<String>,
) -> anyhow::Result<i32> {
    use std::io::IsTerminal;
    let reach = nypi_mesh::reach::Reach::local();
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if let Some(days) = rate_walk.filter(|_| interactive) {
        return rate_walk_here(paths, &reach, days).await;
    }
    let (text, code) = admin(paths, &reach, argv, input).await?;
    print!("{text}");
    Ok(code)
}

/// `nypi rate` on a personal node: the hub lists what has no verdict, this machine asks, and each
/// answer goes to the hub as `nypi rate <task> <verdict> [note]`.
async fn rate_walk_here(paths: &Paths, reach: &nypi_mesh::reach::Reach, days: i64) -> anyhow::Result<i32> {
    let argv = vec!["rate".to_string(), "--days".to_string(), days.to_string()];
    let (text, code) = admin(paths, reach, argv, None).await?;
    let tasks: Vec<&str> = text.lines().filter(|line| line.starts_with("t-")).collect();
    if tasks.is_empty() {
        print!("{text}");
        return Ok(code);
    }
    println!("{} task(s) have no verdict. Type a verdict and a note, or Enter to skip.", tasks.len());
    let mut rated = 0;
    for line in tasks {
        let id = line.split_whitespace().next().unwrap_or_default().to_string();
        println!("\n{line}");
        print!("Verdict ({}): ", nypi_core::ledger::Verdict::choices());
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        let words: Vec<String> = answer.split_whitespace().map(str::to_string).collect();
        if words.is_empty() {
            continue;
        }
        let argv = ["rate".to_string(), id].into_iter().chain(words).collect();
        let (said, code) = admin(paths, reach, argv, None).await?;
        print!("{said}");
        rated += usize::from(code == 0);
    }
    println!("\nRated {rated}. The week so far: nypi scorecard");
    Ok(0)
}

/// One of the hub's commands typed on the hub that needs its daemon (`update --node`, `--all`):
/// asked of the daemon on its socket, its text printed here (decision D98).
pub async fn hub_command_on_hub(paths: &Paths, argv: Vec<String>) -> anyhow::Result<i32> {
    use tokio::io::AsyncWriteExt;
    let stream = tokio::net::UnixStream::connect(paths.hub_socket())
        .await
        .map_err(|_| anyhow::anyhow!("the hub is not running (nypi hub up starts it)"))?;
    let (read, mut write) = stream.into_split();
    let line = format!("{}\n", json!({ "type": "admin", "argv": argv }));
    write.write_all(line.as_bytes()).await?;
    let mut read = tokio::io::BufReader::new(read);
    while let Some(line) = read_line(&mut read, MAX_RECORD).await? {
        if let Some((output, code)) = admin_result(&line) {
            print!("{output}");
            return Ok(code);
        }
    }
    anyhow::bail!("the hub closed the link without an answer")
}

/// Run `argv` on the hub over a talk link: its text and exit code.
pub async fn admin(
    paths: &Paths,
    reach: &nypi_mesh::reach::Reach,
    argv: Vec<String>,
    input: Option<String>,
) -> anyhow::Result<(String, i32)> {
    use tokio::io::AsyncWriteExt;
    let settings = nypi_hub::mesh::read(paths);
    let mut linked = nypi_mesh::reach::connect(paths, &settings, nypi_mesh::pairing::Purpose::Talk, reach).await?;
    let line = format!("{}\n", json!({ "type": "admin", "argv": argv, "input": input }));
    linked.write.write_all(line.as_bytes()).await?;
    linked.write.flush().await?;
    loop {
        let Some(line) = read_line(&mut linked.read, MAX_RECORD).await? else {
            anyhow::bail!("the hub closed the link without an answer");
        };
        if let Some(result) = admin_result(&line) {
            return Ok(result);
        }
    }
}

/// An admin command's text and exit code, when `line` is its result.
fn admin_result(line: &str) -> Option<(String, i32)> {
    match serde_json::from_str::<HubRecord>(line).ok()?.body {
        FromHub::AdminResult { output, code } => Some((output, code)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_ai::{Message, text_of};

    #[test]
    fn the_greeting_says_where_and_what() {
        let hello: Hello = serde_json::from_value(
            json!({ "agent": "Lucia", "model": "faux/faux-1", "cwd": "/Users/x", "busy": true }),
        )
        .unwrap();
        assert_eq!(greeting(&hello), "Lucia · faux/faux-1 · you are at /Users/x · working on a task");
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

    fn chat_in_front() -> Hello {
        Hello { chat: Some("fast".into()), ..Default::default() }
    }

    /// With `chat.review: "off"`, the task this message led to is its result; those of a schedule
    /// or of another message, whenever they began, are not (decisions D132, D136).
    #[test]
    fn only_its_own_task_is_the_result() {
        let mut sent = Sent::taken(&chat_in_front());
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
        let mut sent = Sent::taken(&chat_in_front());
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
        let hello = Hello { busy: true, lanes, ..chat_in_front() };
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

    /// The worker alone, whose records carry no trace, and a hub of before decision D136.
    #[test]
    fn without_traces_the_order_tells() {
        let taken = json!({ "type": "response", "id": "c-1", "command": "prompt", "success": true,
                            "data": { "disposition": "started" } });
        let mut alone = Sent(Answer::new(&Hello::default()));
        alone.0.exchange.sent("c-1", ());
        alone.take(taken.clone());
        alone.take(json!({ "type": "agent_start" }));
        let settled = alone.take(json!({ "type": "agent_settled", "answer": "done", "error": "boom" }));
        assert_eq!((settled.first(), alone.0.code), (Some(&Said::Result("done".into())), Some(1)));

        let mut older = Sent(Answer::new(&chat_in_front()));
        older.0.exchange.sent("c-1", ());
        older.take(taken);
        older.take(json!({ "type": "chat_settled", "reply": "On it.", "working": true }));
        older.take(json!({ "type": "task_started", "task": "x", "lane": "t-1" }));
        older.take(json!({ "type": "agent_settled", "lane": "t-1", "task": "t-1", "answer": "42 files" }));
        assert_eq!(older.0.code, Some(0));
    }

    /// A runtime on a scripted model, for a hub of this process.
    fn faux_runtime(
        home: &std::path::Path,
        work: &std::path::Path,
        faux: &nypi_ai::providers::faux::FauxProvider,
    ) -> nypi_core::runtime::Runtime {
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
        let wait = tokio::time::timeout(Duration::from_secs(20), async {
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

    #[tokio::test]
    async fn without_a_daemon_the_same_interface_talks_to_a_hub_of_its_own() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed.\n\nDone: pushed."),
        ]);
        let runtime = faux_runtime(home.path(), work.path(), &faux);
        let mut link = Link::local(runtime, true).await.unwrap();
        assert!(link.is_local() && !link.chat());
        assert_eq!((link.hello.local, link.hello.busy), (true, false));
        assert_eq!(greeting(&link.hello), "Lucia · faux/faux-1 · thinking off");

        // The protocol is the daemon's: a message starts a run, its question is put to this
        // interface, and the answer is told to everyone showing it.
        link.send(message("m1", "push it")).await.unwrap();
        assert_eq!(next_of(&mut link, "response").await["data"]["disposition"], "started");
        let asked = next_of(&mut link, "approval_request").await;
        assert_eq!(asked["summary"], "echo would git push");
        link.send(json!({ "type": "approval_response", "id": asked["id"], "approved": true })).await.unwrap();
        let resolved = next_of(&mut link, "approval_resolved").await;
        assert_eq!((resolved["id"].clone(), resolved["approved"].clone()), (asked["id"].clone(), json!(true)));
        assert_eq!(next_of(&mut link, "agent_settled").await["status"]["text"], "pushed.");

        // Leaving ends a conversation of one's own.
        let Left::Ended { reflections, session } = link.leave().await else { panic!("the hub was this process's own") };
        assert!(reflections.is_empty() && session.is_none(), "nothing to reflect on, and no session file was kept");
    }

    #[tokio::test]
    async fn a_question_nobody_can_answer_is_denied_at_once_and_the_run_goes_on() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("I could not push.\n\nBlocked: nobody was there to approve the push."),
        ]);
        // `nypi -p` with no daemon: nobody is at the run, nobody can attach, and Telegram is not there.
        let mut link = Link::local(faux_runtime(home.path(), work.path(), &faux), false).await.unwrap();
        let code = send_over(&mut link, "push it", true).await.unwrap();
        assert_eq!(code, 0, "blocked is an answer, not a failure of the run");
        let requests = faux.requests();
        let Some(Message::ToolResult(result)) = requests[1].messages.last() else { panic!("no tool result") };
        assert!(result.is_error);
        assert!(text_of(&result.content).contains("no one can answer"), "{}", text_of(&result.content));
    }
}
