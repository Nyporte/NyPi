//! The records a thread of the hub sends, typed once (decision D128). Every record is a
//! `HubRecord`: one of the protocol's own (`nypi_hub_proto::FromHub`), or a run's own event
//! (`RunEvent`, the agent's event or a retry notice, as the run said it). The shell makes them,
//! the pump and the jobs match on them in the process, and each is serialized once, where it
//! leaves for an interface (`Outgoing::line`). An interface in another process reads them back
//! with the same types (`link.rs`).
//!
//! What a record says to a person (`said_of`, `settled_note`) is here too, worded once and
//! undecorated (decision D155): the terminal, `nypi send`, the full-screen UI, and the Telegram
//! channel each add only their own brackets, colour, or capital letter.

use std::sync::{Arc, OnceLock};

use nypi_agent::AgentEvent;
use nypi_core::inspector::call_summary;
use nypi_core::retry::RetryNotice;
use serde::{Deserialize, Serialize};

pub use nypi_hub_proto::{
    ActivationFinished, AlertLevel, AlertRecord, ApprovalAsked, ChatFailed, ChatSettled, Disposition, FromHub, Hello,
    JoinAsked, LaneSummary, MemoryHint, Module, Origin, Response, Review, Reviewed, Settled, SourcedPrompt, Status,
    Taken, Usage,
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

/// A record on its way out of a thread: typed for the readers in this process, and serialized
/// at most once for the interfaces that read lines.
#[derive(Debug)]
pub struct Outgoing {
    pub record: HubRecord,
    line: OnceLock<Arc<str>>,
}

impl Outgoing {
    pub fn new(record: impl Into<HubRecord>) -> Outgoing {
        Outgoing { record: record.into(), line: OnceLock::new() }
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

/// `text` on one line, its runs of white space one space, cut at `limit` characters.
pub fn one_line(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > limit { format!("{}…", line.chars().take(limit).collect::<String>()) } else { line }
}

/// What a record says to a person, worded once (decision D155): no brackets, no colour, and a
/// small first letter, for each front end to put in its own frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wording {
    pub tone: Tone,
    pub text: String,
}

/// How a `Wording` weighs, for a front end to mark or colour it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// A step of the work under way: a tool call.
    Step,
    /// What happened, for whoever is there.
    Aside,
    /// What waits on the user: an approval, a join request.
    Asks,
    /// What may have gone wrong.
    Warns,
    /// What went wrong.
    Fails,
}

impl Wording {
    pub fn new(tone: Tone, text: impl Into<String>) -> Wording {
        Wording { tone, text: text.into() }
    }

    /// The words as a sentence opens: the first letter a capital.
    pub fn sentence(&self) -> String {
        let mut chars = self.text.chars();
        chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
    }
}

/// What a record says to a person watching, in the one wording every front end shares: None for
/// records that are only machinery, or that a front end draws as it likes (a reply, a run's end).
pub fn said_of(record: &HubRecord) -> Option<Wording> {
    use Tone::*;
    let lane = record.lane.as_deref();
    Some(match &record.body {
        FromHub::Event(RunEvent::Agent(AgentEvent::ToolExecutionStart { tool_name, arguments, .. })) => {
            Wording::new(Step, format!("{tool_name} {}", one_line(&call_summary(tool_name, arguments), 140)))
        }
        FromHub::Event(RunEvent::Agent(AgentEvent::ToolExecutionEnd { tool_name, output, .. })) if output.is_error => {
            Wording::new(Warns, format!("{tool_name} failed"))
        }
        FromHub::Event(RunEvent::Retry(RetryNotice::AutoRetryStart { .. })) => {
            Wording::new(Warns, "retrying after a provider error")
        }
        // The Inspector supplies the effective decision. The local answer may have lost a race.
        FromHub::ApprovalResolved { id, approved } => {
            let result = if *approved { "granted" } else { "denied" };
            Wording::new(Aside, format!("approval {id} {result}"))
        }
        FromHub::MissedNotice(notice) => Wording::new(Warns, crate::notify::missed_line(notice)),
        FromHub::ApprovalRequest(asked) => {
            let why = match asked.reason.is_empty() {
                true => String::new(),
                false => format!(" ({})", asked.reason),
            };
            let summary = one_line(&asked.summary, 200);
            Wording::new(Asks, format!("approval needed · {} · {}: {summary}{why}", asked.id, asked.tool))
        }
        FromHub::Alert(alert) => {
            let tone = match alert.level {
                AlertLevel::Error => Fails,
                AlertLevel::Warning => Warns,
                AlertLevel::Notice | AlertLevel::Other => Aside,
            };
            Wording::new(tone, alert.message.clone())
        }
        FromHub::CompactionStart { .. } => Wording::new(Aside, "summarizing older context"),
        FromHub::Reflection { summary } => Wording::new(Aside, summary.clone()),
        FromHub::SourcedPrompt(sourced) => Wording::new(
            Aside,
            match &sourced.origin {
                Some(Origin::Timer) => "a scheduled task is starting".to_string(),
                Some(origin) => format!("a task from {origin} is starting"),
                None => "a task nobody typed is starting".to_string(),
            },
        ),
        FromHub::DaemonLagged { missed } => Wording::new(Warns, format!("{missed} record(s) went by too fast to show")),
        // Answered from any place that shows it (decision D93), by its code.
        FromHub::JoinRequest(asked) => Wording::new(
            Asks,
            format!(
                "join request · {0} · {1} (/admit {0}, /admit {0} exec-only, or /refuse {0})",
                asked.code, asked.text
            ),
        ),
        FromHub::TaskStarted { task, .. } => Wording::new(
            Aside,
            match lane {
                Some(lane) => format!("task {lane} started: {}", one_line(task, 160)),
                None => format!("task started: {}", one_line(task, 160)),
            },
        ),
        FromHub::AgentSettled(settled) if lane.is_some() => {
            let review = if settled.under_review() { " · under review" } else { "" };
            Wording::new(Aside, format!("task {} {}{review}", lane.unwrap_or_default(), settled.kind()))
        }
        FromHub::TaskReviewed(reviewed) if !reviewed.accepted => Wording::new(
            Aside,
            format!("the report fell short; sent back to the worker (round {})", reviewed.round.max(1)),
        ),
        FromHub::TaskReviewed(reviewed) if reviewed.said => {
            Wording::new(Aside, format!("full report: nypi tasks show {}", reviewed.task.as_deref()?))
        }
        FromHub::ChatCancelled => Wording::new(Aside, "that reply was set aside"),
        FromHub::ChatFailed(failed) => Wording::new(
            Fails,
            match failed.delegated {
                true => {
                    format!("the chat model did not answer ({}); your message went on to the Principal", failed.error)
                }
                false => format!("the chat model did not answer ({}); say it again once it is back", failed.error),
            },
        ),
        FromHub::Response(response) if !response.success => {
            Wording::new(Warns, format!("not taken: {}", response.error.as_deref().unwrap_or("no reason was given")))
        }
        FromHub::Response(response) if response.disposition() == Some(Disposition::Queued) => {
            Wording::new(Aside, "queued for when the task ends")
        }
        _ => return None,
    })
}

/// How a settled run ended, when the reply itself does not say (an error, or a status the
/// harness had to derive), in the same wording.
pub fn settled_note(settled: &Settled) -> Option<Wording> {
    if let Some(error) = &settled.error {
        return Some(Wording::new(Tone::Fails, format!("error: {error}")));
    }
    let status = settled.status.as_ref().filter(|status| status.synthesized)?;
    Some(Wording::new(Tone::Aside, format!("status: {}: {}", status.kind, status.text)))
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

#[cfg(test)]
mod tests {
    use nypi_ai::Message;
    use serde_json::json;

    use super::*;

    fn read(line: serde_json::Value) -> HubRecord {
        serde_json::from_value(line).unwrap()
    }

    fn said(line: serde_json::Value) -> Option<(Tone, String)> {
        said_of(&read(line)).map(|wording| (wording.tone, wording.text))
    }

    /// One wording for every front end, undecorated (decision D155).
    #[test]
    fn a_record_is_worded_once_for_every_front_end() {
        let tool = json!({ "type": "tool_execution_start", "call_id": "c1", "tool_name": "bash", "arguments": { "command": "ls -la" } });
        assert_eq!(said(tool), Some((Tone::Step, "bash ls -la".into())));
        let failed = json!({ "type": "tool_execution_end", "call_id": "c1", "tool_name": "bash",
            "output": { "content": [], "isError": true } });
        assert_eq!(said(failed), Some((Tone::Warns, "bash failed".into())));
        let fine = json!({ "type": "tool_execution_end", "call_id": "c1", "tool_name": "bash",
            "output": { "content": [], "isError": false } });
        assert_eq!(said(fine), None);
        let mut reply = nypi_ai::AssistantMessage::empty("faux", "faux", "faux-1");
        reply.content.push(nypi_ai::ContentBlock::text("On it."));
        assert_eq!(
            said(json!({ "type": "message_end", "message": Message::Assistant(reply) })),
            None,
            "a reply is drawn"
        );

        let approval = json!({ "type": "approval_request", "id": "approval-2", "tool": "bash", "summary": "git push",
                               "reason": "pushes to a remote" });
        assert_eq!(
            said(approval),
            Some((Tone::Asks, "approval needed · approval-2 · bash: git push (pushes to a remote)".into()))
        );
        assert_eq!(
            said(json!({ "type": "alert", "level": "warning", "message": "blocked rm" })),
            Some((Tone::Warns, "blocked rm".into()))
        );
        let retry = json!({ "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "429" });
        assert!(matches!(read(retry.clone()).body, FromHub::Event(RunEvent::Retry(_))));
        assert_eq!(said(retry), Some((Tone::Warns, "retrying after a provider error".into())));
        assert_eq!(
            said(json!({ "type": "message_update", "event": { "type": "text_delta", "index": 0, "delta": "x" } })),
            None
        );
        assert!(matches!(read(json!({ "no": "type" })).body, FromHub::Unknown(_)));
        let join = json!({ "type": "join_request", "id": "j-1", "code": "123456", "text": "mini asks to join" });
        assert_eq!(
            said(join).unwrap().1,
            "join request · 123456 · mini asks to join (/admit 123456, /admit 123456 exec-only, or /refuse 123456)"
        );
        let by_origin = |origin: serde_json::Value| {
            said(json!({ "type": "sourced_prompt", "origin": origin, "text": "x" })).unwrap().1
        };
        assert_eq!(by_origin(json!("timer")), "a scheduled task is starting");
        assert_eq!(by_origin(json!("goals")), "a task from goals is starting");
        assert_eq!(by_origin(json!(null)), "a task nobody typed is starting");
        // A task of the pool is named by its lane; the conversation's own is not.
        assert_eq!(
            said(json!({ "type": "task_started", "task": "count  the\nfiles" })).unwrap().1,
            "task started: count the files"
        );
        let lane = json!({ "type": "agent_settled", "lane": "t-2", "review": "pending", "key": "t-2" });
        assert_eq!(said(lane).unwrap().1, "task t-2 done · under review");
        assert_eq!(said(json!({ "type": "agent_settled", "aborted": false })), None, "the own run's end is drawn");
        let short = json!({ "type": "task_reviewed", "key": "t-1", "task": "t-1", "accepted": false, "said": false, "round": 2 });
        assert_eq!(said(short).unwrap().1, "the report fell short; sent back to the worker (round 2)");
        let failed = json!({ "type": "chat_failed", "error": "429", "delegated": true, "working": true });
        assert_eq!(
            said(failed),
            Some((Tone::Fails, "the chat model did not answer (429); your message went on to the Principal".into()))
        );
        let refused = json!({ "type": "response", "command": "prompt", "success": false, "error": "no" });
        assert_eq!(said(refused), Some((Tone::Warns, "not taken: no".into())));

        let wording = said_of(&read(json!({ "type": "chat_cancelled" }))).unwrap();
        assert_eq!(
            (wording.text.as_str(), wording.sentence()),
            ("that reply was set aside", "That reply was set aside".into())
        );

        let failed: Settled = serde_json::from_value(json!({ "error": "no API key" })).unwrap();
        assert_eq!(settled_note(&failed).unwrap().text, "error: no API key");
        let derived: Settled = serde_json::from_value(
            json!({ "status": { "kind": "done", "text": "no status line given", "synthesized": true } }),
        )
        .unwrap();
        assert_eq!(settled_note(&derived).unwrap().text, "status: done: no status line given");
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
