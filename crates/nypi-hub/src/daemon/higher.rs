//! Is another hub at a higher epoch (decisions D95, D133)? Stepping down stops this hub and sets
//! its state aside, so it happens only once the hub's own key shows that another holds it: by an
//! `EpochProof` an admitted machine or the relay passes on, or by that hub's own answer on a link
//! pinned to the key. A number in a hello, an mDNS packet, or the relay's refusal is a claim that
//! makes this hub ask, and nothing more. Asking is bounded, since anyone on the network can make
//! claims: a few addresses at once, and one address again only after a while.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_core::config::Paths;
use nypi_mesh::epoch::{self, EpochProof, ProvenEpoch};
use nypi_mesh::pairing::Way;
use tokio::time::Instant;

use super::{Handover, log};

/// An address that was asked is not asked again for this long.
const ASK_AGAIN: Duration = Duration::from_secs(20);
/// Addresses of one claim that are asked.
const ASKED_AT_ONCE: usize = 4;
/// Addresses remembered as asked.
const ASKED_KEPT: usize = 256;

/// The epoch this hub is at.
pub(super) fn own_epoch(paths: &Paths) -> u64 {
    nypi_mesh::instance::Instance::load(paths).map_or(1, |instance| instance.epoch.max(1))
}

pub(crate) struct Higher {
    paths: Paths,
    /// The fingerprint of this hub's key.
    ours: String,
    handover: Arc<Handover>,
    asked: Mutex<HashMap<String, Instant>>,
}

impl Higher {
    pub(super) fn new(paths: &Paths, ours: String, handover: Arc<Handover>) -> Higher {
        Higher { paths: paths.clone(), ours, handover, asked: Mutex::default() }
    }

    /// Step down when `proof` shows a higher epoch by this hub's own key. Whether it did.
    pub(super) fn shown(&self, proof: &EpochProof) -> bool {
        epoch::check(&self.ours, proof).is_some_and(|proven| self.met(proven))
    }

    fn met(&self, proven: ProvenEpoch) -> bool {
        let higher = proven.get() > own_epoch(&self.paths);
        if higher {
            self.handover.step_down(proven);
        }
        higher
    }

    /// Ask the hub at each of `ways` for its epoch, on links pinned to this hub's key, and step
    /// down when one answers with a higher epoch.
    pub(super) async fn ask(&self, ways: Vec<Way>) {
        let ways: Vec<Way> = ways.into_iter().take(ASKED_AT_ONCE).filter(|way| self.may_ask(way)).collect();
        let known = own_epoch(&self.paths);
        let asking = ways.iter().map(|way| epoch::ask(&self.paths, way, &self.ours, known));
        let answers = futures::future::join_all(asking).await;
        match answers.into_iter().flatten().max_by_key(|proven| proven.get()) {
            Some(proven) if self.met(proven) => {}
            _ if !ways.is_empty() => {
                log("a higher epoch was claimed, and no hub with this hub's key answered with one; nothing changed")
            }
            _ => {}
        }
    }

    /// Ask the hub the entry leads to, when the settings name one.
    pub(super) async fn ask_at_entry(&self) {
        if let Some(entry) = crate::mesh::read(&self.paths).entry {
            self.ask(vec![Way::Relayed(entry)]).await;
        }
    }

    fn may_ask(&self, way: &Way) -> bool {
        let now = Instant::now();
        let mut asked = self.asked.lock().unwrap();
        asked.retain(|_, at| now.duration_since(*at) < ASK_AGAIN);
        let label = way.label();
        if asked.contains_key(&label) || asked.len() >= ASKED_KEPT {
            return false;
        }
        asked.insert(label, now);
        true
    }
}
