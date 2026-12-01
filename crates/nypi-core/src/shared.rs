//! What the parts of one process share by a key, for as long as one of them holds it (decision
//! D124): `SharedByKey`, kept in `nypi-vault` with the stores' write locks (decision D126), and
//! the one `LiveScrubber` per home every part of the process scrubs with.

use std::sync::Arc;

pub use nypi_vault::shared::SharedByKey;

/// The secret scrubbers of the homes this process works in: one `LiveScrubber` per home while
/// anything holds it, so every part of the process (the runtime, chat, the Principal, the task
/// pool, the board, the channels) scrubs with the same store reading, and a home nobody works in
/// any more is let go.
static LIVE_SCRUBBERS: SharedByKey<std::path::PathBuf, nypi_vault::secrets::LiveScrubber> = SharedByKey::new();

/// The live scrubber of the NyPi home `home`, shared with every other holder of it.
pub fn live_scrubber(home: &std::path::Path) -> Arc<nypi_vault::secrets::LiveScrubber> {
    // Keyed by the home's real path, so two spellings of one home (a symlink, `..`) share one.
    let key = nypi_vault::home::real_path(home);
    LIVE_SCRUBBERS.get_or_insert_with(key, || nypi_vault::secrets::LiveScrubber::new(home))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_live_scrubber_per_home_while_held() {
        let home = tempfile::tempdir().unwrap();
        let first = live_scrubber(home.path());
        let second = live_scrubber(home.path());
        assert!(Arc::ptr_eq(&first, &second));
        let other = tempfile::tempdir().unwrap();
        assert!(!Arc::ptr_eq(&first, &live_scrubber(other.path())));
        let weak = Arc::downgrade(&first);
        drop((first, second));
        assert!(weak.upgrade().is_none(), "the last holder takes it with it");
    }
}
