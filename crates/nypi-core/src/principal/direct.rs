//! `direct` task settlements accepted and not yet delivered (decision D105):
//! `principal/direct.json`, written before a `Direct` task's Done is handed to the runner and
//! cleared once its delivery is in the decision journal. A direct settlement is no activation (it
//! has no line in `stores/activations.jsonl`), so without this file a hub that crashed, or moved
//! to another machine, while the Principal was busy would lose it: the task stands Done in the
//! ledger and nobody tells the user. The hub's recovery delivers what is left here, and the
//! journal's `taskDelivered` line under the same id says one was delivered already, so a
//! restart never delivers it twice. Scrubbed as a value, readable by the user alone, and kept
//! small: only what is waiting is in it.

use std::path::PathBuf;
use std::sync::Arc;

use nypi_vault::secrets::LiveScrubber;
use serde::{Deserialize, Serialize};

use super::Settled;
use crate::config::Paths;

/// One direct settlement waiting to be delivered, under the id its delivery is journaled by.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pending {
    pub(super) id: String,
    pub(super) settled: Settled,
}

#[derive(Clone)]
pub(super) struct DirectQueue {
    path: PathBuf,
    scrubber: Arc<LiveScrubber>,
}

impl DirectQueue {
    pub(super) fn new(paths: &Paths, scrubber: Arc<LiveScrubber>) -> DirectQueue {
        DirectQueue { path: paths.activation_logs().with_file_name("direct.json"), scrubber }
    }

    /// Keep `settled` under `id` until its delivery is journaled. False when one is kept under
    /// that id already: a repeated handoff is acknowledged without a second delivery.
    pub(super) fn accept(&self, id: &str, settled: &Settled) -> std::io::Result<bool> {
        let mut entry = serde_json::to_value(Pending { id: id.to_string(), settled: settled.clone() })?;
        // What a worker answered may quote a secret it read: scrubbed as a value, before it is text.
        self.scrubber.scrub_value(&mut entry);
        self.change(|all| {
            if all.iter().any(|kept| kept["id"].as_str() == Some(id)) {
                return false;
            }
            all.push(entry);
            true
        })
    }

    /// What is waiting, oldest first. An entry this version cannot read is left in the file.
    pub(super) fn pending(&self) -> std::io::Result<Vec<Pending>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let all: Vec<serde_json::Value> = serde_json::from_slice(&bytes)?;
        Ok(all.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect())
    }

    /// The delivery of `id` is in the journal: it waits no more.
    pub(super) fn delivered(&self, id: &str) -> std::io::Result<()> {
        self.change(|all| {
            let count = all.len();
            all.retain(|kept| kept["id"].as_str() != Some(id));
            all.len() != count
        })
        .map(|_| ())
    }

    /// Change the list under the file's lock, written whole; a damaged file is never replaced.
    fn change(&self, change: impl FnOnce(&mut Vec<serde_json::Value>) -> bool) -> std::io::Result<bool> {
        nypi_vault::atomic::update(&self.path, true, |before| {
            let mut all: Vec<serde_json::Value> =
                before.as_deref().map(serde_json::from_slice).transpose()?.unwrap_or_default();
            let changed = change(&mut all);
            Ok((changed.then(|| serde_json::to_vec(&all)).transpose()?, changed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_vault::secrets::{Handle, Secret, SecretScrubber};

    fn settled(task: &str, answer: &str) -> Settled {
        Settled {
            task: task.into(),
            ledger_task: None,
            round: 0,
            workspace: None,
            brief: crate::task_pool::TaskBrief {
                instruction: "look it up".into(),
                review_policy: crate::task_pool::ReviewPolicy::Direct,
                ..Default::default()
            },
            status_kind: crate::status::StatusKind::Done,
            status: "Done: looked".into(),
            answer: answer.into(),
            evidence: String::new(),
            review_attempts: 0,
        }
    }

    /// A direct settlement is kept once under its id, scrubbed, private, until it was delivered.
    #[test]
    fn a_direct_settlement_waits_once_scrubbed_until_delivered() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let scrubber = Arc::new(LiveScrubber::fixed(SecretScrubber::new([(
            Handle::parse("cred://x/y").unwrap(),
            Secret::new("sk-direct-9931"),
        )])));
        let queue = DirectQueue::new(&paths, scrubber);
        assert!(queue.pending().unwrap().is_empty());
        assert!(queue.accept("a-1", &settled("t-1", "the key is sk-direct-9931")).unwrap());
        assert!(!queue.accept("a-1", &settled("t-1", "again")).unwrap(), "a repeated handoff is one");
        assert!(queue.accept("a-2", &settled("t-2", "two")).unwrap());
        let pending = queue.pending().unwrap();
        assert_eq!(pending.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a-1", "a-2"]);
        assert_eq!(pending[0].settled.answer, "the key is [REDACTED:cred://x/y]");
        assert!(!std::fs::read_to_string(&queue.path).unwrap().contains("sk-direct-9931"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&queue.path).unwrap().permissions().mode() & 0o777, 0o600);
        queue.delivered("a-1").unwrap();
        queue.delivered("a-1").unwrap();
        assert_eq!(queue.pending().unwrap().len(), 1);
        // A damaged file is an error, never an empty queue that a new entry would replace.
        std::fs::write(&queue.path, b"[{").unwrap();
        assert!(queue.pending().is_err() && queue.accept("a-3", &settled("t-3", "")).is_err());
        assert_eq!(std::fs::read(&queue.path).unwrap(), b"[{");
    }
}
