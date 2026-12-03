//! What a command writes, kept within bounds while it runs (decision D133): the end of it in
//! memory, which is what is shown, and the whole in a temporary file once it is long, up to
//! `MAX_SPILL`. Text is decoded, and cleaned when asked, as it comes, so a command that writes
//! for an hour costs no more memory than one that writes a page.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, truncate_tail};

/// The text kept in memory; at most twice this between cuts. More than what is ever shown.
const KEPT: usize = 4 * DEFAULT_MAX_BYTES;
/// The longest the file of a command's whole output gets.
pub(crate) const MAX_SPILL: usize = 64 << 20;
/// The most of one line held back to be cleaned whole.
const MAX_HELD: usize = 64 << 10;

/// The file a command's whole output goes to.
enum Spill {
    /// All of it is still in `tail`.
    NotNeeded,
    Open {
        file: File,
        path: PathBuf,
        left: usize,
        cut: bool,
    },
    /// It could not be made or written; the end of the output is still shown.
    Failed,
}

pub(crate) struct OutputLog {
    clean: bool,
    max_spill: usize,
    /// The bytes of a character whose rest has not come.
    partial: Vec<u8>,
    /// With `clean`, the line being written: an escape sequence may come in two pieces.
    held: String,
    tail: String,
    /// Bytes of text and newlines, in all; and newlines at the very end.
    bytes: usize,
    newlines: usize,
    last_newlines: usize,
    spill: Spill,
}

/// What a finished command wrote, as it is shown.
pub(crate) struct Kept {
    pub text: String,
    pub truncated: bool,
    pub total_lines: usize,
    pub kept_lines: usize,
    /// The file with the whole output, when `text` is not all of it.
    pub path: Option<PathBuf>,
    /// The file holds only the first `MAX_SPILL` bytes.
    pub path_cut: bool,
}

impl OutputLog {
    pub(crate) fn new(clean: bool) -> Self {
        OutputLog::with_spill_limit(clean, MAX_SPILL)
    }

    fn with_spill_limit(clean: bool, max_spill: usize) -> Self {
        OutputLog {
            clean,
            max_spill,
            partial: Vec::new(),
            held: String::new(),
            tail: String::new(),
            bytes: 0,
            newlines: 0,
            last_newlines: 0,
            spill: Spill::NotNeeded,
        }
    }

    /// Bytes of text taken so far: grows with the output.
    pub(crate) fn len(&self) -> usize {
        self.bytes
    }

    /// The end of the output so far.
    pub(crate) fn tail(&self) -> &str {
        &self.tail
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let mut pending = std::mem::take(&mut self.partial);
        pending.extend_from_slice(bytes);
        // A character cut by the end of this piece waits for the next one.
        let whole = match pending.utf8_chunks().last() {
            Some(last)
                if last.invalid().len() < 4
                    && std::str::from_utf8(last.invalid()).is_err_and(|e| e.error_len().is_none()) =>
            {
                pending.len() - last.invalid().len()
            }
            _ => pending.len(),
        };
        self.partial = pending.split_off(whole);
        let text = String::from_utf8_lossy(&pending);
        self.take(&text);
    }

    fn take(&mut self, text: &str) {
        if !self.clean {
            return self.keep(text);
        }
        self.held.push_str(text);
        let end = match self.held.rfind('\n') {
            Some(newline) => newline + 1,
            None if self.held.len() > MAX_HELD => self.held.len(),
            None => return,
        };
        let rest = self.held.split_off(end);
        let lines = std::mem::replace(&mut self.held, rest);
        self.keep(&super::bash::clean_output(&lines));
    }

    fn keep(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.bytes += text.len();
        self.newlines += text.bytes().filter(|byte| *byte == b'\n').count();
        let body = text.trim_end_matches('\n');
        let last = text.len() - body.len();
        self.last_newlines = if body.is_empty() { self.last_newlines + last } else { last };
        self.tail.push_str(text);
        match &self.spill {
            Spill::NotNeeded if self.tail.len() > KEPT => {
                self.open_spill();
            }
            Spill::NotNeeded => {}
            _ => self.spill_more(text),
        }
        if self.tail.len() > 2 * KEPT {
            let mut cut = self.tail.len() - KEPT;
            while !self.tail.is_char_boundary(cut) {
                cut += 1;
            }
            self.tail.drain(..cut);
        }
    }

    /// Start the file with everything so far, which `tail` still holds whole.
    fn open_spill(&mut self) {
        let made = tempfile::Builder::new().prefix("nypi-bash-").suffix(".log").tempfile().map(|file| file.keep());
        self.spill = match made {
            Ok(Ok((file, path))) => Spill::Open { file, path, left: self.max_spill, cut: false },
            _ => Spill::Failed,
        };
        let so_far = std::mem::take(&mut self.tail);
        self.spill_more(&so_far);
        self.tail = so_far;
    }

