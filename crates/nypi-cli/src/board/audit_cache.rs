//! The audit log as the board's trace and telemetry scans read it, kept in memory and brought
//! up to date by reading only what was appended (decision D115). The log grows by tens of
//! megabytes a day, and the Live view asks for its traces whenever the planes move: parsing it
//! whole for each request took seconds and held every other request up behind it.
//!
//! Each record is kept only as far as a scan reads it (`slim`): a model call's role, stop
//! reason, model, usage, and tool calls (not its text or reasoning), a tool result cut to what a
//! span shows, a pulse's id, cause, and tool timing, and the approval reviewer's, the fabric's,
//! and the harness's notes. Everything else of the log is read from disk where it is needed, through
//! `load_window`: whole records from a time on, parsing only the lines a reader keeps (a task's
//! story, a trace's detail, the raw events), decided from the raw line, not by parsing every one.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// A tool result's text kept: what a span shows, and a little more.
const RESULT_CHARS: usize = 4000;

/// One audit file as read so far.
struct Cached {
    /// Bytes read, up to the last whole line.
    offset: u64,
    /// The trimmed records, in the chunks they were read in: new lines add a chunk rather than
    /// copy what a scan still holds.
    chunks: Vec<Arc<Vec<Value>>>,
    /// When a reader last asked for it: a file unused for `IDLE` is let go.
    used: Instant,
}

/// Where a file's lines start, by time: at every `MARK_EVERY`th line of the file, its offset and
/// the newest time of any line before it, taken from the raw text (nothing is parsed), up to
/// `scanned` bytes. A window begins at the last mark whose lines before are all older than it
/// (`load_window`), rather than at the top of the day.
///
/// Lines are counted across appends, so a file scanned a line at a time (as a board polling a
/// busy log does) is marked as sparsely as one read whole. A mark carries the newest time before
/// it, not its own line's: several processes append at once, so times step back now and then, and
/// the newest so far never does, which keeps the marks sorted and the window from skipping a line.
struct Marks {
    scanned: u64,
    /// Whole lines scanned.
    lines: usize,
    /// The newest time among them.
    newest: String,
    marks: Vec<(String, u64)>,
    used: Instant,
}

impl Marks {
    fn new() -> Self {
        Marks { scanned: 0, lines: 0, newest: String::new(), marks: Vec::new(), used: Instant::now() }
    }

    /// Take in the whole lines of `bytes`, which start at `scanned`; what follows the last newline
    /// waits for the next look.
    fn scan(&mut self, bytes: &[u8]) {
        let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        let mut at = self.scanned;
        for line in bytes[..whole].split_inclusive(|byte| *byte == b'\n') {
            if self.lines > 0 && self.lines.is_multiple_of(MARK_EVERY) {
                self.marks.push((self.newest.clone(), at));
            }
            if let Some(ts) = std::str::from_utf8(line).ok().and_then(raw_ts)
                && ts > self.newest.as_str()
            {
                self.newest = ts.to_string();
            }
            self.lines += 1;
            at += line.len() as u64;
        }
        self.scanned += whole as u64;
    }

    /// Where a window from `from` may begin: every line before it is older than `from`.
    fn start(&self, from: &str) -> u64 {
        let before = self.marks.partition_point(|(newest, _)| newest.as_str() < from);
        before.checked_sub(1).map_or(0, |mark| self.marks[mark].1)
    }
}

static MARKS: LazyLock<Mutex<HashMap<PathBuf, Marks>>> = LazyLock::new(Mutex::default);

/// Where a window of `file` from `from` may begin, its marks brought up to date by scanning only
/// what was appended.
fn window_start(file: &Path, from: &str) -> u64 {
    let len = std::fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
    let mut all = MARKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    all.retain(|path, kept| path.exists() && kept.used.elapsed() < IDLE);
    let kept = all.entry(file.to_path_buf()).or_insert_with(Marks::new);
    if len < kept.scanned {
        *kept = Marks::new();
    }
    if len > kept.scanned
        && let Ok(mut handle) = std::fs::File::open(file)
        && handle.seek(SeekFrom::Start(kept.scanned)).is_ok()
    {
        let mut bytes = Vec::new();
        if handle.read_to_end(&mut bytes).is_ok() {
            kept.scan(&bytes);
        }
    }
    kept.used = Instant::now();
    kept.start(from)
}

