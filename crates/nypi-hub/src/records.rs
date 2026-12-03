//! The records a thread of the hub sends, typed once (decision D128). Every record is a
//! `HubRecord`: one of the protocol's own (`nypi_hub_proto::FromHub`), or a run's own event
//! (`RunEvent`, the agent's event or a retry notice, as the run said it). The shell makes them,
//! the pump and the jobs match on them in the process, and each is serialized once, where it
//! leaves for an interface (`Outgoing::line`). An interface in another process reads them back
//! with the same types (`link.rs`).
//!
//! What a record means to a person (`show`, `settled_note`) is here too, shared by the
//! terminal, `nypi send`, and the Telegram channel.

use std::sync::{Arc, OnceLock};

use nypi_agent::AgentEvent;
use nypi_ai::Message;
use nypi_core::inspector::call_summary;
use nypi_core::retry::RetryNotice;
use nypi_core::runtime::RunOutcome;
use serde::{Deserialize, Serialize};

pub use nypi_hub_proto::{
    ActivationFinished, AlertLevel, AlertRecord, ApprovalAsked, ChatFailed, ChatSettled, Disposition, FromHub, Hello,
    JoinAsked, LaneSummary, MemoryHint, Module, Response, Review, Reviewed, Settled, SourcedPrompt, Status, Usage,
};

/// A run's own event, passed on as the run said it: the agent's events, and the notices of its
/// retries (Pi's session events).
// A record is made, sent once, and shared behind an `Arc`, never kept in bulk, so the agent's
// larger event costs nothing a box would save.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunEvent {
    Retry(RetryNotice),
    Agent(AgentEvent),
}

/// A record of a thread of the hub.
pub type HubRecord = nypi_hub_proto::Record<RunEvent>;

/// A record on its way out of a thread: typed for the readers in this process, serialized at
/// most once for the interfaces that read lines, and, for a run's end, with the run's outcome
/// for whoever in the process acts on it (a job, an idle pass).
#[derive(Debug)]
pub struct Outgoing {
    pub record: HubRecord,
    pub outcome: Option<RunOutcome>,
    line: OnceLock<Arc<str>>,
}

impl Outgoing {
    pub fn new(record: impl Into<HubRecord>) -> Outgoing {
        Outgoing { record: record.into(), outcome: None, line: OnceLock::new() }
    }

    /// A run's end, with its outcome.
    pub fn settled(record: HubRecord, outcome: Option<RunOutcome>) -> Outgoing {
        Outgoing { record, outcome, line: OnceLock::new() }
    }

    /// The record as one line of JSON, made the first time it is asked for.
    pub fn line(&self) -> Arc<str> {
        self.line
            .get_or_init(|| serde_json::to_string(&self.record).unwrap_or_else(|_| "{}".to_string()).into())
            .clone()
    }
}

impl From<HubRecord> for Outgoing {
    fn from(record: HubRecord) -> Self {
        Outgoing::new(record)
    }
}

impl From<FromHub<RunEvent>> for Outgoing {
    fn from(body: FromHub<RunEvent>) -> Self {
        Outgoing::new(body.record())
    }
}

/// The agent's event a record carries, if it is one.
pub fn agent_event(record: &HubRecord) -> Option<&AgentEvent> {
    match &record.body {
        FromHub::Event(RunEvent::Agent(event)) => Some(event),
        _ => None,
    }
}

/// One line for a tool call, as every interface shows it.
pub fn tool_line(tool: &str, arguments: &serde_json::Value) -> String {
    let one_line = call_summary(tool, arguments).replace('\n', " ⏎ ");
    match one_line.chars().count() > 200 {
        true => format!("{}…", one_line.chars().take(200).collect::<String>()),
        false => one_line,
    }
}

