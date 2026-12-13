//! Service refusals identified at the harness protocol boundary. The hub shares outages
//! across planes, scoped to the hosting device. Only a successful prompt proves recovery.

use nypi_node::proto::HarnessUnavailable;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

use crate::inspector::{Alert, AlertLevel, Inspector};

/// Agy emits this fixed account notice as a completed message, even when split across chunks.
const AGY_CREDITS: &str = "⚠ Your AI credits balance is too low to continue.";

pub(crate) fn refusal(agent: &str, answer: &Value, text: Option<&str>) -> Option<HarnessUnavailable> {
    match answer["stopReason"].as_str()? {
        "quota_exceeded" => Some(HarnessUnavailable::Quota),
        "rate_limited" => Some(HarnessUnavailable::RateLimited),
        "authentication_required" => Some(HarnessUnavailable::SignedOut),
        "end_turn"
            if agent == "agy"
                && text.map(str::trim) == Some(AGY_CREDITS)
                && answer["usage"]["outputTokens"].as_u64().unwrap_or(0) == 0 =>
        {
            Some(HarnessUnavailable::Quota)
        }
        _ => None,
    }
}

/// ACP uses -32000 for authentication. Some harnesses return HTTP status codes as RPC errors.
pub(crate) fn rpc_refusal(code: Option<i64>) -> Option<HarnessUnavailable> {
    match code? {
        -32000 | 401 => Some(HarnessUnavailable::SignedOut),
        429 => Some(HarnessUnavailable::RateLimited),
        402 => Some(HarnessUnavailable::Quota),
        _ => None,
    }
}

/// One hub remembers its observations of each account on each hosting device.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct RemoteAccount {
    pub device: String,
    /// A key verified by the hub. A local-socket link has only its transient device name.
    pub peer_key: Option<String>,
}

type Key = (Option<RemoteAccount>, String);
#[derive(Clone)]
pub(crate) struct Observation {
    seen: Instant,
    age_when_seen: Duration,
    /// Retain newer live evidence if its journal write failed; a later prompt can save it.
    unsaved: bool,
    check: super::HarnessCheck,
}

impl Observation {
    /// Retain the wall-clock age once, then use monotonic elapsed time across admissions.
    fn recorded(check: super::HarnessCheck, at: chrono::DateTime<chrono::Utc>) -> Self {
        let age_when_seen = (chrono::Utc::now() - at).to_std().unwrap_or_default();
        Self { seen: Instant::now(), age_when_seen, unsaved: false, check }
    }

    /// Measure time monotonically after loading a persisted account observation.
    pub(crate) fn cooling(&self, seconds: u64) -> bool {
        self.check.unavailable.is_some()
            && self.age_when_seen.saturating_add(self.seen.elapsed()) < Duration::from_secs(seconds)
    }

    /// A new successful prompt is evidence that a previous Principal failure can be retried.
    pub(crate) fn served_at(&self) -> Option<Instant> {
        let at = self.seen.checked_sub(self.age_when_seen)?;
        self.check.unavailable.is_none().then_some(at)
    }
}

pub(crate) struct Outages {
    paths: crate::config::Paths,
    states: Mutex<HashMap<Key, Observation>>,
}
static HOMES: crate::shared::SharedByKey<PathBuf, Outages> = crate::shared::SharedByKey::new();

impl super::HarnessCheck {
    /// A hub also sees refusals on remote node sessions, between that node's self-checks.
    pub fn in_process(home: &Path, device: Option<&str>, agent: &str) -> Option<Self> {
        Self::for_peer(home, device, None, agent)
    }

    /// The account seen on this machine or the exact paired key in the node register.
    pub fn for_peer(home: &Path, device: Option<&str>, peer_key: Option<&str>, agent: &str) -> Option<Self> {
        let remote = device.map(|name| RemoteAccount { device: name.into(), peer_key: peer_key.map(str::to_owned) });
        Outages::for_home(home).observation(remote.as_ref(), agent).map(|o| o.check)
    }
}

impl Outages {
    pub(crate) fn for_home(home: &Path) -> Arc<Self> {
        let home = nypi_vault::home::real_path(home);
        HOMES.get_or_insert_with(home.clone(), || Self {
            paths: crate::config::Paths { home },
            states: Mutex::default(),
        })
    }

