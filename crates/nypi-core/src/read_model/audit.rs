//! The audit log as the read model reads it (decisions D115, D117, D121): records told apart by
//! their raw text before any is parsed, each kept only as far as a scan reads it (`slim`), and
//! one scan of the workers' model and tool calls and of what the harness did around every
//! plane's (`scan`), shared by traces, telemetry, and `inspect_system`, kept as the records come
//! in (`Scanner`, decision D157). The alerts and the model calls the cost index counts are not a
//! scan's: each is taken from its record once, as the record is read (`alert_of`, `logged_call`,
//! decisions D147 and D157).

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::usage::Usage;

/// A tool result's text kept: what a span shows, and a little more.
const RESULT_CHARS: usize = 4000;

/// A line's time, read from its raw text: its keys are written sorted, so `ts` is its last field
/// (a `"ts":"` inside a value would have its quotes escaped).
pub fn raw_ts(line: &str) -> Option<&str> {
    let at = line.rfind("\"ts\":\"")? + 6;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// A line's `cause`, read from its raw text: sorted first, it opens the line when there is one.
pub fn raw_cause(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("{\"cause\":\"")?;
    Some(&rest[..rest.find('"')?])
}

/// Whether a line is a pulse's.
pub fn raw_is_pulse(line: &str) -> bool {
    raw_source(line) == Some("pulse")
}

/// A line's `source`, read from its raw text: after it come only the task and trace a run's own
/// record names, and `ts`, so it is the last `source` of the line.
pub fn raw_source(line: &str) -> Option<&str> {
    let at = line.rfind(",\"source\":\"")? + 11;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// The task a run's own record names (decision D135), read from its raw text: the field after the
/// line's own `source`, so never one inside its payload. None in records written before, and in
/// those of no task.
pub fn raw_task(line: &str) -> Option<&str> {
    let source = line.rfind(",\"source\":\"")? + 11;
    let rest = &line[source..];
    let rest = rest[rest.find('"')?..].strip_prefix("\",\"taskId\":\"")?;
    Some(&rest[..rest.find('"')?])
}

/// Every line, parsed: for a reader that wants all of a window.
pub fn parse(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok()
}

/// Milliseconds since the epoch of an RFC 3339 time.
pub fn ms_of(at: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(at).ok().map(|at| at.timestamp_millis())
}

/// A record as far as a scan reads it, or None when no scan reads it.
pub(super) fn slim(record: Value) -> Option<Value> {
    let source = record["source"].as_str().unwrap_or_default().to_string();
    let payload = &record["payload"];
    let kept = match source.as_str() {
        "pulse" => {
            let inner = &payload["payload"];
            let alert = &inner["alert"];
            json!({ "id": payload["id"], "causation": payload["causation"],
                    "payload": { "kind": inner["kind"], "callId": inner["callId"], "durationMs": inner["durationMs"],
                                 "alert": alert.is_object().then(|| json!({ "level": alert["level"], "message": alert["message"], "at": alert["at"] })) } })
        }
        "agent" if payload["type"] == "message_end" => {
            json!({ "type": "message_end", "message": message(&payload["message"])? })
        }
        "approval" => json!({
            "stage": payload["stage"], "autoApproved": payload["autoApproved"],
            "request": payload.get("request").map(|r| json!({ "callId": r["callId"], "tool": r["tool"], "summary": r["summary"] })),
            "decision": payload.get("decision").map(|d| json!({ "callId": d["callId"], "approved": d["approved"], "note": d["note"] })),
        }),
        "fabric" if payload["result"].is_object() => json!({ "result": { "isError": payload["result"]["isError"] } }),
        "harness" | "chat" | "principal" if payload["retry"].is_object() || payload["compaction"].is_object() => {
            json!({ "retry": payload["retry"], "compaction": payload["compaction"], "activation": payload["activation"] })
        }
        // The inbox shows an alert by its level, words, and time.
        "alert" => json!({ "level": payload["level"], "message": payload["message"], "at": payload["at"] }),
        _ => return None,
    };
    let mut slim = json!({ "ts": record["ts"], "session": record["session"], "seq": record["seq"],
                           "cause": record["cause"], "source": source, "payload": kept });
    for key in ["taskId", "round", "traceId"] {
        if !record[key].is_null() {
            slim[key] = record[key].clone();
        }
    }
    Some(slim)
}

/// A model call or tool result without what no scan reads.
fn message(message: &Value) -> Option<Value> {
    let role = message["role"].as_str()?;
    let mut kept = Map::new();
    for key in ["role", "stopReason", "timestamp", "api", "provider", "model", "usage", "toolCallId", "isError"] {
        if !message[key].is_null() {
            kept.insert(key.into(), message[key].clone());
        }
    }
    let blocks = message["content"].as_array().cloned().unwrap_or_default();
    let content: Vec<Value> = match role {
        "assistant" => blocks
            .into_iter()
            .filter(|block| block["type"] == "toolCall")
            .map(|mut block| {
                shorten(&mut block["arguments"]);
                block
            })
            .collect(),
        "toolResult" => {
            let text = match &message["content"] {
                Value::String(text) => text.clone(),
                _ => blocks.iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"),
            };
            let mut cut: String = text.chars().take(RESULT_CHARS).collect();
            // Whether a call ran out of time is read from its output: keep that said.
            if cut.len() < text.len()
                && text.to_lowercase().contains("timed out")
                && !cut.to_lowercase().contains("timed out")
            {
                cut.push_str("\n(timed out)");
            }
            vec![json!({ "type": "text", "text": cut })]
        }
        _ => return None,
    };
    kept.insert("content".into(), Value::Array(content));
    Some(Value::Object(kept))
}

/// Long strings in a call's arguments (a file `write` carries whole) cut to what a label shows.
fn shorten(value: &mut Value) {
    const KEEP: usize = 600;
    match value {
        Value::String(text) if text.len() > KEEP => {
            let cut: String = text.chars().take(KEEP).collect();
            *text = format!("{cut}…");
        }
        Value::Array(items) => items.iter_mut().for_each(shorten),
        Value::Object(fields) => fields.values_mut().for_each(shorten),
        _ => {}
    }
}

/// One model call any plane logged to the audit log (`message_end` of an assistant message), as
/// the cost index keeps it: the line's time, its source (`agent` is a worker's), and what it spent.
#[derive(Clone, Debug, PartialEq)]
pub struct LoggedCall {
    /// Present for a background or compaction request billed separately from the plane's turns.
    pub service: Option<crate::oneshot::ModelService>,
    pub external: bool,
    pub at: i64,
    pub source: String,
    pub model: String,
    pub usage: Usage,
    pub error: bool,
    pub latency_ms: Option<u64>,
}

/// A record's model call, when it is one: what the cost index keeps of a `message_end` of an
/// assistant message, of any plane. Taken from the record as its line is read for everything else
/// (`ReadCache`, decision D157), so no line is parsed twice.
pub(super) fn logged_call(record: &Value) -> Option<LoggedCall> {
    let payload = &record["payload"];
    if record["source"] == "model_service" {
        return Some(LoggedCall {
            service: Some(serde_json::from_value(payload["service"].clone()).ok()?),
            external: false,
            at: record["ts"].as_str().and_then(ms_of)?,
            source: "model_service".into(),
            model: payload["model"].as_str()?.into(),
            usage: Usage::of_message(&payload["usage"]),
            error: payload["error"].as_bool()?,
            latency_ms: payload["durationMs"].as_u64(),
        });
    }
    let message = &payload["message"];
    if payload["type"] != "message_end" || message["role"] != "assistant" {
        return None;
    }
    let at = record["ts"].as_str().and_then(ms_of)?;
    let started = message["timestamp"].as_i64().filter(|started| *started > 0 && *started <= at);
    Some(LoggedCall {
        service: None,
        external: message["api"] == "acp",
        at,
        source: record["source"].as_str().unwrap_or_default().to_string(),
        model: model_name(message),
        usage: Usage::of_message(&message["usage"]),
        error: message["stopReason"] == "error",
        latency_ms: started.map(|started| at.saturating_sub(started) as u64).filter(|ms| *ms < 3_600_000),
    })
}

/// `provider/model`, or the model alone.
fn model_name(message: &Value) -> String {
    match (message["provider"].as_str(), message["model"].as_str()) {
        (Some(provider), Some(model)) if !provider.is_empty() => format!("{provider}/{model}"),
        (_, Some(model)) => model.to_string(),
        _ => String::new(),
    }
}

/// What a record hangs from: the run it is of, as it was written to name it (decision D135), and
/// the pulse and session a record written before is placed by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    pub cause: String,
    pub session: String,
    /// The task, its round, and its trace: the record's own words.
    pub task: Option<String>,
    pub round: u32,
    pub trace_id: Option<String>,
}

impl Origin {
    fn of(record: &Value) -> Origin {
        let text = |key: &str| record[key].as_str().map(str::to_string);
        Origin {
            cause: text("cause").unwrap_or_default(),
            session: text("session").unwrap_or_default(),
            task: text("taskId"),
            round: u32_of(&record["round"]),
            trace_id: text("traceId"),
        }
    }
}

/// One model call of a worker's, from its `message_end`.
#[derive(Clone)]
pub struct ModelCall {
    pub external: bool,
    pub at: i64,
    pub origin: Origin,
    pub model: String,
    pub usage: Usage,
    pub error: bool,
    /// From the message's own time to its end, when the message has one.
    pub latency_ms: Option<u64>,
}

/// One tool call of a worker's: asked in a model call, finished by its result.
#[derive(Clone)]
pub struct ToolUse {
    pub at: i64,
    pub origin: Origin,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    pub duration_ms: Option<u64>,
    pub ended: Option<i64>,
    pub output: Option<String>,
    pub is_error: bool,
    pub timed_out: bool,
}

#[derive(Clone)]
pub enum Note {
    Retry { attempt: u32, max_attempts: u32, delay_ms: u64, error: String },
    RetryEnd { attempt: u32, success: bool, error: String },
    Compaction { reason: String, tokens_before: u64 },
    Approval { tool: String, summary: String, decided: Option<(i64, bool, String)> },
}

/// Something the harness did: a retry, a compaction, an approval asked.
#[derive(Clone)]
pub struct HarnessNote {
    pub at: i64,
    pub origin: Origin,
    /// `worker`, `chat`, or `principal`, by the source that wrote it.
    pub plane: &'static str,
    /// The activation a Principal's retry was of.
    pub activation: Option<String>,
    pub note: Note,
}

#[derive(Default)]
pub struct AuditScan {
    pub calls: Vec<ModelCall>,
    pub tools: Vec<ToolUse>,
    pub harness: Vec<HarnessNote>,
    /// Every pulse, in log order: its id and the pulse that caused it.
    pub pulses: Vec<(String, Option<String>)>,
    /// The approval reviewer's decisions, and the fabric's finished calls (decision D111).
    pub guardian_auto_approved: u32,
    pub guardian_escalated: u32,
    pub fabric_calls: u32,
    pub fabric_errors: u32,
    /// Alerts raised at the error level.
    pub alert_errors: u32,
}

/// An alert, however it was recorded (an `alert` record, or a pulse of kind `alert`).
#[derive(Clone, Debug, PartialEq)]
pub struct AlertNote {
    /// When its record was written (ms): what a window of alerts is told by.
    pub at: i64,
    /// The record's key (`<session>:<seq>`), which the inbox item names.
    pub key: String,
    pub level: String,
    pub message: String,
    /// When it was raised.
    pub since: String,
}

fn u32_of(value: &Value) -> u32 {
    value.as_u64().unwrap_or(0) as u32
}

/// A message's text, whether it is a string or blocks.
pub fn text_of(content: &Value) -> String {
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

/// The workers' model and tool calls since `since`, and what the harness did around every
/// plane's. Chat's own agent events (source `chat`) are left out: its turn log has them.
pub fn scan<'a>(records: impl IntoIterator<Item = &'a Value>, since: i64) -> AuditScan {
    let mut scanner = Scanner::default();
    records.into_iter().for_each(|record| scanner.take(record));
    scanner.since(since)
}

/// A scan kept as its records come in (decision D157): everything the records hold, whatever
/// their time, so the records appended since are taken in alone, and a window is cut from it when
/// it is asked for (`since`). What a scan from `since` would have found is what the cut keeps: a
/// tool's result and an approval's answer come after what they answer, so one whose call or
/// question is before `since` is dropped with it either way.
#[derive(Default)]
pub struct Scanner {
    all: AuditScan,
    tool_at: HashMap<String, usize>,
    approval_at: HashMap<String, usize>,
    /// A finished tool call's length, from its pulse, by its call's id.
    durations: HashMap<String, u64>,
    /// When the approval reviewer decided, and whether it let the call run.
    guardian: Vec<(i64, bool)>,
    /// When the fabric finished a call, and whether it failed.
    fabric: Vec<(i64, bool)>,
    /// When an alert at the error level was recorded.
    alert_errors: Vec<i64>,
}

impl Scanner {
    /// Take in the next record of the log.
    pub fn take(&mut self, record: &Value) {
        let Some(at) = record["ts"].as_str().and_then(ms_of) else { return };
        let audit = &mut self.all;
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
                self.durations.insert(call.to_string(), ms);
            }
            return;
        }
        let origin = Origin::of(record);
        if source == "approval" && payload["stage"] == "guardian" {
            self.guardian.push((at, payload["autoApproved"] == true));
        }
        if source == "fabric" && payload["result"].is_object() {
            self.fabric.push((at, payload["result"]["isError"] == true));
        }
        match source {
            "alert" if payload["level"] == "error" => self.alert_errors.push(at),
            "agent" if payload["type"] == "message_end" => {
                let message = &payload["message"];
                match message["role"].as_str().unwrap_or_default() {
                    "assistant" => {
                        let started = message["timestamp"].as_i64().filter(|started| *started > 0 && *started <= at);
                        audit.calls.push(ModelCall {
                            external: message["api"] == "acp",
                            at,
                            origin: origin.clone(),
                            model: model_name(message),
                            usage: Usage::of_message(&message["usage"]),
                            error: message["stopReason"] == "error",
                            latency_ms: started
                                .map(|started| at.saturating_sub(started) as u64)
                                .filter(|ms| *ms < 3_600_000),
                        });
                        for block in message["content"].as_array().into_iter().flatten() {
                            if block["type"] != "toolCall" {
                                continue;
                            }
                            let call_id = block["id"].as_str().unwrap_or_default().to_string();
                            self.tool_at.insert(call_id.clone(), audit.tools.len());
                            audit.tools.push(ToolUse {
                                at,
                                origin: origin.clone(),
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
                        if let Some(&index) = self.tool_at.get(call) {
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
                    _ => return,
                };
                let plane = match source {
                    "chat" => "chat",
                    "principal" => "principal",
                    _ => "worker",
                };
                let activation = payload["activation"].as_str().map(str::to_string);
                audit.harness.push(HarnessNote { at, origin, plane, activation, note });
            }
            "harness" if payload["compaction"].is_object() => {
                let compaction = &payload["compaction"];
                audit.harness.push(HarnessNote {
                    at,
                    origin,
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
                    self.approval_at.insert(call, audit.harness.len());
                    audit.harness.push(HarnessNote {
                        at,
                        origin,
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
                    if let Some(&index) = self.approval_at.get(call)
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

    /// What a scan of the same records from `since` (ms) finds. Every pulse is kept: a chain of
    /// pulses reaches back before any window.
    pub fn since(&self, since: i64) -> AuditScan {
        let all = &self.all;
        let count = |events: &[(i64, bool)], which: bool| {
            events.iter().filter(|(at, what)| *at >= since && *what == which).count() as u32
        };
        AuditScan {
            calls: all.calls.iter().filter(|call| call.at >= since).cloned().collect(),
            tools: all
                .tools
                .iter()
                .filter(|tool| tool.at >= since)
                .map(|tool| ToolUse {
                    duration_ms: self
                        .durations
                        .get(&tool.call_id)
                        .copied()
                        .or(tool.ended.map(|ended| ended.saturating_sub(tool.at).max(0) as u64)),
                    ..tool.clone()
                })
                .collect(),
            harness: all.harness.iter().filter(|note| note.at >= since).cloned().collect(),
            pulses: all.pulses.clone(),
            guardian_auto_approved: count(&self.guardian, true),
            guardian_escalated: count(&self.guardian, false),
            fabric_calls: self.fabric.iter().filter(|(at, _)| *at >= since).count() as u32,
            fabric_errors: count(&self.fabric, true),
            alert_errors: self.alert_errors.iter().filter(|at| **at >= since).count() as u32,
        }
    }
}

/// The alert a kept record holds, as the inbox shows it; None for every other record, and for an
/// alert whose record has no time to tell its day by.
pub(super) fn alert_of(record: &Value) -> Option<AlertNote> {
    let payload = &record["payload"];
    let alert = match record["source"].as_str()? {
        "alert" => payload,
        "pulse" if payload["payload"]["kind"] == "alert" => &payload["payload"]["alert"],
        _ => return None,
    };
    Some(AlertNote {
        at: record["ts"].as_str().and_then(ms_of)?,
        key: format!("{}:{}", record["session"].as_str().unwrap_or_default(), record["seq"]),
        level: alert["level"].as_str()?.to_lowercase(),
        message: alert["message"].as_str()?.to_string(),
        since: alert["at"].as_str().or(record["ts"].as_str()).unwrap_or_default().to_string(),
    })
}

impl AuditScan {
    /// The retry notices of every plane: each attempt begun and each run of retries ended.
    pub fn retry_notices(&self) -> u32 {
        self.harness.iter().filter(|note| matches!(note.note, Note::Retry { .. } | Note::RetryEnd { .. })).count()
            as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window's lines are told by their raw time, cause, and source, and a model call is found
    /// in its record.
    #[test]
    fn lines_are_told_apart_by_their_raw_text() {
        let line = |value: Value| serde_json::to_string(&value).unwrap();
        let caused =
            line(json!({ "cause": "p-1", "payload": {}, "source": "agent", "ts": "2026-11-25T10:00:01+00:00" }));
        let pulse = line(json!({ "payload": { "id": "p-1" }, "source": "pulse", "ts": "2026-11-25T10:00:00+00:00" }));
        assert_eq!(raw_cause(&caused), Some("p-1"));
        assert_eq!(raw_ts(&caused), Some("2026-11-25T10:00:01+00:00"));
        assert!(raw_is_pulse(&pulse) && !raw_is_pulse(&caused));
        let call = line(json!({ "payload": { "type": "message_end", "message": { "role": "assistant",
            "provider": "faux", "model": "m", "usage": { "input": 5, "cacheRead": 15, "cost": { "total": 0.5 } },
            "stopReason": "stop", "timestamp": 1_795_600_800_500i64 } }, "source": "agent", "ts": "2026-11-25T10:00:01+00:00" }));
        let found = logged_call(&parse(&call).unwrap()).unwrap();
        assert_eq!((found.model.as_str(), found.usage.cache_read_tokens, found.usage.cost), ("faux/m", 15, 0.5));
        assert_eq!(found.latency_ms, Some(500));
        assert!(logged_call(&parse(&caused).unwrap()).is_none());
    }

    /// A result stamped before its call (another process's clock behind) has no length rather
    /// than one of half a billion years.
    #[test]
    fn a_result_stamped_before_its_call_takes_no_time() {
        let call = json!({ "ts": "2026-11-25T10:00:05+00:00", "source": "agent", "payload": { "type": "message_end",
            "message": { "role": "assistant", "content": [ { "type": "toolCall", "id": "c1", "name": "bash",
                "arguments": {} } ], "stopReason": "toolUse", "timestamp": 1 } } });
        let result = json!({ "ts": "2026-11-25T10:00:01+00:00", "source": "agent", "payload": { "type": "message_end",
            "message": { "role": "toolResult", "toolCallId": "c1", "content": [], "isError": false } } });
        let scanned = scan([&call, &result], 0);
        assert_eq!(scanned.tools.len(), 1);
        assert_eq!(scanned.tools[0].duration_ms, Some(0));
    }

    /// A pulse is kept as far as something reads it and no further: its id and cause for the
    /// causal graph, a finished tool call's duration, and an alert for the inbox. What only the
    /// System map's day counts read (the publishing module, a settled run's status, a failed
    /// call) went with the map (decision D151).
    #[test]
    fn a_pulse_is_kept_only_as_far_as_it_is_read() {
        let pulse = |seq: u64, id: &str, cause: Option<&str>, inner: Value| {
            json!({ "ts": "2026-11-25T10:00:02+00:00", "session": "s", "seq": seq, "source": "pulse", "cause": cause,
                "payload": { "id": id, "causation": cause, "source": { "module": "runtime", "channel": "cli" },
                    "payload": inner } })
        };
        let call = json!({ "ts": "2026-11-25T10:00:01+00:00", "source": "agent", "payload": { "type": "message_end",
            "message": { "role": "assistant", "content": [ { "type": "toolCall", "id": "c1", "name": "bash",
                "arguments": {} } ], "stopReason": "toolUse", "timestamp": 1 } } });
        let finished = pulse(
            2,
            "p-2",
            Some("p-1"),
            json!({ "kind": "toolFinished", "callId": "c1", "durationMs": 1200,
            "isError": true, "tool": "bash" }),
        );
        let settled = pulse(3, "p-3", Some("p-1"), json!({ "kind": "runSettled", "status": { "kind": "done" } }));
        let alert = pulse(
            4,
            "p-4",
            None,
            json!({ "kind": "alert", "alert": { "level": "Error", "message": "disk full",
            "at": "2026-11-25T10:00:02+00:00" } }),
        );
        let kept: Vec<Value> = [call, finished, settled, alert].into_iter().filter_map(slim).collect();
        assert_eq!(kept.len(), 4);

        let scanned = scan(&kept, 0);
        let pulses: Vec<(&str, Option<&str>)> =
            scanned.pulses.iter().map(|(id, cause)| (id.as_str(), cause.as_deref())).collect();
        assert_eq!(pulses, [("p-2", Some("p-1")), ("p-3", Some("p-1")), ("p-4", None)]);
        assert_eq!(scanned.tools[0].duration_ms, Some(1200), "the call's own length, from its pulse");
        let raised: Vec<AlertNote> = kept.iter().filter_map(alert_of).collect();
        assert_eq!((raised.len(), raised[0].level.as_str(), raised[0].message.as_str()), (1, "error", "disk full"));
        for record in &kept[1..] {
            let text = record.to_string();
            for unread in ["module", "isError", "status", "channel"] {
                assert!(!text.contains(unread), "{unread} is read by nothing: {text}");
            }
        }
    }

    /// A run's own record is told by the task it names beside its source, never by one its payload
    /// quotes; what a scan keeps of it names it still.
    #[test]
    fn a_record_names_the_task_it_is_of() {
        let quoted = json!({ "type": "message_end", "taskId": "t-9", "text": "\",\"source\":\"agent\",\"taskId\":\"t-9\"",
            "inner": { "source": "agent", "taskId": "t-9" } });
        let mut record = json!({ "cause": "p-1", "payload": quoted, "seq": 1, "session": "s", "source": "agent",
            "ts": "2026-11-25T10:00:01+00:00" });
        assert_eq!(raw_task(&record.to_string()), None);
        for (key, value) in [("taskId", json!("t-1")), ("round", json!(2)), ("traceId", json!("c-1"))] {
            record[key] = value;
        }
        let line = record.to_string();
        assert_eq!((raw_task(&line), raw_source(&line), raw_cause(&line)), (Some("t-1"), Some("agent"), Some("p-1")));
        assert_eq!(raw_ts(&line), Some("2026-11-25T10:00:01+00:00"));
        record["payload"] = json!({ "type": "message_end", "message": { "role": "assistant", "content": [] } });
        let kept = slim(record).unwrap();
        let scanned = scan([&kept], 0);
        let origin = &scanned.calls[0].origin;
        assert_eq!((origin.task.as_deref(), origin.round, origin.trace_id.as_deref()), (Some("t-1"), 2, Some("c-1")));
    }
}
