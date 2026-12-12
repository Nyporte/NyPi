//! The vault with its index, as the vault's tools (`nypi_core::tools::vault`), the briefing, and
//! the runtime share it (decision D77): a write is in the index before the call returns, and a
//! search never waits on the embedding of new notes, nor longer than its caller allows on the
//! query's own (decision D113).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::embed::{Embed, EmbedKind};
use crate::index::{VaultHit, VaultIndex};
use crate::vault::{Vault, VaultError, WriteMode};

/// Chunks embedded in the background after one search, so a vault written to in bulk catches
/// up over a few searches; no search waits for it (decision D113).
const EMBED_PER_SEARCH: usize = 64;
/// Chunks sent in one embedding request: one round trip for a search's catch-up.
const EMBED_BATCH: usize = 64;
/// How long a search waits for its query's embedding before it ranks by words alone, at most.
pub const QUERY_EMBED_TIMEOUT: Duration = Duration::from_secs(3);

/// The vault with its index, as the tools and the runtime share it.
pub struct VaultStore {
    vault: Vault,
    index: Mutex<Option<VaultIndex>>,
    embeddings: Option<Arc<dyn Embed>>,
    /// Set while a search's catch-up runs in the background, so searches do not stack them.
    catching_up: AtomicBool,
}

impl VaultStore {
    /// Open the vault at `root` (made when missing) and read its index.
    pub fn open(root: &Path, embeddings: Option<Arc<dyn Embed>>) -> Result<Arc<VaultStore>, VaultError> {
        let vault = Vault::open(root)?;
        let index = Mutex::new(VaultIndex::open(&vault).ok());
        Ok(Arc::new(VaultStore { vault, index, embeddings, catching_up: AtomicBool::new(false) }))
    }

    /// Drop an unusable cache so the next lookup reconciles every canonical change. A failed
    /// index update after a successful append must never ask the caller to append it again.
    fn indexed<R>(&self, use_index: impl FnOnce(&mut VaultIndex) -> anyhow::Result<R>) -> anyhow::Result<R> {
        let mut held = self.index.lock().unwrap();
        if held.is_none() {
            *held = Some(VaultIndex::open(&self.vault)?);
        }
        let result = use_index(held.as_mut().expect("opened above"));
        if result.is_err() {
            *held = None;
        }
        result
    }

    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    /// Write a note and take it into the index at once.
    pub fn write(&self, path: &str, content: &str, mode: WriteMode) -> Result<String, VaultError> {
        let written = self.vault.write(path, content, mode)?;
        let _ = self.indexed(|index| index.note_written(&self.vault, &written));
        Ok(written)
    }

    pub fn read(&self, path: &str) -> Result<String, VaultError> {
        self.vault.read(path)
    }

