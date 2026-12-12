//! Secondary keys for the canonical activation and decision journals. Each fold consumes only
//! committed lines and resets all its keys together on file replacement or truncation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::audit::ms_of;
use crate::config::Paths;
use crate::jsonl::{Folded, LogFold};
use crate::principal::{ActivationLine, Decision};

/// Activation positions by id and time. Unfinished stories may grow between index transitions.
#[derive(Default, Clone)]
pub struct Activations {
    pub(crate) generation: Arc<()>,
    pub(crate) lines: Vec<ActivationLine>,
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
    pub(crate) rows: Vec<Decision>,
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
