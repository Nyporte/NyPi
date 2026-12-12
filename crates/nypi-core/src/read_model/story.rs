//! A worker's task told from the audit log (decision D135): what it was asked, what it said and
//! called, what the harness did around it, and how each round ended. The one telling: the board's
//! task page and a trace's detail both show this one, and neither reads the audit log for it in a
//! way of its own.
//!
//! What is of the task (`Scope`): every record that names it, and, of those written before records
//! named a task, what hangs from the pulses its runs began with (all its rounds', its resumes').

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::audit::{raw_cause, raw_is_pulse, raw_task, text_of};
use super::cache::ReadCache;
use super::usage::Usage;
use crate::config::Paths;
use crate::ledger::{TaskId, TaskRecord};

/// Tool output kept in a step; `inspect_task_evidence` has the rest.
const OUTPUT_LIMIT: usize = 20_000;
/// How long before a task's entry in the ledger the pulse that began it may have been logged.
pub const LEAD: Duration = Duration::minutes(5);

/// How a note reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Warning,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// What a run was asked.
    Prompt {
        at: String,
        text: String,
        from: String,
    },
    /// A model call's words.
    Said {
        at: String,
        model: String,
        text: String,
        thinking: String,
        usage: Usage,
        error: Option<String>,
    },
    Tool(Box<ToolStep>),
    Note {
        at: String,
        tone: Tone,
        what: Noted,
        /// What was said with it, as it was said: an error, a message, a reason.
        detail: String,
    },
    /// The observer's steer.
    Steer {
        at: String,
        text: String,
    },
    /// A run settled.
    Ended {
        at: String,
        status: String,
        text: String,
        answer: String,
    },
}

/// What a note of the harness's is of, in its parts (decision D158): the board words it, and it
/// holds no sentence of its own.
#[derive(Clone, Debug, PartialEq)]
pub enum Noted {
    StoppedOnBoard,
    /// A message steered the run; `from` is the channel or module it came by.
    Steered {
        from: String,
    },
    FollowUp {
        from: String,
    },
    MemoriesAttached,
    /// An alert, at its level as the record says it, lowercased.
    Alert {
        level: String,
    },
    ApprovalAsked {
        tool: String,
    },
    ApprovalAnswered {
        approved: bool,
    },
    Retry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
    },
    CameThrough {
        attempts: u32,
    },
    GaveUp {
        attempts: u32,
    },
    Compacted {
        tokens_before: u64,
    },
    ModelChanged,
    Resumed {
        attempt: u32,
    },
    Recovered,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolStep {
    pub at: String,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    pub output: Option<String>,
    pub truncated: bool,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
}

impl Step {
    pub fn at(&self) -> &str {
        match self {
            Step::Prompt { at, .. }
            | Step::Said { at, .. }
            | Step::Note { at, .. }
            | Step::Steer { at, .. }
            | Step::Ended { at, .. } => at,
            Step::Tool(tool) => &tool.at,
        }
    }
}

/// Which records are a task's. Records come in log order, so a pulse is seen before what it causes.
pub struct Scope {
    task: String,
    from: String,
    pulses: HashSet<String>,
    /// The pulses its children's runs began with, which hang from its own: a delegated child keeps
    /// a story of its own.
    child_pulses: HashSet<String>,
    child_sessions: HashSet<String>,
}

impl Scope {
    pub fn new(tasks: &BTreeMap<TaskId, TaskRecord>, task: &TaskRecord) -> Scope {
        let children = || tasks.values().filter(|other| other.parent.as_ref() == Some(&task.id));
        Scope {
            task: task.id.0.clone(),
            from: begun(task).map(|at| (at - LEAD).to_rfc3339()).unwrap_or_default(),
            pulses: task.pulses.iter().map(|pulse| pulse.0.clone()).collect(),
            child_pulses: children().flat_map(|child| child.pulses.iter().map(|pulse| pulse.0.clone())).collect(),
            child_sessions: children()
                .map(|child| child.session_id.clone())
                .filter(|session| *session != task.session_id)
                .collect(),
        }
    }

