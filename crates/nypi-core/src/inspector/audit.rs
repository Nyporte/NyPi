//! The audit log's writer (principle A1, docs/architecture.md §3.5): every record appended to
//! `audit/<date>.jsonl` with the session, a sequence number, and the pulse that caused it, each
//! line written whole in one call, through the vault's append for a log that is not synced line
//! by line (`nypi_vault::jsonl::append_unsynced`, decision D150). So it is written as every log
//! is: under the day's file's one write lock, which the Inspectors of one process that write the
//! same folder (the conversation's, a task's beside it) share however each spells it, so their
//! lines never mix (decision D104); the user's alone; and on a fresh line after one a crash
//! tore. Every payload goes through the home's secret scrubber before it is written, whoever
//! recorded it. A run's own records also name its task, round, and trace as they are written
//! (decision D135), so a reader never works out from times and sessions which task a record
//! was of.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nypi_agent::AgentEvent;
use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::alerts::{Alert, AlertLevel};
use crate::ledger::TaskId;
use crate::pulse::{Delivery, Pulse, PulseId, PulsePayload};

/// What a run works on, as its records name it (decision D135).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    pub task: TaskId,
    /// The round it is in: 0 until it is sent back.
    pub round: u32,
    /// The causal trace the task is of, when it has one.
    pub trace_id: Option<String>,
}

/// The run under way, as the records written meanwhile are linked to it.
#[derive(Clone, Default)]
struct Moment {
    /// The pulse whose run is in progress; every record written meanwhile names it.
    cause: Option<PulseId>,
    work: Option<Work>,
}

/// The session and work that initiated one service request, kept until every reply is recorded.
pub(crate) struct ServiceOrigin {
    session: String,
    moment: Moment,
}

impl ServiceOrigin {
    /// Services shared by several planes have no single worker to charge.
    pub(crate) fn without_task(mut self) -> Self {
        self.moment = Moment::default();
        self
    }

    /// A delayed observer pulse or a harness permission belongs only to the named task.
    pub(crate) fn for_task(self, task: Option<&str>) -> Self {
        if self.moment.work.as_ref().is_some_and(|work| Some(work.task.0.as_str()) == task) {
            self
        } else {
            self.without_task()
        }
    }
}

/// Whether a record linked to the cause of the moment is the run's own, by who wrote it. The
/// conversation's Inspector is shared: chat, the Principal, the channels, and the hub record
/// through it while its worker runs something of another trace, and their records would be
/// counted as that task's.
fn of_the_run(source: &str) -> bool {
    matches!(source, "agent" | "harness" | "approval" | "fabric" | "board" | "alert" | "thinking")
}

/// Whether a pulse is of the run `cause` began: what that pulse led to, or a message handed to
/// the run (`delivered`). The pulse that began it was published before the run was; the task's
/// record names it (`TaskRecord::pulses`). A delivered message cannot be told by the pulse: chat,
/// which shares the conversation's thread, publishes what the user says to it exactly as a
/// worker's front end does, a steer included.
fn pulse_of_the_run(pulse: &Pulse, cause: Option<&PulseId>, delivered: bool) -> bool {
    let caused = cause.is_some() && pulse.causation.as_ref() == cause;
    let handed = matches!(
        pulse.payload,
        PulsePayload::UserMessage { delivery: Delivery::Steer | Delivery::FollowUp, .. }
            | PulsePayload::Delegated { delivery: Delivery::Steer | Delivery::FollowUp, .. }
    );
    caused || (delivered && handed)
}

/// Appends records to one audit folder, as one session, linked to the cause of the moment.
pub(super) struct AuditWriter {
    dir: PathBuf,
    session_id: Mutex<String>,
    moment: Mutex<Moment>,
    seq: AtomicU64,
    /// Where a failed write is told: losing the audit trail is itself worth an alert.
    failures: mpsc::UnboundedSender<Alert>,
    scrubber: Arc<LiveScrubber>,
}

impl AuditWriter {
    /// The folder of the audit files.
    pub(super) fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    pub(super) fn new(
        dir: PathBuf,
        session_id: &str,
        failures: mpsc::UnboundedSender<Alert>,
        scrubber: Arc<LiveScrubber>,
    ) -> AuditWriter {
        AuditWriter {
            dir,
            session_id: Mutex::new(session_id.to_string()),
            moment: Mutex::default(),
            seq: AtomicU64::new(0),
            failures,
            scrubber,
        }
    }

    pub(super) fn set_session(&self, session_id: &str) {
        *self.session_id.lock().unwrap() = session_id.to_string();
    }

    pub(super) fn set_cause(&self, cause: Option<PulseId>) {
        self.moment.lock().unwrap().cause = cause;
    }

