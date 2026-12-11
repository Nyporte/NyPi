//! The records a thread sends that are built from the runtime's own values: a run's records and
//! its end, approvals, alerts, memory hints, and a prompt that is not the user's words. The
//! shell, both kinds of planes behind it, and the daemon's pump build them here, as typed
//! records (decision D128), so a record has one shape on every path (decision D123).

use nypi_ai::{Message, StopReason};
use nypi_core::inspector::{Alert, ApprovalRequest};
use nypi_core::principal::Decision;
use nypi_core::pulse::{Pulse, PulsePayload};
use nypi_core::runtime::{RunOutcome, RuntimeEvent};
use nypi_core::task_pool::Working;
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::protocol::Sourced;
use crate::records::{
    ActivationFinished, AlertLevel, AlertRecord, ApprovalAsked, FromHub, HubRecord, LaneSummary, MemoryHint, RunEvent,
    Settled, SourcedPrompt, Status, Usage,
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

/// What `ActivationFinished` names itself of the journal's entry, by the names the entry is kept
/// under: taken out of the rest, so each is said once.
const FINISHED_OWN: [&str; 5] = ["activationId", "summary", "disposition", "stimulatedChat", "joinedTrace"];

/// How an activation ended, as the record interfaces read (decision D150): what the record
/// names is moved from the Principal's decision as it is, and the rest of the journal's entry
/// goes along as it is kept. Nothing is read back from JSON, so the record an exchange ends on
/// cannot fail to be made.
pub(crate) fn activation_finished(decision: Decision, working: Vec<Working>, words: bool) -> ActivationFinished {
    let mut more = match serde_json::to_value(&decision) {
        Ok(Value::Object(entry)) => entry,
        _ => Map::new(),
    };
    for own in FINISHED_OWN {
        more.remove(own);
    }
    ActivationFinished {
        activation_id: decision.activation_id,
        summary: decision.summary,
        disposition: decision.disposition,
        words,
        tasks_working: working
            .into_iter()
            .map(|task| LaneSummary { id: task.task, task: task.name, trace_id: task.trace_id })
            .collect(),
        stimulated_chat: decision.stimulated_chat,
        joined_trace: decision.joined_trace,
        more,
    }
}

/// How a run ended, as every front end and the daemon read it.
pub(crate) fn settled(result: &Result<RunOutcome, String>) -> Settled {
    match result {
        Ok(outcome) => Settled {
            // What the run cost, for whoever accounts for it.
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// An activation's end is told with every field of the journal's entry, each once, whatever
    /// the entry holds (decision D150): the record's own fields come typed from the decision,
    /// the rest go along under the names the journal keeps them by.
    #[test]
    fn an_activations_end_carries_the_journals_entry_each_field_once() {
        let decision = Decision {
            seq: 7,
            activation_id: "a-1".into(),
            at: "2026-12-01T10:00:00Z".into(),
            priority: "P1 Event".into(),
            trigger_kind: "task_settled".into(),
            topic: "the build".into(),
            summary: "Accepted t-1.".into(),
            tasks_touched: vec!["t-1".into()],
            goals_touched: vec!["g-1".into()],
            stimulated_chat: true,
            disposition: "stimulated_chat".into(),
            tokens: 1200,
            cost: 0.25,
            model: "faux-1".into(),
            duration_ms: 900,
            input_tokens: 1000,
            cache_read_tokens: 150,
            cache_write_tokens: 30,
            output_tokens: 20,
            trace_id: Some("c-1".into()),
            joined_trace: Some("c-0".into()),
        };
        let working = vec![Working { task: "t-2".into(), name: "count".into(), trace_id: Some("c-1".into()) }];
        let finished = activation_finished(decision.clone(), working, true);
        assert_eq!(
            (finished.activation_id.as_str(), finished.summary.as_str(), finished.disposition.as_str()),
            ("a-1", "Accepted t-1.", "stimulated_chat")
        );
        assert!(finished.stimulated_chat && finished.words);
        assert_eq!(finished.joined_trace.as_deref(), Some("c-0"));
        assert!(FINISHED_OWN.iter().all(|own| !finished.more.contains_key(*own)), "{:?}", finished.more);

        // On the wire it is the entry as the journal keeps it, with what the record adds.
        let record = FromHub::ActivationFinished(finished.clone()).record().in_trace(decision.trace_id.clone());
        let line = crate::records::Outgoing::new(record).line();
        let sent: Value = serde_json::from_str(&line).unwrap();
        let mut expected = serde_json::to_value(&decision).unwrap();
        expected["type"] = json!("activation_finished");
        expected["words"] = json!(true);
        expected["tasksWorking"] = json!([{ "id": "t-2", "task": "count", "trace_id": "c-1" }]);
        expected["trace_id"] = json!("c-1");
        assert_eq!(sent, expected);
        // A name said twice would make the line one a strict reader refuses.
        for name in ["activationId", "summary", "disposition", "stimulatedChat", "joinedTrace", "seq", "traceId"] {
            assert_eq!(line.matches(&format!("\"{name}\":")).count(), 1, "{name} in {line}");
        }
        // And it reads back as the record it was.
        let back: HubRecord = serde_json::from_str(&line).unwrap();
        assert!(matches!(back.body, FromHub::ActivationFinished(read) if read == finished));

        // An activation that never ran (nothing but its id) is told all the same.
        let bare =
            activation_finished(Decision { activation_id: "a-2".into(), ..Default::default() }, Vec::new(), false);
        assert_eq!((bare.activation_id.as_str(), bare.words, bare.tasks_working.len()), ("a-2", false, 0));
        assert_eq!(bare.more["seq"], 0);
    }
}