    /// A line of the log, parsed when it is the task's: the others, most of any day, are told by
    /// their raw text.
    fn line(&mut self, line: &str) -> Option<Value> {
        let candidate = match raw_task(line) {
            Some(task) => task == self.task,
            None => raw_is_pulse(line) || raw_cause(line).is_some_and(|cause| self.pulses.contains(cause)),
        };
        let record: Value = candidate.then(|| serde_json::from_str(line).ok()).flatten()?;
        self.admits(&record).then_some(record)
    }

    /// Whether a record is the task's.
    fn admits(&mut self, record: &Value) -> bool {
        // The log's own format, so text order is time order.
        if record["ts"].as_str().is_none_or(|ts| ts < self.from.as_str()) {
            return false;
        }
        let named = record["taskId"].as_str().map(|task| task == self.task);
        let inside = if record["source"] == "pulse" {
            let id = record["payload"]["id"].as_str().unwrap_or_default();
            let caused = || record["payload"]["causation"].as_str().is_some_and(|cause| self.pulses.contains(cause));
            let inside =
                named.unwrap_or_else(|| self.pulses.contains(id) || (!self.child_pulses.contains(id) && caused()));
            if inside {
                self.pulses.insert(id.to_string());
            }
            inside
        } else {
            named.unwrap_or_else(|| record["cause"].as_str().is_some_and(|cause| self.pulses.contains(cause)))
        };
        // Written before records named their task, a child's hang from its parent's pulses too.
        inside && (named.is_some() || !self.child_sessions.contains(record["session"].as_str().unwrap_or_default()))
    }
}

fn begun(task: &TaskRecord) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&task.created).ok().map(|at| at.with_timezone(&Utc))
}

/// A task's story, and what its model calls spent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Story {
    pub steps: Vec<Step>,
    pub usage: Usage,
}

/// The story of `task` from the audit log, of which only its own records are parsed.
pub fn load(
    reads: &ReadCache,
    paths: &Paths,
    tasks: &BTreeMap<TaskId, TaskRecord>,
    task: &TaskRecord,
) -> std::io::Result<Story> {
    let days = begun(task).map_or(2, |at| (Utc::now() - at).num_days().max(0) as usize + 2);
    let mut scope = Scope::new(tasks, task);
    let from = scope.from.clone();
    let records = reads.load_window(&paths.audit(), days, &from, |line| scope.line(line))?;
    let mut teller = Teller::default();
    records.iter().for_each(|record| teller.record(record));
    Ok(teller.finish())
}

/// The story of `task` from `records` already read, which go back to `LEAD` before it began.
pub fn tell<'a>(
    tasks: &BTreeMap<TaskId, TaskRecord>,
    task: &TaskRecord,
    records: impl IntoIterator<Item = &'a Value>,
) -> Story {
    let mut scope = Scope::new(tasks, task);
    let mut teller = Teller::default();
    for record in records {
        if scope.admits(record) {
            teller.record(record);
        }
    }
    teller.finish()
}

/// A story being told, record by record.
#[derive(Default)]
struct Teller {
    story: Story,
    /// Where each tool call's step is.
    calls: HashMap<String, usize>,
    /// Notes about a tool call recorded before the call itself (an approval asked while the
    /// call's message was still on its way to the log).
    early: BTreeMap<String, Vec<Step>>,
}

impl Teller {
    fn finish(mut self) -> Story {
        self.story.steps.extend(self.early.into_values().flatten());
        self.story
    }

    fn push(&mut self, step: Step) {
        self.story.steps.push(step);
    }

    fn note(&mut self, at: &str, tone: Tone, what: Noted, detail: impl Into<String>) {
        self.push(Step::Note { at: at.into(), tone, what, detail: detail.into() });
    }

    /// The observer's steer, as it told the working agent (decisions D78, D129), when it said one.
    fn steer(&mut self, at: &str, said: Option<&str>) {
        if let Some(text) = said.filter(|say| !say.trim().is_empty()) {
            self.push(Step::Steer { at: at.into(), text: text.into() });
        }
    }

    fn tool(&mut self, call: &Value) -> Option<&mut ToolStep> {
        match self.calls.get(call.as_str()?).map(|index| &mut self.story.steps[*index]) {
            Some(Step::Tool(tool)) => Some(tool),
            _ => None,
        }
    }

