//! What the Principal asked chat to tell the user and chat has not told yet (decision D133):
//! `chat/stimuli.json`, written before the stimulus waits in memory and taken out once the user
//! was told (or chose not to hear it), so a hub that stops, crashes, or moves to another machine
//! in between tells it at its next start. It is told again at worst, never lost. Scrubbed as a
//! value, readable by the user alone, and one of the files the hub's state carries.

use std::path::PathBuf;
use std::sync::Arc;

use nypi_vault::secrets::LiveScrubber;
use serde::{Deserialize, Serialize};

use crate::principal::Stimulus;

/// A stimulus and the id it waits under.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Waiting {
    pub(super) id: String,
    pub(super) stimulus: Stimulus,
}

#[derive(Clone)]
pub(super) struct Stimuli {
    path: PathBuf,
    scrubber: Arc<LiveScrubber>,
}

impl Stimuli {
    pub(super) fn new(paths: &crate::config::Paths, scrubber: Arc<LiveScrubber>) -> Stimuli {
        Stimuli { path: paths.home.join("chat").join("stimuli.json"), scrubber }
    }

    /// What was not told when chat last stopped, oldest first.
    pub(super) fn left(&self) -> std::io::Result<Vec<Waiting>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        // Restore the messages this version understands, in their original order.
        Ok(entries(&bytes)?.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect())
    }

    /// Keep `stimulus`, scrubbed, until it is told: what chat's model reads of it is what is on
    /// disk. A file that cannot be written costs only the keeping: the stimulus is handed on
    /// either way, and the error says so.
    pub(super) fn keep(&self, stimulus: Stimulus) -> (Waiting, std::io::Result<()>) {
        let stimulus = serde_json::to_value(&stimulus)
            .and_then(|mut clean| {
                self.scrubber.scrub_value(&mut clean);
                serde_json::from_value(clean)
            })
            .unwrap_or(stimulus);
        let waiting = Waiting { id: uuid::Uuid::now_v7().simple().to_string(), stimulus };
        let kept = serde_json::to_value(&waiting)
            .map_err(std::io::Error::from)
            .and_then(|entry| self.change(|all| all.push(entry)));
        (waiting, kept)
    }

    /// Whether a direct delivery (decision D105) under `id` already waits to be told: the hub's
    /// recovery delivers again one whose journal line a crash cut off, and it is told once.
    pub(super) fn waits_direct(&self, id: &str) -> bool {
        self.left().is_ok_and(|left| left.iter().any(|waiting| waiting.stimulus.direct.as_deref() == Some(id)))
    }

    /// The user was told it, or it needs no telling any more.
    pub(super) fn told(&self, id: &str) -> std::io::Result<()> {
        self.change(|all| all.retain(|entry| entry.get("id").and_then(serde_json::Value::as_str) != Some(id)))
    }

    fn change(&self, change: impl FnOnce(&mut Vec<serde_json::Value>)) -> std::io::Result<()> {
        nypi_vault::atomic::update(&self.path, true, |before| {
            let mut all = before.as_deref().map(entries).transpose()?.unwrap_or_default();
            let count = all.len();
            change(&mut all);
            let changed = all.len() != count;
            Ok((changed.then(|| serde_json::to_vec(&all)).transpose()?, ()))
        })
    }
}

/// Preserve entries and fields from other versions when a known message is added or cleared.
/// A damaged array cannot authorize replacing the whole queue with a new one.
fn entries(bytes: &[u8]) -> std::io::Result<Vec<serde_json::Value>> {
    Ok(serde_json::from_slice(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_vault::secrets::{Handle, Secret, SecretScrubber};

    /// An unreadable queue may still hold pending decisions. A later keep or acknowledgement
    /// must preserve its bytes until the file can be restored.
    #[test]
    fn a_damaged_queue_survives_a_new_stimulus_and_acknowledgement() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        let stimuli = Stimuli::new(&paths, Arc::new(LiveScrubber::fixed(SecretScrubber::default())));
        let (first, kept) = stimuli.keep(Stimulus::default());
        kept.unwrap();
        let original = std::fs::read(&stimuli.path).unwrap();
        let partial = &original[..original.len() - 1];
        std::fs::write(&stimuli.path, partial).unwrap();
        let (_, kept) = stimuli.keep(Stimulus::default());
        assert!(kept.is_err(), "a damaged queue was replaced");
        assert!(stimuli.told(&first.id).is_err());
        assert_eq!(std::fs::read(&stimuli.path).unwrap(), partial);
        std::fs::write(&stimuli.path, original).unwrap();
        stimuli.told(&first.id).unwrap();
        assert_eq!(std::fs::read_to_string(stimuli.path).unwrap(), "[]");
    }

    /// A version-specific entry in a readable array can wait for a compatible reader while
    /// this hub keeps and acknowledges the entries it understands.
    #[test]
    fn changing_one_stimulus_preserves_unrecognized_siblings() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        let stimuli = Stimuli::new(&paths, Arc::new(LiveScrubber::fixed(SecretScrubber::default())));
        let (first, kept) = stimuli.keep(Stimulus::default());
        kept.unwrap();
        let mut entries: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&stimuli.path).unwrap()).unwrap();
        let future = serde_json::json!({"id": "later-version", "delivery": {"mode": "summary"}});
        entries.push(future.clone());
        std::fs::write(&stimuli.path, serde_json::to_vec(&entries).unwrap()).unwrap();
        let (second, kept) = stimuli.keep(Stimulus::default());
        kept.unwrap();
        stimuli.told(&first.id).unwrap();
        stimuli.told(&second.id).unwrap();
        let left: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&stimuli.path).unwrap()).unwrap();
        assert_eq!(left, [future]);
    }

    #[test]
    fn a_stimulus_waits_on_disk_scrubbed_until_it_is_told() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        let secret = "hunter\"2\nwithlines";
        let scrubber = Arc::new(LiveScrubber::fixed(SecretScrubber::new([(
            Handle::parse("cred://x/y").unwrap(),
            Secret::new(secret),
        )])));
        let stimuli = Stimuli::new(&paths, scrubber);
        let of = |headline: &str| Stimulus { headline: headline.into(), ..Default::default() };
        let (first, kept) = stimuli.keep(of(&format!("the key is {secret}")));
        kept.unwrap();
        let (second, kept) = stimuli.keep(of("second"));
        kept.unwrap();
        assert!(!first.stimulus.headline.contains(secret), "chat's model reads it scrubbed too");
        let left = stimuli.left().unwrap();
        assert_eq!(left.iter().map(|w| &w.id).collect::<Vec<_>>(), [&first.id, &second.id], "oldest first");
        assert_eq!(left[0].stimulus.headline, "the key is [REDACTED:cred://x/y]");
        stimuli.told(&first.id).unwrap();
        stimuli.told(&first.id).unwrap();
        assert_eq!(stimuli.left().unwrap().len(), 1);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("chat/stimuli.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
