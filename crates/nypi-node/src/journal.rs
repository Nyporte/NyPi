//! The node's journal of calls (docs/devices.md section 7, decision D74): the ids it has taken,
//! so a call is carried out at most once even across a restart of the node, and the result of
//! every call that ended, kept until the hub says it has it (`ack`). A link that drops in the
//! middle of a call therefore loses nothing: the call goes on, and its result is handed over
//! when the hub is back. Without a file the journal lives only as long as the process.
//!
//! On disk it is one JSON line per entry (`taken`, `ended`, `acked`), appended as things happen
//! and rewritten without what is settled once it has grown.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use nypi_node_proto::FromNode;
use serde::{Deserialize, Serialize};

/// Call ids remembered as taken, newest kept: a hub never repeats an id older than these.
const REMEMBERED: usize = 10_000;
/// Entries on disk past which the file is rewritten with only what still matters.
const REWRITE_AFTER: usize = 4 * REMEMBERED;

#[derive(Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
enum Entry {
    Taken { id: String },
    Ended { event: FromNode },
    Acked { id: String },
}

#[derive(Default)]
pub(crate) struct Journal {
    file: Option<PathBuf>,
    taken: HashSet<String>,
    order: VecDeque<String>,
    /// The last word on each call that ended and the hub has not acknowledged, by id.
    ended: BTreeMap<String, FromNode>,
    written: usize,
}

