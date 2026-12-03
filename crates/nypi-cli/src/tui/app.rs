//! What the full-screen UI shows, updated from the records of the thread it is attached to. No
//! terminal I/O here, so every update can be tested. What a record means (who said what, what
//! runs, which questions wait) is the shared `Conversation`'s (decision D128); this is how the
//! screen draws it.

use std::collections::VecDeque;
use std::time::Instant;

use nypi_agent::AgentEvent;
use nypi_ai::{Message, StopReason, StreamEvent};
use nypi_core::flight::{FlightMeta, FlightTool, FlightTracker, Keeping, Plane, ToolState};
use nypi_core::inspector::Alert;
use nypi_core::retry::RetryNotice;
use nypi_core::runtime::RuntimeEvent;
use nypi_hub::records::{Disposition, Hello, HubRecord, RunEvent, Settled};
use nypi_hub_proto::FromHub;
use serde_json::Value;

use super::input::Input;
use crate::client::runtime_event;
use crate::conversation::Conversation;
use crate::render::{retry_note, tool_summary};

/// Lines kept for the activity panel.
const ACTIVITY_LIMIT: usize = 200;
/// Tool calls kept for the task panel.
const TOOLS_KEPT: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    /// The chat module, or the single agent when chat is off.
    Lucia,
    /// The worker, when chat is on.
    Task,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(String),
    Reply { speaker: Speaker, text: String, thinking: String },
    Tool { call_id: String, line: String, state: ToolState },
    Notice { text: String, level: Level },
}

/// The request waiting for the user's yes or no.
#[derive(Clone, Debug)]
pub struct ApprovalView {
    pub id: String,
    pub tool: String,
    pub summary: String,
    pub reason: String,
    pub waiting: usize,
}

/// A task under way, as the panel shows it: its tool calls as the one tracker every plane uses
/// works them out (decision D127).
#[derive(Clone, Debug)]
pub struct TaskView {
    /// The pool's task it is, by its id in the ledger; None for the conversation's own run.
    pub lane: Option<String>,
    pub task: String,
    pub started: Instant,
    flight: FlightTracker,
}

impl TaskView {
    fn new(lane: Option<&str>, task: &str) -> Self {
        let flight = FlightTracker::new(FlightMeta::new(Plane::Worker, ""), Keeping::CurrentReply);
        TaskView { lane: lane.map(str::to_string), task: task.to_string(), started: Instant::now(), flight }
    }

    /// Its newest tool calls, oldest first.
    pub fn tools(&self) -> &[FlightTool] {
        let tools = &self.flight.flight().tools;
        &tools[tools.len().saturating_sub(TOOLS_KEPT)..]
    }

    /// A few lines for `/task`.
    pub fn describe(&self) -> String {
        let id = self.lane.as_ref().map(|lane| format!("{lane} · ")).unwrap_or_default();
        let mut text = format!("{id}running for {} s: {}", self.started.elapsed().as_secs(), self.task);
        for tool in self.tools() {
            text.push_str(&format!("\n- {} {} ({})", tool.name, tool.summary, tool.state.as_str()));
        }
        text
    }
}

pub struct App {
    pub agent_name: String,
    pub chat_model: Option<String>,
    pub worker_model: String,
    /// Where this interface is, as the hub took it (decision D79): what is asked here is done there.
    pub focus: Option<String>,
    pub show_thinking: bool,
    pub entries: Vec<Entry>,
    pub input: Input,
    /// Lines scrolled up from the bottom of the conversation; 0 follows new output.
    pub scroll: usize,
    /// The conversation's own run.
    pub task: Option<TaskView>,
    /// The pool's tasks at work, whoever started them, in the order they began (decision D136).
    pub lanes: Vec<TaskView>,
    pub activity: VecDeque<String>,
    /// The oldest question waiting.
    pub approval: Option<ApprovalView>,
    /// What Lucia recalls for the message being typed, shown under the input.
    pub hint: Option<String>,
    pub quit: bool,
    /// Commands for the thread, sent by the loop that owns the link.
    pub out: Vec<Value>,
    /// What the records mean, as every interface reads them.
    pub conversation: Conversation,
    open_chat: Option<usize>,
    open_worker: Option<usize>,
}

