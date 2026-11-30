//! Causal traces (decision D107): one piece of work followed across the planes, stitched from
//! what they keep on disk, with what is in flight now laid over it. Read-only.
//!
//! The links, all already written by the planes: a user's chat turn names the activations its
//! signals became; a task names the activation that started it (`spawned_by_activation`) and the
//! task it works for (`parent`); a review activation names the tasks it settled in its trigger;
//! a stimulus turn names the activation that asked for it; and a `direct` task's answer
//! (decision D105) is a stimulus matched to its line in the decision journal. Whatever has no
//! link above it starts a trace of its own, and the trace is called by that root's id (`c-…`,
//! `a-…`, `t-…`), which is URL-safe as it is.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use chrono::{DateTime, Utc};
use nypi_board_proto::{ChatTurn, PlaneLive, SpanPayload, TraceDetail, TraceList, TraceSpan, TraceSummary, Usage};
use nypi_core::chat::TurnRecord;
use nypi_core::config::{Paths, Settings};
use nypi_core::ledger::{self, Ledger, TaskId, TaskRecord, TaskState};
use nypi_core::principal::{self, ActivationEvent, ActivationLine, Decision, DecisionJournal, Settled, Trigger};
use serde_json::Value;

/// A trace longer than this from start to end is `slow`.
const SLOW_MS: i64 = 30_000;
/// A trace whose cache hit is under this is `low_cache`.
const LOW_CACHE_PCT: f64 = 50.0;
/// A tool's output, as the inspector shows it.
const OUTPUT_CHARS: usize = 4000;
/// How long before its journal line a direct task's stimulus turn may have been logged.
const DELIVERY_SLACK_MS: i64 = 5_000;
/// How far back `/api/trace/:id` reads, at most.
const DETAIL_DAYS: i64 = 30;

/// What `/api/traces` was asked for.
#[derive(Clone, Debug, Default)]
pub struct TraceQuery {
    pub hours: u32,
    pub q: Option<String>,
    pub origin: Option<String>,
    pub status: Option<String>,
    pub anomaly: Option<String>,
    pub turn: Option<String>,
    pub limit: usize,
}

impl TraceQuery {
    pub fn from_query(query: &str) -> TraceQuery {
        let get = |key: &str| {
            super::web::pairs(query).into_iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
        };
        TraceQuery {
            hours: get("hours").and_then(|n| n.parse().ok()).unwrap_or(72),
            q: get("q"),
            origin: get("origin"),
            status: get("status"),
            anomaly: get("anomaly"),
            turn: get("turn"),
            limit: get("limit").and_then(|n| n.parse().ok()).unwrap_or(120),
        }
    }

    fn admits(&self, summary: &TraceSummary, text: &str) -> bool {
        let q = self.q.as_ref().is_none_or(|q| text.contains(&q.to_lowercase()));
        let origin = self.origin.as_ref().is_none_or(|origin| match origin.as_str() {
            // Everything no user turn began.
            "autonomous" => summary.origin != "user",
            origin => summary.origin == origin,
        });
        let status = self.status.as_ref().is_none_or(|status| summary.status == *status);
        let turn = self.turn.as_ref().is_none_or(|turn| summary.turn_ids.contains(turn));
        let anomaly = self.anomaly.as_ref().is_none_or(|anomaly| match anomaly.as_str() {
            "error" => summary.has_error || summary.status == "error",
            "retry" => summary.has_retry,
            "slow" => summary.slow,
            "low_cache" | "lowCache" => summary.cache_hit_pct.is_some_and(|pct| pct < LOW_CACHE_PCT),
            "unchecked" => summary.unchecked_change,
            "running" => summary.status == "running",
            _ => true,
        });
        q && origin && status && turn && anomaly
    }
}

/// `/api/traces`: the traces with anything in the last `hours`, newest first.
pub fn list(paths: &Paths, _settings: &Settings, ask: &TraceQuery, live: &[PlaneLive]) -> TraceList {
    let now = Utc::now().timestamp_millis();
    let cutoff = now - i64::from(ask.hours.clamp(1, 24 * 90)) * 3_600_000;
    let store = Store::open(paths, now, cutoff);
    let audit = audit_since(paths, now, cutoff);
    let built = Built::new(&store, &audit, &[], cutoff, live, false);
    let mut traces: Vec<(TraceSummary, String)> = built
        .traces()
        .into_iter()
        .filter(|trace| trace.end >= cutoff)
        .map(|trace| (trace.summary, trace.text))
        .collect();
    traces.extend(built.live_traces().into_iter().map(|trace| (trace.summary, trace.text)));
    traces.retain(|(summary, text)| ask.admits(summary, text));
    traces.sort_by(|a, b| b.0.started_at.cmp(&a.0.started_at));
    let total = traces.len() as u32;
    traces.truncate(ask.limit.max(1));
    TraceList { traces: traces.into_iter().map(|(summary, _)| summary).collect(), total }
}

/// `/api/trace/:id`: the trace `id` names, or the one a turn, activation, or task of it is in.
pub fn detail(paths: &Paths, _settings: &Settings, id: &str, live: &[PlaneLive]) -> Option<TraceDetail> {
    let now = Utc::now().timestamp_millis();
    let floor = now - DETAIL_DAYS * 86_400_000;
    let store = Store::open(paths, now, floor);
    // Read from a little before the thing named, so the trace it starts is whole; the audit log
    // once, for the spans and for every task's story.
    let from = store.time_of(id).map_or(now - 7 * 86_400_000, |at| at - 60_000).max(floor);
    // Whole records, as the spans and stories read them, but only from the trace's start on.
    let records = super::audit_cache::load_window(
        &paths.audit(),
        ((now - from).max(0) / 86_400_000) as usize + 2,
        &rfc(from),
        super::audit_cache::parse,
    );
    let audit = scan(&records, from);
    let built = Built::new(&store, &audit, &records, from, live, true);
    if let Some(trace) = built.live_traces().into_iter().find(|trace| trace.summary.id == id) {
        return Some(TraceDetail { summary: trace.summary, spans: trace.spans });
    }
    let node = store.node_of(id)?;
    let root = store.root_of(&node);
    let trace = built.trace(&root)?;
    Some(TraceDetail { summary: trace.summary, spans: trace.spans })
}

/// Put each turn's trace on it, for the conversation's trace cards.
pub fn attach(paths: &Paths, _settings: &Settings, turns: &mut [ChatTurn]) {
    let Some(earliest) = turns.iter().filter_map(|turn| ms_of(&turn.at)).min() else { return };
    let now = Utc::now().timestamp_millis();
    let store = Store::open(paths, now, earliest - 86_400_000);
    for turn in turns.iter_mut() {
        if let Some(&index) = store.turn_index.get(&turn.turn_id) {
            turn.trace_id = Some(store.trace_id(&store.root_of(&Node::Turn(index))));
        }
    }
}

/// The trace of tasks and activations, for the Brain view's links. Built once, asked many times.
pub(super) struct Roots<'p>(Store<'p>);

impl<'p> Roots<'p> {
    pub(super) fn open(paths: &'p Paths, from: i64) -> Roots<'p> {
        Roots(Store::open(paths, Utc::now().timestamp_millis(), from))
    }

    pub(super) fn of_task(&self, id: &str) -> Option<String> {
        let node = Node::Task(id.to_string());
        self.0.tasks.contains_key(&TaskId(id.to_string())).then(|| self.0.trace_id(&self.0.root_of(&node)))
    }

    pub(super) fn of_activation(&self, id: &str) -> Option<String> {
        let node = Node::Act(id.to_string());
        self.0.act(id).map(|_| self.0.trace_id(&self.0.root_of(&node)))
    }
}

// ---------------------------------------------------------------------------------------------
// Times.

pub(super) fn ms_of(at: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(at).ok().map(|at| at.timestamp_millis())
}

pub(super) fn rfc(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339()
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    format!("{}…", text.chars().take(limit).collect::<String>())
}

fn one_line(text: &str, limit: usize) -> String {
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), limit)
}

// ---------------------------------------------------------------------------------------------
// The workers' audit log, read once per answer.

/// One model call of a worker's, from its `message_end`.
pub(super) struct ModelCall {
    pub at: i64,
    pub cause: String,
    pub session: String,
    pub model: String,
    pub usage: Usage,
    pub error: bool,
    /// From the message's own time to its end, when the message has one.
    pub latency_ms: Option<u64>,
}

/// One tool call of a worker's: asked in a model call, finished by its result.
pub(super) struct ToolUse {
    pub at: i64,
    pub cause: String,
    pub session: String,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    pub duration_ms: Option<u64>,
    pub ended: Option<i64>,
    pub output: Option<String>,
    pub is_error: bool,
    pub timed_out: bool,
}

pub(super) enum Note {
    Retry { attempt: u32, max_attempts: u32, delay_ms: u64, error: String },
    RetryEnd { attempt: u32, success: bool, error: String },
    Compaction { reason: String, tokens_before: u64 },
    Approval { tool: String, summary: String, decided: Option<(i64, bool, String)> },
}

/// Something the harness did: a retry, a compaction, an approval asked.
pub(super) struct HarnessNote {
    pub at: i64,
    pub cause: String,
    pub session: String,
    /// `worker`, `chat`, or `principal`, by the source that wrote it.
    pub plane: &'static str,
    /// The activation a Principal's retry was of.
    pub activation: Option<String>,
    pub note: Note,
}

#[derive(Default)]
pub(super) struct AuditScan {
    pub calls: Vec<ModelCall>,
    pub tools: Vec<ToolUse>,
    pub harness: Vec<HarnessNote>,
    /// Every pulse, in log order: its id and the pulse that caused it.
    pulses: Vec<(String, Option<String>)>,
    /// The approval reviewer's decisions, and the fabric's finished calls (decision D111).
    pub guardian_auto_approved: u32,
    pub guardian_escalated: u32,
    pub fabric_calls: u32,
    pub fabric_errors: u32,
}

fn audit_since(paths: &Paths, now: i64, since: i64) -> AuditScan {
    let days = ((now - since).max(0) / 86_400_000) as usize + 2;
    let files = super::audit_cache::load(&paths.audit(), days);
    scan(files.iter().flat_map(|file| file.iter()), since)
}