    fn record(&mut self, record: &Value) {
        let at = record["ts"].as_str().unwrap_or_default();
        let payload = &record["payload"];
        match record["source"].as_str().unwrap_or_default() {
            "pulse" => self.pulse(at, payload),
            // The observer's steer, as its own audit record says it (decision D129).
            "thinking" => self.steer(at, payload["observed"]["steer"].as_str()),
            "agent" if payload["type"] == "message_end" => {
                let message = &payload["message"];
                match message["role"].as_str().unwrap_or_default() {
                    "assistant" => self.said(at, message),
                    "toolResult" => self.result(message),
                    _ => {}
                }
                self.place_early();
            }
            "approval" => self.approval(at, payload),
            "harness" => self.harness(at, payload),
            "alert" => self.alert(at, payload),
            "board" if payload["stop"] == true => {
                self.note(at, Tone::Warning, Noted::StoppedOnBoard, "");
            }
            _ => {}
        }
    }

    fn pulse(&mut self, at: &str, payload: &Value) {
        let inner = &payload["payload"];
        let from = payload["source"]["channel"].as_str().or(payload["source"]["module"].as_str()).unwrap_or_default();
        let text = inner["text"].as_str().unwrap_or_default();
        match inner["kind"].as_str().unwrap_or_default() {
            "userMessage" | "delegated" if inner["delivery"] == "steer" => {
                self.note(at, Tone::Plain, Noted::Steered { from: from.into() }, text);
            }
            "userMessage" | "delegated" if inner["delivery"] == "followUp" => {
                self.note(at, Tone::Plain, Noted::FollowUp { from: from.into() }, text);
            }
            "userMessage" | "delegated" => {
                self.push(Step::Prompt { at: at.into(), text: text.into(), from: from.into() });
            }
            "runSettled" => {
                let status = &inner["status"];
                self.push(Step::Ended {
                    at: at.into(),
                    status: status["kind"].as_str().unwrap_or_default().into(),
                    text: status["text"].as_str().unwrap_or_default().into(),
                    answer: inner["answer"].as_str().unwrap_or_default().into(),
                });
            }
            "toolFinished" => {
                if let Some(tool) = self.tool(&inner["callId"]) {
                    tool.duration_ms = inner["durationMs"].as_u64();
                }
            }
            // Older logs: the observer's steer as a pulse of its own (before decision D129).
            "thought" => self.steer(at, inner["thought"]["say"].as_str()),
            "memoryValve" if inner["decision"]["attached"].as_array().is_some_and(|all| !all.is_empty()) => {
                self.note(at, Tone::Plain, Noted::MemoriesAttached, compact(&inner["decision"]));
            }
            _ => {}
        }
    }

    fn alert(&mut self, at: &str, alert: &Value) {
        let (Some(level), Some(message)) = (alert["level"].as_str(), alert["message"].as_str()) else { return };
        let level = level.to_lowercase();
        let tone = if level == "error" { Tone::Bad } else { Tone::Warning };
        self.note(at, tone, Noted::Alert { level }, message);
    }

    fn said(&mut self, at: &str, message: &Value) {
        // Split the way the provider bills it (decision D121).
        let usage = Usage::of_message(&message["usage"]);
        self.story.usage.add(&usage);
        let (mut text, mut thinking, mut tools) = (Vec::new(), Vec::new(), Vec::new());
        for block in message["content"].as_array().into_iter().flatten() {
            match block["type"].as_str().unwrap_or_default() {
                "text" => text.extend(block["text"].as_str()),
                "thinking" => thinking.extend(block["thinking"].as_str()),
                "toolCall" => tools.push(block),
                _ => {}
            }
        }
        let stop = message["stopReason"].as_str().unwrap_or_default();
        let error =
            matches!(stop, "error" | "aborted").then(|| message["errorMessage"].as_str().unwrap_or(stop).to_string());
        let (text, thinking) = (text.join("\n\n"), thinking.join("\n\n"));
        if !text.trim().is_empty() || !thinking.trim().is_empty() || error.is_some() || tools.is_empty() {
            let model = message["model"].as_str().unwrap_or_default().into();
            self.push(Step::Said { at: at.into(), model, text, thinking, usage, error });
        }
        for call in tools {
            let call_id = call["id"].as_str().unwrap_or_default().to_string();
            self.calls.insert(call_id.clone(), self.story.steps.len());
            self.push(Step::Tool(Box::new(ToolStep {
                at: at.into(),
                call_id,
                name: call["name"].as_str().unwrap_or_default().into(),
                arguments: call["arguments"].clone(),
                output: None,
                truncated: false,
                is_error: false,
                duration_ms: None,
            })));
        }
    }

