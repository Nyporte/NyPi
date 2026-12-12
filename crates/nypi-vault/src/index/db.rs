//! Per-file derived rows, lexical postings and digest-guarded vectors for a Markdown vault.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

use anyhow::{Result, ensure};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};

use super::{
    Chunk, FLOOR, GRAPH_BOOST, GRAPH_FLOOR, GRAPH_SHARE, INDEX_FILE, SEEDS, VaultHit, embedding_text, link_name,
    parse_note, sha, snippet,
};
use crate::ranking::{Blend, Corpus, cosine, tokens};
use crate::vault::Vault;

/// Owned by a reader or store. Other connections see committed changes through WAL.
pub struct VaultIndex(Connection, u64);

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
            db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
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
            }
            tx.commit()?;
            let mut index = Self(db, file.metadata()?.ino());
            index.reconcile(vault)?;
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

    /// Reconcile external file edits in one snapshot. Unchanged files require only a stat.
    pub fn refresh(&mut self, vault: &Vault) -> Result<usize> {
        self.current(vault, |index| index.reconcile(vault))
    }

    /// A long-running reader may still hold a replaced or damaged database. Reopen through
    /// the same integrity checks as startup, then retry only a proven cache failure.
    fn current<T>(&mut self, vault: &Vault, operation: impl Fn(&mut Self) -> Result<T>) -> Result<T> {
        match std::fs::symlink_metadata(vault.root().join(INDEX_FILE)) {
            Ok(meta) if meta.ino() == self.1 => match operation(self) {
                Err(err) if corrupt(&err) => {}
                other => return other,
            },
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        // Close the old WAL before opening the new database under the same name.
        *self = Self(Connection::open_in_memory()?, 0);
        *self = Self::open(vault)?;
        operation(self)
    }

    fn reconcile(&mut self, vault: &Vault) -> Result<usize> {
        let tx = self.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut previous = tx
            .prepare("SELECT path FROM notes")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let mut changed = 0;
        for file in vault.try_note_files("")? {
            let path = file.path;
            previous.remove(&path);
            changed += usize::from(Self::update(&tx, vault, &path, false)?);
        }
        for gone in previous {
            changed += tx.execute("DELETE FROM notes WHERE path=?", [gone])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// A tool knows exactly which note it wrote and need not enumerate the vault.
    pub fn note_written(&mut self, vault: &Vault, path: &str) -> Result<()> {
        self.current(vault, |index| {
            let tx = index.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
            Self::update(&tx, vault, path, true)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// A canonical rename changes both keys together, including their FTS postings and links.
    pub fn note_moved(&mut self, vault: &Vault, from: &str, to: &str) -> Result<()> {
        self.current(vault, |index| {
            let tx = index.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM notes WHERE path=?", [from])?;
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
        let meta = std::fs::metadata(&file)?;
        let time = meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec());
        let changed = meta.ctime().saturating_mul(1_000_000_000).saturating_add(meta.ctime_nsec());
        let size = meta.len();
        let old = db
            .query_row("SELECT mtime,ctime,size,hash FROM notes WHERE path=?", [path], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, u64>(2)?, r.get::<_, String>(3)?))
            })
            .optional()?;
        if !force && old.as_ref().is_some_and(|o| (o.0, o.1, o.2) == (time, changed, size)) {
            return Ok(false);
        }
        // Editors replace notes by rename. Read from a regular descriptor and never block on
        // a FIFO or follow a symlink swapped in after enumeration.
        let mut opened = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&file)?;
        ensure!(opened.metadata()?.is_file(), "indexed note is not a regular file");
        let mut bytes = Vec::new();
        opened.read_to_end(&mut bytes)?;
        let source = String::from_utf8_lossy(&bytes);
        let hash = sha(&bytes);
        if old.is_some_and(|o| o.3 == hash) {
            db.execute("UPDATE notes SET mtime=?,ctime=?,size=? WHERE path=?", params![time, changed, size, path])?;
            return Ok(false);
        }
        let note = parse_note(path, &source);
        db.execute(
            "INSERT INTO notes(path,mtime,ctime,size,hash,title) VALUES(?,?,?,?,?,?)
             ON CONFLICT(path) DO UPDATE SET mtime=excluded.mtime,ctime=excluded.ctime,
             size=excluded.size,hash=excluded.hash,title=excluded.title",
            params![path, time, changed, size, hash, note.title],
        )?;
        db.execute("DELETE FROM names WHERE path=?", [path])?;
        db.execute("DELETE FROM links WHERE path=?", [path])?;
        let full = link_name(path);
        let stem = full.rsplit('/').next().unwrap_or(&full);
        for (priority, name) in std::iter::once((0, full.as_str()))
            .chain([stem, &note.title].into_iter().chain(note.aliases.iter().map(String::as_str)).map(|name| (1, name)))
        {
            db.execute("INSERT OR IGNORE INTO names VALUES(?,?,?)", params![link_name(name), path, priority])?;
        }
        for target in &note.links {
            db.execute("INSERT INTO links VALUES(?,?)", params![path, target])?;
        }
        let mut old_chunks = db
            .prepare("SELECT id FROM chunks WHERE path=?")?
            .query_map([path], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        for chunk in &note.chunks {
            old_chunks.remove(&chunk.id);
            let input = embedding_text(&note, chunk);
            let digest = sha(&input);
            // Keep the row and its vector when a sibling section alone has changed.
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM chunks WHERE id=? AND digest=?)",
                params![chunk.id, digest],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            db.execute("DELETE FROM chunks WHERE id=?", [&chunk.id])?;
            db.execute(
                "INSERT INTO chunks(id,path,heading,body,input,digest) VALUES(?,?,?,?,?,?)",
                params![chunk.id, path, chunk.heading, chunk.text, input, digest],
            )?;
            db.execute(
                "INSERT INTO words(rowid,terms) VALUES(?,?)",
                params![db.last_insert_rowid(), tokens(&format!("{path} {input}")).join(" ")],
            )?;
        }
        for id in old_chunks {
            db.execute("DELETE FROM chunks WHERE id=?", [id])?;
        }
        Ok(true)
    }

    pub fn unembedded(&self, model: &str, limit: usize) -> Result<Vec<Pending>> {
        Ok(self
            .0
            .prepare("SELECT id,digest,input FROM chunks WHERE model IS NOT ? ORDER BY id LIMIT ?")?
            .query_map(params![model, limit.min(i64::MAX as usize)], |r| {
                Ok(Pending { id: r.get(0)?, digest: r.get(1)?, text: r.get(2)? })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_vector(&self, pending: &Pending, model: &str, vector: &[f32]) -> Result<bool> {
        let bytes: Vec<_> = vector.iter().flat_map(|n| n.to_le_bytes()).collect();
        Ok(self.0.execute(
            "UPDATE chunks SET model=?,vector=? WHERE id=? AND digest=?",
            params![model, bytes, pending.id, pending.digest],
        )? > 0)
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
        Ok(self.0.prepare(sql)?.query_map([path], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn section(&self, path: &str, heading: &str) -> Result<Option<String>> {
        let mut stmt = self.0.prepare("SELECT id,heading,body FROM chunks WHERE path=? ORDER BY rowid")?;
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

    pub fn body(&self, id: &str) -> Result<String> {
        Ok(self.0.query_row("SELECT body FROM chunks WHERE id=?", [id], |r| r.get(0))?)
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
        let tx = self.0.unchecked_transaction()?;
        let hits = self.rank(query, limit, embedding)?;
        tx.commit()?;
        Ok(hits)
    }

    fn rank(&self, query: &str, limit: usize, embedding: Option<(&str, &[f32])>) -> Result<Vec<VaultHit>> {
        let terms =
            Corpus::terms(query).into_iter().take(128).map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(" OR ");
        let blend = Blend::default();
        let mut scores = BTreeMap::new();
        if !terms.is_empty() {
            let mut stmt = self.0.prepare("SELECT rowid,rank FROM words WHERE words MATCH ?")?;
            for row in stmt.query_map([terms], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))? {
                let (id, rank) = row?;
                // FTS5 floors IDF for common terms. A match in a one-note vault still counts.
                scores.insert(id, blend.lexical(1.0 - rank));
            }
        }
        if let Some((model, query)) = embedding {
            let mut stmt = self.0.prepare("SELECT rowid,vector FROM chunks WHERE model=?")?;
            for row in stmt.query_map([model], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))? {
                let (id, bytes) = row?;
                ensure!(bytes.len() % 4 == 0, "invalid cached vector");
                let vec: Vec<_> =
                    bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().expect("four bytes"))).collect();
                let score = scores.entry(id).or_default();
                *score = blend.relevance(*score, Some(blend.semantic(cosine(query, &vec))));
            }
        }
        let mut best = BTreeMap::<String, VaultHit>::new();
        let mut stmt = self.0.prepare(
            "SELECT c.id,n.path,n.title,c.heading,c.body FROM chunks c JOIN notes n USING(path) WHERE c.rowid=?",
        )?;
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
            let mut h = stmt.query_row([id], hit)?;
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
            for path in self.neighbors(&seed.path)? {
                let original = own.get(&path).map_or(0.0, |h| h.score);
                let score = (original * (1.0 + GRAPH_BOOST * seed.score)).max(GRAPH_SHARE * seed.score).min(1.0);
                if best.get(&path).is_some_and(|h| h.score >= score) {
                    continue;
                }
                let mut h = if let Some(previous) = own.get(&path) {
                    previous.clone()
                } else {
                    let first = self
                        .0
                        .query_row(
                            "SELECT c.id,n.path,n.title,c.heading,c.body FROM chunks c JOIN notes n USING(path)
                         WHERE path=? ORDER BY c.rowid LIMIT 1",
                            [&path],
                            hit,
                        )
                        .optional()?;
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
        Ok(hits)
    }
}
