//! The causal chain behind a pulse, from the audit log (principle A4): the pulses that led to it,
//! the pulses it caused, and every audit record written while it was the active cause. Read
//! through the `ReadCache`'s windowed reader, which parses only pulses and the lines of the one
//! cause asked about.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::audit;
use super::cache::ReadCache;

pub struct PulseChain {
    /// Root first, ending with the pulse itself.
    pub chain: Vec<Value>,
    /// Pulses whose causation is this pulse.
    pub children: Vec<Value>,
    /// Non-pulse records (agent events, approvals, harness notes) written with this pulse as cause.
    pub effects: Vec<Value>,
}

fn pulse_id(record: &Value) -> Option<&str> {
    (record["source"] == "pulse").then(|| record["payload"]["id"].as_str()).flatten()
}

/// The most recent pulse records of the last `days` files, newest first.
pub fn recent(reads: &ReadCache, audit_dir: &Path, days: usize, limit: usize) -> std::io::Result<Vec<Value>> {
    let mut pulses: Vec<Value> = reads
        .load_window(audit_dir, days, "", |line| audit::raw_is_pulse(line).then(|| audit::parse(line)).flatten())?;
    pulses.retain(|record| pulse_id(record).is_some());
    pulses.reverse();
    pulses.truncate(limit);
    Ok(pulses)
}

/// None when no pulse with this ID is in the searched files.
pub fn find(reads: &ReadCache, audit_dir: &Path, id: &str, days: usize) -> std::io::Result<Option<PulseChain>> {
    let records = reads.load_window(audit_dir, days, "", |line| {
        (audit::raw_is_pulse(line) || audit::raw_cause(line) == Some(id)).then(|| audit::parse(line)).flatten()
    })?;
    let pulses: HashMap<&str, &Value> = records.iter().filter_map(|r| Some((pulse_id(r)?, r))).collect();
    let Some(&target) = pulses.get(id) else { return Ok(None) };

    let mut chain = vec![target.clone()];
    let mut current = target;
    // The bound guards against a corrupted log that links pulses in a cycle.
    while chain.len() <= pulses.len() {
        let Some(parent) = current["payload"]["causation"].as_str().and_then(|p| pulses.get(p)) else { break };
        chain.push((*parent).clone());
        current = parent;
    }
    chain.reverse();

    let children =
        records.iter().filter(|r| pulse_id(r).is_some() && r["payload"]["causation"] == id).cloned().collect();
    let effects = records.iter().filter(|r| pulse_id(r).is_none() && r["cause"] == id).cloned().collect();
    Ok(Some(PulseChain { chain, children, effects }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pulse(id: &str, causation: Option<&str>, kind: &str, ts: &str) -> Value {
        json!({ "payload": { "causation": causation, "id": id, "payload": { "kind": kind } }, "source": "pulse", "ts": ts })
    }

    fn effect(source: &str, cause: &str, ts: &str) -> Value {
        json!({ "cause": cause, "payload": {}, "source": source, "ts": ts })
    }

    #[test]
    fn follows_causation_across_days() {
        let dir = tempfile::tempdir().unwrap();
        let reads = ReadCache::new();
        let day1 =
            [pulse("a-1", None, "userMessage", "2026-10-31T10:00:00Z"), effect("agent", "a-1", "2026-10-31T10:00:01Z")];
        let day2 = [
            pulse("a-2", Some("a-1"), "toolStarted", "2026-11-01T10:00:00Z"),
            pulse("a-3", Some("a-2"), "toolFinished", "2026-11-01T10:00:01Z"),
            pulse("a-4", Some("a-1"), "runSettled", "2026-11-01T10:00:02Z"),
            effect("approval", "a-1", "2026-11-01T10:00:03Z"),
        ];
        let write = |name: &str, records: &[Value]| {
            // Written as the audit log writes them: keys sorted, `cause` first and `ts` last.
            let text: String = records.iter().map(|r| format!("{}\n", serde_json::to_string(r).unwrap())).collect();
            std::fs::write(dir.path().join(name), text + "{\"partial").unwrap();
        };
        write("2026-10-31.jsonl", &day1);
        write("2026-11-01.jsonl", &day2);

        let trace = find(&reads, dir.path(), "a-3", 7).unwrap().unwrap();
        let ids: Vec<&str> = trace.chain.iter().filter_map(pulse_id).collect();
        assert_eq!(ids, ["a-1", "a-2", "a-3"]);

        let root = find(&reads, dir.path(), "a-1", 7).unwrap().unwrap();
        assert_eq!(root.children.iter().filter_map(pulse_id).collect::<Vec<_>>(), ["a-2", "a-4"]);
        assert_eq!(root.effects.len(), 2);

        assert!(find(&reads, dir.path(), "a-1", 1).unwrap().is_none(), "only the newest day is searched");
        let newest: Vec<String> =
            recent(&reads, dir.path(), 7, 2).unwrap().iter().filter_map(|r| pulse_id(r).map(str::to_string)).collect();
        assert_eq!(newest, ["a-4", "a-3"]);
    }
}
