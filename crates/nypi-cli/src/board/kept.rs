//! Views the board builds once and shares between pages (decision D120): the chat view and the
//! stories of tasks. Each is kept for one NyPi home, never served to another (two boards in one
//! process, or tests side by side), and only while every file it was read from stands as it did.
//!
//! What a view was read from is recorded as it is built (`Inputs::read`), each file stamped before
//! it is read: one that changes while the view is built shows changed at the next look, and the
//! view is built again rather than kept stale. The set of files is itself read from files (a
//! turn's tasks from the ledger): as long as those stand, so does the set.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// A file as it stood: its length and when it last changed, or None while there is none.
type Stamp = Option<(u64, SystemTime)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// The files a view was read from, each with its stamp from just before it was read.
#[derive(Default)]
pub(super) struct Inputs(Vec<(PathBuf, Stamp)>);

impl Inputs {
    /// `path` is about to be read (or looked for: a file not there yet is an input too).
    pub(super) fn read(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        if !self.0.iter().any(|(known, _)| *known == path) {
            let stamp = stamp(&path);
            self.0.push((path, stamp));
        }
    }

    fn unchanged(&self) -> bool {
        self.0.iter().all(|(path, was)| stamp(path) == *was)
    }
}

struct Entry<V> {
    /// What else the view was made from that is no file (a limit, a model, a clock's tick).
    salt: String,
    inputs: Inputs,
    value: V,
}

/// Views by NyPi home and name.
pub(super) struct Kept<V> {
    entries: Mutex<HashMap<(PathBuf, String), Entry<V>>>,
    /// Views kept at most: past it, all are let go and built again as asked.
    most: usize,
}

impl<V: Clone> Kept<V> {
    pub(super) fn new(most: usize) -> Self {
        Kept { entries: Mutex::default(), most }
    }

    /// The view `name` of `home` as kept, while its `salt` and its inputs are as they were; else
    /// built by `build` (which records what it reads), kept, and returned. A build that gives
    /// nothing keeps nothing.
    pub(super) fn get_or_build(
        &self,
        home: &Path,
        name: &str,
        salt: &str,
        build: impl FnOnce(&mut Inputs) -> Option<V>,
    ) -> Option<V> {
        let key = (home.to_path_buf(), name.to_string());
        {
            // A board that panicked mid-request leaves a view whole or absent, never half written:
            // a poisoned lock is taken as it is.
            let entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry) = entries.get(&key)
                && entry.salt == salt
                && entry.inputs.unchanged()
            {
                return Some(entry.value.clone());
            }
        }
        // Built outside the lock: another page's view of another subject does not wait for it.
        let mut inputs = Inputs::default();
        let value = build(&mut inputs)?;
        let mut entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.len() >= self.most && !entries.contains_key(&key) {
            entries.clear();
        }
        entries.insert(key, Entry { salt: salt.to_string(), inputs, value: value.clone() });
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn built(kept: &Kept<String>, home: &Path, file: &Path, salt: &str, builds: &Cell<u32>) -> String {
        kept.get_or_build(home, "view", salt, |inputs| {
            builds.set(builds.get() + 1);
            inputs.read(file);
            Some(std::fs::read_to_string(file).unwrap_or_default())
        })
        .unwrap()
    }

    /// A view is shared while its files stand, built again when one changes (or first appears),
    /// and never served to another home under the same name.
    #[test]
    fn a_view_is_kept_per_home_and_per_state_of_its_files() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let kept = Kept::<String>::new(8);
        let builds = Cell::new(0);
        let file = one.path().join("turns.jsonl");
        assert_eq!(built(&kept, one.path(), &file, "", &builds), "");
        std::fs::write(&file, "a").unwrap();
        assert_eq!(built(&kept, one.path(), &file, "", &builds), "a", "a file that appeared is read");
        assert_eq!(built(&kept, one.path(), &file, "", &builds), "a");
        assert_eq!(builds.get(), 2, "an unchanged view is shared");
        std::fs::write(&file, "ab").unwrap();
        assert_eq!(built(&kept, one.path(), &file, "", &builds), "ab");
        assert_eq!(built(&kept, one.path(), &file, "other", &builds), "ab");
        assert_eq!(builds.get(), 4, "a new salt builds again");
        let theirs = two.path().join("turns.jsonl");
        std::fs::write(&theirs, "theirs").unwrap();
        assert_eq!(built(&kept, two.path(), &theirs, "other", &builds), "theirs", "another home's view is its own");
        assert_eq!(built(&kept, one.path(), &file, "other", &builds), "ab");
        assert_eq!(builds.get(), 5);
    }

    /// Past its bound, what is kept is let go; a build that gives nothing keeps nothing.
    #[test]
    fn kept_views_are_bounded_and_failures_are_not_kept() {
        let home = tempfile::tempdir().unwrap();
        let kept = Kept::<u32>::new(2);
        for name in ["a", "b", "c"] {
            kept.get_or_build(home.path(), name, "", |_| Some(1));
        }
        assert_eq!(kept.entries.lock().unwrap().len(), 1);
        assert_eq!(kept.get_or_build(home.path(), "d", "", |_| None), None);
        assert!(!kept.entries.lock().unwrap().contains_key(&(home.path().to_path_buf(), "d".to_string())));
    }
}
