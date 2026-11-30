//! What the three planes spent, and how the harness held up, counted one way for every reader
//! (decision D121): `inspect_system`'s economics and health, the board's day and week, and its
//! telemetry all take their numbers from here. Chat's spending is its turn log's, the
//! Principal's its decision journal's (one line per activation), and the workers' their model
//! calls in the audit log (source `agent`). Chat's and the Principal's own model calls are in the
//! audit log too, so counting them from there as well would count them twice.

use std::collections::BTreeMap;

use serde::Serialize;

use super::audit::ms_of;
use super::cache::ReadCache;
use super::usage::Usage;
use crate::config::Paths;

/// The plane a spend was made on (decision D84).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Plane {
    Chat,
    Principal,
    Worker,
}

impl Plane {
    pub const ALL: [Plane; 3] = [Plane::Chat, Plane::Principal, Plane::Worker];

    /// Its name on the wire and in logs: `chat`, `principal`, `worker`.
    pub fn name(self) -> &'static str {
        match self {
            Plane::Chat => "chat",
            Plane::Principal => "principal",
            Plane::Worker => "worker",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Plane::Chat => "Chat",
            Plane::Principal => "Principal",
            Plane::Worker => "Worker",
        }
    }
}

/// One spend: a chat turn, a Principal's activation, or a worker's model call.
#[derive(Clone, Debug, PartialEq)]
pub struct Spend {
    pub at: i64,
    pub plane: Plane,
    /// `provider/model`, or the model alone; empty when the line did not say.
    pub model: String,
    pub usage: Usage,
    /// The turn's, the activation's runs', or the call's time.
    pub latency_ms: Option<u64>,
    pub error: bool,
}

/// Spends summed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tally {
    pub calls: u64,
    pub usage: Usage,
}

impl Tally {
    pub fn add(&mut self, usage: &Usage) {
        self.calls += 1;
        self.usage.add(usage);
    }
}

/// What the planes spent in a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Economics {
    pub planes: BTreeMap<Plane, Tally>,
    pub models: BTreeMap<String, Tally>,
    pub total: Tally,
    /// Chat's time to the first character the user saw, of its first replies and its lookups,
    /// sorted (decision D114).
    pub first_reply_ms: Vec<u64>,
    pub lookup_ms: Vec<u64>,
}

impl Economics {
    /// The spends summed by plane and by model.
    pub fn of(spends: &[Spend]) -> Economics {
        let mut economics = Economics::default();
        for spend in spends {
            economics.planes.entry(spend.plane).or_default().add(&spend.usage);
            if !spend.model.is_empty() {
                economics.models.entry(spend.model.clone()).or_default().add(&spend.usage);
            }
            economics.total.add(&spend.usage);
        }
        economics
    }

    /// What the planes spent from `since` to before `until` (milliseconds since the epoch).
    pub fn over(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> Economics {
        let turns = crate::chat::read_turns(paths);
        let mut spends = chat_spends(&turns, since, until);
        spends.extend(principal_spends(paths, since, until));
        spends.extend(worker_spends(reads, paths, since, until));
        let mut economics = Economics::of(&spends);
        for turn in &turns {
            if turn.ttft_ms == 0 || !ms_of(&turn.at).is_some_and(|at| at >= since && at < until) {
                continue;
            }
            match turn.origin.as_str() {
                "userSay" => economics.first_reply_ms.push(turn.ttft_ms),
                "chatLookup" => economics.lookup_ms.push(turn.ttft_ms),
                _ => {}
            }
        }
        economics.first_reply_ms.sort_unstable();
        economics.lookup_ms.sort_unstable();
        economics
    }

    pub fn plane(&self, plane: Plane) -> Tally {
        self.planes.get(&plane).copied().unwrap_or_default()
    }
}

/// Every spend of the three planes from `since` to before `until`.
pub fn spends(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> Vec<Spend> {
    let mut spends = chat_spends(&crate::chat::read_turns(paths), since, until);
    spends.extend(principal_spends(paths, since, until));
    spends.extend(worker_spends(reads, paths, since, until));
    spends
}

fn chat_spends(turns: &[crate::chat::TurnRecord], since: i64, until: i64) -> Vec<Spend> {
    turns
        .iter()
        .filter_map(|turn| {
            let at = ms_of(&turn.at).filter(|at| *at >= since && *at < until)?;
            Some(Spend {
                at,
                plane: Plane::Chat,
                model: turn.model.clone(),
                usage: Usage {
                    input_tokens: turn.input_tokens,
                    cache_read_tokens: turn.cache_read_tokens,
                    cache_write_tokens: turn.cache_write_tokens,
                    output_tokens: turn.output_tokens,
                    cost: turn.cost,
                },
                latency_ms: Some(turn.duration_ms),
                error: false,
            })
        })
        .collect()
}

/// An activation that spent nothing (one never run, a direct task's delivery) is no spend.
fn principal_spends(paths: &Paths, since: i64, until: i64) -> Vec<Spend> {
    crate::principal::DecisionJournal::new(paths)
        .load()
        .into_iter()
        .filter(|d| !d.model.is_empty() || d.cost > 0.0 || d.tokens > 0)
        .filter_map(|d| {
            let at = ms_of(&d.at).filter(|at| *at >= since && *at < until)?;
            Some(Spend {
                at,
                plane: Plane::Principal,
                model: d.model.clone(),
                usage: Usage {
                    input_tokens: d.input_tokens,
                    cache_read_tokens: d.cache_read_tokens,
                    cache_write_tokens: d.cache_write_tokens,
                    output_tokens: d.output_tokens,
                    cost: d.cost,
                },
                latency_ms: (d.duration_ms > 0).then_some(d.duration_ms),
                error: d.disposition == "error",
            })
        })
        .collect()
}

fn worker_spends(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> Vec<Spend> {
    let now = chrono::Utc::now().timestamp_millis();
    let days = ((now - since).max(0) / 86_400_000) as usize + 2;
    reads
        .logged_calls(&paths.audit(), days)
        .iter()
        .flat_map(|chunk| chunk.iter())
        .filter(|call| call.source == "agent" && call.at >= since && call.at < until)
        .map(|call| Spend {
            at: call.at,
            plane: Plane::Worker,
            model: call.model.clone(),
            usage: call.usage,
            latency_ms: call.latency_ms,
            error: call.error,
        })
        .collect()
}

/// How the harness held up in a window, from the audit log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// Retry notices of every plane: each attempt begun and each run of retries ended.
    pub retry_notices: u32,
    pub alert_errors: u32,
    pub guardian_auto_approved: u32,
    pub guardian_escalated: u32,
    pub fabric_calls: u32,
    pub fabric_errors: u32,
}

impl Health {
    pub fn over(reads: &ReadCache, paths: &Paths, now: i64, since: i64) -> Health {
        let audit = reads.audit_scan(&paths.audit(), now, since);
        Health {
            retry_notices: audit.retry_notices(),
            alert_errors: audit.alert_errors,
            guardian_auto_approved: audit.guardian_auto_approved,
            guardian_escalated: audit.guardian_escalated,
            fabric_calls: audit.fabric_calls,
            fabric_errors: audit.fabric_errors,
        }
    }
}