fn u32_of(value: &Value) -> u32 {
    value.as_u64().unwrap_or(0) as u32
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        content => content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Usage as a provider message carries it.
pub(super) fn usage_of(usage: &Value) -> Usage {
    Usage {
        input_tokens: usage["input"].as_u64().unwrap_or(0),
        cache_read_tokens: usage["cacheRead"].as_u64().unwrap_or(0),
        cache_write_tokens: usage["cacheWrite"].as_u64().unwrap_or(0),
        output_tokens: usage["output"].as_u64().unwrap_or(0),
        cost: usage["cost"]["total"].as_f64().unwrap_or(0.0),
    }
}

/// The workers' model and tool calls since `since`, and what the harness did around every
/// plane's. Chat's own agent events (source `chat`) are left out: its turn log has them.
pub(super) fn scan<'a>(records: impl IntoIterator<Item = &'a Value>, since: i64) -> AuditScan {
    let mut audit = AuditScan::default();
    let mut tool_at: HashMap<String, usize> = HashMap::new();
    let mut approval_at: HashMap<String, usize> = HashMap::new();
    let mut durations: HashMap<String, u64> = HashMap::new();
    for record in records {
        let Some(at) = record["ts"].as_str().and_then(ms_of) else { continue };
        let payload = &record["payload"];
        let source = record["source"].as_str().unwrap_or_default();
        if source == "pulse" {
            if let Some(id) = payload["id"].as_str() {
                audit.pulses.push((id.to_string(), payload["causation"].as_str().map(str::to_string)));
            }
            let inner = &payload["payload"];
            if inner["kind"] == "toolFinished"
                && let (Some(call), Some(ms)) = (inner["callId"].as_str(), inner["durationMs"].as_u64())
            {
                durations.insert(call.to_string(), ms);
            }
            continue;
        }
        if at < since {
            continue;
        }
        let cause = record["cause"].as_str().unwrap_or_default().to_string();
        let session = record["session"].as_str().unwrap_or_default().to_string();
        if source == "approval" && payload["stage"] == "guardian" {
            if payload["autoApproved"] == true {
                audit.guardian_auto_approved += 1;
            } else {
                audit.guardian_escalated += 1;
            }
        }
        if source == "fabric" && payload["result"].is_object() {
            audit.fabric_calls += 1;
            audit.fabric_errors += u32::from(payload["result"]["isError"] == true);
        }
        match source {
            "agent" if payload["type"] == "message_end" => {
                let message = &payload["message"];
                match message["role"].as_str().unwrap_or_default() {
                    "assistant" => {
                        let stop = message["stopReason"].as_str().unwrap_or_default();
                        let started = message["timestamp"].as_i64().filter(|started| *started > 0 && *started <= at);
                        let model = match (message["provider"].as_str(), message["model"].as_str()) {
                            (Some(provider), Some(model)) if !provider.is_empty() => format!("{provider}/{model}"),
                            (_, Some(model)) => model.to_string(),
                            _ => String::new(),
                        };
                        audit.calls.push(ModelCall {
                            at,
                            cause: cause.clone(),
                            session: session.clone(),
                            model,
                            usage: usage_of(&message["usage"]),
                            error: stop == "error",
                            latency_ms: started.map(|started| (at - started) as u64).filter(|ms| *ms < 3_600_000),
                        });
                        for block in message["content"].as_array().into_iter().flatten() {
                            if block["type"] != "toolCall" {
                                continue;
                            }
                            let call_id = block["id"].as_str().unwrap_or_default().to_string();
                            tool_at.insert(call_id.clone(), audit.tools.len());
                            audit.tools.push(ToolUse {
                                at,
                                cause: cause.clone(),
                                session: session.clone(),
                                call_id,
                                name: block["name"].as_str().unwrap_or_default().to_string(),
                                arguments: block["arguments"].clone(),
                                duration_ms: None,
                                ended: None,
                                output: None,
                                is_error: false,
                                timed_out: false,
                            });
                        }
                    }
                    "toolResult" => {
                        let call = message["toolCallId"].as_str().unwrap_or_default();
                        if let Some(&index) = tool_at.get(call) {
                            let tool = &mut audit.tools[index];
                            let output = text_of(&message["content"]);
                            tool.timed_out = output.to_lowercase().contains("timed out");
                            tool.output = Some(output);
                            tool.is_error = message["isError"] == true;
                            tool.ended = Some(at);
                        }
                    }
                    _ => {}
                }
            }
            "harness" | "chat" | "principal" if payload["retry"].is_object() => {
                let retry = &payload["retry"];
                let error = retry["errorMessage"].as_str().or(retry["finalError"].as_str()).unwrap_or_default();
                let note = match retry["type"].as_str().unwrap_or_default() {
                    "auto_retry_start" | "summarization_retry_scheduled" => Note::Retry {
                        attempt: u32_of(&retry["attempt"]),
                        max_attempts: u32_of(&retry["maxAttempts"]),
                        delay_ms: retry["delayMs"].as_u64().unwrap_or(0),
                        error: error.to_string(),
                    },
                    "auto_retry_end" => Note::RetryEnd {
                        attempt: u32_of(&retry["attempt"]),
                        success: retry["success"] == true,
                        error: error.to_string(),
                    },
                    _ => continue,
                };
                let plane = match source {
                    "chat" => "chat",
                    "principal" => "principal",
                    _ => "worker",
                };
                let activation = payload["activation"].as_str().map(str::to_string);
                audit.harness.push(HarnessNote { at, cause, session, plane, activation, note });
            }
            "harness" if payload["compaction"].is_object() => {
                let compaction = &payload["compaction"];
                audit.harness.push(HarnessNote {
                    at,
                    cause,
                    session,
                    plane: "worker",
                    activation: None,
                    note: Note::Compaction {
                        reason: compaction["reason"].as_str().unwrap_or_default().to_string(),
                        tokens_before: compaction["tokensBefore"].as_u64().unwrap_or(0),
                    },
                });
            }
            "approval" => {
                if let Some(request) = payload.get("request").filter(|request| request.is_object()) {
                    let call = request["callId"].as_str().unwrap_or_default().to_string();
                    approval_at.insert(call, audit.harness.len());
                    audit.harness.push(HarnessNote {
                        at,
                        cause,
                        session,
                        plane: "worker",
                        activation: None,
                        note: Note::Approval {
                            tool: request["tool"].as_str().unwrap_or_default().to_string(),
                            summary: request["summary"].as_str().unwrap_or_default().to_string(),
                            decided: None,
                        },
                    });
                } else if let Some(decision) = payload.get("decision").filter(|decision| decision.is_object()) {
                    let call = decision["callId"].as_str().unwrap_or_default();
                    if let Some(&index) = approval_at.get(call)
                        && let Note::Approval { decided, .. } = &mut audit.harness[index].note
                    {
                        let note = decision["note"].as_str().unwrap_or_default().to_string();
                        *decided = Some((at, decision["approved"] == true, note));
                    }
                }
            }
            _ => {}
        }
    }
    for tool in &mut audit.tools {
        tool.duration_ms = durations.get(&tool.call_id).copied().or(tool.ended.map(|ended| (ended - tool.at) as u64));
    }
    audit
}

/// What the workers' records say of each task, by the pulses they hang from.
#[derive(Default)]
struct Work {
    usage: Usage,
    model: String,
    error: bool,
    tools: Vec<usize>,
    harness: Vec<usize>,
}

/// Which task each record of the audit log is of: by its cause, the pulse its run hangs from
/// (and every pulse that pulse led to), or by its session when that is a child task's own.
fn assign(audit: &AuditScan, tasks: &BTreeMap<TaskId, TaskRecord>) -> HashMap<String, Work> {
    let mut by_pulse: HashMap<String, String> = HashMap::new();
    for task in tasks.values() {
        if let Some(pulse) = &task.pulse {
            by_pulse.insert(pulse.0.clone(), task.id.0.clone());
        }
    }
    for (id, causation) in &audit.pulses {
        if by_pulse.contains_key(id) {
            continue;
        }
        if let Some(task) = causation.as_ref().and_then(|cause| by_pulse.get(cause)).cloned() {
            by_pulse.insert(id.clone(), task);
        }
    }
    let mut by_session: HashMap<&str, Vec<&TaskRecord>> = HashMap::new();
    for task in tasks.values() {
        by_session.entry(task.session_id.as_str()).or_default().push(task);
    }
    for list in by_session.values_mut() {
        list.sort_by(|a, b| a.created.cmp(&b.created));
    }
    let task_of = |cause: &str, session: &str, at: i64| -> Option<String> {
        let by_cause = by_pulse.get(cause).cloned();
        // A delegated child runs in a session of its own, under its parent's pulses.
        let own = by_cause.as_ref().and_then(|id| tasks.get(&TaskId(id.clone()))).map(|task| task.session_id.as_str());
        if by_cause.is_some() && (own == Some(session) || session.is_empty()) {
            return by_cause;
        }
        let in_session = by_session.get(session).and_then(|list| {
            list.iter().rev().find(|task| ms_of(&task.created).is_some_and(|created| created <= at + 60_000))
        });
        in_session.map(|task| task.id.0.clone()).or(by_cause)
    };
    let mut work: HashMap<String, Work> = HashMap::new();
    for call in &audit.calls {
        if let Some(task) = task_of(&call.cause, &call.session, call.at) {
            let entry = work.entry(task).or_default();
            entry.usage.add(&call.usage);
            entry.error |= call.error;
            if !call.model.is_empty() {
                entry.model = call.model.clone();
            }
        }
    }
    for (index, tool) in audit.tools.iter().enumerate() {
        if let Some(task) = task_of(&tool.cause, &tool.session, tool.at) {
            work.entry(task).or_default().tools.push(index);
        }
    }
    for (index, note) in audit.harness.iter().enumerate().filter(|(_, note)| note.plane == "worker") {
        if let Some(task) = task_of(&note.cause, &note.session, note.at) {
            work.entry(task).or_default().harness.push(index);
        }
    }
    work
}

// ---------------------------------------------------------------------------------------------
// Activations.

/// One activation's story, read from its log once.
pub(super) struct Act {
    pub id: String,
    pub created: i64,
    pub priority: String,
    pub kind: String,
    pub topic: String,
    pub trigger: Option<Trigger>,
    pub finished: Option<i64>,
    pub last: i64,
    pub usage: Usage,
    pub model: String,
    pub error: bool,
    pub events: Vec<ActivationEvent>,
}

fn event_at(event: &ActivationEvent) -> &str {
    match event {
        ActivationEvent::Created { at, .. }
        | ActivationEvent::Started { at }
        | ActivationEvent::AssistantTurn { at, .. }
        | ActivationEvent::ToolResult { at, .. }
        | ActivationEvent::Joined { at, .. }
        | ActivationEvent::Suspended { at, .. }
        | ActivationEvent::Resumed { at, .. }
        | ActivationEvent::StimulatedChat { at, .. }
        | ActivationEvent::Nudged { at, .. }
        | ActivationEvent::Briefed { at, .. }
        | ActivationEvent::Finished { at, .. } => at,
    }
}

pub(super) fn trigger_kind(trigger: &Trigger) -> String {
    serde_json::to_value(trigger).ok().and_then(|value| value["kind"].as_str().map(str::to_string)).unwrap_or_default()
}

impl Act {
    pub(super) fn of(id: &str, events: Vec<ActivationEvent>) -> Option<Act> {
        let first = events.first().and_then(|event| ms_of(event_at(event)))?;
        let mut act = Act {
            id: id.to_string(),
            created: first,
            priority: String::new(),
            kind: String::new(),
            topic: String::new(),
            trigger: None,
            finished: None,
            last: first,
            usage: Usage::default(),
            model: String::new(),
            error: false,
            events: Vec::new(),
        };
        let mut finished_usage = Usage::default();
        for event in &events {
            if let Some(at) = ms_of(event_at(event)) {
                act.last = act.last.max(at);
            }
            match event {
                ActivationEvent::Created { at, priority, topic, trigger } => {
                    act.created = ms_of(at).unwrap_or(first);
                    act.priority = priority.label().to_string();
                    // A fired schedule is named by what it asks: activations logged before named it
                    // by the scheduler's note in front of it.
                    act.topic = match &**trigger {
                        Trigger::SchedulePrompt { .. } => trigger.topic(),
                        _ => topic.clone(),
                    };
                    act.kind = trigger_kind(trigger);
                    act.trigger = Some((**trigger).clone());
                }
                ActivationEvent::AssistantTurn {
                    stop_reason,
                    model,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    cost,
                    ..
                } => {
                    act.usage.add(&Usage {
                        input_tokens: *input_tokens,
                        cache_read_tokens: *cache_read_tokens,
                        cache_write_tokens: *cache_write_tokens,
                        output_tokens: *output_tokens,
                        cost: *cost,
                    });
                    act.error = stop_reason == "error";
                    if !model.is_empty() {
                        act.model = model.clone();
                    }
                }
                ActivationEvent::Finished {
                    at,
                    cost,
                    model,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    ..
                } => {
                    act.finished = ms_of(at);
                    finished_usage = Usage {
                        input_tokens: *input_tokens,
                        cache_read_tokens: *cache_read_tokens,
                        cache_write_tokens: *cache_write_tokens,
                        output_tokens: *output_tokens,
                        cost: *cost,
                    };
                    if act.model.is_empty() {
                        act.model = model.clone();
                    }
                }
                _ => {}
            }
        }
        // Logs before D107 keep the spending only on the end, and only the cost of it.
        let tokens = act.usage.input_tokens + act.usage.cache_read_tokens + act.usage.output_tokens;
        if tokens == 0 {
            let cost = act.usage.cost;
            act.usage = finished_usage;
            if act.usage.cost == 0.0 {
                act.usage.cost = cost;
            }
        } else if act.usage.cost == 0.0 {
            act.usage.cost = finished_usage.cost;
        }
        act.events = events;
        Some(act)
    }

    /// The tasks (the pool's names for them) it sent back.
    fn sent_back(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                ActivationEvent::ToolResult { tool, arguments, is_error: false, .. } if tool == "continue_task" => {
                    arguments["task_id"].as_str().map(|task| task.trim().to_string())
                }
                _ => None,
            })
            .collect()
    }

    fn is_review(&self) -> bool {
        matches!(self.trigger, Some(Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. }))
    }
}

// ---------------------------------------------------------------------------------------------
// The store of what links what.

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Node {
    Turn(usize),
    Act(String),
    Task(String),
}

struct Store<'p> {
    paths: &'p Paths,
    now: i64,
    turns: Vec<TurnRecord>,
    turn_index: HashMap<String, usize>,
    /// The turn whose signal became each activation.
    signalled: HashMap<String, usize>,
    /// A user's activation that joined one already running, and that one (decision D84).
    joined: HashMap<String, String>,
    lines: Vec<ActivationLine>,
    tasks: BTreeMap<TaskId, TaskRecord>,
    decisions: Vec<Decision>,
    /// A stimulus turn that carried a `direct` task's answer, and the journal's line of it.
    delivered: HashMap<usize, usize>,
    acts: RefCell<HashMap<String, Option<Rc<Act>>>>,
    /// The activations whose process says they run now.
    alive: HashSet<String>,
    /// The activation the Principal is on now (not set aside or waiting).
    active: Option<String>,
}