/// What a record means to a person watching: None for records that are only machinery.
/// `replies` shows each assistant message as it ends (a conversation); without it only the
/// final answer is shown, by the caller.
pub fn show(record: &HubRecord, replies: bool) -> Option<String> {
    match &record.body {
        FromHub::Event(RunEvent::Agent(AgentEvent::ToolExecutionStart { tool_name, arguments, .. })) => {
            let summary: String = call_summary(tool_name, arguments).chars().take(120).collect();
            Some(format!("· {tool_name} {summary}"))
        }
        FromHub::Event(RunEvent::Agent(AgentEvent::ToolExecutionEnd { tool_name, output, .. })) if output.is_error => {
            Some(format!("· {tool_name} failed"))
        }
        FromHub::Event(RunEvent::Agent(AgentEvent::MessageEnd { message: Message::Assistant(reply) }))
            if replies && !reply.text().trim().is_empty() =>
        {
            Some(reply.text().trim().to_string())
        }
        FromHub::ApprovalRequest(asked) => Some(format!(
            "[approval needed · {}] {}: {}{}",
            asked.id,
            asked.tool,
            asked.summary,
            match asked.reason.is_empty() {
                true => String::new(),
                false => format!(" ({})", asked.reason),
            }
        )),
        FromHub::Alert(alert) => Some(format!("[{}] {}", alert.level.as_str(), alert.message)),
        FromHub::Event(RunEvent::Retry(RetryNotice::AutoRetryStart { .. })) => {
            Some("[retrying after a provider error]".into())
        }
        FromHub::CompactionStart { .. } => Some("[summarizing older context]".into()),
        FromHub::Reflection { summary } => Some(format!("[{summary}]")),
        FromHub::SourcedPrompt(sourced) => Some(match sourced.origin.as_deref() {
            Some("timer") => "[a scheduled task is starting]".to_string(),
            Some("goals") => "[a goal review is starting]".to_string(),
            Some(origin) => format!("[a task from {origin} is starting]"),
            None => "[a task nobody typed is starting]".to_string(),
        }),
        FromHub::DaemonLagged { missed } => Some(format!("[{missed} record(s) went by too fast to show]")),
        // Answered from any place that shows it (decision D93), by its code.
        FromHub::JoinRequest(asked) => Some(format!(
            "[join request · {0}] {1} (/admit {0}, /admit {0} exec-only, or /refuse {0})",
            asked.code, asked.text
        )),
        _ => None,
    }
}

/// How a settled run ended, when the reply itself does not say (an error, or a status the
/// harness had to derive).
pub fn settled_note(settled: &Settled) -> Option<String> {
    if let Some(error) = &settled.error {
        return Some(format!("error: {error}"));
    }
    let status = settled.status.as_ref().filter(|status| status.synthesized)?;
    Some(format!("[status: {}: {}]", status.kind, status.text))
}

/// A settled run as the line the user reads (`Done: ...`), and how loud a notice of it is.
pub fn settled_report(settled: &Settled) -> (nypi_core::inspector::AlertLevel, String) {
    use nypi_core::inspector::AlertLevel;
    if let Some(error) = &settled.error {
        return (AlertLevel::Error, format!("Failed: {error}"));
    }
    let kind = settled.kind();
    let level = match kind {
        "failed" => AlertLevel::Error,
        "blocked" => AlertLevel::Warning,
        _ => AlertLevel::Notice,
    };
    let mut label = kind.to_string();
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let text = settled.status.as_ref().map(|status| status.text.as_str()).unwrap_or_default();
    (level, if text.is_empty() { label } else { format!("{label}: {text}") })
}

/// The text of a user message that just entered a run's transcript, if this record is one.
fn user_text(record: &HubRecord) -> Option<String> {
    match agent_event(record)? {
        AgentEvent::MessageEnd { message: Message::User(user) } => Some(nypi_ai::text_of(&user.content)),
        _ => None,
    }
}

