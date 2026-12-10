//! What a turn of chat's, an activation of the Principal's, or a task's run has written so far
//! (decisions D101 and D127): its reasoning, its reply, and its tool calls, with what it is about
//! (`FlightMeta`: the plane, the turn, task, activation, and trace it belongs to). One tracker
//! (`FlightTracker`) follows an agent's events for all three planes, and for the worker's own
//! status report (`worker.rs`), so a tool call's state and a running command's output are worked
//! out in one place. The board shows what it reports (`board_link.rs`).

use std::time::{Duration, Instant};

use nypi_agent::AgentEvent;
use nypi_ai::StreamEvent;
use serde::Serialize;
use serde_json::Value;

/// The three planes a flight can be of (decision D84).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Plane {
    Chat,
    Principal,
    /// A task's run in the task pool.
    Worker,
}

impl Plane {
    pub fn as_str(self) -> &'static str {
        match self {
            Plane::Chat => "chat",
            Plane::Principal => "principal",
            Plane::Worker => "worker",
        }
    }
}

/// What a flight answers (decision D127), so the board never reads it from the words of `origin`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlightOrigin {
    #[default]
    Other,
    /// Chat's first reply to the user's message.
    UserSay,
    /// Chat's lookup after a reply that promised one (decision D114).
    ChatLookup,
    /// Chat conveying what the Principal asked it to tell the user.
    PrincipalStimulus,
    /// One of the Principal's activations.
    Activation,
    /// A worker's run of a task.
    Task,
}

/// Which flight: its plane and its id there (the activation, chat's turn pulse, or the run's
/// card on the board).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FlightKey {
    pub plane: Plane,
    pub id: String,
}

/// What a flight is about, known before it writes anything.
#[derive(Clone, Debug, PartialEq)]
pub struct FlightMeta {
    pub key: FlightKey,
    /// What it answers, in words: the user, the stimulus's headline, the trigger, the task.
    pub origin: String,
    pub origin_kind: FlightOrigin,
    pub model: String,
    /// The chat turn it writes, minted before the turn began.
    pub turn_id: Option<String>,
    pub task_id: Option<String>,
    pub activation_id: Option<String>,
    pub trace_id: Option<String>,
}

impl FlightMeta {
    pub fn new(plane: Plane, id: impl Into<String>) -> FlightMeta {
        FlightMeta {
            key: FlightKey { plane, id: id.into() },
            origin: String::new(),
            origin_kind: FlightOrigin::Other,
            model: String::new(),
            turn_id: None,
            task_id: None,
            activation_id: None,
            trace_id: None,
        }
    }
}

/// How a tool call stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolState {
    #[default]
    Running,
    Ok,
    Failed,
}

impl ToolState {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolState::Running => "running",
            ToolState::Ok => "ok",
            ToolState::Failed => "failed",
        }
    }
}

/// One tool call of a flight.
#[derive(Clone, Debug, PartialEq)]
pub struct FlightTool {
    pub call_id: String,
    pub name: String,
    /// The argument that says what it does (`argument_summary`).
    pub summary: String,
    pub state: ToolState,
    /// When it began, for how long it has been running.
    pub started: Instant,
    pub duration_ms: Option<u64>,
    /// The last lines a running command printed so far (`command_tail`), not yet scrubbed:
    /// whoever shows it scrubs it whole.
    pub output_tail: String,
}

/// Everything a flight wrote so far.
#[derive(Clone, Debug, PartialEq)]
pub struct Flight {
    pub meta: FlightMeta,
    pub started_at: String,
    pub thinking: String,
    pub text: String,
    pub tools: Vec<FlightTool>,
}

/// How a flight keeps what its agent writes across its replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeping {
    /// Every reply of the turn or activation, one after another (chat, the Principal).
    Whole,
    /// The reply being written only: each new one starts the text again (a task's run, whose
    /// earlier replies are in its story). Its tool calls are kept for the run.
    CurrentReply,
}

/// What one agent event changed in a flight.
#[derive(Clone, Debug, PartialEq)]
pub enum FlightChange {
    /// A new reply began. `cleared` when its text and reasoning started again (`CurrentReply`);
    /// `separator` is what was added to the text between two replies (`Whole`).
    Reply { cleared: bool, separator: Option<String> },
    /// A piece of reasoning (`thinking`) or reply.
    Delta { thinking: bool, text: String },
    /// A tool call began, printed (at most four times a second), or ended.
    Tool(FlightTool),
}

/// How often a running command's output is told, at most (decision D107).
pub const OUTPUT_EVERY: Duration = Duration::from_millis(250);
/// How much of a running command's output a flight keeps: its last lines, within a size.
pub const OUTPUT_TAIL_LINES: usize = 24;
pub const OUTPUT_TAIL_BYTES: usize = 2048;

/// Follows one flight's agent events: the one place a reply's text, a tool call's state, and a
/// running command's output are worked out.
#[derive(Clone, Debug)]
pub struct FlightTracker {
    flight: Flight,
    keeping: Keeping,
    /// When a running command's output was last told.
    output_told: Option<Instant>,
}

