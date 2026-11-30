//! The records a thread sends that are built from the runtime's own values: a run's records and
//! its end, approvals, alerts, memory hints, and a prompt that is not the user's words. The
//! shell, both kinds of planes behind it, and the daemon's pump build them here, so a record has
//! one shape on every path (decision D123).

use nypi_ai::{Message, StopReason};
use nypi_core::inspector::{Alert, ApprovalRequest};
use nypi_core::pulse::{Pulse, PulsePayload};
use nypi_core::runtime::{RunOutcome, RuntimeEvent};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::protocol::Sourced;

/// A prompt that is not the user's own words is about to run: where it came from, and its text.
pub(crate) fn sourced_record(sourced: &Sourced) -> Value {
    json!({ "type": "sourced_prompt", "origin": sourced.origin, "source": sourced.source, "text": sourced.text })
}

/// How a run ended, as the record every front end and the daemon read.
pub(crate) fn settled_record(result: &Result<RunOutcome, String>) -> Value {
    match result {
        Ok(outcome) => json!({
            "type": "agent_settled",
            // What the run cost, for whoever accounts for it (an idle pass has a daily budget).
            "usage": usage_of(outcome),
            "aborted": outcome.final_stop == Some(StopReason::Aborted),
            "status": outcome.status,
            "pulse": outcome.pulse,
            "citations": outcome.citations,
            // Beyond Pi's record: the reply and its task, for clients that only want the result.
            "answer": outcome.answer,
            "task": outcome.task,
            "sources": outcome.citations.footer(),
        }),
        Err(error) => json!({ "type": "agent_settled", "aborted": false, "error": error }),
    }
}

/// Tokens and cost of a run's own messages.
fn usage_of(outcome: &RunOutcome) -> Value {
    let (mut tokens, mut cost) = (0u64, 0.0);
    for message in &outcome.new_messages {
        if let Message::Assistant(reply) = message {
            tokens += reply.usage.input + reply.usage.output + reply.usage.cache_read;
            cost += reply.usage.cost.total;
        }
    }
    json!({ "tokens": tokens, "cost": cost })
}

pub(crate) fn event_record(event: &RuntimeEvent) -> Value {
    match event {
        RuntimeEvent::Agent { event } => serde_json::to_value(event).unwrap_or(Value::Null),
        RuntimeEvent::Alert { alert } => alert_record(alert),
        RuntimeEvent::CompactionStart { reason } => json!({ "type": "compaction_start", "reason": reason }),
        RuntimeEvent::CompactionEnd { tokens_before, error } => {
            json!({ "type": "compaction_end", "tokensBefore": tokens_before, "error": error })
        }
        // Already in the shape of Pi's session events.
        RuntimeEvent::Retry { notice } => serde_json::to_value(notice).unwrap_or(Value::Null),
    }
}

pub(crate) fn hint_record(pulse: &Pulse) -> Value {
    let memories = match &pulse.payload {
        PulsePayload::MemoryHint { memories } => json!(memories),
        _ => json!([]),
    };
    json!({ "type": "memory_hint", "pulse": pulse.id, "memories": memories })
}

/// An approval request as every interface and channel receives it. `listened` says the board
/// shows it too, so a hub with nobody attached need not deny it at once.
pub(crate) fn approval_record(request: &ApprovalRequest) -> Value {
    json!({
        "type": "approval_request", "id": request.id, "tool": request.tool, "summary": request.summary,
        "reason": request.reason, "listened": request.listened,
    })
}

pub(crate) fn alert_record(alert: &Alert) -> Value {
    json!({ "type": "alert", "level": alert.level, "message": alert.message, "at": alert.at })
}

/// Receive from an optional alert channel; pends forever when there is none.
pub async fn recv_alert(alerts: &mut Option<mpsc::UnboundedReceiver<Alert>>) -> Option<Alert> {
    match alerts {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}
