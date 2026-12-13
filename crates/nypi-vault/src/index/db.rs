//! Per-file derived rows, lexical postings and digest-guarded vectors for a Markdown vault.
//!
//! Two guards keep the cache honest without paying for it on every call (D165):
//!
//! - **Which file.** The database is named by its path but held by an open connection. When
//!   another process replaces or removes the file, the connection keeps reading and writing the
//!   old, unlinked inode. Every operation therefore compares the file's `(dev, ino)` with the one
//!   it opened: an operation given the vault (`&mut self`) reopens and retries, one that is not
//!   (`&self`) fails with a stale-index error the `&mut` paths recover from.
//! - **Which tree.** A reconcile walks the vault once, keeping each note's stamps from the
//!   listing itself, and writes SQLite only for what differs. A clean walk also records every
//!   folder's stamp; for a short while after it (`WALK_TTL`), and while no folder's stamp moved,
//!   a `refresh` trusts it and skips the walk.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    Chunk, FLOOR, GRAPH_BOOST, GRAPH_FLOOR, GRAPH_SHARE, INDEX_FILE, SEEDS, VaultHit, embedding_text, link_name,
    parse_note, sha, snippet,
};
use crate::ranking::{Blend, Corpus, QueryVector, tokens};
use crate::vault::Vault;

/// How long a clean walk vouches for the vault while no folder's stamp has moved.
///
/// A folder's stamp moves when an entry in it is made, removed, or renamed (an editor's save by
/// rename, a new note, a deleted one, a new subfolder), and the walk records them all, so such a
/// change is seen at the very next refresh. A note written *in place* (opened and rewritten, or
/// appended to) moves no folder's stamp: only the TTL bounds how long that goes unseen. The
/// tools' own writes never wait on it: they go through `note_written`/`note_moved`, which index
/// the note at once and forget the walk. A filesystem whose stamps are coarser than a change and
/// the walk that missed it is bounded by the TTL the same way.
const WALK_TTL: Duration = Duration::from_secs(2);

/// What SQLite is told on every open. WAL lets readers in other processes go on while one
/// writes; `synchronous=NORMAL` is WAL's usual durability for a cache that Markdown can always
/// rebuild; a writer waits up to five seconds for another before it fails.
const PRAGMAS: &str = "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON; PRAGMA cache_size=-32000; PRAGMA temp_store=MEMORY;";

/// A file as the kernel tells it apart: the same path may name another file after a rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(meta: &Metadata) -> FileId {
        FileId { dev: meta.dev(), ino: meta.ino() }
    }
}

/// What a note's row is compared by: modified and changed times in nanoseconds, and size.
type NoteStamp = (i64, i64, u64);

fn note_stamp(meta: &Metadata) -> NoteStamp {
    let nanos = |seconds: i64, nanos: i64| seconds.saturating_mul(1_000_000_000).saturating_add(nanos);
    (nanos(meta.mtime(), meta.mtime_nsec()), nanos(meta.ctime(), meta.ctime_nsec()), meta.len())
}

/// A folder as a walk saw it: which folder, and its modified and changed times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirStamp {
    file: FileId,
    times: (i64, i64, i64, i64),
}

impl DirStamp {
    fn of(meta: &Metadata) -> DirStamp {
        DirStamp { file: FileId::of(meta), times: (meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec()) }
    }
}

/// The last clean walk: when it began and every folder it read, stamped before it was read.
struct Walked {
    at: Instant,
    dirs: Vec<(PathBuf, DirStamp)>,
}

impl Walked {
    /// Whether the tree is still the one this walk reconciled, as far as folder stamps can say
    /// (see `WALK_TTL` for what they cannot). Any folder gone, replaced, or touched says no.
    fn vouches(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < WALK_TTL
            && self.dirs.iter().all(|(dir, stamp)| {
                std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && DirStamp::of(&meta) == *stamp)
            })
    }
}

/// The database file was replaced or removed under an open connection.
#[derive(Debug)]
struct Stale;

impl std::fmt::Display for Stale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the vault index was replaced on disk; reopen it")
    }
}

impl std::error::Error for Stale {}

/// Owned by a reader or store. Other connections see committed changes through WAL.
pub struct VaultIndex {
    db: Connection,
    /// The database's path, and the file it named when this connection opened it.
    path: PathBuf,
    file: FileId,
    /// The last clean walk, while it may still vouch for the tree; None forces the next walk.
    walked: Option<Walked>,
    /// Walks of the vault made by this connection, and refreshes asked of it: what a test counts.
    walks: u64,
    refreshes: u64,
}

/// The exact input in flight. A response can update only its matching chunk generation.
pub struct Pending {
    id: String,
    digest: String,
    pub text: String,
}

const SCHEMA: &str = "
CREATE TABLE notes(path TEXT PRIMARY KEY,mtime INTEGER,ctime INTEGER,size INTEGER,hash TEXT,title TEXT);
CREATE TABLE names(name TEXT,path TEXT REFERENCES notes ON DELETE CASCADE,priority INTEGER,PRIMARY KEY(path,name));
CREATE INDEX by_name ON names(name,priority,path);
CREATE TABLE links(path TEXT REFERENCES notes ON DELETE CASCADE,name TEXT,PRIMARY KEY(path,name));
CREATE INDEX by_target ON links(name,path);
CREATE TABLE chunks(id TEXT UNIQUE,path TEXT REFERENCES notes ON DELETE CASCADE,heading TEXT,body TEXT,input TEXT,digest TEXT,model TEXT,vector BLOB);
CREATE INDEX by_path ON chunks(path);
CREATE INDEX by_model ON chunks(model,id);
CREATE VIRTUAL TABLE words USING fts5(terms);
CREATE TRIGGER forget AFTER DELETE ON chunks BEGIN DELETE FROM words WHERE rowid=old.rowid; END;
PRAGMA user_version=2;";

/// Busy, permission and disk errors must never cause deletion of a usable index.
fn corrupt(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code()),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

/// A connection to a file no longer at the index's path: reopening, not deleting, repairs it.
fn stale(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Stale>().is_some()
}

/// One hit's columns, keyed by the chunk's rowid; `WHERE` clauses below choose the rows.
const HIT: &str = "SELECT c.rowid,c.id,n.path,n.title,c.heading,c.body FROM chunks c JOIN notes n USING(path)";

/// A note's place in a ranking before its text is read: the chunk that stands for it, its score,
/// and the seed that brought it in when only a link did.
#[derive(Clone)]
struct Lead {
    rowid: i64,
    score: f64,
    linked_from: Option<String>,
}