impl App {
    /// The screen of a thread as the hub greeted: its models, and what works already.
    pub fn new(hello: &Hello, show_thinking: bool) -> Self {
        let mut app = App {
            agent_name: hello.agent().to_string(),
            chat_model: hello.chat.clone(),
            worker_model: hello.model().to_string(),
            focus: crate::client::focus_label(hello),
            show_thinking,
            entries: Vec::new(),
            input: Input::default(),
            scroll: 0,
            task: None,
            lanes: Vec::new(),
            activity: VecDeque::new(),
            hint: None,
            approval: None,
            quit: false,
            out: Vec::new(),
            conversation: Conversation::new(hello),
            open_chat: None,
            open_worker: None,
        };
        app.show_lanes();
        if hello.own_run() {
            let name = hello.tasks.iter().find(|task| !task.beside && task.state == "running");
            app.task = Some(TaskView::new(None, name.map_or("", |task| &task.goal)));
        }
        app
    }

    /// The tasks under way: the conversation's own run, then the pool's.
    pub fn tasks(&self) -> impl Iterator<Item = &TaskView> {
        self.task.iter().chain(&self.lanes)
    }

    /// The pool's tasks shown are those the conversation knows to work.
    fn show_lanes(&mut self) {
        let mut shown = std::mem::take(&mut self.lanes);
        self.lanes = self
            .conversation
            .lanes()
            .map(|lane| match shown.iter().position(|view| view.lane.as_ref() == Some(&lane.id)) {
                Some(at) => shown.remove(at),
                None => TaskView::new(Some(&lane.id), &lane.task),
            })
            .collect();
    }

    /// What works, for `/task`.
    pub fn describe(&self) -> String {
        let tasks: Vec<String> = self.tasks().map(TaskView::describe).collect();
        if tasks.is_empty() { "No task is running.".into() } else { tasks.join("\n") }
    }

    pub fn chat_mode(&self) -> bool {
        self.chat_model.is_some()
    }

    /// Something runs, or is still to be said.
    pub fn busy(&self) -> bool {
        !self.conversation.idle() || self.task.is_some()
    }

    /// Something sent from here has not been answered.
    pub fn replying(&self) -> bool {
        self.conversation.replying()
    }

    pub fn user(&mut self, text: &str) {
        self.entries.push(Entry::User(text.to_string()));
        self.scroll = 0;
    }

    /// A message this interface is sending: shown at once, and not shown again when it comes back.
    #[cfg(test)]
    pub fn sent(&mut self, text: &str) {
        self.user(text);
        self.send(crate::client::message(&crate::client::new_id(), text));
        self.out.clear();
    }

    /// A command on its way to the thread: an answer takes its question off the screen at once.
    pub fn send(&mut self, command: Value) {
        if command["type"] == "prompt" {
            self.hint = None;
        }
        self.conversation.sending(&command);
        self.show_oldest();
        self.out.push(command);
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.entries.push(Entry::Notice { text: text.into(), level });
    }

    fn retry(&mut self, notice: &RetryNotice, prefix: &str) {
        if let Some(note) = retry_note(notice) {
            let level = if matches!(notice, RetryNotice::AutoRetryEnd { .. }) { Level::Error } else { Level::Warn };
            self.notice(level, format!("{prefix}{note}"));
        }
    }

    pub fn alert(&mut self, alert: &Alert) {
        let level = match alert.level {
            nypi_core::inspector::AlertLevel::Notice => Level::Info,
            nypi_core::inspector::AlertLevel::Warning => Level::Warn,
            nypi_core::inspector::AlertLevel::Error => Level::Error,
        };
        self.notice(level, format!("Alert: {}", alert.message));
        self.act(format!("alert: {}", one_line(&alert.message, 60)));
    }

    /// The ids of the questions waiting, oldest first.
    #[cfg(test)]
    pub fn waiting(&self) -> Vec<String> {
        self.conversation.waiting()
    }

    fn show_oldest(&mut self) {
        self.approval = self.conversation.oldest().map(|(asked, waiting)| ApprovalView {
            id: asked.id.clone(),
            tool: asked.tool.clone(),
            summary: asked.summary.clone(),
            reason: asked.reason.clone(),
            waiting,
        });
    }