    pub(super) fn cause(&self) -> Option<PulseId> {
        self.moment.lock().unwrap().cause.clone()
    }

    pub(super) fn set_work(&self, work: Option<Work>) {
        self.moment.lock().unwrap().work = work;
    }

    /// Append a record linked to the cause of the moment.
    pub(super) fn record(&self, source: &str, payload: Value) {
        let Moment { cause, work } = self.moment.lock().unwrap().clone();
        self.append(source, payload, cause.as_ref(), work.filter(|_| of_the_run(source)));
    }

    /// Append a pulse, linked to the cause of the moment like any record. `delivered` says it
    /// hands a message to the run under way.
    pub(super) fn pulse(&self, pulse: &Pulse, delivered: bool) {
        let Moment { cause, work } = self.moment.lock().unwrap().clone();
        let work = work.filter(|_| pulse_of_the_run(pulse, cause.as_ref(), delivered));
        self.append("pulse", serde_json::to_value(pulse).unwrap_or(Value::Null), cause.as_ref(), work);
    }

    /// Append a record linked to `cause`, whatever the cause of the moment is: another module's,
    /// never of the run under way.
    pub(super) fn write(&self, source: &str, payload: Value, cause: Option<&PulseId>) {
        self.append(source, payload, cause, None);
    }

    /// Bind a provider call to the session and run that started it.
    pub(super) fn service_origin(&self) -> ServiceOrigin {
        ServiceOrigin { session: self.session_id.lock().unwrap().clone(), moment: self.moment.lock().unwrap().clone() }
    }

    /// A response can arrive after the next task or session starts.
    pub(super) fn service_receipt(&self, origin: &ServiceOrigin, payload: Value) {
        self.append_at(
            &origin.session,
            "model_service",
            payload,
            origin.moment.cause.as_ref(),
            origin.moment.work.as_ref(),
        );
    }

    fn append(&self, source: &str, payload: Value, cause: Option<&PulseId>, work: Option<Work>) {
        let session = self.session_id.lock().unwrap().clone();
        self.append_at(&session, source, payload, cause, work.as_ref());
    }

