//! Secondary keys for the canonical activation and decision journals. Each fold consumes only
//! committed lines and resets all its keys together on file replacement or truncation.
//!
//! A reader holds a snapshot (`Arc`) while the fold goes on taking lines, so the fold's next
//! change copies what the reader holds (`Arc::make_mut`). The lines themselves, the bulk of it,
//! are kept in shared chunks of a fixed size (`Rows`): a copy shares every full chunk and copies
//! only the last, so a board that looks at every hint does not copy the whole journal each time
//! a line is appended. `generation` is shared by every snapshot of one file and is new only when
//! the file was replaced or cut short: what is kept by it stays good across appends.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Index;
use std::sync::Arc;

use super::audit::ms_of;
use crate::config::Paths;
use crate::jsonl::{Folded, LogFold};
use crate::principal::{ActivationLine, Decision};

/// Lines in a chunk of `Rows`.
const ROWS_CHUNK: usize = 512;

/// A journal's lines by position, in shared chunks of `ROWS_CHUNK`: cloning shares them all, and
/// a push copies at most the last chunk, when a snapshot still holds it.
#[derive(Clone)]
pub struct Rows<T> {
    chunks: Vec<Arc<Vec<T>>>,
    len: usize,
}

impl<T> Default for Rows<T> {
    fn default() -> Self {
        Rows { chunks: Vec::new(), len: 0 }
    }
}

impl<T: Clone> Rows<T> {
    pub(crate) fn push(&mut self, row: T) {
        if self.len.is_multiple_of(ROWS_CHUNK) {
            self.chunks.push(Arc::new(Vec::with_capacity(ROWS_CHUNK)));
        }
        let last = self.chunks.last_mut().expect("a chunk with room was just made");
        Arc::make_mut(last).push(row);
        self.len += 1;
    }
}

impl<T> Rows<T> {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    pub(crate) fn chunks(&self) -> &[Arc<Vec<T>>] {
        &self.chunks
    }

    /// The rows from position `start` on, in order.
    pub(crate) fn from(&self, start: usize) -> impl Iterator<Item = &T> {
        let first = start / ROWS_CHUNK;
        self.chunks
            .iter()
            .skip(first)
            .enumerate()
            .flat_map(move |(n, chunk)| chunk.get(if n == 0 { start % ROWS_CHUNK } else { 0 }..).unwrap_or(&[]).iter())
    }
}

impl<T> Index<usize> for Rows<T> {
    type Output = T;
    fn index(&self, pos: usize) -> &T {
        assert!(pos < self.len, "row {pos} of {}", self.len);
        &self.chunks[pos / ROWS_CHUNK][pos % ROWS_CHUNK]
    }
}

/// Activation positions by id and time. Unfinished stories may grow between index transitions.
#[derive(Default, Clone)]
pub struct Activations {
    pub(crate) generation: Arc<()>,
    pub(crate) lines: Rows<ActivationLine>,
    pub(crate) ids: HashMap<String, Vec<usize>>,
    pub(crate) times: BTreeMap<i64, Vec<usize>>,
    pub(crate) open: HashSet<String>,
    pub(crate) joined: HashMap<String, String>,
    pub(crate) reviews: HashMap<String, Vec<String>>,
    pub(crate) hosted: HashMap<String, Vec<String>>,
    pub(crate) legacy: BTreeMap<i64, Vec<String>>,
    pub(crate) idle: BTreeMap<i64, Vec<String>>,
    pub(crate) traces: HashMap<String, HashSet<String>>,
}

#[derive(Default)]
struct ActivationFold(Arc<Activations>);
impl LogFold for ActivationFold {
    fn apply(&mut self, line: &str, _: u64) {
        let Ok(line) = serde_json::from_str::<ActivationLine>(line) else { return };
        let s = Arc::make_mut(&mut self.0);
        let pos = s.lines.len();
        s.ids.entry(line.id.clone()).or_default().push(pos);
        if let Some(at) = ms_of(&line.at) {
            s.times.entry(at).or_default().push(pos);
            if line.trace_id.is_none() {
                s.legacy.entry(at).or_default().push(line.id.clone());
            }
            if line.kind == "idle" && line.state == "created" {
                s.idle.entry(at).or_default().push(line.id.clone());
            }
        }
        for task in &line.reviewed_tasks {
            s.reviews.entry(task.clone()).or_default().push(line.id.clone());
        }
        if let Some(trace) = &line.trace_id {
            s.traces.entry(trace.clone()).or_default().insert(line.id.clone());
        }
        if matches!(line.state.as_str(), "finished" | "joined") {
            s.open.remove(&line.id);
        } else {
            s.open.insert(line.id.clone());
        }
        if line.state == "joined" && !line.summary.is_empty() {
            s.hosted.entry(line.summary.clone()).or_default().push(line.id.clone());
            s.joined.insert(line.id.clone(), line.summary.clone());
        }
        s.lines.push(line);
    }
}

pub(crate) fn activations(paths: &Paths) -> std::io::Result<Arc<Activations>> {
    Folded::shared(&paths.activations_index()).read(|fold: &ActivationFold| fold.0.clone())
}

/// Journal positions for a review, direct delivery or time window.
#[derive(Default, Clone)]
pub struct Decisions {
    pub(crate) generation: Arc<()>,
    pub(crate) rows: Rows<Decision>,
    pub(crate) ids: HashMap<String, Vec<usize>>,
    pub(crate) reviews: HashMap<String, Vec<usize>>,
    pub(crate) times: BTreeMap<i64, Vec<usize>>,
    pub(crate) legacy: Vec<usize>,
}
#[derive(Default)]
struct DecisionFold(Arc<Decisions>);
impl LogFold for DecisionFold {
    fn apply(&mut self, line: &str, _: u64) {
        let Ok(d) = serde_json::from_str::<Decision>(line) else { return };
        let s = Arc::make_mut(&mut self.0);
        let pos = s.rows.len();
        s.ids.entry(d.activation_id.clone()).or_default().push(pos);
        if matches!(d.trigger_kind.as_str(), "taskSettled" | "taskSettledBatch") {
            for task in &d.tasks_touched {
                s.reviews.entry(task.clone()).or_default().push(pos);
            }
        }
        if let Some(at) = ms_of(&d.at) {
            s.times.entry(at).or_default().push(pos);
        }
        if d.disposition == "delivered_direct" && d.trace_id.is_none() {
            s.legacy.push(pos);
        }
        s.rows.push(d);
    }
}
pub(crate) fn decisions(paths: &Paths) -> std::io::Result<Arc<Decisions>> {
    Folded::shared(&paths.decisions()).read(|fold: &DecisionFold| fold.0.clone())
}