    fn act(&mut self, what: String) {
        let time = chrono::Local::now().format("%H:%M:%S");
        self.activity.push_back(format!("{time} {what}"));
        while self.activity.len() > ACTIVITY_LIMIT {
            self.activity.pop_front();
        }
    }

    /// Take one record of the thread.
    pub fn on_record(&mut self, record: &HubRecord) {
        let observed = self.conversation.observe(record);
        self.show_oldest();
        self.show_lanes();
        // A task of the pool: said when it starts and when it ends, with its answer when nobody
        // reviews it first. Its steps are the task panel's; in the one conversation drawn here
        // those of several would only interleave.
        if let Some(lane) = &record.lane {
            match &record.body {
                FromHub::TaskStarted { task, .. } => {
                    self.notice(Level::Info, format!("Task {lane} started: {}", one_line(task, 160)));
                }
                FromHub::Event(RunEvent::Agent(event)) => {
                    if let Some(view) = self.lanes.iter_mut().find(|view| view.lane.as_ref() == Some(lane)) {
                        view.flight.observe(event);
                    }
                    self.act_of(event, &format!("{lane} "));
                }
                FromHub::AgentSettled(settled) => {
                    let review = if settled.under_review() { ", under review" } else { "" };
                    self.notice(Level::Info, format!("Task {lane} settled: {}{review}", settled.kind()));
                    if let Some(answer) = settled.answer().filter(|_| !settled.under_review()) {
                        self.notice(Level::Success, answer.trim().to_string());
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(text) = &observed.said {
            // Another interface's words are shown as they arrive; one's own are on screen already.
            self.user(text);
        }
        if let Some(text) = nypi_hub::records::said(record) {
            self.act(format!("said: {}", one_line(&text, 60)));
        }
        match &record.body {
            FromHub::TaskReviewed(reviewed) => {
                if !reviewed.accepted {
                    let round = reviewed.round.max(1);
                    self.notice(Level::Info, format!("The report fell short; sent back to the worker (round {round})"));
                } else if let Some(task) = reviewed.task.as_ref().filter(|_| reviewed.said) {
                    self.notice(Level::Info, format!("Full report: nypi tasks show {task}"));
                }
            }
            FromHub::TaskReport(settled) => {
                if let Some(answer) = settled.answer() {
                    self.notice(Level::Success, answer.trim().to_string());
                }
            }
            FromHub::Event(RunEvent::Agent(AgentEvent::AgentStart)) if !record.is_chat() => {
                if self.task.is_none() {
                    self.task = Some(TaskView::new(None, self.conversation.last_said()));
                }
                self.on_event(record);
            }
            FromHub::TaskStarted { task, .. } => {
                self.task = Some(TaskView::new(None, task));
                self.notice(Level::Info, format!("Task started: {}", one_line(task, 200)));
                self.act(format!("→ worker: {}", one_line(task, 60)));
            }
            FromHub::ChatSettled(settled) => {
                self.open_chat = None;
                // With no words, the Principal's request ended without a reply (decision D133).
                if !settled.reply.trim().is_empty() {
                    self.act(format!("replied: {}", one_line(&settled.reply, 60)));
                }
            }
            // A reply that had begun was set aside for the user's message (decision D101): its
            // half-written bubble goes, and the reply comes again after the user is answered.
            FromHub::ChatCancelled => {
                if let Some(index) = self.open_chat.take()
                    && index < self.entries.len()
                {
                    self.entries.remove(index);
                    self.reindex_after(index);
                }
            }
            FromHub::ChatFailed(failed) => {
                self.open_chat = None;
                self.notice(Level::Error, format!("Chat model failed: {}", failed.error));
                let next = if failed.delegated {
                    "Passed your message straight to the worker."
                } else {
                    "The worker is busy; say it again shortly, or /abort the task."
                };
                self.notice(Level::Warn, next);
            }
            FromHub::ApprovalRequest(asked) => {
                self.notice(
                    Level::Warn,
                    format!("Approval needed: {} · {}", asked.tool, one_line(&asked.summary, 200)),
                );
            }
            FromHub::ApprovalResolved { .. } => {
                // Still waiting here: somebody else answered it (another terminal, Telegram).
                if let Some(approved) = observed.elsewhere {
                    let verdict = if approved { "approved" } else { "denied" };
                    self.notice(Level::Info, format!("Approval {verdict} elsewhere"));
                }
            }
            FromHub::AgentSettled(settled) => self.settled(settled),
            FromHub::Response(response) if !response.success => {
                self.notice(Level::Warn, response.error.clone().unwrap_or_else(|| "refused".into()));
            }
            FromHub::Response(response) => match response.disposition() {
                Some(Disposition::Handled) => {
                    let output = response.output().unwrap_or_default();
                    if !output.trim().is_empty() {
                        self.notice(Level::Info, output.to_string());
                    }
                }
                Some(Disposition::Queued) => self.notice(Level::Info, "Steering: injected after the current step"),
                _ => {}
            },
            FromHub::MemoryHint(hint) => {
                let memories: Vec<String> = hint.memories.iter().map(|m| one_line(&m.text, 70)).collect();
                // A hint belongs under the input: it changes as the user types.
                self.hint = (!memories.is_empty() && !self.input.is_empty())
                    .then(|| format!("remembers: {}", memories.join(" · ")));
            }
            FromHub::Reflection { summary } => self.notice(Level::Info, summary.clone()),
            FromHub::SourcedPrompt(_) => {
                // Nobody's words: said by a note, and not shown again when its message comes by.
                if let Some(note) = crate::client::show(record, true) {
                    self.notice(Level::Info, note.trim_matches(['[', ']']).to_string());
                }
            }
            FromHub::DaemonLagged { missed } => {
                self.notice(Level::Warn, format!("{missed} records went by too fast to show"))
            }
            // A machine or a browser asks to join (decision D93): answered here as anywhere.
            FromHub::JoinRequest(_) => {
                if let Some(note) = crate::client::show(record, true) {
                    self.notice(Level::Warn, note.trim_start_matches('[').replacen("] ", ": ", 1));
                }
            }
            FromHub::JoinResolved { .. } => {
                if let Some(name) = &observed.join_gone {
                    self.notice(Level::Info, format!("The join request of {name} was answered, or expired"));
                }
            }
            _ => self.on_event(record),
        }
    }

    /// A record that is an event of a module.
    fn on_event(&mut self, record: &HubRecord) {
        let from_chat = record.is_chat();
        match runtime_event(record) {
            // Chat's tool calls only steer the worker; the task panel shows their effect.
            Some(RuntimeEvent::Agent {
                event:
                    AgentEvent::ToolExecutionStart { .. }
                    | AgentEvent::ToolExecutionUpdate { .. }
                    | AgentEvent::ToolExecutionEnd { .. },
            }) if from_chat => {}
            Some(RuntimeEvent::Agent { event }) => {
                let speaker = if self.chat_mode() && !from_chat { Speaker::Task } else { Speaker::Lucia };
                self.tool_activity(&event);
                self.agent_event(&event, speaker);
            }
            Some(RuntimeEvent::Alert { alert }) => self.alert(&alert),
            Some(RuntimeEvent::CompactionStart { reason }) => {
                self.notice(Level::Info, format!("Compacting context: {reason}"))
            }
            Some(RuntimeEvent::CompactionEnd { error: Some(error), .. }) => {
                self.notice(Level::Error, format!("Compaction failed: {error}"))
            }
            Some(RuntimeEvent::CompactionEnd { .. }) | None => {}
            Some(RuntimeEvent::Retry { notice }) => self.retry(&notice, if from_chat { "Chat: " } else { "" }),
        }
    }

    /// Keep the task panel's tool list and the activity panel in step with the worker.
    fn tool_activity(&mut self, event: &AgentEvent) {
        if let Some(task) = &mut self.task {
            task.flight.observe(event);
        }
        self.act_of(event, "");
    }

    /// A tool call in the activity panel, after whose it is.
    fn act_of(&mut self, event: &AgentEvent, whose: &str) {
        match event {
            AgentEvent::ToolExecutionStart { tool_name, .. } => self.act(format!("{whose}{tool_name} started")),
            AgentEvent::ToolExecutionEnd { tool_name, output, duration_ms, .. } => {
                let result = if output.is_error { "failed" } else { "ok" };
                let took = duration_ms.map(|ms| format!(" {ms} ms")).unwrap_or_default();
                self.act(format!("{whose}{tool_name} {result}{took}"));
            }
            _ => {}
        }
    }

    /// The questions still waiting stay: a task beside this run may have asked them, and each
    /// goes by its own `approval_resolved`. One the Principal reviews first is said to be: its
    /// words, or the report it lets stand, follow.
    fn settled(&mut self, settled: &Settled) {
        self.open_worker = None;
        let elapsed = self.task.take().map(|task| task.started.elapsed().as_secs());
        let took = elapsed.map(|s| format!(" · {s} s")).unwrap_or_default();
        if let Some(error) = &settled.error {
            self.act("settled: error".into());
            return self.notice(Level::Error, format!("Task error: {error}"));
        }
        let kind = settled.kind();
        let level = match kind {
            "done" => Level::Success,
            "continuing" => Level::Info,
            _ => Level::Warn,
        };
        // Behind chat the worker's words were shown as the task's; without it they are the reply.
        let mut label = kind.to_string();
        if let Some(first) = label.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let mut text = format!("{label}{took}");
        if settled.under_review() {
            text.push_str(" · under review");
        }
        if let Some(status) = settled.status.as_ref().filter(|status| status.synthesized) {
            text.push_str(&format!(" (derived by the harness: {})", status.text));
        }
        if let Some(sources) = settled.sources.as_ref().filter(|_| !settled.under_review()) {
            self.notice(Level::Info, sources.clone());
        }
        self.notice(level, text);
        self.act(format!("settled: {kind}"));
    }

    fn agent_event(&mut self, event: &AgentEvent, speaker: Speaker) {
        match event {
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } => {
                let index = self.open_reply(speaker);
                if let Entry::Reply { text, .. } = &mut self.entries[index] {
                    text.push_str(delta);
                }
            }
            AgentEvent::MessageUpdate { event: StreamEvent::ThinkingDelta { delta, .. } } if self.show_thinking => {
                let index = self.open_reply(speaker);
                if let Entry::Reply { thinking, .. } = &mut self.entries[index] {
                    thinking.push_str(delta);
                }
            }
            AgentEvent::MessageEnd { message: Message::Assistant(assistant) } => {
                self.close_reply(speaker);
                if let Some(error) = &assistant.error_message {
                    let label = if assistant.stop_reason == StopReason::Aborted { "Aborted" } else { "Error" };
                    self.notice(Level::Error, format!("{label}: {error}"));
                }
            }
            AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
                self.close_reply(speaker);
                let line = format!("{tool_name} {}", tool_summary(tool_name, arguments));
                self.entries.push(Entry::Tool { call_id: call_id.clone(), line, state: ToolState::Running });
            }
            AgentEvent::ToolExecutionEnd { call_id, output, .. } => {
                let found = self.entries.iter_mut().rev().find_map(|e| match e {
                    Entry::Tool { call_id: id, state, .. } if id == call_id => Some(state),
                    _ => None,
                });
                if let Some(state) = found {
                    *state = if output.is_error { ToolState::Failed } else { ToolState::Ok };
                }
            }
            _ => {}
        }
    }

    fn open_reply(&mut self, speaker: Speaker) -> usize {
        let slot = if speaker == Speaker::Lucia && self.chat_mode() { self.open_chat } else { self.open_worker };
        if let Some(index) = slot {
            return index;
        }
        self.entries.push(Entry::Reply { speaker, text: String::new(), thinking: String::new() });
        let index = self.entries.len() - 1;
        if speaker == Speaker::Lucia && self.chat_mode() {
            self.open_chat = Some(index);
        } else {
            self.open_worker = Some(index);
        }
        index
    }

    /// An entry before the open worker reply was taken away: its place moves up one.
    fn reindex_after(&mut self, removed: usize) {
        if let Some(index) = self.open_worker.as_mut().filter(|index| **index > removed) {
            *index -= 1;
        }
    }

    fn close_reply(&mut self, speaker: Speaker) {
        if speaker == Speaker::Lucia && self.chat_mode() {
            self.open_chat = None;
        } else {
            self.open_worker = None;
        }
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_add(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }
}

pub fn one_line(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > limit { format!("{}…", line.chars().take(limit).collect::<String>()) } else { line }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    impl App {
        /// A record as the link reads it from the line it came as.
        fn take(&mut self, record: &Value) {
            self.on_record(&serde_json::from_value(record.clone()).unwrap());
        }
    }

    fn app(chat: Option<&str>) -> App {
        App::new(&Hello { chat: chat.map(str::to_string), ..Hello::default() }, false)
    }

    fn delta(text: &str, module: Option<&str>) -> Value {
        json!({ "type": "message_update", "module": module, "event": { "type": "text_delta", "index": 0, "delta": text } })
    }

    fn end(module: Option<&str>) -> Value {
        let message = Message::Assistant(nypi_ai::AssistantMessage::empty("api", "p", "m"));
        json!({ "type": "message_end", "module": module, "message": message })
    }

    /// A join request is shown with how to answer it, and its end is said (decision D132).
    #[test]
    fn join_requests_are_shown_and_their_end_said() {
        let mut app = app(Some("fast"));
        app.take(&json!({ "type": "join_request", "id": "j-1", "kind": "machine", "name": "mini",
                          "code": "123456", "text": "mini asks to join" }));
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice { text, level: Level::Warn })
                if text.starts_with("join request · 123456: mini asks to join") && text.contains("/refuse 123456")),
            "{:?}",
            app.entries
        );
        app.take(&json!({ "type": "join_resolved", "id": "j-1" }));
        assert!(matches!(app.entries.last(), Some(Entry::Notice { text, .. }) if text.contains("mini")));
    }