    fn append_at(&self, session: &str, source: &str, mut payload: Value, cause: Option<&PulseId>, work: Option<&Work>) {
        // Scrubbed as a value: in JSON text a secret holding a newline or a quote is escaped
        // and no longer matches.
        self.scrubber.scrub_value(&mut payload);
        let mut record = json!({
            "ts": chrono::Utc::now().to_rfc3339(),
            "session": session,
            "seq": self.seq.fetch_add(1, Ordering::SeqCst),
            "source": source,
            "payload": payload,
        });
        if let Some(cause) = cause {
            record["cause"] = json!(cause);
        }
        // Beside the payload, not in it. The keys are written sorted, which readers of the raw
        // text count on: `cause` first, `source` before these two, `ts` last.
        if let Some(Work { task, round, trace_id }) = work {
            record["taskId"] = json!(task);
            record["round"] = json!(round);
            if let Some(trace_id) = trace_id {
                record["traceId"] = json!(trace_id);
            }
        }
        // Not synced: a line for every message and call of every run, each sync a few
        // milliseconds. The line is one write to a file opened to append, so another process's
        // line lands before or after it, never inside.
        let file = self.dir.join(format!("{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
        if let Err(error) = nypi_vault::jsonl::append_unsynced(&file, &record) {
            let _ = self.failures.send(Alert::new(AlertLevel::Error, format!("Audit log write failed: {error}")));
        }
    }
}

/// An agent event as the audit log keeps it, or None when another record holds it whole
/// (decision D120). Every message is kept once, as it ends (`message_end`: a model call with its
/// tool calls, a tool's result with its output); the other events keep what they alone say. A tool
/// result was written four or five times before (its end, its message's start and end, the turn's
/// end, the run's end), and a day's log grew to a hundred megabytes for sixteen of sessions.
pub(super) fn audited(event: &AgentEvent) -> Option<Value> {
    match event {
        AgentEvent::MessageUpdate { .. } | AgentEvent::ToolExecutionUpdate { .. } | AgentEvent::MessageStart { .. } => {
            None
        }
        AgentEvent::ToolExecutionStart { call_id, tool_name, .. } => {
            Some(json!({ "type": "tool_execution_start", "call_id": call_id, "tool_name": tool_name }))
        }
        AgentEvent::ToolExecutionEnd { call_id, tool_name, output, duration_ms } => Some(json!({
            "type": "tool_execution_end", "call_id": call_id, "tool_name": tool_name, "duration_ms": duration_ms,
            "output": { "isError": output.is_error },
        })),
        AgentEvent::TurnEnd { tool_results, .. } => {
            Some(json!({ "type": "turn_end", "tool_results": tool_results.len() }))
        }
        AgentEvent::AgentEnd { new_messages } => Some(json!({ "type": "agent_end", "messages": new_messages.len() })),
        // An image the user attached is kept by its name, never its bytes (decision D141).
        AgentEvent::MessageEnd { message }
            if !crate::attachments::images_of(std::slice::from_ref(message)).is_empty() =>
        {
            let mut message = message.clone();
            crate::attachments::strip_images(std::slice::from_mut(&mut message));
            serde_json::to_value(AgentEvent::MessageEnd { message }).ok()
        }
        other => serde_json::to_value(other).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn writer(dir: &Path, session: &str) -> AuditWriter {
        let (failures, _) = mpsc::unbounded_channel();
        AuditWriter::new(dir.to_path_buf(), session, failures, crate::shared::live_scrubber(dir))
    }

    /// Whatever records it, a payload is written with no secret in it, a secret that JSON text
    /// escapes too, and the line still reads.
    #[test]
    fn a_record_is_scrubbed_before_it_is_written() {
        use nypi_vault::secrets::{Handle, Secret, SecretScrubber};
        let home = tempfile::tempdir().unwrap();
        let pem = "-----BEGIN KEY-----\nQx7\"Zr8\\Wv5\tKp3\n-----END KEY-----";
        let scrubber = SecretScrubber::new([(Handle::parse("cred://tls/key").unwrap(), Secret::new(pem))]);
        let (failures, _) = mpsc::unbounded_channel();
        let audit =
            AuditWriter::new(home.path().to_path_buf(), "s-1", failures, Arc::new(LiveScrubber::fixed(scrubber)));
        audit.record("principal", json!({ "retry": { "error": format!("rejected {pem}") }, pem: [pem] }));
        let file = std::fs::read_dir(home.path()).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(file).unwrap();
        assert!(!text.contains("Qx7") && !text.contains("Kp3"), "{text}");
        let kept = lines(home.path());
        assert_eq!(kept[0]["payload"]["retry"]["error"], "rejected [REDACTED:cred://tls/key]");
        assert_eq!(kept[0]["payload"]["[REDACTED:cred://tls/key]"][0], "[REDACTED:cred://tls/key]");
    }

    fn lines(dir: &Path) -> Vec<Value> {
        let file = std::fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
        std::fs::read_to_string(file).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    #[test]
    fn a_record_names_its_session_its_order_and_its_cause() {
        let home = tempfile::tempdir().unwrap();
        let audit = writer(home.path(), "s-1");
        audit.record("harness", json!({ "a": 1 }));
        audit.set_cause(Some(PulseId("p-1".into())));
        audit.set_session("s-2");
        audit.record("harness", json!({ "b": 2 }));
        audit.write("chat", json!({ "c": 3 }), Some(&PulseId("p-9".into())));
        let kept = lines(home.path());
        assert_eq!(kept.len(), 3);
        assert_eq!((kept[0]["session"].as_str(), kept[0]["seq"].as_u64()), (Some("s-1"), Some(0)));
        assert!(kept[0].get("cause").is_none());
        assert_eq!((kept[1]["session"].as_str(), kept[1]["cause"].as_str()), (Some("s-2"), Some("p-1")));
        assert_eq!((kept[2]["source"].as_str(), kept[2]["cause"].as_str()), (Some("chat"), Some("p-9")));
    }

    /// A run's own records name its task, round, and trace beside the payload, keys in the order
    /// the raw-text readers count on; nobody else's do, and none does between runs (D135).
    #[test]
    fn a_runs_own_records_name_its_task_round_and_trace() {
        let home = tempfile::tempdir().unwrap();
        let audit = writer(home.path(), "s-1");
        let work = Work { task: TaskId("t-1".into()), round: 0, trace_id: Some("c-1".into()) };
        audit.set_cause(Some(PulseId("p-1".into())));
        audit.set_work(Some(work.clone()));
        audit.record("agent", json!({ "a": 1 }));
        for source in ["harness", "approval", "fabric", "board", "alert", "thinking"] {
            audit.record(source, json!({}));
        }
        for source in ["chat", "principal", "telegram", "hub", "portrait", "reflection", "memory"] {
            audit.record(source, json!({}));
        }
        audit.write("agent", json!({}), Some(&PulseId("p-9".into())));
        audit.set_work(Some(Work { round: 2, trace_id: None, ..work }));
        audit.record("harness", json!({}));
        audit.set_work(None);
        audit.record("harness", json!({}));
        let kept = lines(home.path());
        assert!(kept[..7].iter().all(|r| r["taskId"] == "t-1" && r["round"] == 0 && r["traceId"] == "c-1"), "{kept:?}");
        let unnamed = |r: &Value| ["taskId", "round", "traceId"].iter().all(|key| r.get(key).is_none());
        assert!(kept[7..15].iter().all(unnamed), "{kept:?}");
        assert_eq!((&kept[15]["taskId"], &kept[15]["round"]), (&json!("t-1"), &json!(2)));
        assert!(kept[15].get("traceId").is_none() && unnamed(&kept[16]));

        let file = std::fs::read_dir(home.path()).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(file).unwrap();
        let first = text.lines().next().unwrap();
        let ts = kept[0]["ts"].as_str().unwrap();
        assert_eq!(
            first,
            format!(
                r#"{{"cause":"p-1","payload":{{"a":1}},"round":0,"seq":0,"session":"s-1","source":"agent","taskId":"t-1","traceId":"c-1","ts":"{ts}"}}"#
            )
        );
        use crate::read_model::audit::{raw_cause, raw_source, raw_ts};
        assert_eq!((raw_cause(first), raw_source(first), raw_ts(first)), (Some("p-1"), Some("agent"), Some(ts)));
    }

    /// Decisions D104, D150: the Inspectors of one process that write one audit folder, however
    /// each spells it, never mix their lines: every line is whole, each writer's are in its own
    /// order, and none is lost. The log is the user's alone, and a line a crash tore is closed
    /// before the next record.
    #[test]
    fn writers_of_one_folder_never_mix_their_lines() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("audit");
        std::fs::create_dir_all(home.path().join("sub")).unwrap();
        // A payload long enough that a line is several pages: a write that could be cut would be.
        let long = "审计".repeat(4000);
        let writers: Vec<_> = (0..8)
            .map(|n| {
                let dir = if n % 2 == 0 { dir.clone() } else { home.path().join("sub/../audit") };
                let long = long.clone();
                std::thread::spawn(move || {
                    let audit = writer(&dir, &format!("s-{n}"));
                    for _ in 0..50 {
                        audit.record("harness", json!({ "text": long }));
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|writer| writer.join().unwrap());
        let kept = lines(&dir);
        assert_eq!(kept.len(), 8 * 50, "every line reads, and none is lost");
        for n in 0..8 {
            let session = format!("s-{n}");
            let seqs: Vec<u64> = kept
                .iter()
                .filter(|line| line["session"] == session.as_str())
                .map(|line| line["seq"].as_u64().unwrap())
                .collect();
            assert_eq!(seqs, (0..50).collect::<Vec<u64>>(), "{session}'s records, in its order");
        }
        let file = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(&dir)), (0o600, 0o700), "the log and its folder are the user's alone");

        // A crash left half a line: the next record starts a line of its own.
        let mut torn = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::Write::write_all(&mut torn, b"{\"payload\":{\"text\":\"\xe5\xae").unwrap();
        drop(torn);
        writer(&dir, "s-after").record("harness", json!({ "after": true }));
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!((last["session"].as_str(), &last["payload"]["after"]), (Some("s-after"), &json!(true)));
        assert_eq!(text.lines().filter(|line| serde_json::from_str::<Value>(line).is_err()).count(), 1);
    }

    #[test]
    fn a_tools_partial_output_and_streaming_are_not_audited() {
        let partial = AgentEvent::ToolExecutionUpdate {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            partial: nypi_agent::ToolOutput::text("10%"),
        };
        assert!(audited(&partial).is_none());
        let end = AgentEvent::ToolExecutionEnd {
            call_id: "c1".into(),
            tool_name: "bash".into(),
            output: nypi_agent::ToolOutput::text("a long output"),
            duration_ms: Some(5),
        };
        let kept = audited(&end).unwrap();
        assert_eq!(kept["output"], json!({ "isError": false }), "the output is its message's, kept once");
    }

    /// A user message with an attached picture is audited with a label for the picture, not its
    /// base64.
    #[test]
    fn an_image_is_audited_without_its_bytes() {
        use nypi_ai::{ContentBlock, Message, UserMessage};
        let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg";
        let message = Message::User(UserMessage {
            content: vec![
                ContentBlock::text("what is this?"),
                ContentBlock::Image { data: data.into(), mime_type: "image/png".into() },
            ],
            timestamp: 0,
        });
        let kept = audited(&AgentEvent::MessageEnd { message }).unwrap();
        let text = kept.to_string();
        assert!(!text.contains("iVBORw0KGgo"), "{text}");
        assert!(text.contains("what is this?") && text.contains("[Attached image: image/png]"), "{text}");
    }
}
