//! The records a thread sends that are built from the runtime's own values: a run's records and
//! its end, approvals, alerts, memory hints, and a prompt that is not the user's words. The
//! shell, both kinds of planes behind it, and the daemon's pump build them here, as typed
//! records (decision D128), so a record has one shape on every path (decision D123).

use nypi_ai::{Message, StopReason};
use nypi_core::inspector::{Alert, ApprovalRequest};
use nypi_core::pulse::{Pulse, PulsePayload};
use nypi_core::runtime::{RunOutcome, RuntimeEvent};
use tokio::sync::mpsc;

use crate::protocol::Sourced;
use crate::records::{
    AlertLevel, AlertRecord, ApprovalAsked, FromHub, HubRecord, MemoryHint, RunEvent, Settled, SourcedPrompt, Status,
    Usage,
};

/// A prompt that is not the user's own words is about to run: where it came from, and its text.
pub(crate) fn sourced_record(sourced: &Sourced) -> HubRecord {
    FromHub::SourcedPrompt(SourcedPrompt {
        origin: sourced.origin.clone(),
        source: serde_json::to_value(&sourced.source).unwrap_or_default(),
        text: sourced.text.clone(),
    })
    .record()
}

/// How a run ended, as every front end and the daemon read it.
pub(crate) fn settled(result: &Result<RunOutcome, String>) -> Settled {
    match result {
        Ok(outcome) => Settled {
            // What the run cost, for whoever accounts for it (an idle pass has a daily budget).
            usage: Some(usage_of(outcome)),
            aborted: outcome.final_stop == Some(StopReason::Aborted),
            status: Some(Status {
                kind: outcome.status.kind.as_str().to_string(),
                text: outcome.status.text.clone(),
                synthesized: outcome.status.synthesized,
            }),
            pulse: Some(outcome.pulse.0.clone()),
            citations: serde_json::to_value(&outcome.citations).ok(),
            // Beyond Pi's record: the reply and its task, for clients that only want the result.
            answer: Some(outcome.answer.clone()),
            task: outcome.task.as_ref().map(|task| task.0.clone()),
            sources: outcome.citations.footer(),
            ..Settled::default()
        },
        Err(error) => Settled { error: Some(error.clone()), ..Settled::default() },
    }
}

/// The record of a run's end.
pub(crate) fn settled_record(result: &Result<RunOutcome, String>) -> HubRecord {
    FromHub::AgentSettled(settled(result)).record()
}

/// Tokens and cost of a run's own messages.
pub fn usage_of(outcome: &RunOutcome) -> Usage {
    let (mut tokens, mut cost) = (0u64, 0.0);
    for message in &outcome.new_messages {
        if let Message::Assistant(reply) = message {
            tokens += reply.usage.input + reply.usage.output + reply.usage.cache_read;
            cost += reply.usage.cost.total;
        }
    }
    Usage { tokens, cost }
}

/// A run's event as the record interfaces read.
pub(crate) fn event_record(event: RuntimeEvent) -> HubRecord {
    match event {
        RuntimeEvent::Agent { event } => FromHub::Event(RunEvent::Agent(event)).record(),
        RuntimeEvent::Alert { alert } => alert_record(&alert),
        RuntimeEvent::CompactionStart { reason } => FromHub::CompactionStart { reason }.record(),
        RuntimeEvent::CompactionEnd { tokens_before, error } => {
            FromHub::CompactionEnd { tokens_before, error }.record()
        }
        // Already in the shape of Pi's session events.
        RuntimeEvent::Retry { notice } => FromHub::Event(RunEvent::Retry(notice)).record(),
    }
}

pub(crate) fn hint_record(pulse: &Pulse) -> HubRecord {
    let memories = match &pulse.payload {
        PulsePayload::MemoryHint { memories } => memories
            .iter()
            .filter_map(|memory| serde_json::from_value(serde_json::to_value(memory).ok()?).ok())
            .collect(),
        _ => Vec::new(),
    };
    FromHub::MemoryHint(MemoryHint { pulse: pulse.id.0.clone(), memories }).record()
}

/// An approval request as every interface and channel receives it. `listened` says the board
/// shows it too, so a hub with nobody attached need not deny it at once.
pub(crate) fn approval_record(request: &ApprovalRequest) -> HubRecord {
    FromHub::ApprovalRequest(ApprovalAsked {
        id: request.id.clone(),
        tool: request.tool.clone(),
        summary: request.summary.clone(),
        reason: request.reason.clone(),
        listened: request.listened,
    })
    .record()
}

pub(crate) fn alert_record(alert: &Alert) -> HubRecord {
    use nypi_core::inspector::AlertLevel as Level;
    let level = match alert.level {
        Level::Notice => AlertLevel::Notice,
        Level::Warning => AlertLevel::Warning,
        Level::Error => AlertLevel::Error,
    };
    FromHub::Alert(AlertRecord { level, message: alert.message.clone(), at: alert.at.clone() }).record()
}

/// Receive from an optional alert channel; pends forever when there is none.
pub async fn recv_alert(alerts: &mut Option<mpsc::UnboundedReceiver<Alert>>) -> Option<Alert> {
    match alerts {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}