const MARK_EVERY: usize = 256;
const IDLE: Duration = Duration::from_secs(2 * 3600);

static FILES: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(Mutex::default);

/// Bring `file`'s entry up to date: read only what was appended since; read it whole again
/// when it shrank (replaced).
fn update<'a>(cache: &'a mut HashMap<PathBuf, Cached>, file: &Path) -> &'a mut Cached {
    let len = std::fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
    let entry = cache.entry(file.to_path_buf()).or_insert_with(|| Cached {
        offset: 0,
        chunks: Vec::new(),
        used: Instant::now(),
    });
    if len < entry.offset {
        *entry = Cached { offset: 0, chunks: Vec::new(), used: Instant::now() };
    }
    if len > entry.offset
        && let Some((read, fresh)) = read_from(file, entry.offset)
    {
        entry.offset += read;
        if !fresh.is_empty() {
            entry.chunks.push(Arc::new(fresh));
        }
    }
    entry.used = Instant::now();
    entry
}

/// Let go of files gone from disk, and of those no reader asked for in `IDLE`.
fn evict(cache: &mut HashMap<PathBuf, Cached>) {
    cache.retain(|path, entry| path.exists() && entry.used.elapsed() < IDLE);
}

/// The trimmed records of the last `days` audit files, oldest file first, in the chunks they
/// were read in. A file read before is read again only from where it was left.
pub(super) fn load(dir: &Path, days: usize) -> Vec<Arc<Vec<Value>>> {
    let mut files = nypi_core::audit_log::audit_files(dir, days);
    files.reverse();
    // Held while reading: a request that comes meanwhile waits for this read rather than
    // parsing the same lines again.
    let mut cache = FILES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    evict(&mut cache);
    files.into_iter().flat_map(|file| update(&mut cache, &file).chunks.clone()).collect()
}

/// The whole lines of `file` from `offset` on, trimmed, and how many bytes they took.
fn read_from(file: &Path, offset: u64) -> Option<(u64, Vec<Value>)> {
    let mut handle = std::fs::File::open(file).ok()?;
    handle.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).ok()?;
    // A line still being written is left for the next look.
    let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    let records = bytes[..whole]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(slim)
        .collect();
    Some((whole as u64, records))
}

/// A record as far as a scan reads it, or None when no scan reads it.
fn slim(record: Value) -> Option<Value> {
    let source = record["source"].as_str().unwrap_or_default().to_string();
    let payload = &record["payload"];
    let kept = match source.as_str() {
        "pulse" => {
            let inner = &payload["payload"];
            json!({ "id": payload["id"], "causation": payload["causation"],
                    "payload": { "kind": inner["kind"], "callId": inner["callId"], "durationMs": inner["durationMs"] } })
        }
        "agent" if payload["type"] == "message_end" => {
            json!({ "type": "message_end", "message": message(&payload["message"])? })
        }
        "approval" => json!({
            "stage": payload["stage"], "autoApproved": payload["autoApproved"],
            "request": payload.get("request").map(|r| json!({ "callId": r["callId"], "tool": r["tool"], "summary": r["summary"] })),
            "decision": payload.get("decision").map(|d| json!({ "callId": d["callId"], "approved": d["approved"], "note": d["note"] })),
        }),
        "fabric" if payload["result"].is_object() => json!({ "result": { "isError": payload["result"]["isError"] } }),
        "harness" | "chat" | "principal" if payload["retry"].is_object() || payload["compaction"].is_object() => {
            json!({ "retry": payload["retry"], "compaction": payload["compaction"], "activation": payload["activation"] })
        }
        _ => return None,
    };
    Some(
        json!({ "ts": record["ts"], "session": record["session"], "cause": record["cause"], "source": source, "payload": kept }),
    )
}