    #[test]
    fn chat_and_worker_stream_into_separate_entries() {
        let mut app = app(Some("fast"));
        app.sent("count the files");
        app.take(&json!({ "type": "user_said", "text": "count the files" }));
        app.take(&delta("On ", Some("chat")));
        app.take(&json!({ "type": "task_started", "task": "count the files" }));
        app.take(&delta("Counting", Some("worker")));
        app.take(&delta("it.", Some("chat")));
        app.take(&end(Some("chat")));
        app.take(&json!({ "type": "tool_execution_start", "module": "worker", "call_id": "t1", "tool_name": "bash",
                               "arguments": { "command": "ls | wc -l" } }));
        assert_eq!(app.task.as_ref().unwrap().tools()[0].state, ToolState::Running);
        app.take(&json!({ "type": "tool_execution_end", "module": "worker", "call_id": "t1", "tool_name": "bash",
                               "output": { "content": [{ "type": "text", "text": "boom" }], "isError": true } }));
        assert_eq!(
            app.entries,
            [
                Entry::User("count the files".into()),
                Entry::Reply { speaker: Speaker::Lucia, text: "On it.".into(), thinking: String::new() },
                Entry::Notice { text: "Task started: count the files".into(), level: Level::Info },
                Entry::Reply { speaker: Speaker::Task, text: "Counting".into(), thinking: String::new() },
                Entry::Tool { call_id: "t1".into(), line: "bash ls | wc -l".into(), state: ToolState::Failed },
            ],
            "one's own words are shown once"
        );
        assert_eq!(app.task.as_ref().unwrap().tools()[0].state, ToolState::Failed);

        app.take(&json!({ "type": "agent_settled", "status": { "kind": "done", "text": "counted" } }));
        assert!(app.task.is_none());
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice { text, level: Level::Success }) if text.starts_with("Done"))
        );
        assert!(app.activity.iter().any(|line| line.ends_with("bash failed")), "{:?}", app.activity);
    }

    /// A background reply streams once, is not printed again when it settles, and a reply
    /// set aside for the user's message leaves no half-written bubble (decision D101).
    #[test]
    fn a_streamed_background_reply_shows_once_and_a_cancelled_one_goes() {
        let mut app = app(Some("fast"));
        app.take(&delta("The backup ", Some("chat")));
        app.take(&delta("ran.", Some("chat")));
        app.take(&end(Some("chat")));
        app.take(&json!({ "type": "chat_settled", "reply": "The backup ran.", "stimulus": true }));
        let replies = |app: &App| app.entries.iter().filter(|entry| matches!(entry, Entry::Reply { .. })).count();
        assert_eq!(replies(&app), 1);
        assert!(matches!(&app.entries[0], Entry::Reply { text, .. } if text == "The backup ran."));

        app.take(&delta("Meanwhile the dep", Some("chat")));
        assert_eq!(replies(&app), 2);
        app.take(&json!({ "type": "chat_cancelled" }));
        assert_eq!(replies(&app), 1, "the draft set aside is gone");
        app.take(&delta("Yes?", Some("chat")));
        assert!(matches!(app.entries.last(), Some(Entry::Reply { text, .. }) if text == "Yes?"));
    }

    #[test]
    fn without_chat_the_worker_speaks_as_lucia_and_others_words_are_shown() {
        let mut app = app(None);
        let from_the_phone = Message::user_text("from the phone");
        app.take(&json!({ "type": "message_end", "message": from_the_phone }));
        app.take(&json!({ "type": "agent_start" }));
        app.take(&delta("Hello", None));
        assert_eq!(app.entries[0], Entry::User("from the phone".into()));
        assert!(matches!(&app.entries[1], Entry::Reply { speaker: Speaker::Lucia, text, .. } if text == "Hello"));
        assert_eq!(app.task.as_ref().unwrap().task, "from the phone", "a task is named for what started it");
    }

    #[test]
    fn questions_wait_in_order_and_go_when_anybody_answers() {
        let mut app = app(None);
        for id in ["approval-1", "approval-2"] {
            app.take(&json!({ "type": "approval_request", "id": id, "tool": "bash", "summary": "git push", "reason": "remote" }));
        }
        let shown = app.approval.clone().unwrap();
        assert_eq!((shown.id.as_str(), shown.waiting), ("approval-1", 2));
        app.take(&json!({ "type": "approval_resolved", "id": "approval-1", "approved": true }));
        assert_eq!(app.approval.as_ref().unwrap().id, "approval-2");
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice { text, .. }) if text == "Approval approved elsewhere")
        );
        // One answered here is taken off before the record comes back, and is not announced.
        app.send(json!({ "type": "approval_response", "id": "approval-2", "approved": false }));
        let before = app.entries.len();
        app.take(&json!({ "type": "approval_resolved", "id": "approval-2", "approved": false }));
        assert_eq!((app.entries.len(), app.approval.is_none()), (before, true));
    }

    /// A task beside the main run asked: the main run settling leaves its question answerable,
    /// and only the question's own close takes it away.
    #[test]
    fn a_run_settling_leaves_a_question_another_task_asked() {
        let mut app = app(None);
        app.take(&json!({ "type": "approval_request", "id": "beside-1", "tool": "bash", "summary": "git push", "reason": "remote" }));
        app.take(&json!({ "type": "agent_settled", "status": { "kind": "done", "text": "main run done" } }));
        assert_eq!(
            (app.waiting(), app.approval.as_ref().map(|a| a.id.as_str())),
            (vec!["beside-1".to_string()], Some("beside-1"))
        );
        app.take(&json!({ "type": "approval_resolved", "id": "beside-1", "approved": true }));
        assert!(app.waiting().is_empty() && app.approval.is_none());
    }

    /// The Principal reviews a settled task before the user hears of it: the screen says so and
    /// keeps waiting for its result; a task beside the main one says its answer when nobody
    /// reviews it.
    #[test]
    fn a_report_under_review_is_awaited_and_a_beside_answer_is_shown() {
        let mut app = app(Some("fast"));
        app.take(&json!({ "type": "task_started", "task": "count the files", "lane": "t-1" }));
        app.take(&json!({ "type": "agent_settled", "lane": "t-1", "review": "pending", "key": "t-1", "task": "t-1",
                         "status": { "kind": "done", "text": "counted" }, "answer": "42 files" }));
        assert!(app.busy(), "the result is still to come");
        assert!(matches!(app.entries.last(), Some(Entry::Notice { text, .. }) if text.contains("under review")));
        assert!(!app.entries.iter().any(|entry| matches!(entry, Entry::Notice { text, .. } if text == "42 files")));
        app.take(&json!({ "type": "task_reviewed", "key": "t-1", "task": "t-1", "accepted": true, "said": false }));
        app.take(&json!({ "type": "task_report", "answer": "42 files", "task": "t-1" }));
        assert!(!app.busy());
        assert!(
            matches!(app.entries.last(), Some(Entry::Notice { text, level: Level::Success }) if text == "42 files")
        );

        app.take(&json!({ "type": "agent_settled", "lane": "t-2", "status": { "kind": "done", "text": "ok" },
                         "answer": "The build is green." }));
        assert!(matches!(app.entries.last(), Some(Entry::Notice { text, .. }) if text == "The build is green."));
    }
}
