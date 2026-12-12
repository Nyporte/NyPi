//! Count real ACP sessions from session/new through close or cancellation. The hub owns both
//! ends of the conversation even for a remote harness. A warm, idle process is not a session.
use crate::shared::SharedByKey;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

type Key = (PathBuf, Option<String>, String);
static COUNTS: SharedByKey<Key, AtomicU32> = SharedByKey::new();

/// The lifetime of one successfully opened worker or Principal session.
pub struct OpenSession(Arc<AtomicU32>);
impl OpenSession {
    fn key(home: &Path, device: Option<&str>, agent: &str) -> Key {
        (nypi_vault::home::real_path(home), device.map(str::to_owned), agent.into())
    }
    pub(crate) fn new(home: &Path, device: Option<&str>, agent: &str) -> Self {
        let count = COUNTS.get_or_insert_with(Self::key(home, device, agent), AtomicU32::default);
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
    /// A read holds no session of its own.
    pub fn count(home: &Path, device: Option<&str>, agent: &str) -> u32 {
        let key = Self::key(home, device, agent);
        COUNTS.find(|k| *k == key).map_or(0, |n| n.load(Ordering::Relaxed))
    }
}
impl Drop for OpenSession {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