impl FlightTracker {
    pub fn new(meta: FlightMeta, keeping: Keeping) -> FlightTracker {
        FlightTracker {
            flight: Flight {
                meta,
                started_at: chrono::Utc::now().to_rfc3339(),
                thinking: String::new(),
                text: String::new(),
                tools: Vec::new(),
            },
            keeping,
            output_told: None,
        }
    }

    pub fn flight(&self) -> &Flight {
        &self.flight
    }

    pub fn meta_mut(&mut self) -> &mut FlightMeta {
        &mut self.flight.meta
    }

    /// Start over as a new flight of the same kind (a task's next run on the same runtime).
    pub fn restart(&mut self, meta: FlightMeta) {
        *self = FlightTracker::new(meta, self.keeping);
    }

    /// Its tool calls as if they began `ago` earlier, for a test of how long one has run.
    #[cfg(test)]
    pub fn backdate_tools(&mut self, ago: Duration) {
        for tool in &mut self.flight.tools {
            tool.started -= ago;
        }
    }

    /// Take in one agent event; what it changed, if anything a viewer would see.
    pub fn observe(&mut self, event: &AgentEvent) -> Option<FlightChange> {
        let flight = &mut self.flight;
        match event {
            AgentEvent::MessageStart { message } if message.role() == "assistant" => match self.keeping {
                Keeping::CurrentReply => {
                    flight.thinking.clear();
                    flight.text.clear();
                    Some(FlightChange::Reply { cleared: true, separator: None })
                }
                Keeping::Whole => {
                    let separator = (!flight.text.is_empty() && !flight.text.ends_with("\n\n")).then(|| {
                        flight.text.push_str("\n\n");
                        "\n\n".to_string()
                    });
                    Some(FlightChange::Reply { cleared: false, separator })
                }
            },
            AgentEvent::MessageUpdate { event: StreamEvent::ThinkingDelta { delta, .. } } => {
                flight.thinking.push_str(delta);
                Some(FlightChange::Delta { thinking: true, text: delta.clone() })
            }
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } => {
                flight.text.push_str(delta);
                Some(FlightChange::Delta { thinking: false, text: delta.clone() })
            }
            AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
                let tool = FlightTool {
                    call_id: call_id.clone(),
                    name: tool_name.clone(),
                    summary: argument_summary(arguments),
                    state: ToolState::Running,
                    started: Instant::now(),
                    duration_ms: None,
                    output_tail: String::new(),
                };
                flight.tools.push(tool.clone());
                Some(FlightChange::Tool(tool))
            }
            AgentEvent::ToolExecutionUpdate { call_id, partial, .. } => {
                let tool = flight.tools.iter_mut().find(|tool| tool.call_id == *call_id)?;
                let tail = command_tail(&nypi_ai::text_of(&partial.content));
                if tail == tool.output_tail {
                    return None;
                }
                tool.output_tail = tail;
                // Kept at every piece; told at most four times a second.
                if self.output_told.is_some_and(|told| told.elapsed() < OUTPUT_EVERY) {
                    return None;
                }
                self.output_told = Some(Instant::now());
                Some(FlightChange::Tool(tool.clone()))
            }
            AgentEvent::ToolExecutionEnd { call_id, output, duration_ms, .. } => {
                let tool = flight.tools.iter_mut().find(|tool| tool.call_id == *call_id)?;
                tool.state = if output.is_error { ToolState::Failed } else { ToolState::Ok };
                tool.duration_ms = duration_ms.or_else(|| Some(tool.started.elapsed().as_millis() as u64));
                Some(FlightChange::Tool(tool.clone()))
            }
            _ => None,
        }
    }
}

/// What a flight is doing, as its last change says (decisions D88, D148): a fact the board
/// puts on a plane's card, which the page words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlightStep {
    Thinking,
    Writing,
    /// A tool call began, named with the argument that says what it does (`argument_summary`),
    /// not yet scrubbed.
    Tool {
        name: String,
        summary: String,
    },
}

/// The step a change puts its flight in; None for one that leaves it where it was (a running
/// command printed more).
pub fn step_of(change: &FlightChange) -> Option<FlightStep> {
    Some(match change {
        FlightChange::Reply { .. } => FlightStep::Thinking,
        FlightChange::Delta { thinking: true, .. } => FlightStep::Thinking,
        FlightChange::Delta { thinking: false, .. } => FlightStep::Writing,
        FlightChange::Tool(tool) if tool.state == ToolState::Running && tool.output_tail.is_empty() => {
            FlightStep::Tool { name: tool.name.clone(), summary: tool.summary.clone() }
        }
        // Its result goes back to the model, which thinks next.
        FlightChange::Tool(tool) if tool.state != ToolState::Running => FlightStep::Thinking,
        FlightChange::Tool(_) => return None,
    })
}