    fn result(&mut self, message: &Value) {
        let Some(tool) = self.tool(&message["toolCallId"]) else { return };
        let mut text = text_of(&message["content"]);
        if text.len() > OUTPUT_LIMIT {
            text.truncate(text.floor_char_boundary(OUTPUT_LIMIT));
            tool.truncated = true;
        }
        tool.output = Some(text);
        tool.is_error = message["isError"] == true;
    }

    /// An approval asked or answered: after the call it is about when that is known, else once it
    /// is.
    fn approval(&mut self, at: &str, payload: &Value) {
        let (about, tone, what, detail) = if let Some(request) = payload.get("request") {
            let said = |key: &str| request[key].as_str().unwrap_or_default();
            let what = Noted::ApprovalAsked { tool: said("tool").into() };
            (request, Tone::Warning, what, format!("{} — {}", said("summary"), said("reason")))
        } else if let Some(decision) = payload.get("decision") {
            let approved = decision["approved"] == true;
            let tone = if approved { Tone::Good } else { Tone::Bad };
            let note = decision["note"].as_str().unwrap_or_default().to_string();
            (decision, tone, Noted::ApprovalAnswered { approved }, note)
        } else {
            return;
        };
        let step = Step::Note { at: at.into(), tone, what, detail };
        let call = about["callId"].as_str().unwrap_or_default();
        if call.is_empty() || self.calls.contains_key(call) {
            self.push(step);
        } else {
            self.early.entry(call.to_string()).or_default().push(step);
        }
    }

    /// Put the notes that came before their call behind it, now that the call is there.
    fn place_early(&mut self) {
        let here: Vec<String> = self.early.keys().filter(|call| self.calls.contains_key(*call)).cloned().collect();
        for call in here {
            let notes = self.early.remove(&call).unwrap_or_default();
            let (at, inserted) = (self.calls[&call] + 1, notes.len());
            self.story.steps.splice(at..at, notes);
            // Steps after the insert moved by as many as went in; so did the calls among them.
            for index in self.calls.values_mut().filter(|index| **index >= at) {
                *index += inserted;
            }
        }
    }

    fn harness(&mut self, at: &str, payload: &Value) {
        if let Some(retry) = payload.get("retry") {
            let count = |key: &str| retry[key].as_u64().unwrap_or_default() as u32;
            let attempt = count("attempt");
            let error = retry["errorMessage"].as_str().or(retry["finalError"].as_str()).unwrap_or_default();
            match retry["type"].as_str().unwrap_or_default() {
                "auto_retry_start" | "summarization_retry_scheduled" => {
                    let delay_ms = retry["delayMs"].as_f64().unwrap_or_default().max(0.0) as u64;
                    let what = Noted::Retry { attempt, max_attempts: count("maxAttempts"), delay_ms };
                    self.note(at, Tone::Warning, what, error);
                }
                "auto_retry_end" if retry["success"] == true => {
                    self.note(at, Tone::Good, Noted::CameThrough { attempts: attempt }, "");
                }
                "auto_retry_end" => self.note(at, Tone::Bad, Noted::GaveUp { attempts: attempt }, error),
                _ => {}
            }
        } else if let Some(compaction) = payload.get("compaction") {
            let what = Noted::Compacted { tokens_before: compaction["tokensBefore"].as_u64().unwrap_or_default() };
            self.note(at, Tone::Plain, what, compaction["reason"].as_str().unwrap_or_default());
        } else if let Some(model) = payload["modelChange"].as_str() {
            self.note(at, Tone::Plain, Noted::ModelChanged, model);
        } else if payload.get("taskResumed").is_some() {
            let attempt = payload["attempt"].as_u64().unwrap_or_default() as u32;
            self.note(at, Tone::Warning, Noted::Resumed { attempt }, "");
        } else if let Some(recovery) = payload.get("contextRecovery") {
            self.note(at, Tone::Warning, Noted::Recovered, compact(recovery));
        }
    }
}

/// A value in a line.
pub fn compact(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.chars().take(300).collect()
}
