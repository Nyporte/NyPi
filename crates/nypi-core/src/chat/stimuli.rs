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
    pub(super) fn left(&self) -> Vec<Waiting> {
        std::fs::read(&self.path).map(|bytes| parse(&bytes)).unwrap_or_default()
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
        let kept = self.change(|all| all.push(waiting.clone()));
        (waiting, kept)
    }

    /// The user was told it, or it needs no telling any more.
    pub(super) fn told(&self, id: &str) -> std::io::Result<()> {
        self.change(|all| all.retain(|waiting| waiting.id != id))
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Waiting>)) -> std::io::Result<()> {
        nypi_vault::atomic::update(&self.path, true, |before| {
            let mut all = before.map(|bytes| parse(&bytes)).unwrap_or_default();
            let count = all.len();
            change(&mut all);
            let changed = all.len() != count;
            Ok((changed.then(|| serde_json::to_vec(&all)).transpose()?, ()))
        })
    }
}

/// The waiting stimuli of `bytes`. An entry that does not read costs only itself.
fn parse(bytes: &[u8]) -> Vec<Waiting> {
    let all: Vec<serde_json::Value> = serde_json::from_slice(bytes).unwrap_or_default();
    all.into_iter().filter_map(|waiting| serde_json::from_value(waiting).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_vault::secrets::{Handle, Secret, SecretScrubber};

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
        let left = stimuli.left();
        assert_eq!(left.iter().map(|w| &w.id).collect::<Vec<_>>(), [&first.id, &second.id], "oldest first");
        assert_eq!(left[0].stimulus.headline, "the key is [REDACTED:cred://x/y]");
        stimuli.told(&first.id).unwrap();
        stimuli.told(&first.id).unwrap();
        assert_eq!(stimuli.left().len(), 1);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("chat/stimuli.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