impl Journal {
    /// The journal kept in `file`, with what an earlier run of the node left there.
    pub(crate) fn open(file: PathBuf) -> io::Result<Journal> {
        let mut journal = Journal::default();
        // A result an earlier version journaled whole, longer than a link carries, would drop
        // every link it is handed over on: replaced here (decision D133).
        let mut shortened = false;
        // Read as bytes, a line at a time: a character torn by a crash costs its line, never the
        // ids of every call taken before it.
        let mut torn = false;
        match std::fs::File::open(&file) {
            Ok(handle) => {
                let mut reader = BufReader::new(handle);
                let mut line = Vec::new();
                while reader.read_until(b'\n', &mut line)? > 0 {
                    torn = line.last() != Some(&b'\n');
                    if !torn && let Ok(mut entry) = serde_json::from_str::<Entry>(&String::from_utf8_lossy(&line)) {
                        if let Entry::Ended { event } = &mut entry
                            && !crate::frame::fits(event)
                        {
                            *event = crate::frame::fitted(event.clone());
                            shortened = true;
                        }
                        journal.apply(entry);
                        journal.written += 1;
                    }
                    line.clear();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // A journal an earlier version made readable by others is made the user's alone.
        if let Ok(meta) = std::fs::metadata(&file) {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
            }
        }
        journal.file = Some(file);
        // Written again whole when its last line was cut off, too: the next entry appended to it
        // would join the torn one and be lost with it.
        if torn || shortened {
            journal.rewrite()?;
        }
        Ok(journal)
    }

    fn apply(&mut self, entry: Entry) {
        match entry {
            Entry::Taken { id } => {
                if self.taken.insert(id.clone()) {
                    self.order.push_back(id);
                    if self.order.len() > REMEMBERED
                        && let Some(old) = self.order.pop_front()
                    {
                        self.taken.remove(&old);
                    }
                }
            }
            Entry::Ended { event } => {
                if let Some(id) = event.id() {
                    self.ended.insert(id.to_string(), event);
                }
            }
            Entry::Acked { id } => {
                self.ended.remove(&id);
            }
        }
    }

    fn record(&mut self, entry: Entry) -> io::Result<()> {
        if self.written >= REWRITE_AFTER {
            self.rewrite()?;
        }
        if let Some(file) = &self.file {
            let mut line = serde_json::to_vec(&entry)?;
            line.push(b'\n');
            let mut handle = std::fs::OpenOptions::new().create(true).read(true).append(true).mode(0o600).open(file)?;
            // A failed append may have stopped part way through its line in this process.
            let length = handle.metadata()?.len();
            if length > 0 {
                handle.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                handle.read_exact(&mut last)?;
                if last != [b'\n'] {
                    line.insert(0, b'\n');
                }
            }
            let appended = (|| {
                handle.write_all(&line)?;
                handle.sync_data()?;
                if length == 0
                    && let Some(dir) = file.parent().filter(|dir| !dir.as_os_str().is_empty())
                {
                    std::fs::File::open(dir)?.sync_all()?;
                }
                Ok::<_, io::Error>(())
            })();
            if let Err(error) = appended {
                // A retry must see only the entries this journal has accepted.
                handle.set_len(length)?;
                handle.sync_data()?;
                return Err(error);
            }
            self.written += 1;
        }
        self.apply(entry);
        Ok(())
    }

    /// The file again, with only the ids remembered and the results not acknowledged.
    fn rewrite(&mut self) -> io::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut lines = Vec::new();
        for id in &self.order {
            lines.push(serde_json::to_string(&Entry::Taken { id: id.clone() })?);
        }
        for event in self.ended.values() {
            lines.push(serde_json::to_string(&Entry::Ended { event: event.clone() })?);
        }
        crate::identity::write_private(file, (lines.join("\n") + "\n").as_bytes())?;
        self.written = lines.len();
        Ok(())
    }

    /// Take `id`, or say it was taken before.
    pub(crate) fn take(&mut self, id: &str) -> io::Result<bool> {
        if self.taken.contains(id) || self.ended.contains_key(id) {
            return Ok(false);
        }
        self.record(Entry::Taken { id: id.to_string() })?;
        Ok(true)
    }

    /// The last word on a call, kept until the hub acknowledges it.
    pub(crate) fn ended(&mut self, event: &FromNode) -> io::Result<()> {
        if event.ends_call() {
            self.record(Entry::Ended { event: event.clone() })?;
        }
        Ok(())
    }

    /// What became of a call that ended and is not acknowledged yet.
    pub(crate) fn result(&self, id: &str) -> Option<FromNode> {
        self.ended.get(id).cloned()
    }

    pub(crate) fn ack(&mut self, id: &str) -> io::Result<()> {
        if self.ended.contains_key(id) {
            self.record(Entry::Acked { id: id.to_string() })?;
        }
        Ok(())
    }

    /// Every result the hub has not acknowledged, oldest call first.
    pub(crate) fn unacknowledged(&self) -> Vec<FromNode> {
        self.ended.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use nypi_node_proto::CallResult;

    use super::*;

    #[test]
    fn what_was_taken_and_not_acknowledged_outlives_the_process() {
        let dir = tempfile_dir();
        let file = dir.join("journal.jsonl");
        let mut journal = Journal::open(file.clone()).unwrap();
        assert!(journal.take("c-1").unwrap() && journal.take("c-2").unwrap());
        assert!(!journal.take("c-1").unwrap(), "an id is taken once");
        journal.ended(&FromNode::Started { id: "c-1".into() }).unwrap();
        journal.ended(&FromNode::Finished { id: "c-1".into(), result: CallResult::text("built") }).unwrap();
        journal.ended(&FromNode::Refused { id: "c-2".into(), reason: "no".into() }).unwrap();
        journal.ack("c-2").unwrap();

        let again = Journal::open(file).unwrap();
        assert!(!again.taken.is_empty() && again.taken.contains("c-1"), "taken ids are remembered");
        assert_eq!(
            again.unacknowledged(),
            [FromNode::Finished { id: "c-1".into(), result: CallResult::text("built") }]
        );
        assert!(again.result("c-2").is_none(), "an acknowledged result is let go");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("journal.jsonl")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the journal is the user's alone");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A crash in the middle of a character costs the line it tore, not what came before it, and
    /// the next entry does not join the torn line.
    #[test]
    fn a_torn_last_line_keeps_the_ids_taken_before_it_and_the_next_one() {
        let dir = tempfile_dir();
        let file = dir.join("journal.jsonl");
        let mut journal = Journal::open(file.clone()).unwrap();
        assert!(journal.take("c-1").unwrap());
        let mut bytes = std::fs::read(&file).unwrap();
        bytes.extend_from_slice(
            b"{\"entry\":\"ended\",\"event\":{\"type\":\"refused\",\"id\":\"c-1\",\"reason\":\"\xe4\xbd",
        );
        std::fs::write(&file, bytes).unwrap();

        let mut journal = Journal::open(file.clone()).unwrap();
        assert!(!journal.take("c-1").unwrap(), "taken before the crash, and never again");
        assert!(journal.take("c-2").unwrap());
        let mut journal = Journal::open(file).unwrap();
        assert!(
            !journal.take("c-1").unwrap() && !journal.take("c-2").unwrap(),
            "the entry after the torn line is kept"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A journal an earlier version left with a result no link carries hands over an error that
    /// fits instead, and no longer holds the result.
    #[test]
    fn an_oversized_result_of_an_earlier_version_is_shortened() {
        let dir = tempfile_dir();
        let file = dir.join("journal.jsonl");
        let huge = CallResult::text("x".repeat(crate::link::MAX_LINE + 1));
        let entries = [
            Entry::Taken { id: "c-1".into() },
            Entry::Ended { event: FromNode::Finished { id: "c-1".into(), result: huge } },
        ];
        let text: String = entries.iter().map(|entry| serde_json::to_string(entry).unwrap() + "\n").collect();
        std::fs::write(&file, text).unwrap();
        let mut journal = Journal::open(file.clone()).unwrap();
        let kept = journal.unacknowledged();
        assert!(matches!(&kept[..], [FromNode::Finished { result, .. }] if result.is_error));
        assert!(crate::frame::fits(&kept[0]));
        assert!(std::fs::metadata(&file).unwrap().len() < 10_000, "the file lets go of it too");
        assert!(!journal.take("c-1").unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nypi-journal-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