/// A model call or tool result without what no scan reads.
fn message(message: &Value) -> Option<Value> {
    let role = message["role"].as_str()?;
    let mut kept = Map::new();
    for key in ["role", "stopReason", "timestamp", "provider", "model", "usage", "toolCallId", "isError"] {
        if !message[key].is_null() {
            kept.insert(key.into(), message[key].clone());
        }
    }
    let blocks = message["content"].as_array().cloned().unwrap_or_default();
    let content: Vec<Value> = match role {
        "assistant" => blocks
            .into_iter()
            .filter(|block| block["type"] == "toolCall")
            .map(|mut block| {
                shorten(&mut block["arguments"]);
                block
            })
            .collect(),
        "toolResult" => {
            let text = match &message["content"] {
                Value::String(text) => text.clone(),
                _ => blocks.iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"),
            };
            let mut cut: String = text.chars().take(RESULT_CHARS).collect();
            // Whether a call ran out of time is read from its output: keep that said.
            if cut.len() < text.len()
                && text.to_lowercase().contains("timed out")
                && !cut.to_lowercase().contains("timed out")
            {
                cut.push_str("\n(timed out)");
            }
            vec![json!({ "type": "text", "text": cut })]
        }
        _ => return None,
    };
    kept.insert("content".into(), Value::Array(content));
    Some(Value::Object(kept))
}

/// Long strings in a call's arguments (a file `write` carries whole) cut to what a label shows.
fn shorten(value: &mut Value) {
    const KEEP: usize = 600;
    match value {
        Value::String(text) if text.len() > KEEP => {
            let cut: String = text.chars().take(KEEP).collect();
            *text = format!("{cut}…");
        }
        Value::Array(items) => items.iter_mut().for_each(shorten),
        Value::Object(fields) => fields.values_mut().for_each(shorten),
        _ => {}
    }
}