    /// Hold the observations while incorporating an independently run local self-check.
    /// An unreadable log leaves in-process evidence usable. Remote names never read local accounts.
    fn refreshed(&self, key: &Key) -> std::sync::MutexGuard<'_, HashMap<Key, Observation>> {
        let mut states = self.states.lock().unwrap();
        let current = states.get(key);
        let peer = key.0.as_ref().and_then(|host| host.peer_key.as_deref());
        if (key.0.is_none() || peer.is_some())
            && let Ok(Some(check)) = super::HarnessCheck::account(&self.paths, peer, &key.1)
            && current.is_none_or(|old| old.check != check)
            && let Some(at) =
                check.at_or_after(current.filter(|old| old.unsaved || peer.is_some()).map(|old| old.check.at.as_str()))
        {
            states.insert(key.clone(), Observation::recorded(check, at));
        }
        states
    }

    /// A node can verify its own account independently while the hub is running or offline.
    /// Only a newer report for the same named harness on that device can replace a prompt outcome.
    pub(crate) fn on_device_report(
        &self,
        device: &RemoteAccount,
        agent: &str,
        profile: &nypi_node::proto::HarnessProfile,
    ) {
        let Some(at) = profile.account_time() else { return };
        let key = (Some(device.clone()), agent.to_owned());
        let mut states = self.refreshed(&key);
        let last = states.get(&key).map(|old| old.check.at.as_str());
        if last == Some(at) {
            return;
        }
        let unavailable =
            profile.unavailable.or_else(|| (profile.signed_in == Some(false)).then_some(HarnessUnavailable::SignedOut));
        let check = super::HarnessCheck {
            agent: agent.into(),
            at: at.into(),
            peer_key: device.peer_key.clone(),
            account_at: None,
            passed: unavailable.is_none(),
            signed_in: match unavailable {
                None => Some(true),
                Some(HarnessUnavailable::SignedOut) => Some(false),
                _ => None,
            },
            unavailable,
        };
        if let Some(at) = check.at_or_after(last) {
            states.insert(key, Observation::recorded(check, at));
        }
    }

    pub(crate) fn observation(&self, device: Option<&RemoteAccount>, agent: &str) -> Option<Observation> {
        let key = (device.cloned(), agent.to_owned());
        self.refreshed(&key).get(&key).cloned()
    }

    pub(crate) fn cooling(&self, device: Option<&RemoteAccount>, agent: &str, seconds: u64) -> bool {
        self.observation(device, agent).is_some_and(|o| o.cooling(seconds))
    }

    /// Whether either plane has already reported this outage to the user.
    pub(crate) fn reported(&self, device: Option<&RemoteAccount>, agent: &str) -> bool {
        self.observation(device, agent).is_some_and(|o| o.check.unavailable.is_some())
    }

    /// Report an outage once across both planes. Repeated refusals extend its cooldown.
    pub(crate) fn observe(
        &self,
        device: Option<&RemoteAccount>,
        agent: &str,
        why: Option<HarnessUnavailable>,
        next: Option<&str>,
        inspector: &Inspector,
    ) {
        let key = (device.cloned(), agent.into());
        let mut states = self.refreshed(&key);
        let last = states.get(&key);
        let previous = last.and_then(|o| o.check.unavailable);
        // Healthy traffic does not grow the journal. Every refusal carries its own time,
        // even when it renews an outage that was already reported to the user.
        if previous.is_none() && why.is_none() && !last.is_some_and(|o| o.unsaved) {
            return;
        }
        let check = super::HarnessCheck {
            agent: agent.into(),
            at: chrono::Utc::now().to_rfc3339(),
            peer_key: device.and_then(|host| host.peer_key.clone()),
            account_at: None,
            passed: why.is_none(),
            unavailable: why,
            signed_in: match why {
                None => Some(true),
                Some(HarnessUnavailable::SignedOut) => Some(false),
                _ => None,
            },
        };
        let write_error =
            if device.is_none() || check.peer_key.is_some() { check.save(&self.paths).err() } else { None };
        states.insert(
            key,
            Observation { seen: Instant::now(), age_when_seen: Duration::ZERO, unsaved: write_error.is_some(), check },
        );
        drop(states);
        if let Some(error) = write_error {
            inspector.alert(Alert::new(AlertLevel::Warning, format!("Could not record {agent} availability: {error}")));
        }
        if previous.is_some() == why.is_some() {
            return;
        }
        let where_ = device.map(|host| format!(" on {}", host.device)).unwrap_or_default();
        let message = match (why, next) {
            (Some(reason), Some(next)) => {
                format!("{agent}{where_} is unavailable ({reason}). The next configured executor is {next}.")
            }
            (Some(reason), None) => format!(
                "{agent}{where_} is unavailable ({reason}). Eligible work follows the remaining executor order."
            ),
            (None, _) => format!("{agent}{where_} is serving requests again."),
        };
        inspector.alert(Alert::new(if why.is_some() { AlertLevel::Warning } else { AlertLevel::Notice }, message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Agy's literal, whole, unmetered notice is the sole prose exception.
    #[test]
    fn the_notice_is_not_an_error_in_ordinary_model_output() {
        let stopped = json!({"stopReason":"end_turn"});
        assert_eq!(refusal("agy", &stopped, Some(AGY_CREDITS)), Some(HarnessUnavailable::Quota));
        assert_eq!(refusal("agy", &stopped, Some(&format!("The message was {AGY_CREDITS}"))), None);
        assert_eq!(refusal("codex", &stopped, Some(AGY_CREDITS)), None);
        let generated = json!({"stopReason":"end_turn","usage":{"outputTokens":12}});
        assert_eq!(refusal("agy", &generated, Some(AGY_CREDITS)), None);
    }
}
