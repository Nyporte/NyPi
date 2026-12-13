//! What the three planes spent, and how the harness held up, counted one way for every reader
//! (decision D121): `inspect_system`'s economics and health, the board's day and week, and its
//! telemetry all take their numbers from here. Chat's spending is its turn log's, the
//! Principal's the model calls its activations' logs name (decision D135; `activations::spent`,
//! which falls back on the decision journal), and the workers' their model calls in the audit log
//! (source `agent`). Auxiliary usage is recorded once per returned provider attempt (D209). Chat's and the Principal's own model calls are in the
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

/// The three execution planes and separately metered model services share one cost ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpendSource {
    Plane(Plane),
    Service(crate::oneshot::ModelService),
}

/// One reported model call or chat turn, attributed to its originating plane or service.
#[derive(Clone, Debug, PartialEq)]
pub struct Spend {
    /// Harness activity is billed outside the native API.
    pub external: bool,
    pub at: i64,
    pub source: SpendSource,
    /// The turn it is, or the activation it was made in; empty for a worker's.
    pub of: String,
    /// `provider/model`, or the model alone; empty when the line did not say.
    pub model: String,
    pub usage: Usage,
    /// The turn's, or the call's time.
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

/// Recorded plane and auxiliary usage in a window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Economics {
    pub planes: BTreeMap<Plane, Tally>,
    pub services: BTreeMap<crate::oneshot::ModelService, Tally>,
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
            let tally = match spend.source {
                SpendSource::Plane(plane) => economics.planes.entry(plane).or_default(),
                SpendSource::Service(service) => economics.services.entry(service).or_default(),
            };
            tally.add(&spend.usage);
            if !spend.model.is_empty() {
                economics.models.entry(spend.model.clone()).or_default().add(&spend.usage);
            }
            economics.total.add(&spend.usage);
        }
        economics
    }

    /// What the planes spent from `since` to before `until` (milliseconds since the epoch).
    pub fn over(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> std::io::Result<Economics> {
        let turns = crate::chat::try_turns(paths)?;
        let mut spends = chat_spends(&turns, since, until);
        spends.extend(principal_spends(reads, paths, since, until)?);
        spends.extend(audit_spends(reads, paths, since, until)?);
        let mut economics = Economics::of(&spends);
        for turn in turns.iter() {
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
        Ok(economics)
    }

    pub fn plane(&self, plane: Plane) -> Tally {
        self.planes.get(&plane).copied().unwrap_or_default()
    }
}

/// Every plane and auxiliary spend from `since` to before `until`.
pub fn spends(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> std::io::Result<Vec<Spend>> {
    let mut spends = chat_spends(&crate::chat::try_turns(paths)?, since, until);
    spends.extend(principal_spends(reads, paths, since, until)?);
    spends.extend(audit_spends(reads, paths, since, until)?);
    Ok(spends)
}

fn chat_spends(turns: &[crate::chat::TurnRecord], since: i64, until: i64) -> Vec<Spend> {
    turns
        .iter()
        .filter_map(|turn| {
            let at = ms_of(&turn.at).filter(|at| *at >= since && *at < until)?;
            Some(Spend {
                external: false,
                at,
                source: SpendSource::Plane(Plane::Chat),
                of: turn.turn_id.clone(),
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

/// The Principal's alone, for its card on the board's home screen.
pub fn principal_spends(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> std::io::Result<Vec<Spend>> {
    Ok(super::activations::spent(reads, paths, since, until)?
        .into_iter()
        .map(|spent| Spend {
            external: spent.call.external,
            at: spent.call.at,
            source: SpendSource::Plane(Plane::Principal),
            of: spent.activation,
            model: spent.call.model,
            usage: spent.call.usage,
            latency_ms: spent.call.latency_ms,
            error: spent.call.error,
        })
        .collect())
}

fn audit_spends(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> std::io::Result<Vec<Spend>> {
    let now = chrono::Utc::now().timestamp_millis();
    let days = ((now - since).max(0) / 86_400_000) as usize + 2;
    Ok(reads
        .logged_calls(&paths.audit(), days)?
        .iter()
        .flat_map(|chunk| chunk.iter())
        .filter(|call| call.at >= since && call.at < until)
        .filter_map(|call| {
            // Chat and Principal turns already have authoritative journals. A service has only this receipt.
            let source = match call.service {
                Some(service) => SpendSource::Service(service),
                None if call.source == "agent" => SpendSource::Plane(Plane::Worker),
                None => return None,
            };
            Some(Spend {
                external: call.external,
                at: call.at,
                source,
                of: String::new(),
                model: call.model.clone(),
                usage: call.usage,
                latency_ms: call.latency_ms,
                error: call.error,
            })
        })
        .collect())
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
    pub fn over(reads: &ReadCache, paths: &Paths, now: i64, since: i64) -> std::io::Result<Health> {
        let audit = reads.audit_scan(&paths.audit(), now, since)?;
        Ok(Health {
            retry_notices: audit.retry_notices(),
            alert_errors: audit.alert_errors,
            guardian_auto_approved: audit.guardian_auto_approved,
            guardian_escalated: audit.guardian_escalated,
            fabric_calls: audit.fabric_calls,
            fabric_errors: audit.fabric_errors,
        })
    }
}