/// A line's time, read from its raw text: its keys are written sorted, so `ts` is its last field
/// (a `"ts":"` inside a value would have its quotes escaped).
pub(super) fn raw_ts(line: &str) -> Option<&str> {
    let at = line.rfind("\"ts\":\"")? + 6;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// A line's `cause`, read from its raw text: sorted first, it opens the line when there is one.
pub(super) fn raw_cause(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("{\"cause\":\"")?;
    Some(&rest[..rest.find('"')?])
}

/// Whether a line is a pulse's: `source` is the field before `ts`.
pub(super) fn raw_is_pulse(line: &str) -> bool {
    raw_source(line) == Some("pulse")
}

/// A line's `source`, read from its raw text: the field before `ts`.
pub(super) fn raw_source(line: &str) -> Option<&str> {
    let at = line.rfind(",\"source\":\"")? + 11;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// The whole records of the last `days` audit files written at `from` or later, oldest first, as
/// `keep` makes them of each line: it sees the raw line and parses only those it wants. A day of
/// the log is tens of megabytes; a reader that wants a task's or a trace's records no longer
/// parses all of it.
pub(super) fn load_window(
    dir: &Path,
    days: usize,
    from: &str,
    mut keep: impl FnMut(&str) -> Option<Value>,
) -> Vec<Value> {
    let mut files = nypi_core::audit_log::audit_files(dir, days);
    files.reverse();
    // Files are named by the local day, times written in UTC: a file named two days before `from`
    // holds nothing wanted, whatever the time zone.
    let first_day = chrono::DateTime::parse_from_rfc3339(from)
        .map(|at| (at - chrono::Duration::days(1)).format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let mut kept = Vec::new();
    for file in files {
        let day = file.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
        if day.len() == 10 && day < first_day.as_str() {
            continue;
        }
        let start = window_start(&file, from);
        let Ok(mut handle) = std::fs::File::open(&file) else { continue };
        if handle.seek(SeekFrom::Start(start)).is_err() {
            continue;
        }
        let mut text = String::new();
        if handle.read_to_string(&mut text).is_err() {
            let mut bytes = Vec::new();
            let _ = handle.seek(SeekFrom::Start(start));
            let _ = handle.read_to_end(&mut bytes);
            text = String::from_utf8_lossy(&bytes).into_owned();
        }
        for line in text.lines() {
            if raw_ts(line).is_some_and(|ts| ts >= from)
                && let Some(record) = keep(line)
            {
                kept.push(record);
            }
        }
    }
    kept
}

/// Every line, parsed: for a reader that wants all of a window.
pub(super) fn parse(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// A file read once is read again only from where it was left, a line still being written
    /// waits, and what no scan reads is not kept.
    /// A window's lines are told by their raw time and cause, and only those kept are parsed.
    #[test]
    fn a_window_reads_lines_by_their_raw_time_and_cause() {
        let dir = tempfile::tempdir().unwrap();
        let line = |value: Value| serde_json::to_string(&value).unwrap();
        let early = line(
            json!({ "cause": "p-1", "payload": { "ts": "2026-11-25T23:00:00Z" }, "source": "agent", "ts": "2026-11-25T09:00:00+00:00" }),
        );
        let pulse = line(json!({ "payload": { "id": "p-1" }, "source": "pulse", "ts": "2026-11-25T10:00:00+00:00" }));
        let caused =
            line(json!({ "cause": "p-1", "payload": {}, "source": "agent", "ts": "2026-11-25T10:00:01+00:00" }));
        let other = line(
            json!({ "cause": "p-9", "payload": { "source": "pulse" }, "source": "agent", "ts": "2026-11-25T10:00:02+00:00" }),
        );
        std::fs::write(dir.path().join("2026-11-23.jsonl"), format!("{caused}\n")).unwrap();
        std::fs::write(dir.path().join("2026-11-25.jsonl"), format!("{early}\n{pulse}\n{caused}\n{other}\n")).unwrap();
        assert_eq!(raw_cause(&caused), Some("p-1"));
        assert!(raw_is_pulse(&pulse) && !raw_is_pulse(&other));
        let kept = load_window(dir.path(), 3, "2026-11-25T09:30:00+00:00", |line| {
            (raw_is_pulse(line) || raw_cause(line) == Some("p-1")).then(|| parse(line)).flatten()
        });
        let times: Vec<&str> = kept.iter().filter_map(|r| r["ts"].as_str()).collect();
        assert_eq!(times, ["2026-11-25T10:00:00+00:00", "2026-11-25T10:00:01+00:00"]);
    }

    /// A window begins near its start, by the marks taken from the file's raw lines, and still
    /// returns every line from its time on.
    #[test]
    fn a_window_begins_at_the_marks_near_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-11-25.jsonl");
        let mut text = String::new();
        for i in 0..1000 {
            let line = json!({ "payload": { "n": i }, "source": "agent", "ts": format!("2026-11-25T10:{:02}:{:02}+00:00", i / 60, i % 60) });
            text.push_str(&format!("{line}\n"));
        }
        std::fs::write(&file, text).unwrap();
        let from = "2026-11-25T10:15:00+00:00"; // line 900
        let kept = load_window(dir.path(), 2, from, parse);
        assert_eq!(kept.len(), 100);
        assert_eq!(kept[0]["payload"]["n"], 900);
        let marks = MARKS.lock().unwrap();
        assert!(marks.get(&file).unwrap().marks.len() >= 3, "marks were taken as it was read");
    }

    fn timed(i: usize, ts: &str) -> String {
        format!("{}\n", json!({ "payload": { "n": i }, "source": "agent", "ts": ts }))
    }

    fn second(i: usize) -> String {
        format!("2026-11-25T10:{:02}:{:02}+00:00", i / 60, i % 60)
    }

    /// A file scanned a line at a time is marked as sparsely as one scanned whole: lines are
    /// counted across appends, not from each append's start.
    #[test]
    fn marks_stay_sparse_when_lines_come_one_at_a_time() {
        let mut whole = Marks::new();
        let mut each = Marks::new();
        let mut text = String::new();
        for i in 0..1000 {
            let line = timed(i, &second(i));
            each.scan(line.as_bytes());
            text.push_str(&line);
        }
        whole.scan(text.as_bytes());
        assert_eq!(each.marks, whole.marks);
        assert_eq!(each.marks.len(), 3, "a mark every {MARK_EVERY} lines");
        assert_eq!((each.lines, each.scanned), (1000, text.len() as u64));
        // A half line waits, and is counted once it is whole.
        let next = timed(1000, &second(1000));
        let (head, tail) = next.split_at(10);
        each.scan(head.as_bytes());
        assert_eq!(each.lines, 1000);
        let mut rest = head.as_bytes().to_vec();
        rest.extend_from_slice(tail.as_bytes());
        each.scan(&rest);
        assert_eq!(each.lines, 1001);
    }

    /// Times that step back (several processes appending at once) keep the marks in order, and a
    /// window never begins after a line of its time, however early in the file that line sits.
    #[test]
    fn a_window_misses_no_line_written_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-11-25.jsonl");
        // Line 100 was stamped by a clock ahead of the others.
        let lines: Vec<String> = (0..1000).map(|i| timed(i, &if i == 100 { second(990) } else { second(i) })).collect();
        // Appended a few lines at a time, read between, as a polling board reads a busy log.
        let mut handle = std::fs::File::create(&file).unwrap();
        for chunk in lines.chunks(7) {
            handle.write_all(chunk.concat().as_bytes()).unwrap();
            window_start(&file, &second(0));
        }
        let kept = load_window(dir.path(), 2, &second(950), parse);
        let numbers: Vec<u64> = kept.iter().filter_map(|r| r["payload"]["n"].as_u64()).collect();
        assert_eq!(numbers.first(), Some(&100), "the early line of a late time is in the window");
        assert_eq!(numbers.len(), 51);
        {
            let all = MARKS.lock().unwrap();
            let marks = &all.get(&file).unwrap().marks;
            assert_eq!(marks.len(), 3);
            assert!(marks.windows(2).all(|pair| pair[0].0 <= pair[1].0), "the marks are in order: {marks:?}");
        }
        // Later than every line before the last mark, a window still begins at that mark.
        assert!(window_start(&file, &second(995)) > 0);
    }

    #[test]
    fn only_what_was_appended_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-11-25.jsonl");
        let call = json!({ "ts": "2026-11-25T10:00:00Z", "source": "agent", "payload": { "type": "message_end",
            "message": { "role": "assistant", "content": [ { "type": "text", "text": "long reasoning" },
                { "type": "toolCall", "id": "w1", "name": "bash", "arguments": { "command": "ls" } } ],
                "usage": { "input": 5 }, "stopReason": "toolUse", "timestamp": 1 } } });
        let noise = json!({ "ts": "2026-11-25T10:00:01Z", "source": "agent", "payload": { "type": "message_update" } });
        std::fs::write(&file, format!("{call}\n{noise}\n{{\"ts\":")).unwrap();
        let first = load(dir.path(), 2);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].len(), 1, "the update is not kept, the half line waits");
        let kept = &first[0][0]["payload"]["message"];
        assert_eq!(
            kept["content"],
            json!([{ "type": "toolCall", "id": "w1", "name": "bash", "arguments": { "command": "ls" } }])
        );
        assert_eq!(kept["usage"]["input"], 5);
        let mut handle = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(handle, "\"2026-11-25T10:00:02Z\",\"source\":\"pulse\",\"payload\":{{\"id\":\"p-1\",\"causation\":null,\"payload\":{{\"kind\":\"userMessage\",\"text\":\"secret words\"}}}}}}").unwrap();
        let second = load(dir.path(), 2);
        let second: Vec<&Value> = second.iter().flat_map(|chunk| chunk.iter()).collect();
        assert_eq!(second.len(), 2, "the finished line is read once");
        assert_eq!(second[1]["payload"]["id"], "p-1");
        assert!(second[1]["payload"]["payload"]["text"].is_null(), "a pulse's text is not kept");
    }
}
