//! The audit log's writer (principle A1, docs/architecture.md §3.5): every record appended to
//! `audit/<date>.jsonl` with the session, a sequence number, and the pulse that caused it, each
//! line written whole in one call. Inspectors of one process that write the same folder (the
//! conversation's, a task's beside it) share one lock while any of them lives, so their lines
//! never mix (decision D104); the lock goes with the last of them (decision D124). Every
//! payload goes through the home's secret scrubber before it is written, whoever recorded it.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nypi_agent::AgentEvent;
use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::alerts::{Alert, AlertLevel};
use crate::pulse::PulseId;
use crate::shared::SharedByKey;

/// The lock of each audit folder written in this process, while an Inspector writes it.
static LOCKS: SharedByKey<PathBuf, Mutex<()>> = SharedByKey::new();

/// Appends records to one audit folder, as one session, linked to the cause of the moment.
pub(super) struct AuditWriter {
    dir: PathBuf,
    session_id: Mutex<String>,
    /// The pulse whose run is in progress; every record written meanwhile names it.
    cause: Mutex<Option<PulseId>>,
    seq: AtomicU64,
    /// Shared by every writer of the process on the same folder.
    file_lock: Arc<Mutex<()>>,
    /// Where a failed write is told: losing the audit trail is itself worth an alert.
    failures: mpsc::UnboundedSender<Alert>,
    scrubber: Arc<LiveScrubber>,
}

impl AuditWriter {
    pub(super) fn new(
        dir: PathBuf,
        session_id: &str,
        failures: mpsc::UnboundedSender<Alert>,
        scrubber: Arc<LiveScrubber>,
    ) -> AuditWriter {
        // By the folder's real path: two spellings of one folder take one lock.
        let file_lock = LOCKS.get_or_insert_with(nypi_vault::home::real_path(&dir), Mutex::default);
        AuditWriter {
            dir,
            session_id: Mutex::new(session_id.to_string()),
            cause: Mutex::new(None),
            seq: AtomicU64::new(0),
            file_lock,
            failures,
            scrubber,
        }
    }

    pub(super) fn set_session(&self, session_id: &str) {
        *self.session_id.lock().unwrap() = session_id.to_string();
    }

    pub(super) fn set_cause(&self, cause: Option<PulseId>) {
        *self.cause.lock().unwrap() = cause;
    }

    pub(super) fn cause(&self) -> Option<PulseId> {
        self.cause.lock().unwrap().clone()
    }

    /// Append a record linked to the cause of the moment.
    pub(super) fn record(&self, source: &str, payload: Value) {
        let cause = self.cause();
        self.write(source, payload, cause.as_ref());
    }

    /// Append a record linked to `cause`, whatever the cause of the moment is.
    pub(super) fn write(&self, source: &str, mut payload: Value, cause: Option<&PulseId>) {
        // Scrubbed as a value: in JSON text a secret holding a newline or a quote is escaped
        // and no longer matches.
        self.scrubber.scrub_value(&mut payload);
        let mut record = json!({
            "ts": chrono::Utc::now().to_rfc3339(),
            "session": *self.session_id.lock().unwrap(),
            "seq": self.seq.fetch_add(1, Ordering::SeqCst),
            "source": source,
            "payload": payload,
        });
        if let Some(cause) = cause {
            record["cause"] = json!(cause);
        }
        // One write of the whole line: with the file opened to append, another process's line
        // lands before or after it, never inside.
        let mut line = serde_json::to_vec(&record).unwrap_or_default();
        line.push(b'\n');
        let _guard = self.file_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let file = self.dir.join(format!("{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
        let written = std::fs::create_dir_all(&self.dir)
            .and_then(|_| OpenOptions::new().create(true).append(true).open(&file))
            .and_then(|mut f| f.write_all(&line));
        if let Err(error) = written {
            let _ = self.failures.send(Alert::new(AlertLevel::Error, format!("Audit log write failed: {error}")));
        }
    }
}

/// Whether an Inspector of this process writes the audit folder `dir` now.
#[cfg(test)]
pub(super) fn locked(dir: &std::path::Path) -> bool {
    LOCKS.holds(&nypi_vault::home::real_path(dir))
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

    /// Writers of one folder share its lock while any of them lives; the last one to go takes
    /// it away, so temporary homes leave nothing behind (decision D124).
    #[test]
    fn a_folders_lock_is_shared_while_written_and_reclaimed_after() {
        let homes: Vec<tempfile::TempDir> = (0..20).map(|_| tempfile::tempdir().unwrap()).collect();
        for home in &homes {
            let (a, b) = (writer(home.path(), "a"), writer(home.path(), "b"));
            assert!(Arc::ptr_eq(&a.file_lock, &b.file_lock), "one lock per folder");
            std::fs::create_dir_all(home.path().join("sub")).unwrap();
            let spelled = writer(&home.path().join("sub").join(".."), "c");
            assert!(Arc::ptr_eq(&a.file_lock, &spelled.file_lock), "one lock however the folder is spelled");
            drop(spelled);
            assert!(locked(home.path()));
            drop(a);
            assert!(locked(home.path()), "still written by the other");
            drop(b);
            assert!(!locked(home.path()), "nobody writes it any more");
        }
        // Later writers sweep what the earlier ones left: none of these folders is in the table.
        let last = tempfile::tempdir().unwrap();
        let _held = writer(last.path(), "c");
        for home in &homes {
            assert!(!locked(home.path()));
        }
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
}