    fn spill_more(&mut self, text: &str) {
        let Spill::Open { file, path, left, cut } = &mut self.spill else { return };
        if *cut {
            return;
        }
        let end = text.floor_char_boundary(*left);
        let mut written = file.write_all(&text.as_bytes()[..end]);
        *left -= end;
        *cut = end < text.len();
        if written.is_ok() && *cut {
            let note =
                format!("\n[The output went past {}; the rest was not kept here.]\n", format_size(self.max_spill));
            written = file.write_all(note.as_bytes());
        }
        if written.is_err() {
            let _ = std::fs::remove_file(path);
            self.spill = Spill::Failed;
        }
    }

    /// The end of the output, and the file with all of it when that is more.
    pub(crate) fn finish(mut self) -> Kept {
        let partial = std::mem::take(&mut self.partial);
        if !partial.is_empty() {
            self.take(&String::from_utf8_lossy(&partial));
        }
        if !self.held.is_empty() {
            let held = std::mem::take(&mut self.held);
            self.keep(&super::bash::clean_output(&held));
        }
        let shown = self.tail.trim_end_matches('\n');
        let truncation = truncate_tail(shown, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        // Also when one long line shows only its end.
        let truncated = truncation.text.len() < self.bytes - self.last_newlines;
        if truncated && matches!(self.spill, Spill::NotNeeded) {
            self.open_spill();
        }
        let (path, path_cut) = match self.spill {
            Spill::Open { path, cut, .. } if truncated => (Some(path), cut),
            Spill::Open { path, .. } => {
                let _ = std::fs::remove_file(path);
                (None, false)
            }
            _ => (None, false),
        };
        Kept {
            text: truncation.text,
            truncated,
            total_lines: self.newlines - self.last_newlines + 1,
            kept_lines: truncation.kept_lines,
            path,
            path_cut,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_output_keeps_its_end_in_memory_and_all_of_it_in_a_file() {
        let mut log = OutputLog::new(false);
        let mut whole = String::new();
        for n in 0..200_000 {
            let line = format!("line {n}\n");
            log.push(line.as_bytes());
            whole.push_str(&line);
            assert!(log.tail().len() <= 2 * KEPT);
        }
        assert!(log.tail().ends_with("line 199999\n"));
        let kept = log.finish();
        assert!(kept.truncated && kept.text.ends_with("line 199999") && !kept.path_cut);
        assert_eq!((kept.total_lines, kept.kept_lines), (200_000, DEFAULT_MAX_LINES));
        let path = kept.path.unwrap();
        assert!(std::fs::read_to_string(&path).unwrap() == whole, "the whole output is in the file");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_file_stops_at_its_limit_and_says_so() {
        let mut log = OutputLog::with_spill_limit(false, 1 << 20);
        for _ in 0..40 {
            log.push(&[b'x'; 64 << 10]);
        }
        let kept = log.finish();
        assert!(kept.truncated && kept.path_cut);
        assert_eq!((kept.text.len(), kept.total_lines, kept.kept_lines), (DEFAULT_MAX_BYTES, 1, 1));
        let path = kept.path.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() < (1 << 20) + 200 && text.contains("went past 1.0MB"), "{}", text.len());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn characters_and_escape_sequences_split_between_pieces_stay_whole() {
        let text = "caf\u{e9} \u{1F600} done\n";
        let mut log = OutputLog::new(false);
        for byte in text.as_bytes() {
            log.push(std::slice::from_ref(byte));
        }
        log.push(b"bad \xff byte\n\xe4\xbd");
        assert_eq!(log.finish().text, "caf\u{e9} \u{1F600} done\nbad \u{FFFD} byte\n\u{FFFD}");

        let mut log = OutputLog::new(true);
        for piece in [&b"\x1B[1;3"[..], b"1merr", b"or\x1B[0m\r\nno", b" newline\x1B[", b"0m"] {
            log.push(piece);
        }
        let kept = log.finish();
        assert_eq!((kept.text.as_str(), kept.truncated, kept.total_lines), ("error\nno newline", false, 2));
    }

    #[test]
    fn a_short_output_makes_no_file() {
        let mut log = OutputLog::new(false);
        log.push(b"one\ntwo\n\n");
        let kept = log.finish();
        assert_eq!((kept.text.as_str(), kept.total_lines, kept.kept_lines), ("one\ntwo", 2, 2));
        assert!(!kept.truncated && kept.path.is_none());
        assert_eq!(OutputLog::new(false).finish().text, "");
    }
}