/// What somebody said on the thread, if this record is that: behind chat the shell says so
/// itself (`user_said`; the modules' transcripts also hold notes that are nobody's words).
pub fn said(record: &HubRecord) -> Option<String> {
    if let FromHub::UserSaid { text } = &record.body {
        return Some(text.clone());
    }
    // What the harness tells the agent between turns is in the transcript as a message too.
    record.module.is_none().then(|| user_text(record)).flatten().filter(|text| !text.starts_with("[NyPi harness]"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(line: serde_json::Value) -> HubRecord {
        serde_json::from_value(line).unwrap()
    }

    #[test]
    fn records_are_shown_as_a_person_would_want_them() {
        let tool = read(
            json!({ "type": "tool_execution_start", "call_id": "c1", "tool_name": "bash", "arguments": { "command": "ls -la" } }),
        );
        assert_eq!(show(&tool, false).unwrap(), "· bash ls -la");
        let failed = read(json!({ "type": "tool_execution_end", "call_id": "c1", "tool_name": "bash",
            "output": { "content": [], "isError": true } }));
        assert_eq!(show(&failed, false).unwrap(), "· bash failed");
        let fine = read(json!({ "type": "tool_execution_end", "call_id": "c1", "tool_name": "bash",
            "output": { "content": [], "isError": false } }));
        assert_eq!(show(&fine, true), None);

        let mut reply = nypi_ai::AssistantMessage::empty("faux", "faux", "faux-1");
        reply.content.push(nypi_ai::ContentBlock::text("On it."));
        let ended = read(json!({ "type": "message_end", "message": Message::Assistant(reply) }));
        assert_eq!(show(&ended, true).unwrap(), "On it.");
        assert_eq!(show(&ended, false), None, "send prints only the final answer");
        let user = read(json!({ "type": "message_end", "message": Message::user_text("hi") }));
        assert_eq!(show(&user, true), None, "what the user typed is not echoed");
        assert_eq!(said(&user).as_deref(), Some("hi"));

        let approval = read(
            json!({ "type": "approval_request", "id": "approval-2", "tool": "bash", "summary": "git push", "reason": "pushes to a remote" }),
        );
        assert_eq!(
            show(&approval, true).unwrap(),
            "[approval needed · approval-2] bash: git push (pushes to a remote)"
        );
        let alert = read(json!({ "type": "alert", "level": "warning", "message": "blocked rm" }));
        assert_eq!(show(&alert, true).unwrap(), "[warning] blocked rm");
        let retry = read(
            json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "429" }),
        );
        assert!(matches!(retry.body, FromHub::Event(RunEvent::Retry(_))));
        assert_eq!(
            show(
                &read(json!({ "type": "message_update", "event": { "type": "text_delta", "index": 0, "delta": "x" } })),
                true
            ),
            None
        );
        assert!(matches!(read(json!({ "no": "type" })).body, FromHub::Unknown(_)));
        let join = read(json!({ "type": "join_request", "id": "j-1", "code": "123456", "text": "mini asks to join" }));
        assert_eq!(
            show(&join, true).unwrap(),
            "[join request · 123456] mini asks to join (/admit 123456, /admit 123456 exec-only, or /refuse 123456)"
        );

        let failed: Settled = serde_json::from_value(json!({ "error": "no API key" })).unwrap();
        assert_eq!(settled_note(&failed).unwrap(), "error: no API key");
        let derived: Settled = serde_json::from_value(
            json!({ "status": { "kind": "done", "text": "no status line given", "synthesized": true } }),
        )
        .unwrap();
        assert_eq!(settled_note(&derived).unwrap(), "[status: done: no status line given]");
        let notice = nypi_core::inspector::AlertLevel::Notice;
        assert_eq!(settled_report(&derived), (notice, "Done: no status line given".into()));
    }

    #[test]
    fn a_record_is_written_once_however_many_read_it() {
        let out = Outgoing::new(FromHub::Reflection { summary: "learned".into() });
        let (first, second) = (out.line(), out.line());
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(&*first, r#"{"type":"reflection","summary":"learned"}"#);
        let line = tool_line("edit", &json!({ "path": "a.rs", "edits": [1, 2] }));
        assert_eq!(line, "a.rs (2 edit(s))");
    }
}
