//! What the parts of one process share by a key (an audit folder, a file being edited, the
//! vault's root, a board's socket) for as long as one of them holds it (decision D124). The
//! table keeps no strong reference: when the last holder drops its `Arc`, the value goes, and its
//! entry is swept the next time the table is used. A process that meets many homes or files (a
//! test run with a temporary home each, a hub up for weeks) keeps only what is still in use,
//! while two holders of the same key at the same time still share one value.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

pub struct SharedByKey<K, V> {
    entries: Mutex<BTreeMap<K, Weak<V>>>,
}

impl<K: Ord + Clone, V> SharedByKey<K, V> {
    pub const fn new() -> Self {
        SharedByKey { entries: Mutex::new(BTreeMap::new()) }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<K, Weak<V>>> {
        // A holder that panicked leaves the table as it was: every entry is still whole.
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The value held for `key`, made by `make` when nobody holds one now.
    pub fn get_or_insert_with(&self, key: K, make: impl FnOnce() -> V) -> Arc<V> {
        match self.get_or_try_insert_with(key, || Ok::<_, std::convert::Infallible>(Arc::new(make()))) {
            Ok(value) => value,
            Err(never) => match never {},
        }
    }

    /// The same, for a value whose making may fail: nothing is kept when it does. The table is
    /// held while `make` runs, so two callers never make two values for one key.
    pub fn get_or_try_insert_with<E>(&self, key: K, make: impl FnOnce() -> Result<Arc<V>, E>) -> Result<Arc<V>, E> {
        let mut entries = self.entries();
        if let Some(value) = entries.get(&key).and_then(Weak::upgrade) {
            return Ok(value);
        }
        entries.retain(|_, value| value.strong_count() > 0);
        let value = make()?;
        entries.insert(key, Arc::downgrade(&value));
        Ok(value)
    }

    /// The value held for the first key `wanted` accepts, when one is held. Only that entry is
    /// raised to a strong reference, and it is handed out whole, so no value is ever dropped
    /// while the table is locked.
    pub fn find(&self, wanted: impl Fn(&K) -> bool) -> Option<Arc<V>> {
        let entries = self.entries();
        entries.iter().filter(|(key, _)| wanted(key)).find_map(|(_, value)| value.upgrade())
    }

    /// Take out the entries nobody holds any more.
    pub fn sweep(&self) {
        self.entries().retain(|_, value| value.strong_count() > 0);
    }

    /// Whether anyone holds a value for `key` now.
    pub fn holds(&self, key: &K) -> bool {
        self.entries().get(key).is_some_and(|value| value.strong_count() > 0)
    }

    /// How many entries the table has, swept or not: what a test checks has not grown.
    pub fn entries_kept(&self) -> usize {
        self.entries().len()
    }
}

/// The secret scrubbers of the homes this process works in: one `LiveScrubber` per home while
/// anything holds it, so every part of the process (the runtime, chat, the Principal, the task
/// pool, the board, the channels) scrubs with the same store reading, and a home nobody works in
/// any more is let go.
static LIVE_SCRUBBERS: SharedByKey<std::path::PathBuf, nypi_vault::secrets::LiveScrubber> = SharedByKey::new();

/// The live scrubber of the NyPi home `home`, shared with every other holder of it.
pub fn live_scrubber(home: &std::path::Path) -> Arc<nypi_vault::secrets::LiveScrubber> {
    LIVE_SCRUBBERS.get_or_insert_with(home.to_path_buf(), || nypi_vault::secrets::LiveScrubber::new(home))
}

impl<K: Ord + Clone, V> Default for SharedByKey<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holders_of_a_key_share_one_value_and_the_last_one_out_takes_it_away() {
        let table: SharedByKey<String, Mutex<u32>> = SharedByKey::new();
        let first = table.get_or_insert_with("a".into(), || Mutex::new(1));
        let second = table.get_or_insert_with("a".into(), || Mutex::new(2));
        assert!(Arc::ptr_eq(&first, &second), "one value while either holds it");
        assert!(table.holds(&"a".to_string()));
        drop((first, second));
        assert!(!table.holds(&"a".to_string()), "nobody holds it any more");
        // Many keys used once each leave nothing behind once a later use sweeps.
        for n in 0..100 {
            drop(table.get_or_insert_with(format!("k{n}"), || Mutex::new(n)));
        }
        let kept = table.get_or_insert_with("b".into(), || Mutex::new(0));
        assert_eq!(table.entries_kept(), 1, "only the one held now");
        table.sweep();
        assert_eq!(table.entries_kept(), 1);
        drop(kept);
        table.sweep();
        assert_eq!(table.entries_kept(), 0);
    }

    #[test]
    fn a_value_that_fails_to_be_made_is_not_kept_and_find_raises_only_its_match() {
        let table: SharedByKey<u32, String> = SharedByKey::new();
        assert!(table.get_or_try_insert_with(1, || Err::<Arc<String>, _>("no")).is_err());
        assert_eq!(table.entries_kept(), 0);
        let one = table.get_or_try_insert_with(1, || Ok::<_, ()>(Arc::new("one".to_string()))).unwrap();
        let two = table.get_or_insert_with(2, || "two".to_string());
        assert_eq!(table.find(|key| *key == 2).as_deref().map(String::as_str), Some("two"));
        assert!(table.find(|key| *key == 3).is_none());
        drop((one, two));
        assert!(table.find(|_| true).is_none());
    }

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
