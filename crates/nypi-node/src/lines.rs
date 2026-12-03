//! Lines read from a stream that nobody here controls, each held to a limit (decision D134): the
//! one reader for a link's messages, a harness's, an MCP server's, and an ACP agent's output, a
//! local client's records, and an HTTP head. A line longer than its limit is an error found
//! before more than the limit is held, never a buffer that grows until the process is killed.
//!
//! `Lines::next_line` may be dropped half way (in a `select!`, under a timeout) and called again:
//! what it had read of a line stays with it. `read_line` keeps nothing between calls, so it is
//! for a reader that waits for one line and gives up, or ends the stream, when that fails.

use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader};

/// The longest of a program's stderr lines kept whole; the rest of a longer one is dropped.
pub const STDERR_LINE: usize = 4 << 10;
/// Lines of a program's stderr kept for the message that says why it ended.
pub const STDERR_LINES: usize = 20;

/// The lines of `reader`, each at most `limit` bytes with its newline.
pub struct Lines<R> {
    reader: R,
    limit: usize,
    partial: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    pub fn new(reader: R, limit: usize) -> Lines<R> {
        Lines { reader, limit, partial: Vec::new() }
    }

    /// The next line without its line ending; None at the end. Safe to drop and call again. Once
    /// a line was too long the stream has no next line: every later call fails too.
    pub async fn next_line(&mut self) -> Result<Option<String>> {
        if !fill(&mut self.reader, self.limit, &mut self.partial).await? {
            return Ok(None);
        }
        text(std::mem::take(&mut self.partial)).map(Some)
    }

    /// The reader, for what is not lines after these. Only between lines: what was read of a line
    /// that has not ended is dropped.
    pub fn into_inner(self) -> R {
        self.reader
    }
}

/// One line of `reader`, as `Lines::next_line` gives it.
pub async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> Result<Option<String>> {
    let mut line = Vec::new();
    if !fill(reader, limit, &mut line).await? { Ok(None) } else { text(line).map(Some) }
}

/// Read into `line` up to and including a newline, or the end. False when there was nothing left.
/// The only await is the one for more bytes, and what is taken from the reader is in `line` at
/// once, so a caller dropped here has lost nothing.
async fn fill<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize, line: &mut Vec<u8>) -> Result<bool> {
    loop {
        if line.len() > limit {
            return Err(Error::new(ErrorKind::InvalidData, format!("a line longer than {limit} bytes")));
        }
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        // One byte over the limit is enough to know.
        let room = &available[..available.len().min(limit + 1 - line.len())];
        let newline = room.iter().position(|byte| *byte == b'\n');
        let taken = newline.map_or(room.len(), |at| at + 1);
        line.extend_from_slice(&room[..taken]);
        reader.consume(taken);
        if newline.is_some() && line.len() <= limit {
            return Ok(true);
        }
    }
}

fn text(mut line: Vec<u8>) -> Result<String> {
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    String::from_utf8(line).map_err(|error| Error::new(ErrorKind::InvalidData, error))
}

/// The last lines a program wrote to its stderr, kept while it runs.
#[derive(Clone, Default)]
pub struct Tail(Arc<Mutex<VecDeque<String>>>);

impl Tail {
    /// Read `stderr` to its end, whatever it holds: a program whose stderr nobody reads stops at
    /// its next write. Only the first `STDERR_LINE` bytes of a line and the last `STDERR_LINES`
    /// lines are ever held.
    pub async fn keep(self, stderr: impl AsyncRead + Unpin) {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while let Ok(available) = reader.fill_buf().await {
            if available.is_empty() {
                break;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let end = newline.unwrap_or(available.len());
            line.extend_from_slice(&available[..end.min(STDERR_LINE.saturating_sub(line.len()))]);
            reader.consume(newline.map_or(end, |at| at + 1));
            if newline.is_some() {
                self.push(&std::mem::take(&mut line));
            }
        }
        if !line.is_empty() {
            self.push(&line);
        }
    }

    fn push(&self, line: &[u8]) {
        let mut lines = self.0.lock().unwrap();
        lines.push_back(String::from_utf8_lossy(line).trim_end_matches('\r').to_string());
        while lines.len() > STDERR_LINES {
            lines.pop_front();
        }
    }

    /// What is kept, one line under the other.
    pub fn text(&self) -> String {
        self.0.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncWriteExt;

    use super::*;

    #[tokio::test]
    async fn a_line_is_held_to_its_limit_and_the_end_is_told_from_an_empty_line() {
        let mut lines = Lines::new(&b"one\r\n\n12345\nlast"[..], 6);
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("one"));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(""));
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("12345"), "the limit counts the newline");
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("last"));
        assert_eq!(lines.next_line().await.unwrap(), None);

        let mut lines = Lines::new(&b"123456\nnext\n"[..], 6);
        assert_eq!(lines.next_line().await.unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(lines.next_line().await.is_err(), "the rest of a runaway line is no line of its own");
        assert!(read_line(&mut &b"\xff\n"[..], 6).await.is_err());
    }

    /// A newline-less stream fails with no more than the limit held.
    #[tokio::test]
    async fn a_stream_without_a_newline_fails_at_the_limit() {
        let mut lines = Lines::new(BufReader::new(tokio::io::repeat(b'x')), 1 << 20);
        assert!(lines.next_line().await.is_err());
        assert!(lines.partial.len() <= (1 << 20) + 1);
    }

    #[tokio::test]
    async fn a_wait_given_up_half_way_loses_nothing() {
        let (mut ours, theirs) = tokio::io::duplex(64);
        let mut lines = Lines::new(BufReader::new(theirs), 64);
        ours.write_all(b"half ").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await.is_err());
        ours.write_all(b"and half\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("half and half"));
    }

    #[tokio::test]
    async fn a_tail_keeps_the_start_of_long_lines_and_the_last_ones() {
        let tail = Tail::default();
        let mut said = format!("{}\n", "e".repeat(3 * STDERR_LINE));
        said.push_str("why it ended");
        tail.clone().keep(said.as_bytes()).await;
        let text = tail.text();
        let (long, last) = text.split_once('\n').unwrap();
        assert_eq!((long.len(), last), (STDERR_LINE, "why it ended"));

        let tail = Tail::default();
        tail.clone().keep("line\n".repeat(100).as_bytes()).await;
        assert_eq!(tail.text().lines().count(), STDERR_LINES);
    }
}