/// The end of a command's output so far: its last `OUTPUT_TAIL_LINES` lines, within
/// `OUTPUT_TAIL_BYTES`. A progress bar redraws its line with `\r`, so of each line only what was
/// drawn last counts.
pub fn command_tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split('\r').rev().map(str::trim_end).find(|part| !part.trim().is_empty()))
        .collect();
    let kept = lines[lines.len().saturating_sub(OUTPUT_TAIL_LINES)..].join("\n");
    if kept.len() <= OUTPUT_TAIL_BYTES {
        return kept;
    }
    let mut start = kept.len() - OUTPUT_TAIL_BYTES;
    while !kept.is_char_boundary(start) {
        start += 1;
    }
    kept[start..].to_string()
}

/// A tool call's arguments in one line: the argument that says what it does.
pub fn argument_summary(arguments: &Value) -> String {
    // A coding agent names its arguments its own way (`CommandLine`, `AbsolutePath`): a key is
    // matched without case or underscores.
    const KEYS: [&str; 16] = [
        "command",
        "commandline",
        "cmd",
        "path",
        "filepath",
        "absolutepath",
        "targetfile",
        "directorypath",
        "pattern",
        "query",
        "url",
        "uri",
        "task",
        "goal",
        "text",
        "name",
    ];
    let fields = arguments.as_object();
    let named = |key: &str| {
        fields?.iter().find_map(|(name, value)| {
            let plain: String = name.chars().filter(|c| *c != '_').collect::<String>().to_lowercase();
            (plain == key).then(|| value.as_str()).flatten()
        })
    };
    let text = KEYS.iter().find_map(|key| named(key)).map(str::to_string).unwrap_or_else(|| {
        let compact = arguments.to_string();
        if compact == "{}" || compact == "null" { String::new() } else { compact }
    });
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(140).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_agent::ToolOutput;
    use nypi_ai::{AssistantMessage, Message};
    use serde_json::json;

    fn start() -> AgentEvent {
        AgentEvent::MessageStart { message: Message::Assistant(AssistantMessage::empty("", "", "")) }
    }

    fn text(delta: &str) -> AgentEvent {
        AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index: 0, delta: delta.into() } }
    }

    fn update(output: &str) -> AgentEvent {
        AgentEvent::ToolExecutionUpdate {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            partial: ToolOutput::text(output),
        }
    }

    /// One tracker for every plane (decision D127): a turn keeps all its replies, a task's run
    /// only the one being written, and both work out tool calls and command output the same way.
    #[test]
    fn a_flight_keeps_its_replies_as_its_plane_does_and_tools_alike() {
        let mut chat = FlightTracker::new(FlightMeta::new(Plane::Chat, "pulse-1"), Keeping::Whole);
        chat.observe(&start());
        chat.observe(&text("First."));
        let again = chat.observe(&start());
        assert_eq!(again, Some(FlightChange::Reply { cleared: false, separator: Some("\n\n".into()) }));
        chat.observe(&text("Second."));
        assert_eq!(chat.flight().text, "First.\n\nSecond.");

        let mut worker = FlightTracker::new(FlightMeta::new(Plane::Worker, "r1"), Keeping::CurrentReply);
        worker.observe(&text("Looking."));
        let call = AgentEvent::ToolExecutionStart {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            arguments: json!({ "command": "make\nmore" }),
        };
        let Some(FlightChange::Tool(begun)) = worker.observe(&call) else { panic!("a tool call") };
        assert_eq!((begun.summary.as_str(), begun.state), ("make…", ToolState::Running));
        assert_eq!(
            step_of(&FlightChange::Tool(begun)),
            Some(FlightStep::Tool { name: "bash".into(), summary: "make…".into() })
        );
        let output: String = (1..=40).map(|n| format!("step {n}\n")).collect::<String>() + "50%\r100%\n";
        let Some(FlightChange::Tool(printed)) = worker.observe(&update(&output)) else { panic!("its output") };
        assert_eq!(printed.output_tail.lines().count(), OUTPUT_TAIL_LINES);
        assert!(printed.output_tail.ends_with("step 40\n100%"), "a redrawn line counts as drawn last");
        assert_eq!(worker.observe(&update(&format!("{output}more\n"))), None, "told at most four times a second");
        assert!(worker.flight().tools[0].output_tail.ends_with("more"), "but kept");
        let end = AgentEvent::ToolExecutionEnd {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            output: ToolOutput::text("done"),
            duration_ms: Some(12),
        };
        let Some(FlightChange::Tool(ended)) = worker.observe(&end) else { panic!("its end") };
        assert_eq!((ended.state, ended.duration_ms), (ToolState::Ok, Some(12)));
        assert_eq!(worker.observe(&start()), Some(FlightChange::Reply { cleared: true, separator: None }));
        assert_eq!((worker.flight().text.as_str(), worker.flight().tools.len()), ("", 1));
    }

    #[test]
    fn an_argument_summary_takes_the_telling_argument_whatever_its_name() {
        assert_eq!(argument_summary(&json!({ "CommandLine": "ls -la" })), "ls -la");
        assert_eq!(argument_summary(&json!({ "absolute_path": "/tmp/x" })), "/tmp/x");
        assert_eq!(argument_summary(&json!({})), "");
        assert_eq!(argument_summary(&json!({ "n": 1 })), r#"{"n":1}"#);
    }
}