fn hit_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, VaultHit)> {
    Ok((
        r.get(0)?,
        VaultHit {
            chunk: r.get(1)?,
            path: r.get(2)?,
            title: r.get(3)?,
            heading: r.get(4)?,
            snippet: snippet(&r.get::<_, String>(5)?),
            score: 0.0,
            linked_from: None,
        },
    ))
}

impl VaultIndex {
    /// Open private files before SQLite creates sidecars, which inherit the database permissions.
    pub fn open(vault: &Vault) -> Result<Self> {
        let path = vault.root().join(INDEX_FILE);
        let lock = crate::jsonl::write_lock(&path);
        let _held = crate::jsonl::hold(&lock);
        let connect = || -> Result<Self> {
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)?;
            let mut db = Connection::open(&path)?;
            db.execute_batch(PRAGMAS)?;
            // Room for every statement of `update` and of a search at once.
            db.set_prepared_statement_cache_capacity(64);
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if tx.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? != 2 {
                tx.execute_batch("DROP TABLE IF EXISTS chunks; DROP TABLE IF EXISTS words; DROP TABLE IF EXISTS links; DROP TABLE IF EXISTS names; DROP TABLE IF EXISTS notes;")?;
                tx.execute_batch(SCHEMA)?;
            } else {
                // FTS shadow pages can be corrupt even when the notes table still reads.
                let check: String = tx.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
                if check != "ok" {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                        Some(check),
                    )
                    .into());
                }
                tx.execute("INSERT INTO words(words) VALUES('integrity-check')", [])?;
                // A version-2 cache made before the index existed gains it in place: the schema
                // is otherwise the same, so its rows and vectors stay.
                tx.execute_batch("CREATE INDEX IF NOT EXISTS by_model ON chunks(model,id);")?;
            }
            tx.commit()?;
            let mut index = Self {
                db,
                path: path.clone(),
                file: FileId::of(&file.metadata()?),
                walked: None,
                walks: 0,
                refreshes: 0,
            };
            index.reconcile(vault, Instant::now())?;
            Ok(index)
        };
        match connect() {
            Err(err) if corrupt(&err) => {
                // Only the private, disposable index family is replaced on proven corruption.
                for name in [INDEX_FILE.to_owned(), format!("{INDEX_FILE}-wal"), format!("{INDEX_FILE}-shm")] {
                    match std::fs::remove_file(vault.root().join(name)) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                        other => other?,
                    }
                }
                connect()
            }
            other => other,
        }
    }

    /// Reconcile external file edits in one snapshot. Unchanged files require only the walk's
    /// own stat, and a walk shortly after a clean one is skipped while no folder changed.
    pub fn refresh(&mut self, vault: &Vault) -> Result<usize> {
        self.refresh_at(vault, Instant::now())
    }

    /// `refresh` at `now`, which tests give to step past the TTL without sleeping.
    fn refresh_at(&mut self, vault: &Vault, now: Instant) -> Result<usize> {
        self.refreshes += 1;
        self.current(vault, |index| {
            if index.walked.as_ref().is_some_and(|walked| walked.vouches(now)) {
                return Ok(0);
            }
            index.reconcile(vault, now)
        })
    }

    /// Reconcile now, whatever the last walk vouches for: for a caller that has just changed
    /// the tree itself in a way no single note names (a workspace moved to the archive).
    pub fn rescan(&mut self, vault: &Vault) -> Result<usize> {
        self.walked = None;
        self.refresh(vault)
    }

    /// Walks made and refreshes asked since this connection opened, for tests of who walks.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (u64, u64) {
        (self.walks, self.refreshes)
    }

    /// Whether the connection still holds the file at the index's path. Missing counts as not.
    fn live(&self) -> Result<bool> {
        match std::fs::symlink_metadata(&self.path) {
            Ok(meta) => Ok(FileId::of(&meta) == self.file),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// For an operation that cannot reopen: writing into, or reading from, a file nobody else
    /// will see again is refused, so its `&mut` caller reopens and retries (`current`).
    fn ensure_live(&self) -> Result<()> {
        if self.live()? { Ok(()) } else { Err(Stale.into()) }
    }

    /// A long-running reader may still hold a replaced or damaged database. Reopen through
    /// the same integrity checks as startup, then retry only a proven cache failure.
    fn current<T>(&mut self, vault: &Vault, operation: impl Fn(&mut Self) -> Result<T>) -> Result<T> {
        if self.live()? {
            match operation(self) {
                Err(err) if corrupt(&err) || stale(&err) => {}
                other => return other,
            }
        }
        // Close the old WAL before opening the new database under the same name. The walk
        // vouched for the old database's rows, not the new one's.
        self.db = Connection::open_in_memory()?;
        self.walked = None;
        *self = Self::open(vault)?;
        operation(self)
    }

    /// Walk the vault once and bring the rows in line with it. The walk's own metadata decides
    /// which notes differ; when none does and none is gone, SQLite is only read: no write
    /// transaction is begun, so a clean reconcile never waits on, or blocks, another writer.
    fn reconcile(&mut self, vault: &Vault, now: Instant) -> Result<usize> {
        // A walk that fails vouches for nothing, and neither does the one before it.
        self.walked = None;
        let mut dirs = Vec::new();
        let mut seen: Vec<(String, NoteStamp)> = Vec::new();
        vault.walk_notes(
            "",
            |dir, meta| {
                if meta.is_dir() {
                    dirs.push((dir.to_path_buf(), DirStamp::of(meta)));
                }
            },
            |path, meta| seen.push((vault.relative(path), note_stamp(&meta))),
        )?;
        self.walks += 1;
        let known = self
            .db
            .prepare_cached("SELECT path,mtime,ctime,size FROM notes")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?
            .collect::<rusqlite::Result<HashMap<String, NoteStamp>>>()?;
        // Sorted, as the listing always was: new chunks take rowids in path order, which a tie
        // between two notes' scores falls back on.
        let mut dirty: Vec<&str> =
            seen.iter().filter(|(path, stamp)| known.get(path) != Some(stamp)).map(|(path, _)| path.as_str()).collect();
        dirty.sort_unstable();
        let present: HashSet<&str> = seen.iter().map(|(path, _)| path.as_str()).collect();
        let gone: Vec<&String> = known.keys().filter(|path| !present.contains(path.as_str())).collect();
        let mut changed = 0;
        if !dirty.is_empty() || !gone.is_empty() {
            // Each note is compared again inside the write lock: another process may have
            // brought it up to date since the read above.
            let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for path in dirty {
                changed += usize::from(Self::update(&tx, vault, path, false)?);
            }
            for path in gone {
                changed += tx.prepare_cached("DELETE FROM notes WHERE path=?")?.execute([path])?;
            }
            tx.commit()?;
        }
        self.walked = Some(Walked { at: now, dirs });
        Ok(changed)
    }

    /// A tool knows exactly which note it wrote and need not enumerate the vault.
    pub fn note_written(&mut self, vault: &Vault, path: &str) -> Result<()> {
        self.current(vault, |index| {
            // The tree changed by our own hand: the next refresh walks rather than trust stamps
            // that may not have moved within the filesystem's clock tick.
            index.walked = None;
            let tx = index.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            Self::update(&tx, vault, path, true)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// A canonical rename changes both keys together, including their FTS postings and links.
    pub fn note_moved(&mut self, vault: &Vault, from: &str, to: &str) -> Result<()> {
        self.current(vault, |index| {
            index.walked = None;
            let tx = index.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.prepare_cached("DELETE FROM notes WHERE path=?")?.execute([from])?;
            // A writer may have recreated the source after the rename.
            if vault.resolve(from)?.try_exists()? {
                Self::update(&tx, vault, from, true)?;
            }
            Self::update(&tx, vault, to, true)?;
            tx.commit()?;
            Ok(())
        })
    }

    fn update(db: &Connection, vault: &Vault, path: &str, force: bool) -> Result<bool> {
        let file = vault.resolve(path)?;
        if file.extension().is_none_or(|s| !s.eq_ignore_ascii_case("md")) {
            return Ok(false);
        }
        // Editors replace notes by rename. Read from a regular descriptor and never block on
        // a FIFO or follow a symlink swapped in after enumeration. The stamps kept are the open
        // file's own, so they describe the bytes read below, never a later version.
        let mut opened = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&file)?;
        let meta = opened.metadata()?;
        ensure!(meta.is_file(), "indexed note is not a regular file");
        let (time, changed, size) = note_stamp(&meta);
        let old = db
            .prepare_cached("SELECT mtime,ctime,size,hash FROM notes WHERE path=?")?
            .query_row([path], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, u64>(2)?, r.get::<_, String>(3)?))
            })
            .optional()?;
        if !force && old.as_ref().is_some_and(|o| (o.0, o.1, o.2) == (time, changed, size)) {
            return Ok(false);
        }
        let mut bytes = Vec::new();
        opened.read_to_end(&mut bytes)?;
        let source = String::from_utf8_lossy(&bytes);
        let hash = sha(&bytes);
        if old.is_some_and(|o| o.3 == hash) {
            db.prepare_cached("UPDATE notes SET mtime=?,ctime=?,size=? WHERE path=?")?
                .execute(params![time, changed, size, path])?;
            return Ok(false);
        }
        let note = parse_note(path, &source);
        db.prepare_cached(
            "INSERT INTO notes(path,mtime,ctime,size,hash,title) VALUES(?,?,?,?,?,?)
             ON CONFLICT(path) DO UPDATE SET mtime=excluded.mtime,ctime=excluded.ctime,
             size=excluded.size,hash=excluded.hash,title=excluded.title",
        )?
        .execute(params![path, time, changed, size, hash, note.title])?;
        db.prepare_cached("DELETE FROM names WHERE path=?")?.execute([path])?;
        db.prepare_cached("DELETE FROM links WHERE path=?")?.execute([path])?;
        let full = link_name(path);
        let stem = full.rsplit('/').next().unwrap_or(&full);
        let mut name_row = db.prepare_cached("INSERT OR IGNORE INTO names VALUES(?,?,?)")?;
        for (priority, name) in std::iter::once((0, full.as_str()))
            .chain([stem, &note.title].into_iter().chain(note.aliases.iter().map(String::as_str)).map(|name| (1, name)))
        {
            name_row.execute(params![link_name(name), path, priority])?;
        }
        let mut link_row = db.prepare_cached("INSERT INTO links VALUES(?,?)")?;
        for target in &note.links {
            link_row.execute(params![path, target])?;
        }
        let mut old_chunks = db
            .prepare_cached("SELECT id FROM chunks WHERE path=?")?
            .query_map([path], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let mut same = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM chunks WHERE id=? AND digest=?)")?;
        let mut forget = db.prepare_cached("DELETE FROM chunks WHERE id=?")?;
        let mut insert =
            db.prepare_cached("INSERT INTO chunks(id,path,heading,body,input,digest) VALUES(?,?,?,?,?,?)")?;
        let mut words = db.prepare_cached("INSERT INTO words(rowid,terms) VALUES(?,?)")?;
        for chunk in &note.chunks {
            old_chunks.remove(&chunk.id);
            let input = embedding_text(&note, chunk);
            let digest = sha(&input);
            // Keep the row and its vector when a sibling section alone has changed.
            if same.query_row(params![chunk.id, digest], |r| r.get::<_, bool>(0))? {
                continue;
            }
            forget.execute([&chunk.id])?;
            let rowid = insert.insert(params![chunk.id, path, chunk.heading, chunk.text, input, digest])?;
            words.execute(params![rowid, tokens(&format!("{path} {input}")).join(" ")])?;
        }
        for id in old_chunks {
            forget.execute([id])?;
        }
        Ok(true)
    }

    pub fn unembedded(&self, model: &str, limit: usize) -> Result<Vec<Pending>> {
        self.ensure_live()?;
        Ok(self
            .db
            .prepare_cached("SELECT id,digest,input FROM chunks WHERE model IS NOT ? ORDER BY id LIMIT ?")?
            .query_map(params![model, limit.min(i64::MAX as usize)], |r| {
                Ok(Pending { id: r.get(0)?, digest: r.get(1)?, text: r.get(2)? })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// `unembedded`, reopening a database replaced on disk first.
    pub fn unembedded_current(&mut self, vault: &Vault, model: &str, limit: usize) -> Result<Vec<Pending>> {
        self.current(vault, |index| index.unembedded(model, limit))
    }

    pub fn set_vector(&self, pending: &Pending, model: &str, vector: &[f32]) -> Result<bool> {
        Ok(self.set_vectors(model, &[(pending, vector)])? > 0)
    }

    /// Store a batch of vectors in one write transaction: one lock and one commit for the batch,
    /// all of it or none. Each lands only on the chunk generation it was made from (its digest),
    /// so a vector for text that changed meanwhile is dropped. How many landed.
    fn set_vectors(&self, model: &str, vectors: &[(&Pending, &[f32])]) -> Result<usize> {
        self.ensure_live()?;
        // `&self` cannot take `transaction_with_behavior`; nothing else of this connection is
        // in a transaction while a `&self` call runs, so the unchecked form is the same here.
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let mut landed = 0;
        {
            let mut set = tx.prepare_cached("UPDATE chunks SET model=?,vector=? WHERE id=? AND digest=?")?;
            for (pending, vector) in vectors {
                let bytes: Vec<_> = vector.iter().flat_map(|n| n.to_le_bytes()).collect();
                landed += set.execute(params![model, bytes, pending.id, pending.digest])?;
            }
        }
        tx.commit()?;
        Ok(landed)
    }

    /// `set_vector` for a whole batch, in one transaction, reopening a database replaced on
    /// disk first. How many landed.
    pub fn set_vectors_current(&mut self, vault: &Vault, model: &str, vectors: &[(&Pending, &[f32])]) -> Result<usize> {
        self.current(vault, |index| index.set_vectors(model, vectors))
    }

    /// Resolve names by full path first, then by the first path advertising the alias.
    pub fn neighbors(&self, path: &str) -> Result<BTreeSet<String>> {
        let sql = "SELECT target FROM (
                       SELECT (SELECT path FROM names WHERE name=l.name ORDER BY priority,path LIMIT 1) target
                       FROM links l WHERE l.path=?1
                   ) WHERE target IS NOT NULL AND target!=?1
                   UNION SELECT l.path FROM names n JOIN links l ON l.name=n.name
                   WHERE n.path=?1 AND l.path!=?1 AND ?1=(
                       SELECT path FROM names WHERE name=n.name ORDER BY priority,path LIMIT 1
                   )";
        Ok(self.db.prepare_cached(sql)?.query_map([path], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn section(&self, path: &str, heading: &str) -> Result<Option<String>> {
        self.ensure_live()?;
        let mut stmt = self.db.prepare_cached("SELECT id,heading,body FROM chunks WHERE path=? ORDER BY rowid")?;
        let rows = stmt.query_map([path], |r| Ok(Chunk { id: r.get(0)?, heading: r.get(1)?, text: r.get(2)? }))?;
        let suffix = format!("#{}", crate::vault::slug(heading));
        for row in rows {
            let c = row?;
            if c.heading.eq_ignore_ascii_case(heading.trim()) || c.id.ends_with(&suffix) {
                return Ok(Some(c.text));
            }
        }
        Ok(None)
    }

    /// `section`, reopening a database replaced on disk first.
    pub fn section_current(&mut self, vault: &Vault, path: &str, heading: &str) -> Result<Option<String>> {
        self.current(vault, |index| index.section(path, heading))
    }

    pub fn body(&self, id: &str) -> Result<String> {
        Ok(self.db.prepare_cached("SELECT body FROM chunks WHERE id=?")?.query_row([id], |r| r.get(0))?)
    }

    /// An ordinary search can repair a cache damaged while the board or hub was running.
    /// The non-waiting briefing uses its existing snapshot through `search` alone.
    pub fn search_current(
        &mut self,
        vault: &Vault,
        query: &str,
        limit: usize,
        embedding: Option<(&str, &[f32])>,
    ) -> Result<Vec<VaultHit>> {
        self.current(vault, |index| index.search(query, limit, embedding))
    }

    /// Rank lexical matches and compatible vectors, then expand the best notes by one wiki link.
    pub fn search(&self, query: &str, limit: usize, embedding: Option<(&str, &[f32])>) -> Result<Vec<VaultHit>> {
        // Row ids, scores, text and backlinks must all refer to one committed WAL snapshot.
        let tx = self.db.unchecked_transaction()?;
        let hits = self.rank(query, limit, embedding)?;
        tx.commit()?;
        Ok(hits)
    }

    /// The hits for `keys` (a JSON array) by one statement of `sql`, keyed by chunk rowid.
    fn hydrate(&self, sql: &str, keys: String) -> Result<HashMap<i64, VaultHit>> {
        Ok(self.db.prepare_cached(sql)?.query_map([keys], hit_row)?.collect::<rusqlite::Result<_>>()?)
    }

    fn rank(&self, query: &str, limit: usize, embedding: Option<(&str, &[f32])>) -> Result<Vec<VaultHit>> {
        let terms =
            Corpus::terms(query).into_iter().take(128).map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(" OR ");
        let blend = Blend::default();
        let mut scores = BTreeMap::new();
        if !terms.is_empty() {
            let mut stmt = self.db.prepare_cached("SELECT rowid,rank FROM words WHERE words MATCH ?")?;
            for row in stmt.query_map([terms], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))? {
                let (id, rank) = row?;
                // FTS5 floors IDF for common terms. A match in a one-note vault still counts.
                scores.insert(id, blend.lexical(1.0 - rank));
            }
        }
        if let Some((model, query)) = embedding {
            // The query's norm is worked out once; each stored vector is read in place from the
            // row's bytes, with no vector of its own made for it.
            let query = QueryVector::new(query);
            let mut stmt = self.db.prepare_cached("SELECT rowid,vector FROM chunks WHERE model=?")?;
            let mut rows = stmt.query([model])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let bytes = row.get_ref(1)?.as_blob()?;
                ensure!(bytes.len().is_multiple_of(4), "invalid cached vector");
                let score = scores.entry(id).or_default();
                *score = blend.relevance(*score, Some(blend.semantic(query.cosine_le(bytes))));
            }
        }
        let wanted: Vec<i64> = scores.iter().filter(|(_, s)| **s >= GRAPH_FLOOR).map(|(id, _)| *id).collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        // Ranking needs only each chunk's note: every chunk that can count is placed in one light
        // statement, and only the hits that survive the cut are read whole (`hydrate`) at the end.
        let notes: HashMap<i64, String> = self
            .db
            .prepare_cached(
                "SELECT c.rowid,n.path FROM chunks c JOIN notes n USING(path)
                 WHERE c.rowid IN (SELECT value FROM json_each(?1))",
            )?
            .query_map([serde_json::to_string(&wanted)?], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        // Taken in rowid order as the scores are: the first of equal scores in a note stays its
        // best, as one query a row did.
        let mut best = BTreeMap::<String, Lead>::new();
        for (id, score) in scores.into_iter().filter(|(_, s)| *s >= GRAPH_FLOOR) {
            // A scored rowid always has its chunk and note (a trigger and a cascade keep them
            // together); one that has not fails the search as reading it alone did.
            let path = notes.get(&id).ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if best.get(path).is_none_or(|old| old.score < score) {
                best.insert(path.clone(), Lead { rowid: id, score, linked_from: None });
            }
        }
        let order = |(a_path, a): &(String, Lead), (b_path, b): &(String, Lead)| {
            b.score.total_cmp(&a.score).then(a_path.cmp(b_path))
        };
        let mut seeds: Vec<(String, Lead)> = best
            .iter()
            .filter(|(_, lead)| lead.score >= FLOOR)
            .map(|(path, lead)| (path.clone(), lead.clone()))
            .collect();
        seeds.sort_by(order);
        let own = best.clone();
        // What a seed links to does not depend on the scores, so every seed's neighbors, and the
        // first chunk of each linked note without a hit of its own, are read before the loop.
        let linked: Vec<(&(String, Lead), BTreeSet<String>)> =
            seeds.iter().take(SEEDS).map(|seed| Ok((seed, self.neighbors(&seed.0)?))).collect::<Result<_>>()?;
        let strangers: BTreeSet<&String> =
            linked.iter().flat_map(|(_, paths)| paths).filter(|path| !own.contains_key(*path)).collect();
        let first: HashMap<String, i64> = if strangers.is_empty() {
            HashMap::new()
        } else {
            self.db
                .prepare_cached(
                    "SELECT c.path,MIN(c.rowid) FROM chunks c JOIN notes n USING(path)
                     WHERE c.path IN (SELECT value FROM json_each(?1)) GROUP BY c.path",
                )?
                .query_map([serde_json::to_string(&strangers)?], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for ((seed_path, seed), paths) in linked {
            for path in paths {
                let original = own.get(&path).map_or(0.0, |h| h.score);
                let score = (original * (1.0 + GRAPH_BOOST * seed.score)).max(GRAPH_SHARE * seed.score).min(1.0);
                if best.get(&path).is_some_and(|h| h.score >= score) {
                    continue;
                }
                let Some(rowid) = own.get(&path).map(|h| h.rowid).or_else(|| first.get(&path).copied()) else {
                    continue;
                };
                let linked_from = (original < FLOOR).then(|| seed_path.clone());
                best.insert(path, Lead { rowid, score, linked_from });
            }
        }
        let mut leads: Vec<_> =
            best.into_iter().filter(|(_, lead)| lead.score >= FLOOR || lead.linked_from.is_some()).collect();
        leads.sort_by(order);
        leads.truncate(limit);
        if leads.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<i64> = leads.iter().map(|(_, lead)| lead.rowid).collect();
        let mut rows = self.hydrate(
            &format!("{HIT} WHERE c.rowid IN (SELECT value FROM json_each(?1))"),
            serde_json::to_string(&keys)?,
        )?;
        leads
            .into_iter()
            .map(|(_, lead)| {
                // Placed in this same snapshot a moment ago: a row gone now fails as one missing then.
                let mut hit = rows.remove(&lead.rowid).ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                hit.score = lead.score;
                hit.linked_from = lead.linked_from;
                Ok(hit)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::WriteMode;
    use std::path::Path;

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("vault")).unwrap();
        (dir, vault)
    }

    fn write(vault: &Vault, path: &str, text: &str) {
        vault.write(path, text, WriteMode::Replace).unwrap();
    }

    /// Put another file where the database is, as a second process rebuilding it would: the
    /// open connection keeps the old, unlinked inode.
    fn replace_database(vault: &Vault) {
        let swap = vault.root().join(".swap");
        std::fs::write(&swap, b"").unwrap();
        std::fs::rename(&swap, vault.root().join(INDEX_FILE)).unwrap();
    }

    fn on_disk(vault: &Vault) -> FileId {
        FileId::of(&std::fs::symlink_metadata(vault.root().join(INDEX_FILE)).unwrap())
    }

    /// Every folder's modified time set far back, so the next entry made in one moves its stamp
    /// whatever the clock's resolution: the guard tests never depend on two changes falling in
    /// different ticks.
    fn backdate(root: &Path) {
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                }
            }
            std::fs::File::open(&dir).unwrap().set_modified(old).unwrap();
        }
    }

    /// Arm the guard at `at` on a tree whose folders are backdated.
    fn armed(index: &mut VaultIndex, vault: &Vault, at: Instant) {
        backdate(vault.root());
        index.walked = None;
        index.refresh_at(vault, at).unwrap();
        assert!(index.walked.is_some());
    }

    #[test]
    fn the_database_is_opened_with_its_settings() {
        let (_dir, vault) = vault();
        let index = VaultIndex::open(&vault).unwrap();
        let read =
            |name: &str| index.db.pragma_query_value(None, name, |r| r.get::<_, rusqlite::types::Value>(0)).unwrap();
        use rusqlite::types::Value::{Integer, Text};
        assert_eq!(read("journal_mode"), Text("wal".into()));
        assert_eq!(read("foreign_keys"), Integer(1));
        assert_eq!(read("busy_timeout"), Integer(5000));
        assert_eq!(read("synchronous"), Integer(1), "NORMAL");
        assert_eq!(read("cache_size"), Integer(-32000));
        assert_eq!(read("temp_store"), Integer(2), "MEMORY");
        assert_eq!(read("user_version"), Integer(2));
    }

    /// A version-2 cache from before `by_model` existed gains it in place, its vectors kept.
    #[test]
    fn an_older_cache_gains_the_model_index_and_keeps_its_vectors() {
        let (_dir, vault) = vault();
        write(&vault, "00-inbox/a.md", "# A\nFirst.\n\n# B\nSecond.\n");
        let index = VaultIndex::open(&vault).unwrap();
        for pending in index.unembedded("m", 10).unwrap() {
            assert!(index.set_vector(&pending, "m", &[1.0, 0.5]).unwrap());
        }
        drop(index);
        let has_index = |db: &Connection| -> bool {
            db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='by_model')", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        let raw = Connection::open(vault.root().join(INDEX_FILE)).unwrap();
        raw.execute_batch("DROP INDEX by_model").unwrap();
        assert!(!has_index(&raw));
        drop(raw);
        let index = VaultIndex::open(&vault).unwrap();
        assert!(has_index(&index.db));
        assert!(index.unembedded("m", 10).unwrap().is_empty(), "no vector was lost");
        let stored: i64 =
            index.db.query_row("SELECT COUNT(*) FROM chunks WHERE vector IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 2);
    }

    /// Every operation follows a database replaced on disk (D165): the `&mut` ones reopen it
    /// and answer from the new file, the `&self` ones refuse rather than touch the old inode.
    #[test]
    fn a_replaced_database_is_followed_by_every_operation() {
        let (_dir, vault) = vault();
        write(&vault, "30-entities/atlas.md", "# Atlas\nThe marketing site.\n\n## Deploy\nRun the script.\n");
        let mut index = VaultIndex::open(&vault).unwrap();
        let pending = index.unembedded("m", 10).unwrap();

        // Vectors: refused through `&self`, landed through `&mut` on the reopened file.
        replace_database(&vault);
        let refused = index.set_vector(&pending[0], "m", &[1.0]).unwrap_err();
        assert!(stale(&refused), "{refused}");
        let pairs: Vec<(&Pending, &[f32])> = pending.iter().map(|p| (p, [1.0f32].as_slice())).collect();
        assert_eq!(index.set_vectors_current(&vault, "m", &pairs).unwrap(), 2);
        assert_eq!(index.file, on_disk(&vault));

        // What is not embedded.
        replace_database(&vault);
        assert!(stale(&index.unembedded("m", 10).err().expect("refused")));
        assert_eq!(index.unembedded_current(&vault, "other", 10).unwrap().len(), 2);
        assert_eq!(index.file, on_disk(&vault));

        // A section.
        replace_database(&vault);
        assert!(stale(&index.section("30-entities/atlas.md", "Deploy").unwrap_err()));
        let section = index.section_current(&vault, "30-entities/atlas.md", "Deploy").unwrap();
        assert!(section.unwrap().contains("Run the script"));

        // A refresh, also when the file is gone altogether.
        std::fs::remove_file(vault.root().join(INDEX_FILE)).unwrap();
        index.refresh(&vault).unwrap();
        assert_eq!(index.file, on_disk(&vault));
        assert_eq!(index.search("marketing", 5, None).unwrap()[0].path, "30-entities/atlas.md");

        // A note written and a note moved.
        replace_database(&vault);
        write(&vault, "00-inbox/b.md", "# B\nA zebra.\n");
        index.note_written(&vault, "00-inbox/b.md").unwrap();
        assert_eq!(index.search("zebra", 5, None).unwrap()[0].path, "00-inbox/b.md");
        replace_database(&vault);
        std::fs::rename(vault.root().join("00-inbox/b.md"), vault.root().join("00-inbox/c.md")).unwrap();
        index.note_moved(&vault, "00-inbox/b.md", "00-inbox/c.md").unwrap();
        assert_eq!(index.search("zebra", 5, None).unwrap()[0].path, "00-inbox/c.md");

        // A search.
        replace_database(&vault);
        let hits = index.search_current(&vault, "zebra marketing", 5, None).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(index.file, on_disk(&vault));
    }

    /// A reconcile over an unchanged tree walks and reads, and begins no write: it succeeds
    /// while another connection holds the write lock, and changes no row.
    #[test]
    fn a_clean_reconcile_only_reads() {
        let (_dir, vault) = vault();
        write(&vault, "00-inbox/a.md", "# A\nFirst text.\n");
        write(&vault, "20-playbooks/b.md", "# B\nSecond text.\n");
        let mut index = VaultIndex::open(&vault).unwrap();
        let writer = Connection::open(vault.root().join(INDEX_FILE)).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (walks, _) = index.counts();
        let changes = index.db.total_changes();
        let began = std::time::Instant::now();
        let later = Instant::now() + WALK_TTL * 2;
        assert_eq!(index.refresh_at(&vault, later).unwrap(), 0);
        assert!(began.elapsed() < Duration::from_secs(2), "it waited for the writer: {:?}", began.elapsed());
        assert_eq!(index.counts().0, walks + 1, "past the TTL it walked");
        assert_eq!(index.db.total_changes(), changes, "and wrote nothing");
        writer.execute_batch("ROLLBACK").unwrap();

        // What changed is written, one walk for the tree.
        std::fs::write(vault.root().join("00-inbox/a.md"), "# A\nOther text, longer now.\n").unwrap();
        assert_eq!(index.refresh_at(&vault, later + WALK_TTL * 2).unwrap(), 1);
        assert_eq!(index.counts().0, walks + 2);
    }

    /// Within the TTL a refresh trusts a clean walk while no folder moved; a note made,
    /// removed, or renamed outside moves its folder and is seen at once; an edit in place is
    /// seen once the TTL has passed; the index's own writes forget the walk.
    #[test]
    fn a_clean_walk_vouches_until_a_folder_moves_or_the_ttl_ends() {
        let (_dir, vault) = vault();
        write(&vault, "00-inbox/a.md", "# A\nFirst text.\n");
        let mut index = VaultIndex::open(&vault).unwrap();
        let t0 = Instant::now();
        armed(&mut index, &vault, t0);
        let walks = index.counts().0;
        let soon = t0 + WALK_TTL / 2;
        assert_eq!(index.refresh_at(&vault, soon).unwrap(), 0);
        assert_eq!(index.counts().0, walks, "skipped");

        // In place: no folder moved, so unseen within the TTL, seen after it.
        // `fs::write` truncates and writes the same inode: no folder entry changes.
        std::fs::write(vault.root().join("00-inbox/a.md"), "# A\nA quokka now.\n").unwrap();
        assert_eq!(index.refresh_at(&vault, soon).unwrap(), 0);
        assert!(index.search("quokka", 5, None).unwrap().is_empty());
        assert_eq!(index.refresh_at(&vault, t0 + WALK_TTL).unwrap(), 1);
        assert_eq!(index.search("quokka", 5, None).unwrap()[0].path, "00-inbox/a.md");

        // Made outside, in a folder of its own: its parent folder moved.
        let t1 = t0 + WALK_TTL * 3;
        armed(&mut index, &vault, t1);
        std::fs::create_dir_all(vault.root().join("30-entities/new")).unwrap();
        std::fs::write(vault.root().join("30-entities/new/b.md"), "# B\nA wombat.\n").unwrap();
        assert_eq!(index.refresh_at(&vault, t1).unwrap(), 1);
        assert_eq!(index.search("wombat", 5, None).unwrap()[0].path, "30-entities/new/b.md");

        // Renamed outside.
        armed(&mut index, &vault, t1);
        std::fs::rename(vault.root().join("30-entities/new/b.md"), vault.root().join("30-entities/new/c.md")).unwrap();
        assert_eq!(index.refresh_at(&vault, t1).unwrap(), 2, "one gone, one new");
        assert_eq!(index.search("wombat", 5, None).unwrap()[0].path, "30-entities/new/c.md");

        // Removed outside.
        armed(&mut index, &vault, t1);
        std::fs::remove_file(vault.root().join("30-entities/new/c.md")).unwrap();
        assert_eq!(index.refresh_at(&vault, t1).unwrap(), 1);
        assert!(index.search("wombat", 5, None).unwrap().is_empty());

        // A folder replaced by another of the same name.
        armed(&mut index, &vault, t1);
        std::fs::remove_dir(vault.root().join("30-entities/new")).unwrap();
        std::fs::create_dir(vault.root().join("30-entities/new")).unwrap();
        let walks = index.counts().0;
        index.refresh_at(&vault, t1).unwrap();
        assert_eq!(index.counts().0, walks + 1);

        // Our own writes forget the walk.
        armed(&mut index, &vault, t1);
        write(&vault, "00-inbox/d.md", "# D\nOwn.\n");
        index.note_written(&vault, "00-inbox/d.md").unwrap();
        assert!(index.walked.is_none());
        armed(&mut index, &vault, t1);
        std::fs::rename(vault.root().join("00-inbox/d.md"), vault.root().join("00-inbox/e.md")).unwrap();
        index.note_moved(&vault, "00-inbox/d.md", "00-inbox/e.md").unwrap();
        assert!(index.walked.is_none());
        armed(&mut index, &vault, t1);
        let walks = index.counts().0;
        index.rescan(&vault).unwrap();
        assert_eq!(index.counts().0, walks + 1, "a rescan always walks");
    }

    /// A batch of vectors is one transaction: a refusal of any one keeps all of them out, and
    /// a vector for text that changed meanwhile is dropped while the rest land.
    #[test]
    fn a_batch_of_vectors_lands_whole_or_not_at_all() {
        let (_dir, vault) = vault();
        write(&vault, "00-inbox/a.md", "# A\nFirst.\n\n# B\nSecond.\n\n# C\nThird.\n");
        let mut index = VaultIndex::open(&vault).unwrap();
        let pending = index.unembedded("m", 10).unwrap();
        assert_eq!(pending.len(), 3);
        let vector = [0.25f32, 0.5];
        let pairs: Vec<(&Pending, &[f32])> = pending.iter().map(|p| (p, vector.as_slice())).collect();
        index
            .db
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER refuse BEFORE UPDATE OF vector ON chunks WHEN new.id='{}'
                 BEGIN SELECT RAISE(ABORT,'refused'); END;",
                pending[2].id
            ))
            .unwrap();
        assert!(index.set_vectors_current(&vault, "m", &pairs).is_err());
        assert_eq!(index.unembedded("m", 10).unwrap().len(), 3, "none landed");
        index.db.execute_batch("DROP TRIGGER temp.refuse").unwrap();

        write(&vault, "00-inbox/a.md", "# A\nFirst.\n\n# B\nSecond.\n\n# C\nThird, changed.\n");
        index.note_written(&vault, "00-inbox/a.md").unwrap();
        assert_eq!(index.set_vectors_current(&vault, "m", &pairs).unwrap(), 2, "the changed one is dropped");
        let left = index.unembedded("m", 10).unwrap();
        assert_eq!(left.len(), 1);
        assert!(left[0].text.contains("changed"));
        let stored: Vec<u8> =
            index.db.query_row("SELECT vector FROM chunks WHERE model='m' LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, vector.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>());
    }

    /// The ranking as it was, a query a row: what the batched one must equal exactly.
    fn rank_one_row_at_a_time(
        index: &VaultIndex,
        query: &str,
        limit: usize,
        embedding: Option<(&str, &[f32])>,
    ) -> Vec<VaultHit> {
        let db = &index.db;
        let terms =
            Corpus::terms(query).into_iter().take(128).map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(" OR ");
        let blend = Blend::default();
        let mut scores = BTreeMap::new();
        if !terms.is_empty() {
            let mut stmt = db.prepare("SELECT rowid,rank FROM words WHERE words MATCH ?").unwrap();
            for row in stmt.query_map([terms], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))).unwrap() {
                let (id, rank) = row.unwrap();
                scores.insert(id, blend.lexical(1.0 - rank));
            }
        }
        if let Some((model, query)) = embedding {
            let mut stmt = db.prepare("SELECT rowid,vector FROM chunks WHERE model=?").unwrap();
            for row in stmt.query_map([model], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))).unwrap() {
                let (id, bytes) = row.unwrap();
                let vec: Vec<_> =
                    bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().expect("four bytes"))).collect();
                let score = scores.entry(id).or_default();
                *score = blend.relevance(*score, Some(blend.semantic(crate::ranking::cosine(query, &vec))));
            }
        }
        let mut best = BTreeMap::<String, VaultHit>::new();
        let mut stmt = db
            .prepare(
                "SELECT c.id,n.path,n.title,c.heading,c.body FROM chunks c JOIN notes n USING(path) WHERE c.rowid=?",
            )
            .unwrap();
        let hit = |r: &rusqlite::Row<'_>| {
            Ok(VaultHit {
                chunk: r.get(0)?,
                path: r.get(1)?,
                title: r.get(2)?,
                heading: r.get(3)?,
                snippet: snippet(&r.get::<_, String>(4)?),
                score: 0.0,
                linked_from: None,
            })
        };
        for (id, score) in scores.into_iter().filter(|(_, s)| *s >= GRAPH_FLOOR) {
            let mut h = stmt.query_row([id], hit).unwrap();
            h.score = score;
            if best.get(&h.path).is_none_or(|old| old.score < score) {
                best.insert(h.path.clone(), h);
            }
        }
        let order = |a: &VaultHit, b: &VaultHit| b.score.total_cmp(&a.score).then(a.path.cmp(&b.path));
        let mut seeds: Vec<_> = best.values().filter(|h| h.score >= FLOOR).cloned().collect();
        seeds.sort_by(order);
        let own = best.clone();
        for seed in seeds.iter().take(SEEDS) {
            for path in index.neighbors(&seed.path).unwrap() {
                let original = own.get(&path).map_or(0.0, |h| h.score);
                let score = (original * (1.0 + GRAPH_BOOST * seed.score)).max(GRAPH_SHARE * seed.score).min(1.0);
                if best.get(&path).is_some_and(|h| h.score >= score) {
                    continue;
                }
                let mut h = if let Some(previous) = own.get(&path) {
                    previous.clone()
                } else {
                    let first = db
                        .query_row(
                            "SELECT c.id,n.path,n.title,c.heading,c.body FROM chunks c JOIN notes n USING(path)
                         WHERE path=? ORDER BY c.rowid LIMIT 1",
                            [&path],
                            hit,
                        )
                        .optional()
                        .unwrap();
                    let Some(first) = first else { continue };
                    first
                };
                h.score = score;
                h.linked_from = (original < FLOOR).then(|| seed.path.clone());
                best.insert(path, h);
            }
        }
        let mut hits: Vec<_> = best.into_values().filter(|h| h.score >= FLOOR || h.linked_from.is_some()).collect();
        hits.sort_by(order);
        hits.truncate(limit);
        hits
    }

    /// Batched hydration, prefetched neighbors, and scoring vectors from their bytes rank
    /// exactly as a query a row did: the same hits, scores, ties, links, and cut.
    #[test]
    fn the_batched_ranking_equals_the_one_row_at_a_time_ranking() {
        let (_dir, vault) = vault();
        let notes = [
            (
                "30-entities/atlas.md",
                "---\naliases: [atlas]\n---\n# Atlas site\nThe marketing site, deployed to [[srv-mini]].\n\n## Deploy\nThe site deploy script.\n",
            ),
            ("30-entities/srv-mini.md", "# srv-mini\nA Mac mini in the office runs Caddy.\n"),
            ("20-playbooks/release.md", "# Release checklist\nFor [[atlas]]: tag, build, upload, verify the site.\n"),
            ("30-entities/garden.md", "# Garden\nTomatoes are planted in May. See [[Seeds]].\n"),
            ("30-entities/seeds.md", "# Seeds\nBought in March.\n"),
            ("00-inbox/twin-a.md", "# Twin\nThe same words about the site.\n"),
            ("00-inbox/twin-b.md", "# Twin\nThe same words about the site.\n"),
            ("00-inbox/repeat.md", "# One\nRepeated site text.\n\n# Two\nRepeated site text.\n"),
            (
                "10-projects/x/plan.md",
                "# Plan\nLinks [[garden]], [[twin-a]], [[release]], [[srv-mini]], [[nowhere]].\n",
            ),
        ];
        for (path, text) in notes {
            write(&vault, path, text);
        }
        let index = VaultIndex::open(&vault).unwrap();
        let mut seed = 7u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        for (n, pending) in index.unembedded("m", 100).unwrap().into_iter().enumerate() {
            // Some chunks left without a vector, some made by another model, two identical.
            let vector: Vec<f32> = if n % 4 == 3 { vec![0.3; 8] } else { (0..8).map(|_| next()).collect() };
            match n % 5 {
                0 => continue,
                1 => assert!(index.set_vector(&pending, "other", &vector).unwrap()),
                _ => assert!(index.set_vector(&pending, "m", &vector).unwrap()),
            }
        }
        let query: Vec<f32> = (0..8).map(|_| next()).collect();
        let flat = vec![0.3f32; 8];
        let embeddings: [Option<(&str, &[f32])>; 4] =
            [None, Some(("m", &query)), Some(("m", &flat)), Some(("nobody", &query))];
        let mut compared = 0;
        for words in ["site", "atlas marketing site deploy", "twin same words", "garden", "repeated", "", "quantum"] {
            for embedding in embeddings {
                for limit in [1, 3, 50] {
                    let batched = index.search(words, limit, embedding).unwrap();
                    let reference = rank_one_row_at_a_time(&index, words, limit, embedding);
                    assert_eq!(batched, reference, "{words:?} {limit} {:?}", embedding.map(|e| e.0));
                    compared += usize::from(!batched.is_empty());
                }
            }
        }
        assert!(compared > 40, "the cases rank something: {compared}");
        let linked = index.search("garden", 50, None).unwrap();
        assert!(linked.iter().any(|hit| hit.linked_from.is_some()), "the graph step is exercised");
    }

    /// A scored row with no chunk behind it fails the search, as reading it alone did, whether
    /// or not it would have made the cut.
    #[test]
    fn a_scored_row_without_its_chunk_fails_the_search() {
        let (_dir, vault) = vault();
        write(&vault, "00-inbox/site.md", "# Site\nThe site, the site, the site.\n");
        let index = VaultIndex::open(&vault).unwrap();
        assert_eq!(index.search("site", 1, None).unwrap().len(), 1);
        index.db.execute("INSERT INTO words(rowid,terms) VALUES(9999,'site orphan')", []).unwrap();
        for limit in [0, 1, 50] {
            let error = index.search("site", limit, None).unwrap_err();
            assert!(
                matches!(error.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::QueryReturnedNoRows)),
                "{error}"
            );
        }
    }

    /// Thousands of chunks clear the graph's floor under semantic scoring while a search keeps a
    /// few: only the winners are read whole, and the ranking still equals a query a row exactly,
    /// ties, links, and missing neighbors included.
    #[test]
    fn a_small_cut_of_a_wide_semantic_ranking_equals_the_one_row_at_a_time_ranking() {
        let (_dir, vault) = vault();
        for n in 0..120 {
            let mut text =
                format!("# Note {n}\nAbout the site, see [[note-{}]] and [[gone-{n}]].\n", (n * 7 + 3) % 120);
            for section in 0..20 {
                text.push_str(&format!("\n## Part {section}\nSection {section} of note {n} on the site.\n"));
            }
            write(&vault, &format!("00-inbox/note-{n}.md"), &text);
        }
        // Notes nothing scores, reached only through links.
        for n in 0..10 {
            write(&vault, &format!("30-entities/quiet-{n}.md"), &format!("# Quiet {n}\nNothing here.\n"));
            write(&vault, &format!("00-inbox/link-{n}.md"), &format!("# Link {n}\nThe site and [[quiet-{n}]].\n"));
        }
        let index = VaultIndex::open(&vault).unwrap();
        let mut seed = 11u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        let query: Vec<f32> = (0..8).map(|_| next()).collect();
        let pending = index.unembedded("m", 10_000).unwrap();
        assert!(pending.len() > 2000, "{} chunks", pending.len());
        for (n, pending) in pending.iter().enumerate() {
            // Near the query, some exactly on it (equal scores), so nearly every chunk counts.
            let vector: Vec<f32> =
                if n % 9 == 0 { query.clone() } else { query.iter().map(|q| q + next() * 0.6).collect() };
            assert!(index.set_vector(pending, "m", &vector).unwrap());
        }
        let opposite: Vec<f32> = query.iter().map(|q| -q).collect();
        let embeddings: [Option<(&str, &[f32])>; 3] = [Some(("m", &query)), Some(("m", &opposite)), None];
        for words in ["site", "quiet nothing", "", "quantum"] {
            for embedding in embeddings {
                for limit in [0, 1, 2, 5, 13] {
                    let batched = index.search(words, limit, embedding).unwrap();
                    let reference = rank_one_row_at_a_time(&index, words, limit, embedding);
                    assert_eq!(batched, reference, "{words:?} {limit} {:?}", embedding.map(|e| e.0));
                }
            }
        }
        let linked = index.search("site", 500, None).unwrap();
        assert!(linked.iter().any(|hit| hit.linked_from.is_some()), "the graph step is exercised");
        assert_eq!(linked, rank_one_row_at_a_time(&index, "site", 500, None));
        let wide = index.search("", 5, Some(("m", &query))).unwrap();
        assert_eq!(wide.len(), 5);
        assert!(index.search("quantum", 5, None).unwrap().is_empty(), "nothing scored, nothing read");
    }
}