    /// Give the note `from` the name `to`, and let the index follow at once. Refused when `to`
    /// is taken: no note is ever written over by another.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), VaultError> {
        let (old, new) = (self.vault.resolve(from)?, self.vault.resolve(to)?);
        {
            // An append to the note under way ends first, or it would leave a second note behind.
            let lock = crate::jsonl::write_lock(&old);
            let _held = crate::jsonl::hold(&lock);
            if !old.is_file() {
                return Err(VaultError::NotFound(format!("no note at {from}")));
            }
            if new.exists() {
                return Err(VaultError::Refused(format!("{to} is already there")));
            }
            std::fs::rename(&old, &new).map_err(|error| VaultError::Io(format!("cannot rename {from}: {error}")))?;
        }
        let _ =
            self.indexed(|index| index.note_moved(&self.vault, &self.vault.relative(&old), &self.vault.relative(&new)));
        Ok(())
    }

    /// Move a workspace to the archive and let the index follow.
    pub fn archive(&self, workspace: &str, month: &str) -> Result<String, VaultError> {
        let archived = self.vault.archive(workspace, month)?;
        let _ = self.indexed(|index| index.refresh(&self.vault));
        Ok(archived)
    }

    /// Look at the files again (something other than these tools may have written a note: the
    /// harness, an inbound message) and embed what has no vector yet, at most `limit` chunks.
    pub async fn catch_up(&self, limit: usize) -> usize {
        let todo = self
            .indexed(|index| {
                index.refresh(&self.vault)?;
                match self.embeddings.as_ref().and_then(|e| e.active()) {
                    Some(model) => index.unembedded(&model, limit),
                    None => Ok(Vec::new()),
                }
            })
            .unwrap_or_default();
        let Some(embeddings) = self.embeddings.as_ref().filter(|_| !todo.is_empty()) else { return 0 };
        let mut done = 0;
        for batch in todo.chunks(EMBED_BATCH) {
            let texts: Vec<String> = batch.iter().map(|pending| pending.text.clone()).collect();
            // An embedding source that fails leaves the search to words; it is not the search's error.
            let Ok((model, vectors)) = embeddings.embed(&texts, EmbedKind::Document).await else { break };
            let _ = self.indexed(|index| {
                for (pending, vector) in batch.iter().zip(vectors) {
                    done += usize::from(index.set_vector(pending, &model, &vector)?);
                }
                Ok(())
            });
        }
        done
    }

    /// The best chunks for `query`, by meaning when an embedding source works and by words
    /// either way, with the notes one link from the best hits brought along. It never waits on
    /// the embedding of new notes, which runs in the background, nor longer than
    /// `QUERY_EMBED_TIMEOUT` on the query's own: past that it ranks by words (decision D113).
    pub async fn search(self: &Arc<Self>, query: &str, limit: usize) -> Vec<VaultHit> {
        self.search_within(query, limit, QUERY_EMBED_TIMEOUT).await
    }

    /// `search`, waiting at most `wait` (and never more than `QUERY_EMBED_TIMEOUT`) for the
    /// query's embedding: chat's lookups wait less (decision D114).
    pub async fn search_within(self: &Arc<Self>, query: &str, limit: usize, wait: Duration) -> Vec<VaultHit> {
        let wait = wait.min(QUERY_EMBED_TIMEOUT);
        if self.indexed(|index| index.refresh(&self.vault)).is_err() {
            return Vec::new();
        }
        self.catch_up_in_background();
        let embedded = match &self.embeddings {
            Some(embeddings) => tokio::time::timeout(wait, embeddings.embed_one(query, EmbedKind::Query))
                .await
                .ok()
                .and_then(Result::ok),
            None => None,
        };
        let embedding = embedded.as_ref().map(|(model, vector)| (model.as_str(), vector.as_slice()));
        self.indexed(|index| index.search_current(&self.vault, query, limit, embedding)).unwrap_or_default()
    }

    /// Embed what has no vector yet, at most `EMBED_PER_SEARCH` chunks, unless that is already
    /// under way.
    fn catch_up_in_background(self: &Arc<Self>) {
        if self.embeddings.is_none() || self.catching_up.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            store.catch_up(EMBED_PER_SEARCH).await;
            store.catching_up.store(false, Ordering::SeqCst);
        });
    }

    /// The best chunks for `query` by words alone, each with its whole text and the notes one
    /// link from it, without waiting: None while the index is in use (decision D88, a briefing
    /// put together before a model call must never hold it up).
    pub fn search_now(&self, query: &str, limit: usize) -> Option<Vec<(VaultHit, String, Vec<String>)>> {
        let held = self.index.try_lock().ok()?;
        let index = held.as_ref()?;
        let hits = index.search(query, limit, None).ok()?;
        Some(
            hits.into_iter()
                .map(|hit| {
                    let text = index.body(&hit.chunk).unwrap_or_else(|_| hit.snippet.clone());
                    let links = index.neighbors(&hit.path).unwrap_or_default().into_iter().collect();
                    (hit, text, links)
                })
                .collect(),
        )
    }

    /// One chunk of a note by its heading (as written, or as its slug), or None.
    pub fn section(&self, path: &str, heading: &str) -> Option<String> {
        self.indexed(|index| index.section(path, heading)).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An embedding source that never answers.
    struct Stalling;

    #[async_trait::async_trait]
    impl Embed for Stalling {
        fn active(&self) -> Option<String> {
            Some("slow-embed".into())
        }

        async fn embed(&self, _: &[String], _: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)> {
            std::future::pending().await
        }
    }

    /// An unavailable disposable file cannot turn a committed Markdown append into a retry.
    #[tokio::test]
    async fn a_cache_failure_does_not_repeat_a_note_write() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join(crate::index::INDEX_FILE);
        std::fs::create_dir(&cache).unwrap();
        let store = VaultStore::open(home.path(), None).unwrap();
        store.write("log.md", "one entry", WriteMode::Append).unwrap();
        assert_eq!(store.read("log.md").unwrap().trim(), "one entry");
        assert!(store.search_now("entry", 1).is_none());
        std::fs::remove_dir(&cache).unwrap();
        assert_eq!(store.search("entry", 1).await[0].path, "log.md");
    }

    /// Hold a real background request open across a frontmatter-only write.
    #[tokio::test]
    async fn an_in_flight_embedding_loses_to_a_frontmatter_edit() {
        #[derive(Default)]
        struct Held {
            began: tokio::sync::Notify,
            finish: tokio::sync::Notify,
        }
        #[async_trait::async_trait]
        impl Embed for Held {
            fn active(&self) -> Option<String> {
                Some("test".into())
            }

            async fn embed(&self, inputs: &[String], _: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)> {
                assert!(inputs[0].contains("first"));
                self.began.notify_one();
                self.finish.notified().await;
                Ok(("test".into(), vec![vec![1.0]]))
            }
        }

        let root = tempfile::tempdir().unwrap();
        let held = Arc::new(Held::default());
        let store = VaultStore::open(root.path(), Some(held.clone())).unwrap();
        let write = |title| {
            store.write("note.md", &format!("---\ntitle: {title}\n---\nsame body"), WriteMode::Replace).unwrap()
        };
        write("first");
        let background = tokio::spawn({
            let store = store.clone();
            async move { store.catch_up(1).await }
        });
        held.began.notified().await;
        write("second");
        held.finish.notify_one();
        assert_eq!(background.await.unwrap(), 0);
        assert_eq!(store.search_now("second", 1).unwrap()[0].0.title, "second");
        assert_eq!(store.indexed(|index| index.unembedded("test", 1)).unwrap().len(), 1);
    }

    /// A renamed note is found under its new name only, and never takes another's place.
    #[test]
    fn a_renamed_note_leaves_nothing_under_its_old_name() {
        let root = tempfile::tempdir().unwrap();
        let store = VaultStore::open(root.path(), None).unwrap();
        store.write("10-workspaces/t/report.md", "The zebra count is nine.", WriteMode::Replace).unwrap();
        store.rename("10-workspaces/t/report.md", "10-workspaces/t/report.round-0.md").unwrap();
        let hits = store.search_now("zebra", 5).unwrap();
        let paths: Vec<&str> = hits.iter().map(|(hit, ..)| hit.path.as_str()).collect();
        assert_eq!(paths, ["10-workspaces/t/report.round-0.md"]);
        let missing = store.rename("10-workspaces/t/report.md", "10-workspaces/t/other.md");
        assert!(matches!(missing, Err(VaultError::NotFound(_))), "{missing:?}");
        store.write("10-workspaces/t/report.md", "Ten.", WriteMode::Replace).unwrap();
        let taken = store.rename("10-workspaces/t/report.md", "10-workspaces/t/report.round-0.md");
        assert!(matches!(taken, Err(VaultError::Refused(_))), "{taken:?}");
        assert!(store.read("10-workspaces/t/report.round-0.md").unwrap().contains("nine"));
        assert!(store.rename("10-workspaces/t/report.md", "../report.md").is_err());
    }

    /// A search answers by words within the query's few seconds when the embedding source
    /// hangs: neither the catch-up of new notes nor the query's own embedding holds it up
    /// (decision D113).
    #[tokio::test]
    async fn a_search_answers_by_words_when_embedding_hangs() {
        let root = tempfile::tempdir().unwrap();
        let store = VaultStore::open(root.path(), Some(Arc::new(Stalling))).unwrap();
        // A note that came in from outside the tools, so the search's catch-up has work to do.
        std::fs::create_dir_all(root.path().join("30-entities")).unwrap();
        std::fs::write(root.path().join("30-entities/atlas.md"), "# Atlas\nThe site runs on a Mac mini.\n").unwrap();

        let began = std::time::Instant::now();
        let hits = store.search("atlas site", 5).await;
        let took = began.elapsed();
        assert!(hits.iter().any(|hit| hit.path == "30-entities/atlas.md"), "{hits:?}");
        assert!(took < QUERY_EMBED_TIMEOUT + Duration::from_millis(1500), "took {took:?}");
        assert!(store.catching_up.load(Ordering::SeqCst), "the catch-up goes on in the background");
        // A second search does not start another catch-up, and does not wait for the first.
        let began = std::time::Instant::now();
        assert!(!store.search("mac mini", 5).await.is_empty());
        assert!(began.elapsed() < QUERY_EMBED_TIMEOUT + Duration::from_millis(1500));
    }
}