fn turn_end(turn: &TurnRecord) -> i64 {
    ms_of(&turn.at).unwrap_or(0)
}

fn turn_start(turn: &TurnRecord) -> i64 {
    turn_end(turn) - turn.duration_ms as i64
}

impl<'p> Store<'p> {
    /// Everything that links, with direct deliveries matched from `from` on.
    fn open(paths: &'p Paths, now: i64, from: i64) -> Store<'p> {
        let turns = nypi_core::chat::read_turns(paths);
        let turn_index = turns.iter().enumerate().map(|(index, turn)| (turn.turn_id.clone(), index)).collect();
        let mut signalled = HashMap::new();
        for (index, turn) in turns.iter().enumerate() {
            for signal in &turn.signals_fired {
                signalled.entry(signal.activation_id.clone()).or_insert(index);
            }
        }
        let lines = principal::activation_lines(paths);
        let joined = lines
            .iter()
            .filter(|line| line.state == "joined" && line.kind == "userSignal" && !line.summary.is_empty())
            .map(|line| (line.id.clone(), line.summary.clone()))
            .collect();
        let active = principal::saved_status(paths).and_then(|saved| saved.status.active.map(|view| view.id));
        let alive = principal::saved_status(paths)
            .map(|saved| {
                let status = saved.status;
                status
                    .active
                    .iter()
                    .chain(&status.suspended)
                    .chain(&status.queued)
                    .map(|view| view.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut store = Store {
            paths,
            now,
            turns,
            turn_index,
            signalled,
            joined,
            lines,
            tasks: Ledger::new(paths.ledger()).load(),
            decisions: DecisionJournal::new(paths).load(),
            delivered: HashMap::new(),
            acts: RefCell::default(),
            alive,
            active,
        };
        store.match_deliveries(from);
        store
    }

    /// Each `direct` task's answer (decision D105): the stimulus turn for the activation above
    /// the task, about its headline, logged next after its journal line.
    fn match_deliveries(&mut self, from: i64) {
        for (line, decision) in self.decisions.iter().enumerate() {
            if decision.disposition != "delivered_direct" {
                continue;
            }
            let Some(at) = ms_of(&decision.at).filter(|at| *at >= from - DELIVERY_SLACK_MS) else { continue };
            let Some(task) = decision.tasks_touched.first() else { continue };
            let activation = self
                .tasks
                .get(&TaskId(task.clone()))
                .and_then(|task| task.spawned_by_activation.clone())
                .unwrap_or_else(|| decision.activation_id.clone());
            let turn = self
                .turns
                .iter()
                .enumerate()
                .filter(|(index, turn)| {
                    let Some(stimulus) = &turn.stimulus else { return false };
                    turn.origin == "principalStimulus"
                        && !self.delivered.contains_key(index)
                        && stimulus.activation == activation
                        && turn_end(turn) >= at - DELIVERY_SLACK_MS
                        && (stimulus.headline.is_empty() || decision.topic.contains(&stimulus.headline))
                })
                .min_by_key(|(_, turn)| turn_end(turn))
                .map(|(index, _)| index);
            if let Some(turn) = turn {
                self.delivered.insert(turn, line);
            }
        }
    }

    fn act(&self, id: &str) -> Option<Rc<Act>> {
        if let Some(known) = self.acts.borrow().get(id) {
            return known.clone();
        }
        let act = Act::of(id, principal::read_activation(self.paths, id)).map(Rc::new);
        self.acts.borrow_mut().insert(id.to_string(), act.clone());
        act
    }

    fn task(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.get(&TaskId(id.to_string()))
    }

    fn settled_task(&self, settled: &Settled) -> Option<Node> {
        [&settled.ledger_task, &settled.task]
            .into_iter()
            .find(|id| self.task(id).is_some())
            .map(|id| Node::Task(id.clone()))
    }

    fn parent(&self, node: &Node) -> Option<Node> {
        match node {
            Node::Turn(index) => {
                let turn = &self.turns[*index];
                if turn.origin == "principalStimulus" {
                    if let Some(&line) = self.delivered.get(index)
                        && let Some(task) = self.decisions[line].tasks_touched.first()
                        && self.task(task).is_some()
                    {
                        return Some(Node::Task(task.clone()));
                    }
                    let id = &turn.stimulus.as_ref()?.activation;
                    return self.act(id).map(|_| Node::Act(id.clone()));
                }
                // A lookup follows the reply that promised it (decision D114): one trace.
                if let Some(parent) = turn.parent_turn_id.as_ref().and_then(|id| self.turn_index.get(id)) {
                    return Some(Node::Turn(*parent));
                }
                // A turn whose every signal joined an activation already running is part of
                // that activation's work.
                let signals = &turn.signals_fired;
                let host = signals.first().and_then(|signal| self.joined.get(&signal.activation_id))?;
                let all_joined = signals.iter().all(|signal| self.joined.contains_key(&signal.activation_id));
                (all_joined && self.signalled.get(host) != Some(index) && self.act(host).is_some())
                    .then(|| Node::Act(host.clone()))
            }
            Node::Act(id) => {
                let act = self.act(id)?;
                match act.trigger.as_ref()? {
                    Trigger::UserSignal { .. } => self.signalled.get(id).map(|index| Node::Turn(*index)),
                    Trigger::TaskSettled(settled) => self.settled_task(settled),
                    Trigger::TaskSettledBatch { tasks } => tasks.iter().find_map(|settled| self.settled_task(settled)),
                    _ => None,
                }
            }
            Node::Task(id) => {
                let task = self.task(id)?;
                if let Some(parent) = &task.parent
                    && self.tasks.contains_key(parent)
                {
                    return Some(Node::Task(parent.0.clone()));
                }
                let activation = task.spawned_by_activation.as_ref()?;
                self.act(activation).map(|_| Node::Act(activation.clone()))
            }
        }
    }

    fn root_of(&self, node: &Node) -> Node {
        let mut seen = HashSet::new();
        let mut at = node.clone();
        while seen.insert(at.clone()) {
            match self.parent(&at) {
                Some(parent) if !seen.contains(&parent) => at = parent,
                _ => break,
            }
        }
        at
    }

    fn trace_id(&self, node: &Node) -> String {
        match node {
            Node::Turn(index) => self.turns[*index].turn_id.clone(),
            Node::Act(id) | Node::Task(id) => id.clone(),
        }
    }

    /// What an id names: a turn, an activation, or a task.
    fn node_of(&self, id: &str) -> Option<Node> {
        if let Some(index) = self.turn_index.get(id) {
            return Some(Node::Turn(*index));
        }
        if self.task(id).is_some() {
            return Some(Node::Task(id.to_string()));
        }
        self.act(id).map(|_| Node::Act(id.to_string()))
    }

    /// When the thing an id names began, for how far back to read.
    fn time_of(&self, id: &str) -> Option<i64> {
        if let Some(index) = self.turn_index.get(id) {
            return Some(turn_start(&self.turns[*index]));
        }
        if let Some(task) = self.task(id) {
            return ms_of(&task.created);
        }
        self.lines.iter().find(|line| line.id == id).and_then(|line| ms_of(&line.at))
    }

    fn start(&self, node: &Node) -> i64 {
        match node {
            Node::Turn(index) => turn_start(&self.turns[*index]),
            Node::Act(id) => self.act(id).map_or(self.now, |act| act.created),
            Node::Task(id) => self.task(id).and_then(|task| ms_of(&task.created)).unwrap_or(self.now),
        }
    }

    /// Everything with something in it from `cutoff` on, and what is above it.
    fn nodes(&self, cutoff: i64) -> Vec<Node> {
        let mut nodes: Vec<Node> = Vec::new();
        for (index, turn) in self.turns.iter().enumerate() {
            if turn_end(turn) >= cutoff {
                nodes.push(Node::Turn(index));
            }
        }
        let mut acts: HashSet<&str> = HashSet::new();
        for line in &self.lines {
            if ms_of(&line.at).is_some_and(|at| at >= cutoff) && acts.insert(&line.id) {
                nodes.push(Node::Act(line.id.clone()));
            }
        }
        for task in self.tasks.values() {
            let recent = [&task.created, &task.heartbeat_at].iter().any(|at| ms_of(at).is_some_and(|at| at >= cutoff));
            if recent {
                nodes.push(Node::Task(task.id.0.clone()));
            }
        }
        nodes
    }
}

// ---------------------------------------------------------------------------------------------
// Building the traces.

/// One trace, built.
struct Trace {
    summary: TraceSummary,
    spans: Vec<TraceSpan>,
    /// Every label, lowercased, for `?q=`.
    text: String,
    end: i64,
}

/// A span with its times as they are, before they are made relative to the trace's start.
struct Draft {
    start: i64,
    end: i64,
    span: TraceSpan,
}

struct Built<'s, 'p> {
    store: &'s Store<'p>,
    audit: &'s AuditScan,
    /// The audit records themselves, for the tasks' stories; empty for a list.
    records: &'s [Value],
    work: HashMap<String, Work>,
    children: BTreeMap<Node, Vec<Node>>,
    roots: Vec<Node>,
    full: bool,
    /// Tasks a worker's flight is in now, by a tool call it is carrying out.
    flying_tasks: HashSet<String>,
    flying_calls: HashSet<String>,
    live: Vec<PlaneLive>,
    /// Done tasks that changed a file nothing checked afterwards.
    unchecked: RefCell<HashMap<String, bool>>,
}

impl<'s, 'p> Built<'s, 'p> {
    fn new(
        store: &'s Store<'p>,
        audit: &'s AuditScan,
        records: &'s [Value],
        cutoff: i64,
        live: &[PlaneLive],
        full: bool,
    ) -> Self {
        let mut set: HashSet<Node> = HashSet::new();
        let mut queue: Vec<Node> = store.nodes(cutoff);
        let mut parents: HashMap<Node, Option<Node>> = HashMap::new();
        while let Some(node) = queue.pop() {
            if !set.insert(node.clone()) {
                continue;
            }
            let parent = store.parent(&node);
            if let Some(parent) = &parent
                && !set.contains(parent)
            {
                queue.push(parent.clone());
            }
            parents.insert(node, parent);
        }
        let mut children: BTreeMap<Node, Vec<Node>> = BTreeMap::new();
        let mut roots = Vec::new();
        for (node, parent) in parents {
            match parent {
                Some(parent) => children.entry(parent).or_default().push(node),
                None => roots.push(node),
            }
        }
        for list in children.values_mut() {
            list.sort_by_key(|node| (store.start(node), node.clone()));
        }
        let work = assign(audit, &store.tasks);
        let mut flying_calls = HashSet::new();
        for flight in live.iter().filter(|flight| flight.plane == "worker") {
            flying_calls
                .extend(flight.tools.iter().filter(|tool| tool.status == "running").map(|tool| tool.call_id.clone()));
        }
        let mut flying_tasks = HashSet::new();
        for flight in live.iter().filter(|flight| flight.plane == "worker") {
            let calls: HashSet<&str> = flight.tools.iter().map(|tool| tool.call_id.as_str()).collect();
            for (task, done) in &work {
                if done.tools.iter().any(|&index| calls.contains(audit.tools[index].call_id.as_str())) {
                    flying_tasks.insert(task.clone());
                }
            }
        }
        Built {
            store,
            audit,
            records,
            work,
            children,
            roots,
            full,
            flying_tasks,
            flying_calls,
            live: live.to_vec(),
            unchecked: RefCell::default(),
        }
    }

    fn traces(&self) -> Vec<Trace> {
        self.roots.iter().filter_map(|root| self.trace(root)).collect()
    }

    fn live_of(&self, plane: &str) -> Option<&PlaneLive> {
        self.live.iter().find(|flight| flight.plane == plane && flight.step != "idle")
    }

    fn act_running(&self, act: &Act) -> bool {
        act.finished.is_none()
            && (self.store.alive.contains(&act.id) || self.live_of("principal").is_some_and(|live| live.id == act.id))
    }

    fn task_running(&self, task: &TaskRecord) -> bool {
        if self.flying_tasks.contains(&task.id.0) {
            return true;
        }
        matches!(task.state, TaskState::Running | TaskState::Planned)
            && task.pid != 0
            && ledger::process_alive(task.pid)
    }

    fn task_status(&self, task: &TaskRecord) -> &'static str {
        if self.task_running(task) {
            return "running";
        }
        match task.state {
            TaskState::Done => "ok",
            TaskState::Failed | TaskState::Stalled => "error",
            TaskState::BlockedOnUser | TaskState::Waiting => "waiting",
            // Its process ended before it did.
            TaskState::Cancelled | TaskState::Running | TaskState::Planned => "cancelled",
        }
    }

    fn unchecked_change(&self, task: &TaskRecord) -> bool {
        if task.state != TaskState::Done {
            return false;
        }
        if let Some(known) = self.unchecked.borrow().get(&task.id.0) {
            return *known;
        }
        let unchecked = nypi_core::evidence::task_steps(self.store.paths, &task.id)
            .is_some_and(|steps| nypi_core::evidence::manifest(&steps, "").unchecked_change());
        self.unchecked.borrow_mut().insert(task.id.0.clone(), unchecked);
        unchecked
    }

    fn trace(&self, root: &Node) -> Option<Trace> {
        let mut drafts: Vec<Draft> = Vec::new();
        let mut seen = HashSet::new();
        self.emit(root, None, 0, &mut drafts, &mut seen);
        if drafts.is_empty() {
            return None;
        }
        let root_turn = match root {
            Node::Turn(index) => Some(self.store.turns[*index].turn_id.clone()),
            _ => None,
        };
        Some(self.finish(self.store.trace_id(root), &self.origin(root), drafts, root_turn))
    }

    fn origin(&self, root: &Node) -> String {
        match root {
            Node::Turn(index) if self.store.turns[*index].origin == "userSay" => "user",
            Node::Turn(_) => "direct",
            Node::Act(id) => match self.store.act(id).map(|act| act.kind.clone()).unwrap_or_default().as_str() {
                "userSignal" => "user",
                "schedulePrompt" => "schedule",
                "inbound" => "webhook",
                "idle" => "dmn",
                _ => "direct",
            },
            Node::Task(id) => {
                let origin = self.store.task(id).map(|task| task.origin.to_lowercase()).unwrap_or_default();
                if origin.contains("schedul") {
                    "schedule"
                } else if origin.contains("dmn") || origin.contains("idle") {
                    "dmn"
                } else if origin.contains("webhook") || origin.contains("inbound") {
                    "webhook"
                } else {
                    "direct"
                }
            }
        }
        .to_string()
    }

    fn span(&self, id: String, parent: Option<&str>, depth: u32, plane: &str, kind: &str, label: String) -> TraceSpan {
        TraceSpan {
            id,
            parent_id: parent.map(str::to_string),
            depth,
            plane: plane.into(),
            kind: kind.into(),
            label,
            status: "ok".into(),
            ..Default::default()
        }
    }

    fn emit(&self, node: &Node, parent: Option<&str>, depth: u32, out: &mut Vec<Draft>, seen: &mut HashSet<Node>) {
        if !seen.insert(node.clone()) {
            return;
        }
        // What the node itself adds: its span, and the steps of its own (tools, model calls).
        let (own, mut steps) = match node {
            Node::Turn(index) => self.turn_span(*index, parent, depth),
            Node::Act(id) => match self.store.act(id) {
                Some(act) => self.act_span(&act, parent, depth),
                None => return,
            },
            Node::Task(id) => match self.store.task(id) {
                Some(task) => self.task_span(task, parent, depth),
                None => return,
            },
        };
        let own_id = own.span.id.clone();
        out.push(own);
        // Its steps and the nodes under it, in the order they began.
        enum Next<'a> {
            Step(Box<Draft>),
            Node(&'a Node),
        }
        let mut next: Vec<(i64, Next)> =
            steps.drain(..).map(|draft| (draft.start, Next::Step(Box::new(draft)))).collect();
        for child in self.children.get(node).into_iter().flatten() {
            next.push((self.store.start(child), Next::Node(child)));
        }
        next.sort_by_key(|(start, _)| *start);
        for (_, item) in next {
            match item {
                Next::Step(draft) => out.push(*draft),
                Next::Node(child) => {
                    // A direct task's answer sits under its task through a span of its own.
                    if let Node::Turn(index) = child
                        && let Some(&line) = self.store.delivered.get(index)
                    {
                        let delivery = self.delivery_span(*index, line, &own_id, depth + 1);
                        let delivery_id = delivery.span.id.clone();
                        out.push(delivery);
                        self.emit(child, Some(&delivery_id), depth + 2, out, seen);
                    } else {
                        self.emit(child, Some(&own_id), depth + 1, out, seen);
                    }
                }
            }
        }
        // A running stimulus turn of this activation's, not yet in the log.
        if let Node::Act(id) = node
            && let Some(live) = self.live_turn_for(id)
        {
            let start = ms_of(&live.started_at).unwrap_or(self.store.now);
            let mut span = self.span(
                format!("live:{}", live.id),
                Some(&own_id),
                depth + 1,
                "chat",
                "turn",
                one_line(&live.origin, 120),
            );
            span.status = "running".into();
            span.model = live.model.clone();
            if self.full {
                span.detail = SpanPayload::Chat {
                    origin: "principalStimulus".into(),
                    focus: None,
                    user_text: None,
                    stimulus: None,
                    recalled_memories: Vec::new(),
                    thinking: live.thinking.clone(),
                    tool_calls: Vec::new(),
                    signals: Vec::new(),
                    reply_text: live.text.clone(),
                    skipped: false,
                };
            }
            out.push(Draft { start, end: self.store.now, span });
        }
    }

    /// Chat's flight, when it answers a stimulus of activation `id`'s.
    fn live_turn_for(&self, id: &str) -> Option<&PlaneLive> {
        let live = self.live_of("chat")?;
        let headline = live.origin.strip_prefix("the Principal: ")?;
        let act = self.store.act(id)?;
        let asked = act.events.iter().any(
            |event| matches!(event, ActivationEvent::StimulatedChat { stimulus, .. } if stimulus.headline == headline),
        );
        let answered = self.children.get(&Node::Act(id.to_string())).into_iter().flatten().any(|child| {
            matches!(child, Node::Turn(index) if self.store.turns[*index].stimulus.as_ref().is_some_and(|s| s.headline == headline))
        });
        (asked && !answered).then_some(live)
    }

    fn turn_span(&self, index: usize, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let turn = &self.store.turns[index];
        let (start, end) = (turn_start(turn), turn_end(turn));
        let label = match (&turn.user_text, &turn.stimulus) {
            (Some(text), _) => one_line(text, 120),
            (None, Some(stimulus)) => one_line(&stimulus.headline, 120),
            _ if turn.origin == "chatLookup" => "Chat lookup".to_string(),
            _ => "Chat turn".to_string(),
        };
        let id = format!("turn:{}", turn.turn_id);
        let mut span = self.span(id.clone(), parent, depth, "chat", "turn", label);
        span.at = rfc(start);
        span.model = turn.model.clone();
        span.cost = turn.cost;
        span.input_tokens = turn.input_tokens;
        span.cache_read_tokens = turn.cache_read_tokens;
        span.cache_write_tokens = turn.cache_write_tokens;
        span.output_tokens = turn.output_tokens;
        span.ref_id = Some(turn.turn_id.clone());
        if self.full {
            let view = super::planes::chat_turn(turn);
            span.detail = SpanPayload::Chat {
                origin: view.origin,
                focus: view.focus,
                user_text: view.user_text,
                stimulus: view.stimulus,
                recalled_memories: view.recalled_memories,
                thinking: view.thinking,
                tool_calls: view.tool_calls,
                signals: view.signals,
                reply_text: view.reply_text,
                skipped: view.skipped,
            };
        }
        // Chat's lookups have no times of their own in the log: laid end to end from the start.
        let mut steps = Vec::new();
        let mut cursor = start;
        for (n, call) in turn.tool_calls.iter().enumerate() {
            let summary = nypi_core::board_link::argument_summary(&call.arguments);
            let label = if summary.is_empty() {
                call.name.clone()
            } else {
                format!("{}: {}", call.name, one_line(&summary, 80))
            };
            let mut tool = self.span(format!("{id}/tool{n}"), Some(&id), depth + 1, "chat", "tool", label);
            tool.is_error = call.is_error || call.timed_out;
            tool.status = if tool.is_error { "error" } else { "ok" }.into();
            if self.full {
                tool.detail = SpanPayload::Tool {
                    name: call.name.clone(),
                    arguments: serde_json::to_string_pretty(&call.arguments).unwrap_or_default(),
                    output: clip(&call.output_excerpt, OUTPUT_CHARS),
                    is_error: call.is_error,
                    timed_out: call.timed_out,
                    device: None,
                };
            }
            let finish = (cursor + call.duration_ms as i64).min(end.max(cursor));
            tool.at = rfc(cursor);
            steps.push(Draft { start: cursor, end: finish, span: tool });
            cursor = finish;
        }
        (Draft { start, end, span }, steps)
    }

    /// The step under way of a running activation or task, open from `from` to now: the tools
    /// its live flight shows running that have no result yet, or else the model call it waits
    /// on (`model_label`, with the flight's step, "Thinking" or "Writing", when there is one).
    #[allow(clippy::too_many_arguments)]
    fn in_flight(
        &self,
        id: &str,
        depth: u32,
        plane: &str,
        live: Option<&PlaneLive>,
        done: &HashSet<&str>,
        from: i64,
        model_label: &str,
    ) -> Vec<Draft> {
        let now = self.store.now.max(from);
        let tools: Vec<Draft> = live
            .into_iter()
            .flat_map(|live| live.tools.iter())
            .filter(|tool| tool.status == "running" && !done.contains(tool.call_id.as_str()))
            .map(|tool| {
                let label = if tool.summary.is_empty() {
                    tool.name.clone()
                } else {
                    format!("{}: {}", tool.name, one_line(&tool.summary, 80))
                };
                let mut span = self.span(format!("{id}/tool:{}", tool.call_id), Some(id), depth, plane, "tool", label);
                span.status = "running".into();
                span.at = rfc(from);
                span.ref_id = Some(tool.call_id.clone());
                Draft { start: from, end: now, span }
            })
            .collect();
        if !tools.is_empty() {
            return tools;
        }
        let label = match live.map(|live| live.step.as_str()).filter(|step| !step.is_empty() && *step != "idle") {
            Some(step) => format!("{model_label} · {step}"),
            None => model_label.to_string(),
        };
        let mut span = self.span(format!("{id}/now"), Some(id), depth, plane, "model", label);
        span.status = "running".into();
        span.at = rfc(from);
        span.model = live.map(|live| live.model.clone()).unwrap_or_default();
        vec![Draft { start: from, end: now, span }]
    }

    fn act_span(&self, act: &Act, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let running = self.act_running(act);
        let end = act.finished.unwrap_or(if running { self.store.now } else { act.last });
        let short = act.priority.split_whitespace().next().unwrap_or_default();
        let label = if short.is_empty() { act.topic.clone() } else { format!("{short} {}", one_line(&act.topic, 120)) };
        let id = format!("act:{}", act.id);
        let mut span = self.span(id.clone(), parent, depth, "principal", "activation", label);
        span.at = rfc(act.created);
        span.model = act.model.clone();
        span.status = if running {
            "running"
        } else if act.finished.is_none() {
            "cancelled"
        } else if act.error {
            "error"
        } else {
            "ok"
        }
        .into();
        span.is_error = act.error;
        set_usage(&mut span, &act.usage);
        span.ref_id = Some(act.id.clone());
        let detail = self.full.then(|| super::planes::activation_detail(self.store.paths, &act.id)).flatten();
        if let Some(detail) = &detail {
            span.detail = SpanPayload::Principal {
                priority: act.priority.clone(),
                trigger_kind: act.kind.clone(),
                topic: act.topic.clone(),
                trigger: detail.trigger.clone(),
                summary: detail.row.summary.clone(),
                disposition: detail.row.disposition.clone(),
                steps: detail.steps.clone(),
            };
        }
        let mut steps = Vec::new();
        let mut turns = 0;
        for event in &act.events {
            match event {
                ActivationEvent::Briefed { at, pack } => {
                    let at = ms_of(at).unwrap_or(act.created);
                    let mut briefing = self.span(
                        format!("{id}/briefing"),
                        Some(&id),
                        depth + 1,
                        "principal",
                        "briefing",
                        format!("Briefing pack · {} items", pack.items.len()),
                    );
                    briefing.at = rfc(at - pack.took_ms as i64);
                    if let Some(view) = detail.as_ref().and_then(|detail| detail.briefing.clone()) {
                        briefing.detail = SpanPayload::Briefing { took_ms: view.took_ms, items: view.items };
                    }
                    steps.push(Draft { start: at - pack.took_ms as i64, end: at, span: briefing });
                }
                ActivationEvent::AssistantTurn {
                    at,
                    stop_reason,
                    model,
                    duration_ms,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    cost,
                    tool_calls,
                    ..
                } => {
                    turns += 1;
                    let at = ms_of(at).unwrap_or(act.created);
                    let calls: Vec<&str> = tool_calls.iter().filter_map(|call| call["name"].as_str()).collect();
                    let label = if calls.is_empty() {
                        format!("Model call {turns}")
                    } else {
                        format!("Model call {turns} → {}", calls.join(", "))
                    };
                    let mut call =
                        self.span(format!("{id}/m{turns}"), Some(&id), depth + 1, "principal", "model", label);
                    call.model = model.clone();
                    call.is_error = stop_reason == "error";
                    call.status = if call.is_error {
                        "error"
                    } else if stop_reason == "aborted" {
                        "cancelled"
                    } else {
                        "ok"
                    }
                    .into();
                    set_usage(
                        &mut call,
                        &Usage {
                            input_tokens: *input_tokens,
                            cache_read_tokens: *cache_read_tokens,
                            cache_write_tokens: *cache_write_tokens,
                            output_tokens: *output_tokens,
                            cost: *cost,
                        },
                    );
                    let start = at - *duration_ms as i64;
                    call.at = rfc(start);
                    steps.push(Draft { start, end: at, span: call });
                }
                ActivationEvent::ToolResult { at, tool, call_id, arguments, output, duration_ms, is_error } => {
                    let at = ms_of(at).unwrap_or(act.created);
                    let start = at - *duration_ms as i64;
                    let summary = nypi_core::board_link::argument_summary(arguments);
                    let label =
                        if summary.is_empty() { tool.clone() } else { format!("{tool}: {}", one_line(&summary, 80)) };
                    let mut span =
                        self.span(format!("{id}/tool:{call_id}"), Some(&id), depth + 1, "principal", "tool", label);
                    span.is_error = *is_error;
                    span.status = if *is_error { "error" } else { "ok" }.into();
                    span.at = rfc(start);
                    span.ref_id = super::planes::task_of(tool, arguments, output).or_else(|| Some(call_id.clone()));
                    if self.full {
                        span.detail = SpanPayload::Tool {
                            name: tool.clone(),
                            arguments: serde_json::to_string_pretty(arguments).unwrap_or_default(),
                            output: clip(output, OUTPUT_CHARS),
                            is_error: *is_error,
                            timed_out: output.to_lowercase().contains("timed out"),
                            device: None,
                        };
                    }
                    steps.push(Draft { start, end: at, span });
                }
                _ => {}
            }
        }
        // The Principal's own retries, from the audit log.
        for (n, note) in self.audit.harness.iter().enumerate() {
            if note.plane == "principal" && note.activation.as_deref() == Some(act.id.as_str()) {
                steps.extend(self.harness_span(note, &format!("{id}/h{n}"), &id, depth + 1));
            }
        }
        // What it is doing now has no event yet: a row for it, open to now, so the waterfall shows
        // the step under way and not only the activation growing.
        let live = self.live_of("principal").filter(|live| live.id == act.id);
        if running && (live.is_some() || self.store.active.as_deref() == Some(act.id.as_str())) {
            let from = steps.iter().map(|draft| draft.end).max().unwrap_or(act.created).min(self.store.now);
            let done: HashSet<&str> = act
                .events
                .iter()
                .filter_map(|event| match event {
                    ActivationEvent::ToolResult { call_id, .. } => Some(call_id.as_str()),
                    _ => None,
                })
                .collect();
            steps.extend(self.in_flight(
                &id,
                depth + 1,
                "principal",
                live,
                &done,
                from,
                &format!("Model call {}", turns + 1),
            ));
        }
        if act.is_review() && act.finished.is_some() {
            let sent_back = act.sent_back();
            let accepted = sent_back.is_empty();
            let label = if accepted {
                "Review: accepted".to_string()
            } else {
                format!("Review: sent back {}", sent_back.join(", "))
            };
            let mut review = self.span(format!("{id}/review"), Some(&id), depth + 1, "principal", "review", label);
            let at = act.finished.unwrap_or(act.last);
            review.at = rfc(at);
            if self.full {
                review.detail = SpanPayload::Review {
                    accepted,
                    summary: detail.as_ref().map(|detail| detail.row.summary.clone()).unwrap_or_default(),
                };
            }
            steps.push(Draft { start: at, end: at, span: review });
        }
        span.at = rfc(act.created);
        (Draft { start: act.created, end, span }, steps)
    }

    fn task_span(&self, task: &TaskRecord, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let start = ms_of(&task.created).unwrap_or(self.store.now);
        let status = self.task_status(task);
        let end =
            if status == "running" { self.store.now } else { ms_of(&task.heartbeat_at).unwrap_or(start).max(start) };
        let id = format!("task:{}", task.id.0);
        let mut span = self.span(id.clone(), parent, depth, "worker", "task", task.title());
        span.at = rfc(start);
        span.status = status.into();
        span.is_error = status == "error";
        span.ref_id = Some(task.id.0.clone());
        let empty = Work::default();
        let work = self.work.get(&task.id.0).unwrap_or(&empty);
        span.model = work.model.clone();
        span.is_error |= work.error;
        set_usage(&mut span, &work.usage);
        let story = self.full.then(|| self.story(task)).flatten();
        if let Some(story) = &story {
            span.detail = SpanPayload::Worker {
                task_id: task.id.0.clone(),
                goal: story.goal.clone(),
                state: story.state.clone(),
                prompt: story.prompt.clone(),
                place: story.place.clone(),
                brief: story.brief.clone(),
                findings: story.findings.clone(),
                plan: story.plan.clone(),
                rounds: story.rounds,
                steps: story.steps.clone(),
            };
        }
        let mut steps = Vec::new();
        for &index in &work.tools {
            let tool = &self.audit.tools[index];
            let summary = nypi_core::board_link::argument_summary(&tool.arguments);
            let label = if summary.is_empty() {
                tool.name.clone()
            } else {
                format!("{}: {}", tool.name, one_line(&summary, 80))
            };
            let mut call =
                self.span(format!("{id}/tool:{}", tool.call_id), Some(&id), depth + 1, "worker", "tool", label);
            let running = tool.output.is_none() && (self.flying_calls.contains(&tool.call_id) || status == "running");
            let finish = match (tool.duration_ms, tool.ended) {
                (Some(ms), _) => tool.at + ms as i64,
                (None, Some(ended)) => ended,
                (None, None) if running => self.store.now,
                (None, None) => tool.at,
            };
            call.at = rfc(tool.at);
            call.is_error = tool.is_error || tool.timed_out;
            call.status = if running {
                "running"
            } else if call.is_error {
                "error"
            } else {
                "ok"
            }
            .into();
            call.ref_id = Some(tool.call_id.clone());
            if self.full {
                call.detail = SpanPayload::Tool {
                    name: tool.name.clone(),
                    arguments: serde_json::to_string_pretty(&tool.arguments).unwrap_or_default(),
                    output: clip(tool.output.as_deref().unwrap_or_default(), OUTPUT_CHARS),
                    is_error: tool.is_error,
                    timed_out: tool.timed_out,
                    device: tool.arguments["device"].as_str().filter(|device| !device.is_empty()).map(str::to_string),
                };
            }
            steps.push(Draft { start: tool.at, end: finish.max(tool.at), span: call });
        }
        // A running task between tool calls is waiting on its model: a row for that, open to now.
        if status == "running" && !steps.iter().any(|draft| draft.span.status == "running") {
            let from = steps.iter().map(|draft| draft.end).max().unwrap_or(start).min(self.store.now);
            steps.extend(self.in_flight(&id, depth + 1, "worker", None, &HashSet::new(), from, "Model call"));
        }
        for &index in &work.harness {
            steps.extend(self.harness_span(&self.audit.harness[index], &format!("{id}/h{index}"), &id, depth + 1));
        }
        // What the Principal reviews it by (decision D87).
        if task.state == TaskState::Done || story.as_ref().is_some_and(|story| story.report.is_some()) {
            let unchecked = story.as_ref().map_or_else(|| self.unchecked_change(task), |story| story.unchecked_change);
            if unchecked {
                self.unchecked.borrow_mut().insert(task.id.0.clone(), true);
            }
            let label = if unchecked { "Evidence: a change nothing checked" } else { "Evidence" };
            let mut evidence =
                self.span(format!("{id}/evidence"), Some(&id), depth + 1, "worker", "evidence", label.into());
            evidence.at = rfc(end);
            evidence.is_error = false;
            if let Some(story) = &story {
                evidence.detail = SpanPayload::Evidence {
                    report: story.report.clone(),
                    manifest: story.manifest.clone(),
                    verified_refs: story.verified_refs.clone(),
                    unknown_refs: story.unknown_refs.clone(),
                    unchecked_change: story.unchecked_change,
                };
            }
            steps.push(Draft { start: end, end, span: evidence });
        }
        (Draft { start, end, span }, steps)
    }

    /// The task's whole story, as `/api/task/:id` tells it.
    fn story(&self, task: &TaskRecord) -> Option<nypi_board_proto::TaskDetail> {
        let mut detail =
            super::records::task_detail(&self.store.tasks, &task.id.0, self.records, ledger::process_alive)?;
        // The board scrubs the whole answer as it sends it.
        super::planes::task_extras(
            self.store.paths,
            task,
            &mut detail,
            &nypi_vault::secrets::SecretScrubber::default(),
            &mut super::kept::Inputs::default(),
        );
        Some(detail)
    }

    fn harness_span(&self, note: &HarnessNote, id: &str, parent: &str, depth: u32) -> Option<Draft> {
        let (kind, label, end, mut is_error, status, detail) = match &note.note {
            Note::Retry { attempt, max_attempts, delay_ms, error } => (
                "retry",
                format!("Retry {attempt}/{max_attempts} in {:.0} s", *delay_ms as f64 / 1000.0),
                note.at + *delay_ms as i64,
                false,
                "ok",
                SpanPayload::Retry {
                    attempt: *attempt,
                    max_attempts: *max_attempts,
                    delay_ms: *delay_ms,
                    error: error.clone(),
                },
            ),
            Note::RetryEnd { success: true, .. } => return None,
            Note::RetryEnd { attempt, error, .. } => (
                "retry",
                format!("Gave up after {attempt} retries"),
                note.at,
                true,
                "error",
                SpanPayload::Retry { attempt: *attempt, max_attempts: *attempt, delay_ms: 0, error: error.clone() },
            ),
            Note::Compaction { reason, tokens_before } => (
                "compaction",
                format!("Compacted about {tokens_before} tokens"),
                note.at,
                false,
                "ok",
                SpanPayload::Compaction {
                    reason: reason.clone(),
                    detail: format!("about {tokens_before} tokens before"),
                },
            ),
            Note::Approval { tool, summary, decided } => {
                let (end, decision, status) = match decided {
                    Some((at, true, _)) => (*at, "approved".to_string(), "ok"),
                    Some((at, false, note)) if note.is_empty() => (*at, "denied".to_string(), "ok"),
                    Some((at, false, note)) => (*at, format!("denied: {note}"), "ok"),
                    None => (self.store.now, "waiting".to_string(), "waiting"),
                };
                (
                    "approval",
                    format!("Approval: {tool}"),
                    end,
                    false,
                    status,
                    SpanPayload::Approval { tool: tool.clone(), summary: summary.clone(), decision },
                )
            }
        };
        if matches!(note.note, Note::Approval { decided: Some((_, false, _)), .. }) {
            is_error = false;
        }
        let mut span = self.span(id.to_string(), Some(parent), depth, "harness", kind, label);
        span.at = rfc(note.at);
        span.is_error = is_error;
        span.status = status.into();
        if self.full {
            span.detail = detail;
        }
        Some(Draft { start: note.at, end: end.max(note.at), span })
    }

    fn delivery_span(&self, turn: usize, line: usize, parent: &str, depth: u32) -> Draft {
        let decision = &self.store.decisions[line];
        let turn = &self.store.turns[turn];
        let at = ms_of(&decision.at).unwrap_or(turn_start(turn)).min(turn_start(turn));
        let stimulus = turn.stimulus.clone().unwrap_or_default();
        let mut span = self.span(
            format!("delivery:{}", turn.turn_id),
            Some(parent),
            depth,
            "principal",
            "delivery",
            format!("Delivered direct: {}", one_line(&stimulus.headline, 100)),
        );
        span.at = rfc(at);
        span.ref_id = Some(turn.turn_id.clone());
        if self.full {
            span.detail = SpanPayload::Delivery { headline: stimulus.headline, must_convey: stimulus.must_convey };
        }
        Draft { start: at, end: turn_end(turn).max(at), span }
    }

    fn finish(&self, id: String, origin: &str, drafts: Vec<Draft>, root_turn: Option<String>) -> Trace {
        let base = drafts.iter().map(|draft| draft.start).min().unwrap_or(self.store.now);
        let running = drafts.iter().any(|draft| draft.span.status == "running");
        let end = drafts.iter().map(|draft| draft.end).max().unwrap_or(base).max(base);
        let end = if running { self.store.now.max(end) } else { end };
        let mut summary = TraceSummary {
            id,
            title: drafts.first().map(|draft| draft.span.label.clone()).unwrap_or_default(),
            origin: origin.to_string(),
            started_at: rfc(base),
            ended_at: (!running).then(|| rfc(end)),
            duration_ms: (end - base).max(0) as u64,
            ..Default::default()
        };
        let mut usage = Usage::default();
        let mut text = String::new();
        let mut sent_back: HashMap<String, u32> = HashMap::new();
        let mut waiting = false;
        for draft in &drafts {
            let span = &draft.span;
            text.push_str(&span.label.to_lowercase());
            text.push('\n');
            if span.plane != "harness" && !summary.planes.contains(&span.plane) {
                summary.planes.push(span.plane.clone());
            }
            match span.kind.as_str() {
                "turn" | "activation" | "task" => usage.add(&Usage {
                    input_tokens: span.input_tokens,
                    cache_read_tokens: span.cache_read_tokens,
                    cache_write_tokens: span.cache_write_tokens,
                    output_tokens: span.output_tokens,
                    cost: span.cost,
                }),
                _ => {}
            }
            match span.kind.as_str() {
                "turn" => summary.turn_ids.extend(span.ref_id.clone()),
                "activation" => {
                    summary.activations_count += 1;
                    if let Some(act) = span.ref_id.as_deref().and_then(|id| self.store.act(id)) {
                        for task in act.sent_back() {
                            *sent_back.entry(task).or_default() += 1;
                        }
                    }
                }
                "task" => {
                    summary.tasks_count += 1;
                    let task = span.ref_id.as_deref().and_then(|id| self.store.task(id));
                    summary.unchecked_change |=
                        task.is_some_and(|task| self.unchecked.borrow().get(&task.id.0).copied().unwrap_or(false));
                }
                "retry" => summary.has_retry = true,
                _ => {}
            }
            // A tool that failed is something the model reads and goes on from; the trace fails
            // when a model call, a task, or the retries do.
            if span.kind != "tool" && (span.is_error || span.status == "error") {
                summary.has_error = true;
            }
            waiting |= span.status == "waiting";
        }
        summary.total_cost = usage.cost;
        summary.input_tokens = usage.input_tokens;
        summary.cache_read_tokens = usage.cache_read_tokens;
        summary.cache_write_tokens = usage.cache_write_tokens;
        summary.output_tokens = usage.output_tokens;
        summary.cache_hit_pct = usage.cache_hit_pct();
        summary.slow = (end - base) > SLOW_MS;
        summary.rounds = if summary.tasks_count > 0 { sent_back.values().copied().max().unwrap_or(0) + 1 } else { 0 };
        summary.span_count = drafts.len() as u32;
        summary.root_turn_id = root_turn;
        let root_status = drafts.first().map(|draft| draft.span.status.as_str()).unwrap_or("ok");
        summary.status = if running {
            "running"
        } else if summary.has_error {
            "error"
        } else if waiting {
            "waiting"
        } else if root_status == "cancelled" {
            "cancelled"
        } else {
            "ok"
        }
        .into();
        let spans = drafts
            .into_iter()
            .map(|draft| {
                let mut span = draft.span;
                span.start_ms = (draft.start - base).max(0) as u64;
                span.duration_ms = (draft.end - draft.start).max(0) as u64;
                if span.at.is_empty() {
                    span.at = rfc(draft.start);
                }
                span
            })
            .collect();
        Trace { summary, spans, text, end }
    }

    /// Chat's turn under way for the user, not in the log yet: a trace of its own.
    fn live_traces(&self) -> Vec<Trace> {
        let Some(live) = self.live_of("chat").filter(|live| live.origin == "the user") else { return Vec::new() };
        let id: String = format!("live-{}", live.id)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let start = ms_of(&live.started_at).unwrap_or(self.store.now);
        let mut span = self.span(format!("live:{}", live.id), None, 0, "chat", "turn", "Chat turn in progress".into());
        span.status = "running".into();
        span.model = live.model.clone();
        if self.full {
            span.detail = SpanPayload::Chat {
                origin: "userSay".into(),
                focus: None,
                user_text: None,
                stimulus: None,
                recalled_memories: Vec::new(),
                thinking: live.thinking.clone(),
                tool_calls: Vec::new(),
                signals: Vec::new(),
                reply_text: live.text.clone(),
                skipped: false,
            };
        }
        let draft = Draft { start, end: self.store.now, span };
        vec![self.finish(id, "user", vec![draft], None)]
    }
}

fn set_usage(span: &mut TraceSpan, usage: &Usage) {
    span.cost = usage.cost;
    span.input_tokens = usage.input_tokens;
    span.cache_read_tokens = usage.cache_read_tokens;
    span.cache_write_tokens = usage.cache_write_tokens;
    span.output_tokens = usage.output_tokens;
}

/// A NyPi home in a temporary folder, written line by line as the planes write their logs.
#[cfg(test)]
pub(super) mod fixture {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    pub struct Home {
        _dir: tempfile::TempDir,
        pub paths: Paths,
        pub now: DateTime<Utc>,
    }

    /// A task as the ledger keeps it; times are seconds before now.
    #[derive(Default)]
    pub struct TaskSpec<'a> {
        pub id: &'a str,
        pub goal: &'a str,
        pub created: i64,
        pub ended: Option<i64>,
        /// `done`, `failed`, `running`, ...
        pub state: &'a str,
        pub parent: Option<&'a str>,
        pub activation: Option<&'a str>,
        pub pulse: &'a str,
        pub session: &'a str,
        pub origin: &'a str,
    }

    pub fn usage(input: u64, read: u64, write: u64, output: u64, cost: f64) -> Usage {
        Usage { input_tokens: input, cache_read_tokens: read, cache_write_tokens: write, output_tokens: output, cost }
    }

    impl Home {
        pub fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths { home: dir.path().to_path_buf() };
            Home { _dir: dir, paths, now: Utc::now() }
        }

        /// `secs` seconds before now, as the logs write times.
        pub fn ago(&self, secs: i64) -> String {
            (self.now - chrono::Duration::milliseconds(secs * 1000)).to_rfc3339()
        }

        pub fn append(&self, path: &std::path::Path, line: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            writeln!(file, "{line}").unwrap();
        }

        pub fn turn(&self, turn: Value) {
            self.append(&self.paths.chat_turns(), &turn.to_string());
        }

        pub fn decision(&self, decision: Value) {
            self.append(&self.paths.decisions(), &decision.to_string());
        }

        /// An activation's log, and its lines in the index.
        pub fn activation(&self, id: &str, events: &[ActivationEvent]) {
            let lines: Vec<String> = events.iter().map(|event| serde_json::to_string(event).unwrap()).collect();
            self.activation_lines(id, &lines);
        }

        /// The same from lines as they are, for logs written before a field existed.
        pub fn activation_lines(&self, id: &str, lines: &[String]) {
            for line in lines {
                self.append(&self.paths.activation_log(id), line);
            }
            let events: Vec<Value> = lines.iter().map(|line| serde_json::from_str(line).unwrap()).collect();
            let created = &events[0];
            let kind = created["trigger"]["kind"].as_str().unwrap_or_default();
            let index = |state: &str, at: &Value| {
                json!({ "id": id, "at": at, "state": state, "priority": created["priority"], "kind": kind,
                    "topic": created["topic"], "summary": "" })
                .to_string()
            };
            self.append(&self.paths.activations_index(), &index("created", &created["at"]));
            if let Some(end) = events.iter().find(|event| event["event"] == "finished") {
                self.append(&self.paths.activations_index(), &index("finished", &end["at"]));
            }
        }

        pub fn task(&self, task: TaskSpec) {
            let ledger = self.paths.ledger();
            let created = json!({ "event": "created", "task": task.id, "at": self.ago(task.created), "goal": task.goal,
                "prompt": task.goal, "owner": "lucia", "origin": if task.origin.is_empty() { "principal" } else { task.origin },
                "parent": task.parent, "sessionId": task.session, "sessionPath": null, "cwd": "/work", "pid": 0,
                "pulse": task.pulse });
            self.append(&ledger, &created.to_string());
            if let Some(activation) = task.activation {
                let campaign = json!({ "event": "campaign", "task": task.id, "at": self.ago(task.created), "activation": activation });
                self.append(&ledger, &campaign.to_string());
            }
            if let Some(ended) = task.ended {
                let state = json!({ "event": "state", "task": task.id, "at": self.ago(ended), "state": task.state, "note": "" });
                self.append(&ledger, &state.to_string());
            }
        }

        pub fn audit(&self, records: &[Value]) {
            let file = self.paths.audit().join(format!("{}.jsonl", self.now.format("%Y-%m-%d")));
            for record in records {
                self.append(&file, &record.to_string());
            }
        }

        /// One audit record.
        pub fn record(&self, ago: i64, source: &str, cause: &str, session: &str, payload: Value) -> Value {
            json!({ "ts": self.ago(ago), "session": session, "seq": ago, "source": source, "cause": cause, "payload": payload })
        }

        pub fn pulse(&self, ago: i64, id: &str, causation: Option<&str>, payload: Value) -> Value {
            json!({ "ts": self.ago(ago), "session": "", "seq": 0, "source": "pulse",
                "payload": { "id": id, "causation": causation, "payload": payload } })
        }

        /// A worker's model call that asks for tools `calls` (id, name, arguments).
        pub fn assistant(
            &self,
            ago: i64,
            cause: &str,
            session: &str,
            used: Usage,
            calls: &[(&str, &str, Value)],
        ) -> Value {
            let mut content = vec![json!({ "type": "text", "text": "Working." })];
            for (id, name, arguments) in calls {
                content.push(json!({ "type": "toolCall", "id": id, "name": name, "arguments": arguments }));
            }
            let usage = json!({ "input": used.input_tokens, "cacheRead": used.cache_read_tokens,
                "cacheWrite": used.cache_write_tokens, "output": used.output_tokens, "cost": { "total": used.cost } });
            self.record(
                ago,
                "agent",
                cause,
                session,
                json!({ "type": "message_end", "message": {
                "role": "assistant", "provider": "faux", "model": "worker-1", "usage": usage,
                "stopReason": if calls.is_empty() { "stop" } else { "toolUse" }, "content": content } }),
            )
        }

        pub fn tool_result(&self, ago: i64, cause: &str, session: &str, call: &str, text: &str, error: bool) -> Value {
            self.record(ago, "agent", cause, session, json!({ "type": "message_end", "message": {
                "role": "toolResult", "toolCallId": call, "isError": error, "content": [ { "type": "text", "text": text } ] } }))
        }
    }

    pub fn created(
        home: &Home,
        ago: i64,
        priority: principal::Priority,
        topic: &str,
        trigger: Trigger,
    ) -> ActivationEvent {
        ActivationEvent::Created { at: home.ago(ago), priority, topic: topic.into(), trigger: Box::new(trigger) }
    }

    pub fn said(home: &Home, ago: i64, duration_ms: u64, used: Usage, calls: &[&str]) -> ActivationEvent {
        ActivationEvent::AssistantTurn {
            at: home.ago(ago),
            thinking: String::new(),
            text: "Deciding.".into(),
            tool_calls: calls.iter().map(|name| json!({ "name": name })).collect(),
            stop_reason: "stop".into(),
            model: "faux/principal-1".into(),
            duration_ms,
            input_tokens: used.input_tokens,
            cache_read_tokens: used.cache_read_tokens,
            cache_write_tokens: used.cache_write_tokens,
            output_tokens: used.output_tokens,
            cost: used.cost,
        }
    }

    pub fn tool(home: &Home, ago: i64, name: &str, arguments: Value, output: &str) -> ActivationEvent {
        ActivationEvent::ToolResult {
            at: home.ago(ago),
            tool: name.into(),
            call_id: format!("call-{name}-{ago}"),
            arguments,
            output: output.into(),
            duration_ms: 50,
            is_error: false,
        }
    }

    pub fn finished(home: &Home, ago: i64, summary: &str, cost: f64) -> ActivationEvent {
        ActivationEvent::Finished {
            at: home.ago(ago),
            summary: summary.into(),
            tokens: 0,
            cost,
            model: "faux/principal-1".into(),
            duration_ms: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
        }
    }

    pub fn user_signal(topic: &str) -> Trigger {
        Trigger::user_signal(topic, "normal", String::new(), String::new(), None)
    }

    pub fn settled(task: &str) -> Trigger {
        Trigger::TaskSettled(Box::new(Settled {
            task: task.into(),
            ledger_task: task.into(),
            round: 0,
            workspace: None,
            brief: Default::default(),
            status: "Done: it works".into(),
            answer: "It works.".into(),
            evidence: String::new(),
            review_attempts: 0,
        }))
    }

    /// The whole chain: the user's turn, the Principal's activation that starts a task, its
    /// child task, the review, and the turn that tells the user. Returns nothing: the ids are
    /// `c-1`, `a-p0`, `t-1`, `t-2`, `a-p1`, `c-2`. `secret` is written into its texts.
    pub fn chain(home: &Home, secret: &str) {
        chain_through(home, secret, false);
    }

    /// The same chain, with the request handed up by chat's lookup (decision D114): `c-1`
    /// promises it, `c-1l` (a `chatLookup` turn following `c-1`) reads and hands it up.
    pub fn chain_through(home: &Home, secret: &str, lookup: bool) {
        use principal::Priority::{P0, P1};
        if lookup {
            home.turn(json!({ "turnId": "c-1", "at": home.ago(310), "origin": "userSay",
                "userText": format!("Run the tests, the key is {secret}"), "replyText": "Let me look first.",
                "tokens": 10, "cost": 0.0001, "model": "faux/chat-1", "durationMs": 1_000, "ttftMs": 400 }));
            home.turn(json!({ "turnId": "c-1l", "at": home.ago(300), "origin": "chatLookup", "parentTurnId": "c-1",
                "replyText": "Nothing runs them now; handing it on.",
                "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
                "toolCalls": [ { "name": "inspect_task", "arguments": {}, "durationMs": 5,
                    "outputExcerpt": "## Task pool", "timedOut": false, "isError": false } ],
                "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 9_000, "ttftMs": 800 }));
        } else {
            home.turn(json!({ "turnId": "c-1", "at": home.ago(300), "origin": "userSay",
                "userText": format!("Run the tests, the key is {secret}"), "replyText": "On it.",
                "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
                "toolCalls": [ { "name": "signal_principal", "arguments": { "topic": "Run the tests" }, "durationMs": 5,
                    "outputExcerpt": "ok", "timedOut": false, "isError": false } ],
                "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 10_000,
                "inputTokens": 40, "cacheReadTokens": 60, "cacheWriteTokens": 0, "outputTokens": 10 }));
        }
        home.activation(
            "a-p0",
            &[
                created(home, 305, P0, "Run the tests", user_signal("Run the tests")),
                ActivationEvent::Started { at: home.ago(305) },
                said(home, 303, 1500, usage(200, 800, 50, 30, 0.01), &["start_task"]),
                tool(
                    home,
                    302,
                    "start_task",
                    json!({ "instruction": "Run the tests" }),
                    "Started task t-1 (pulse p-1).",
                ),
                finished(home, 301, &format!("Started the tests; {secret}"), 0.01),
            ],
        );
        home.task(TaskSpec {
            id: "t-1",
            goal: "Run the tests",
            created: 302,
            ended: Some(200),
            state: "done",
            activation: Some("a-p0"),
            pulse: "p-1",
            session: "s1",
            ..Default::default()
        });
        home.task(TaskSpec {
            id: "t-2",
            goal: "Check the flaky one",
            created: 290,
            ended: Some(250),
            state: "done",
            parent: Some("t-1"),
            pulse: "p-2",
            session: "s2",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(302, "p-1", None, json!({ "kind": "userMessage", "text": "Run the tests" })),
            home.assistant(295, "p-1", "s1", usage(100, 300, 10, 20, 0.02), &[("w1", "bash", json!({ "command": "cargo test" }))]),
            home.pulse(293, "p-w1", Some("p-1"), json!({ "kind": "toolFinished", "callId": "w1", "durationMs": 1200, "isError": false })),
            home.tool_result(293, "p-1", "s1", "w1", &format!("test result: ok, {secret}"), false),
            home.record(292, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded" } })),
            home.record(289, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_end", "attempt": 1, "success": true } })),
            home.pulse(290, "p-2", Some("p-1"), json!({ "kind": "delegated", "text": "Check the flaky one" })),
            home.assistant(270, "p-2", "s2", usage(50, 0, 0, 5, 0.005), &[]),
        ]);
        home.activation(
            "a-p1",
            &[
                created(home, 199, P1, "Task settled: Run the tests", settled("t-1")),
                ActivationEvent::Started { at: home.ago(199) },
                said(home, 195, 1000, usage(100, 900, 0, 20, 0.004), &["stimulate_chat"]),
                ActivationEvent::StimulatedChat {
                    at: home.ago(194),
                    stimulus: principal::Stimulus {
                        activation: "a-p1".into(),
                        kind: "result".into(),
                        headline: "Tests pass".into(),
                        must_convey: vec!["All tests pass.".into()],
                        ..Default::default()
                    },
                },
                finished(home, 193, "Accepted.", 0.004),
            ],
        );
        home.turn(json!({ "turnId": "c-2", "at": home.ago(180), "origin": "principalStimulus",
            "stimulus": { "activation": "a-p1", "kind": "result", "headline": "Tests pass", "mustConvey": ["All tests pass."] },
            "replyText": "All tests pass.", "tokens": 30, "cost": 0.0005, "model": "faux/chat-1", "durationMs": 2000,
            "inputTokens": 10, "cacheReadTokens": 90, "outputTokens": 8 }));
        home.decision(json!({ "seq": 1, "activationId": "a-p0", "at": home.ago(301), "triggerKind": "userSignal",
            "summary": "Started the tests", "tasksTouched": ["t-1"], "disposition": "tasks_touched", "cost": 0.01,
            "model": "faux/principal-1", "durationMs": 1500, "inputTokens": 200, "cacheReadTokens": 800,
            "cacheWriteTokens": 50, "outputTokens": 30 }));
        home.decision(json!({ "seq": 2, "activationId": "a-p1", "at": home.ago(193), "triggerKind": "taskSettled",
            "summary": "Accepted", "tasksTouched": ["t-1"], "stimulatedChat": true, "disposition": "stimulated_chat",
            "cost": 0.004, "model": "faux/principal-1", "durationMs": 1000, "inputTokens": 100, "cacheReadTokens": 900,
            "outputTokens": 20 }));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::fixture::*;
    use super::*;

    fn settings() -> Settings {
        Settings::default()
    }

    fn query(text: &str) -> TraceQuery {
        TraceQuery::from_query(text)
    }

    fn span<'a>(detail: &'a TraceDetail, id: &str) -> &'a TraceSpan {
        detail.spans.iter().find(|span| span.id == id).unwrap_or_else(|| panic!("no span {id}: {:#?}", detail.spans))
    }

    /// A lookup follows the reply that promised it (decision D114): the user's turn, its
    /// lookup, the activation the lookup handed up, the task, the review, and the turn that
    /// tells the user are one trace, the lookup labelled as such.
    #[test]
    fn a_lookup_joins_its_first_reply_in_one_trace() {
        let home = Home::new();
        chain_through(&home, "nothing-secret", true);
        let list = list(&home.paths, &settings(), &query(""), &[]);
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        let trace = &list.traces[0];
        assert_eq!((trace.id.as_str(), trace.origin.as_str()), ("c-1", "user"));
        assert_eq!(trace.turn_ids, ["c-1", "c-1l", "c-2"]);
        let detail = detail(&home.paths, &settings(), "c-1l", &[]).unwrap();
        let parent = |id: &str| span(&detail, id).parent_id.clone();
        assert_eq!(parent("turn:c-1l").as_deref(), Some("turn:c-1"));
        assert_eq!(parent("act:a-p0").as_deref(), Some("turn:c-1l"));
        assert_eq!(parent("turn:c-2").as_deref(), Some("act:a-p1"));
        assert_eq!(span(&detail, "turn:c-1l").label, "Chat lookup");
    }

    #[test]
    fn a_users_request_is_one_trace_from_chat_to_the_workers_and_back() {
        let home = Home::new();
        chain(&home, "nothing-secret");
        let list = list(&home.paths, &settings(), &query(""), &[]);
        let trace = list.traces.iter().find(|trace| trace.id == "c-1").expect("the user's trace");
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        assert_eq!(trace.origin, "user");
        assert_eq!(trace.status, "ok");
        assert_eq!(trace.planes, ["chat", "principal", "worker"]);
        assert_eq!(trace.turn_ids, ["c-1", "c-2"]);
        assert_eq!((trace.tasks_count, trace.activations_count, trace.rounds), (2, 2, 1));
        assert!(trace.has_retry && !trace.has_error);
        assert_eq!(trace.root_turn_id.as_deref(), Some("c-1"));
        // Every plane's spending once: the turns, the activations, and the tasks' model calls.
        assert_eq!(trace.input_tokens, 40 + 200 + 100 + 50 + 100 + 10);
        assert_eq!(trace.cache_read_tokens, 60 + 800 + 300 + 900 + 90);
        let read_in = (trace.input_tokens + trace.cache_read_tokens) as f64;
        assert_eq!(trace.cache_hit_pct, Some(trace.cache_read_tokens as f64 * 100.0 / read_in));
        assert!((trace.total_cost - (0.001 + 0.01 + 0.02 + 0.005 + 0.004 + 0.0005)).abs() < 1e-9);

        let detail = detail(&home.paths, &settings(), "c-1", &[]).unwrap();
        let parent = |id: &str| span(&detail, id).parent_id.clone();
        assert_eq!(parent("turn:c-1"), None);
        assert_eq!(parent("act:a-p0").as_deref(), Some("turn:c-1"));
        assert_eq!(parent("task:t-1").as_deref(), Some("act:a-p0"));
        assert_eq!(parent("task:t-2").as_deref(), Some("task:t-1"));
        assert_eq!(parent("act:a-p1").as_deref(), Some("task:t-1"));
        assert_eq!(parent("turn:c-2").as_deref(), Some("act:a-p1"));
        assert_eq!(parent("task:t-1/tool:w1").as_deref(), Some("task:t-1"));
        assert_eq!(span(&detail, "act:a-p0").depth, 1);
        assert_eq!(span(&detail, "turn:c-2").depth, 4);
        // Pre-order: a span comes after its parent.
        for (at, span) in detail.spans.iter().enumerate() {
            if let Some(parent) = &span.parent_id {
                assert!(detail.spans[..at].iter().any(|before| before.id == *parent), "{} before {parent}", span.id);
            }
        }
        // Times are offsets from the trace's start, durations their own.
        let root = span(&detail, "turn:c-1");
        assert_eq!((root.start_ms, root.duration_ms), (0, 10_000));
        let tool = span(&detail, "task:t-1/tool:w1");
        assert_eq!(tool.duration_ms, 1200);
        assert_eq!(tool.start_ms, 15_000);
        let retry = detail.spans.iter().find(|span| span.kind == "retry").unwrap();
        assert_eq!((retry.plane.as_str(), retry.duration_ms), ("harness", 2000));
        assert!(matches!(&retry.detail, SpanPayload::Retry { attempt: 1, max_attempts: 3, .. }));
        let review = span(&detail, "act:a-p1/review");
        assert!(matches!(&review.detail, SpanPayload::Review { accepted: true, .. }));
        let model = span(&detail, "act:a-p0/m1");
        assert_eq!((model.kind.as_str(), model.cache_read_tokens, model.duration_ms), ("model", 800, 1500));
        assert!(matches!(&span(&detail, "turn:c-1").detail, SpanPayload::Chat { signals, .. } if signals.len() == 1));
        assert!(matches!(&span(&detail, "task:t-1").detail, SpanPayload::Worker { task_id, .. } if task_id == "t-1"));
        assert!(
            matches!(&span(&detail, "act:a-p0").detail, SpanPayload::Principal { trigger_kind, .. } if trigger_kind == "userSignal")
        );
        assert_eq!(detail.summary.span_count as usize, detail.spans.len());
        // Asked by any id in it, the same trace.
        assert_eq!(super::detail(&home.paths, &settings(), "t-2", &[]).unwrap().summary.id, "c-1");

        // `?turn=` finds the trace a turn is in, and each turn carries its trace.
        let found = super::list(&home.paths, &settings(), &query("turn=c-2"), &[]);
        assert_eq!(found.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["c-1"]);
        let mut view = super::super::planes::chat_view(&home.paths, &settings(), 50);
        attach(&home.paths, &settings(), &mut view.turns);
        let ids: Vec<Option<&str>> = view.turns.iter().map(|turn| turn.trace_id.as_deref()).collect();
        assert_eq!(ids, [Some("c-1"), Some("c-1")]);
    }

    #[test]
    fn logs_written_before_the_usage_fields_still_read() {
        let home = Home::new();
        home.turn(json!({ "turnId": "c-old", "at": home.ago(100), "origin": "userSay", "userText": "hello",
            "replyText": "hi", "tokens": 40, "cost": 0.1 }));
        let lines = [
            json!({ "event": "created", "at": home.ago(90), "priority": "P1", "topic": "Morning check",
                "trigger": { "kind": "schedulePrompt", "schedule": "s-1", "text": "check" } }),
            json!({ "event": "started", "at": home.ago(90) }),
            json!({ "event": "assistantTurn", "at": home.ago(85), "thinking": "", "text": "ok", "toolCalls": [], "stopReason": "stop" }),
            json!({ "event": "finished", "at": home.ago(80), "summary": "done", "tokens": 50, "cost": 0.03 }),
        ];
        home.activation_lines("a-old", &lines.iter().map(Value::to_string).collect::<Vec<_>>());
        home.decision(json!({ "seq": 1, "activationId": "a-old", "at": home.ago(80), "triggerKind": "schedulePrompt",
            "summary": "done", "tokens": 50, "cost": 0.03 }));
        assert_eq!(principal::read_activation(&home.paths, "a-old").len(), 4, "every old line parses");
        assert_eq!(DecisionJournal::new(&home.paths).load()[0].input_tokens, 0);
        assert_eq!(nypi_core::chat::read_turns(&home.paths)[0].duration_ms, 0);

        let list = list(&home.paths, &settings(), &query(""), &[]);
        let by_id = |id: &str| list.traces.iter().find(|trace| trace.id == id).unwrap();
        assert_eq!((by_id("c-old").origin.as_str(), by_id("c-old").total_cost), ("user", 0.1));
        let old = by_id("a-old");
        assert_eq!((old.origin.as_str(), old.total_cost, old.cache_hit_pct), ("schedule", 0.03, None));
        let detail = detail(&home.paths, &settings(), "a-old", &[]).unwrap();
        assert_eq!(span(&detail, "act:a-old").duration_ms, 10_000);
    }

    #[test]
    fn a_direct_tasks_answer_hangs_under_its_task() {
        use principal::Priority::P0;
        let home = Home::new();
        home.turn(json!({ "turnId": "c-3", "at": home.ago(500), "origin": "userSay", "userText": "Look it up",
            "signalsFired": [ { "topic": "Look it up", "urgency": "normal", "activationId": "a-d0" } ] }));
        home.activation(
            "a-d0",
            &[
                created(&home, 505, P0, "Look it up", user_signal("Look it up")),
                finished(&home, 501, "Started a direct task", 0.0),
            ],
        );
        home.task(TaskSpec {
            id: "t-3",
            goal: "Look it up",
            created: 500,
            ended: Some(450),
            state: "done",
            activation: Some("a-d0"),
            pulse: "p-3",
            session: "s3",
            ..Default::default()
        });
        home.decision(json!({ "seq": 1, "activationId": "a-wake", "at": home.ago(449), "triggerKind": "taskDelivered",
            "topic": "Deliver task t-3: Look it up", "tasksTouched": ["t-3"], "stimulatedChat": true,
            "disposition": "delivered_direct" }));
        home.turn(json!({ "turnId": "c-4", "at": home.ago(445), "origin": "principalStimulus",
            "stimulus": { "activation": "a-d0", "kind": "result", "headline": "Look it up", "mustConvey": ["The answer"] },
            "replyText": "The answer" }));

        let detail = detail(&home.paths, &settings(), "c-3", &[]).unwrap();
        let delivery = span(&detail, "delivery:c-4");
        assert_eq!((delivery.kind.as_str(), delivery.parent_id.as_deref()), ("delivery", Some("task:t-3")));
        assert_eq!(delivery.ref_id.as_deref(), Some("c-4"));
        assert!(
            matches!(&delivery.detail, SpanPayload::Delivery { must_convey, .. } if must_convey == &["The answer"])
        );
        assert_eq!(span(&detail, "turn:c-4").parent_id.as_deref(), Some("delivery:c-4"));
        assert_eq!(detail.summary.turn_ids, ["c-3", "c-4"]);
        let mut view = super::super::planes::chat_view(&home.paths, &settings(), 50);
        attach(&home.paths, &settings(), &mut view.turns);
        assert!(view.turns.iter().all(|turn| turn.trace_id.as_deref() == Some("c-3")));
    }

    /// Schedules, the webhook, idle time, and a task from a terminal begin traces of their own;
    /// the filters pick them out.
    #[test]
    fn traces_without_a_user_turn_and_the_filters() {
        use principal::Priority::{P1, P2};
        let home = Home::new();
        let schedule =
            Trigger::SchedulePrompt { schedule: "s-1".into(), text: "Morning check".into(), goal: None, focus: None };
        home.activation(
            "a-s",
            &[
                created(&home, 1000, P1, "Morning check", schedule),
                said(&home, 995, 500, usage(50, 50, 0, 5, 0.001), &[]),
                finished(&home, 990, "Checked", 0.001),
            ],
        );
        let inbound = Trigger::Inbound { source: "webhook".into(), note: String::new(), text: "a build failed".into() };
        home.activation(
            "a-w",
            &[
                created(&home, 900, P1, "Build failed", inbound),
                said(&home, 895, 500, usage(90, 10, 0, 5, 0.002), &[]),
                finished(&home, 890, "Noted", 0.002),
            ],
        );
        home.activation(
            "a-i",
            &[
                created(&home, 800, P2, "Idle pass", Trigger::Idle { why: "idle".into(), digest: String::new() }),
                said(&home, 795, 500, usage(10, 90, 0, 5, 0.001), &[]),
                finished(&home, 790, "Nothing to do", 0.001),
            ],
        );
        home.task(TaskSpec {
            id: "t-9",
            goal: "Deploy",
            created: 700,
            ended: Some(600),
            state: "failed",
            pulse: "p-9",
            session: "s9",
            origin: "tui",
            ..Default::default()
        });

        let all = list(&home.paths, &settings(), &query(""), &[]);
        let origin = |id: &str| all.traces.iter().find(|trace| trace.id == id).map(|trace| trace.origin.clone());
        assert_eq!(origin("a-s").as_deref(), Some("schedule"));
        assert_eq!(origin("a-w").as_deref(), Some("webhook"));
        assert_eq!(origin("a-i").as_deref(), Some("dmn"));
        assert_eq!(origin("t-9").as_deref(), Some("direct"));
        // Newest first.
        assert_eq!(all.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["t-9", "a-i", "a-w", "a-s"]);

        let ids = |ask: &str| {
            list(&home.paths, &settings(), &query(ask), &[])
                .traces
                .into_iter()
                .map(|trace| trace.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("anomaly=error"), ["t-9"]);
        assert_eq!(ids("status=error"), ["t-9"]);
        assert_eq!(ids("anomaly=slow"), ["t-9"]);
        assert_eq!(ids("anomaly=low_cache"), ["a-w"]);
        assert!(ids("anomaly=retry").is_empty() && ids("anomaly=unchecked").is_empty());
        assert_eq!(ids("origin=dmn"), ["a-i"]);
        assert_eq!(ids("origin=autonomous").len(), 4);
        assert_eq!(ids("q=morning"), ["a-s"]);
        let cut = list(&home.paths, &settings(), &query("limit=2"), &[]);
        assert_eq!((cut.traces.len(), cut.total), (2, 4));
        // Only what is within the hours asked for.
        assert!(ids("hours=1").contains(&"a-s".to_string()));
        assert!(detail(&home.paths, &settings(), "a-none", &[]).is_none());
    }

    /// A running task between commands is waiting on its model: that shows as a row of its own,
    /// open from its last command to now.
    #[test]
    fn a_task_between_commands_shows_its_model_call_under_way() {
        let home = Home::new();
        home.task(TaskSpec {
            id: "t-think",
            goal: "Think it over",
            created: 40,
            state: "running",
            pulse: "p-think",
            session: "s-think",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(40, "p-think", None, json!({ "kind": "userMessage" })),
            home.assistant(35, "p-think", "s-think", usage(10, 0, 0, 1, 0.0), &[("w-1", "ls", json!({}))]),
            home.tool_result(34, "p-think", "s-think", "w-1", "a b c", false),
        ]);
        let flights = [PlaneLive {
            plane: "worker".into(),
            id: "process-2".into(),
            step: "Thinking".into(),
            tools: vec![nypi_board_proto::ToolLive {
                call_id: "w-1".into(),
                name: "ls".into(),
                status: "ok".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let detail = detail(&home.paths, &settings(), "t-think", &flights).unwrap();
        assert_eq!(span(&detail, "task:t-think").status, "running");
        assert_eq!(span(&detail, "task:t-think/tool:w-1").status, "ok");
        let now = span(&detail, "task:t-think/now");
        assert_eq!((now.status.as_str(), now.label.as_str()), ("running", "Model call"));
        assert!(now.duration_ms >= 30_000, "{}", now.duration_ms);
    }

    #[test]
    fn what_is_in_flight_shows_as_running() {
        use principal::Priority::P0;
        let home = Home::new();
        home.turn(json!({ "turnId": "c-5", "at": home.ago(60), "origin": "userSay", "userText": "Build it",
            "signalsFired": [ { "topic": "Build it", "urgency": "normal", "activationId": "a-run" } ] }));
        home.activation(
            "a-run",
            &[
                created(&home, 62, P0, "Build it", user_signal("Build it")),
                ActivationEvent::Started { at: home.ago(62) },
                tool(&home, 50, "start_task", json!({}), "Started task t-run (pulse p-run)."),
            ],
        );
        home.task(TaskSpec {
            id: "t-run",
            goal: "Build it",
            created: 50,
            state: "running",
            activation: Some("a-run"),
            pulse: "p-run",
            session: "s-run",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(50, "p-run", None, json!({ "kind": "userMessage" })),
            home.assistant(
                40,
                "p-run",
                "s-run",
                usage(10, 0, 0, 1, 0.0),
                &[("w-run", "bash", json!({ "command": "make" }))],
            ),
        ]);
        let flights = [
            PlaneLive { plane: "principal".into(), id: "a-run".into(), step: "Thinking".into(), ..Default::default() },
            PlaneLive {
                plane: "worker".into(),
                id: "process-1".into(),
                step: "Calling bash".into(),
                tools: vec![nypi_board_proto::ToolLive {
                    call_id: "w-run".into(),
                    name: "bash".into(),
                    status: "running".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            PlaneLive {
                plane: "chat".into(),
                id: "p-chat".into(),
                step: "Writing".into(),
                origin: "the user".into(),
                started_at: home.ago(2),
                ..Default::default()
            },
        ];
        let list = list(&home.paths, &settings(), &query(""), &flights);
        let trace = list.traces.iter().find(|trace| trace.id == "c-5").unwrap();
        assert_eq!((trace.status.as_str(), trace.ended_at.as_ref()), ("running", None));
        assert!(trace.duration_ms >= 60_000);
        let detail = detail(&home.paths, &settings(), "c-5", &flights).unwrap();
        assert_eq!(span(&detail, "act:a-run").status, "running");
        assert_eq!(span(&detail, "task:t-run").status, "running");
        assert_eq!(span(&detail, "task:t-run/tool:w-run").status, "running");
        // The activation's step under way is a row of its own, open from its last step to now.
        let now = span(&detail, "act:a-run/now");
        assert_eq!((now.status.as_str(), now.label.as_str()), ("running", "Model call 1 · Thinking"));
        assert_eq!(now.parent_id.as_deref(), Some("act:a-run"));
        let tool = span(&detail, "act:a-run/tool:call-start_task-50");
        assert_eq!(now.start_ms, tool.start_ms + tool.duration_ms, "it starts where the last step ended");
        assert!(now.duration_ms >= 49_000, "{}", now.duration_ms);
        // A task with a command running needs no row for its model.
        assert!(!detail.spans.iter().any(|span| span.id == "task:t-run/now"));
        // Chat's turn for the user, not logged yet, is a trace of its own.
        let live = list.traces.iter().find(|trace| trace.id == "live-p-chat").expect("the turn in flight");
        assert_eq!((live.status.as_str(), live.origin.as_str()), ("running", "user"));
        assert!(super::detail(&home.paths, &settings(), "live-p-chat", &flights).is_some());
        assert!(list.traces.iter().filter(|trace| trace.status == "running").count() == 2);
    }
}
