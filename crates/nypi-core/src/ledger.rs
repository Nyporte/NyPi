//! The task ledger (docs/architecture.md §4.5, principle B6): every run of the agent is a task
//! with an owner, a state, and a heartbeat, kept in an append-only JSONL file. Following Pi's
//! durable harness, intent is written and synced before its effect: a task before its run, a
//! tool call before it executes. A process that dies mid-task leaves the task `Running` under
//! its pid; the next process that opens the same session finds it, counts the lost attempt, and
//! resumes it, until `RESTART_LIMIT` lost attempts end it as failed. Only the harness writes the
//! ledger; the Inspector guard keeps the agent's tools away from it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::place::DeviceFolder;
use crate::pulse::PulseId;
use crate::status::{RunStatus, StatusKind};
use crate::task_pool::ReviewPolicy;

/// Lost attempts after which a task ends instead of resuming (Pi's `restartLimit` default).
pub const RESTART_LIMIT: u32 = 5;
/// Goals and results are kept this long in the ledger; the session has the full text.
const EXCERPT_CHARS: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub String);

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskState {
    Planned,
    Running,
    BlockedOnUser,
    Done,
    Failed,
    Cancelled,
    /// No heartbeat within its window (set by the watchdog).
    Stalled,
    /// The run ended saying it continues, and a schedule it set will bring the agent back
    /// (decision D59). Nothing is running, by design; the watchdog checks the schedule instead.
    Waiting,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(self, TaskState::Done | TaskState::Failed | TaskState::Cancelled)
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskState::Planned => "planned",
            TaskState::Running => "running",
            TaskState::BlockedOnUser => "blocked",
            TaskState::Done => "done",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
            TaskState::Stalled => "stalled",
            TaskState::Waiting => "waiting",
        }
    }

    /// The state a finished run leaves its task in. A run that was stopped leaves it cancelled
    /// instead, whatever it said (`Runtime::end_task`, decision D221).
    pub fn from_run(status: &RunStatus) -> Self {
        match status.kind {
            StatusKind::Done => TaskState::Done,
            StatusKind::Blocked => TaskState::BlockedOnUser,
            StatusKind::Failed => TaskState::Failed,
            // Only a run with status enforcement off ends here: with it on, a Continuing run
            // either named the schedule that brings it back (`LedgerEvent::Waiting`) or was
            // turned into Blocked (decision D59). The watchdog flags it if nothing follows.
            StatusKind::Continuing => TaskState::Running,
        }
    }
}

/// Set in the environment of what a task starts (an ACP agent, decision D109): a NyPi run started
/// with it records its task as this task's child, and the hub refuses it its sockets.
pub const PARENT_TASK_ENV: &str = "NYPI_PARENT_TASK";

/// The branch location and vault references needed to recover one accepted task round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRound {
    pub entry: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::UserAttachment>,
}

/// One ledger line. The state of a task is the fold of its events in file order.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LedgerEvent {
    Created {
        task: TaskId,
        at: String,
        goal: String,
        /// The full prompt, so a resume can send it again if the session never recorded it.
        prompt: String,
        owner: String,
        origin: String,
        parent: Option<TaskId>,
        session_id: String,
        session_path: Option<PathBuf>,
        cwd: PathBuf,
        /// The folder on another device the task works at; `cwd` is then where the hub keeps
        /// its conversation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<DeviceFolder>,
        pid: u32,
        pulse: Option<PulseId>,
    },
    /// The session branch entry preceding this persistent task round’s first prompt.
    SessionRound {
        task: TaskId,
        at: String,
        #[serde(flatten)]
        start: SessionRound,
    },
    /// Interrupted tool outcomes were durably reconciled in the session before resuming work.
    InterruptionsSaved {
        task: TaskId,
        at: String,
    },
    /// The external session responsible for this round. A clean handoff to native clears it.
    Harness {
        task: TaskId,
        at: String,
        agent: Option<String>,
    },
    /// The task was sent back for another round (decision D129): the same task, under the same
    /// id, working again on what its review said it lacks.
    Reopened {
        task: TaskId,
        at: String,
        round: u32,
        /// The round's instruction, as a resume would send it again.
        prompt: String,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pulse: Option<PulseId>,
    },
    /// A new process took the task over after the previous one died.
    Resumed {
        task: TaskId,
        at: String,
        pid: u32,
        /// The pulse the resumed run began with (decision D135); older lines name none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pulse: Option<PulseId>,
    },
    /// The watchdog started a process to resume the task; it is not dispatched again meanwhile.
    Dispatched {
        task: TaskId,
        at: String,
    },
    State {
        task: TaskId,
        at: String,
        state: TaskState,
        note: String,
    },
    /// The run ended `Continuing`; these schedules are its way back (decision D59). A line
    /// written before decision D150 may also carry `on`, a predicate nothing made but for one
    /// schedule; it is not read, and the ids here say all there is.
    Waiting {
        task: TaskId,
        at: String,
        schedules: Vec<String>,
        note: String,
    },
    /// The task's workspace in the vault (`10-workspaces/…`, decision D78).
    Workspace {
        task: TaskId,
        at: String,
        workspace: String,
    },
    /// The task's name in lists: a few words, the Principal's when it gave one (decision D116).
    Titled {
        task: TaskId,
        at: String,
        title: String,
    },
    /// The goal the task serves and the Principal's activation that started it (decision D85),
    /// with what else its brief says of it beside the work itself.
    Campaign {
        task: TaskId,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation: Option<String>,
        /// The causal trace the task is of (decision D121): the one the activation that started
        /// it was of. Lines written before have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
        /// When the Principal reviews it (decision D135): as soon as it settles, when a line
        /// says nothing.
        #[serde(default, skip_serializing_if = "ReviewPolicy::is_immediate")]
        review_policy: ReviewPolicy,
    },
    Heartbeat {
        task: TaskId,
        at: String,
    },
    ToolStarted {
        task: TaskId,
        at: String,
        call_id: String,
        tool: String,
        summary: String,
    },
    ToolFinished {
        task: TaskId,
        at: String,
        call_id: String,
        is_error: bool,
        /// A successful schedule add, with the round that executed the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schedule: Option<CreatedSchedule>,
    },
    /// The user's verdict on the result, as `nypi rate` wrote it before decision D151 retired
    /// it with the scorecard. Nothing writes one now and nothing reads what it says (its
    /// `verdict` and `note` stay in the file): the line is named here so an older ledger folds as
    /// it did, the task it is of unchanged.
    Rated {
        task: TaskId,
        at: String,
    },
}

/// The schedule id in a completed tool result belongs to exactly one round of its task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatedSchedule {
    pub round: u32,
    pub id: String,
}

impl LedgerEvent {
    fn task(&self) -> &TaskId {
        match self {
            LedgerEvent::Created { task, .. }
            | LedgerEvent::InterruptionsSaved { task, .. }
            | LedgerEvent::SessionRound { task, .. }
            | LedgerEvent::Harness { task, .. }
            | LedgerEvent::Reopened { task, .. }
            | LedgerEvent::Resumed { task, .. }
            | LedgerEvent::Dispatched { task, .. }
            | LedgerEvent::State { task, .. }
            | LedgerEvent::Waiting { task, .. }
            | LedgerEvent::Workspace { task, .. }
            | LedgerEvent::Titled { task, .. }
            | LedgerEvent::Campaign { task, .. }
            | LedgerEvent::Heartbeat { task, .. }
            | LedgerEvent::ToolStarted { task, .. }
            | LedgerEvent::ToolFinished { task, .. }
            | LedgerEvent::Rated { task, .. } => task,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenTool {
    pub call_id: String,
    pub tool: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: TaskId,
    pub goal: String,
    pub prompt: String,
    pub owner: String,
    pub origin: String,
    pub parent: Option<TaskId>,
    pub session_id: String,
    pub session_path: Option<PathBuf>,
    pub cwd: PathBuf,
    /// The folder on another device the task works at, when it is not on this computer.
    pub remote: Option<DeviceFolder>,
    /// The pulse that began the task, or the round it was last sent back for.
    pub pulse: Option<PulseId>,
    /// Every pulse that began a run of it, in order: its start, its resumes, and its rounds
    /// (decision D135). A resume recorded before then is missing.
    pub pulses: Vec<PulseId>,
    pub created: String,
    /// Time of the task's latest event: the heartbeat the watchdog checks.
    pub heartbeat_at: String,
    pub state: TaskState,
    pub note: String,
    /// The process running the task.
    pub pid: u32,
    /// Processes that have run it: 1 from its start, counted again from 0 each time it is sent
    /// back (decision D135), so the interruptions of one round never end another. `attempt()`
    /// is the number to judge by and to show.
    pub attempts: u32,
    /// Tool calls that started and never finished.
    pub open_tools: Vec<OpenTool>,
    /// Dispatches a dead process left whose interruption results have yet to be saved.
    #[serde(skip)]
    pub interrupted_calls: Vec<String>,
    /// When the watchdog last started a process to resume it.
    pub dispatched_at: Option<String>,
    /// An interrupted external session cannot be reconstructed from the worker transcript.
    #[serde(skip)]
    pub harness: Option<String>,
    /// The exact place this round begins in a persistent session. Older tasks have no marker.
    #[serde(skip)]
    pub session_round: Option<SessionRound>,
    /// Background resumes started since a process last took the task over: resumes that never
    /// got as far as claiming it.
    pub dispatches: u32,
    /// The schedules a waiting task counts on to bring the agent back.
    pub wake: Vec<String>,
    /// The current round's successful adds, kept across a resume until it is sent back.
    #[serde(skip)]
    pub created_schedules: Vec<String>,
    /// The task's workspace in the vault, when it has one (decision D78).
    pub workspace: Option<String>,
    /// The goal (`g-…`) the task serves, when it serves one (decision D85).
    pub goal_id: Option<String>,
    /// The Principal's activation (`a-…`) that started it.
    pub spawned_by_activation: Option<String>,
    /// Its name in lists, when one was recorded; `title()` makes one from the goal otherwise.
    pub title: Option<String>,
    /// The causal trace it is of, when one was recorded (decision D121); a task without one
    /// begins a trace of its own, unless it is another task's child.
    pub trace_id: Option<String>,
    /// Times it was sent back for another round (decision D129); older ledgers recorded each
    /// round as a task of its own, and read 0 here.
    pub round: u32,
    /// When the Principal reviews it, as its brief says (decisions D87, D135).
    pub review_policy: ReviewPolicy,
}

impl TaskRecord {
    /// Dispatches the original run or an interrupted recovery still needs to reconcile.
    pub(crate) fn unreconciled_calls(&self) -> impl Iterator<Item = &str> {
        self.open_tools
            .iter()
            .map(|tool| tool.call_id.as_str())
            .chain(self.interrupted_calls.iter().map(String::as_str))
    }

    /// Which process of its current round runs it, or last did: 1 for the one that began the
    /// round. A round's own process is in no event but `Reopened`, which starts the count at 0.
    pub fn attempt(&self) -> u32 {
        self.attempts + u32::from(self.round > 0)
    }

    /// A run of it began with `pulse`.
    fn began(&mut self, pulse: Option<&PulseId>) {
        if let Some(pulse) = pulse
            && !self.pulses.contains(pulse)
        {
            self.pulses.push(pulse.clone());
        }
    }

    /// The task's name in lists: its recorded title, else a few words of its goal (older tasks).
    pub fn title(&self) -> String {
        match &self.title {
            Some(title) if !title.trim().is_empty() => title.clone(),
            _ => short_title(&self.goal),
        }
    }

    /// How the task stands now, its record read with whether its process lives, by `alive`
    /// (decision D127): the one reading the board's views, the watchdog, and the resume share.
    pub fn standing(&self, alive: impl Fn(u32) -> bool) -> Standing {
        match self.state {
            state if state.is_terminal() => Standing::Recorded(state),
            // A task that waits for the user or for a schedule has no process by design.
            state @ (TaskState::BlockedOnUser | TaskState::Waiting) => Standing::Recorded(state),
            // No process named yet: as recorded.
            state if self.pid == 0 => Standing::Recorded(state),
            state if self.pid == std::process::id() || alive(self.pid) => match state {
                TaskState::Running => Standing::Running,
                state => Standing::Recorded(state),
            },
            _ => Standing::Interrupted,
        }
    }

    /// The worker has yet to settle this round. Blocked and waiting rounds already reported.
    pub(crate) fn awaits_settlement(&self) -> bool {
        matches!(self.state, TaskState::Planned | TaskState::Running | TaskState::Stalled)
    }

    /// Not finished, and its process is gone: the task was cut off.
    pub fn is_interrupted(&self) -> bool {
        self.standing(process_alive) == Standing::Interrupted
    }
}

/// How a task stands now (`TaskRecord::standing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Its run is under way in a process that lives.
    Running,
    /// Not finished, and its process is gone.
    Interrupted,
    /// As its record says: planned, blocked on the user, waiting, stalled, or finished.
    Recorded(TaskState),
}

impl Standing {
    pub fn label(self) -> &'static str {
        match self {
            Standing::Running => "running",
            Standing::Interrupted => "interrupted",
            Standing::Recorded(state) => state.label(),
        }
    }
}

pub use nypi_vault::process_status::process_alive;

pub struct Ledger {
    path: PathBuf,
    /// Every task as the log's events leave it, kept in step with the file (jsonl.rs).
    tasks: crate::jsonl::Folded<Tasks>,
}

/// Every task, by id, as the ledger's events leave them: a snapshot its readers share (decision
/// D157), copied only when an event arrives while someone still holds the last one.
#[derive(Clone, Default)]
pub struct Tasks(pub(crate) Arc<BTreeMap<TaskId, TaskRecord>>, pub(crate) Arc<TaskKeys>);

/// Secondary keys maintained by the ledger fold at the same position as its task records.
#[derive(Clone, Default)]
pub(crate) struct TaskKeys {
    open: BTreeSet<TaskId>,
    goals: BTreeMap<String, BTreeSet<TaskId>>,
    children: BTreeMap<TaskId, BTreeSet<TaskId>>,
    workspace: BTreeMap<String, BTreeSet<TaskId>>,
    pub(crate) by_activation: BTreeMap<String, BTreeSet<TaskId>>,
    pub(crate) by_trace: BTreeMap<String, BTreeSet<TaskId>>,
    pub(crate) legacy: BTreeSet<(i64, TaskId)>,
    pub(crate) times: BTreeSet<(i64, TaskId)>,
    pub(crate) pulses: BTreeMap<String, TaskId>,
    pub(crate) sessions: BTreeMap<String, BTreeSet<(String, TaskId)>>,
    rounds: BTreeMap<TaskId, Vec<(i64, u32)>>,
}

fn keyed<K: Ord + Clone, V: Ord + Clone>(map: &mut BTreeMap<K, BTreeSet<V>>, key: &K, val: &V, add: bool) {
    if add {
        map.entry(key.clone()).or_default().insert(val.clone());
    } else if let Some(set) = map.get_mut(key) {
        set.remove(val);
        if set.is_empty() {
            map.remove(key);
        }
    }
}

impl TaskKeys {
    fn time(record: &TaskRecord) -> i64 {
        [&record.created, &record.heartbeat_at]
            .into_iter()
            .filter_map(|s| crate::read_model::audit::ms_of(s))
            .max()
            .unwrap_or(0)
    }
    fn links(&mut self, r: &TaskRecord, add: bool) {
        if let Some(goal) = &r.goal_id {
            keyed(&mut self.goals, goal, &r.id, add);
        }
        if let Some(parent) = &r.parent {
            keyed(&mut self.children, parent, &r.id, add);
        }
        if let Some(path) = &r.workspace {
            keyed(&mut self.workspace, path, &r.id, add);
        }
        if let Some(act) = &r.spawned_by_activation {
            keyed(&mut self.by_activation, act, &r.id, add);
        }
        if let Some(trace) = &r.trace_id {
            keyed(&mut self.by_trace, trace, &r.id, add);
        }
        keyed(&mut self.sessions, &r.session_id, &(r.created.clone(), r.id.clone()), add);
        for pulse in &r.pulses {
            if add {
                self.pulses.insert(pulse.0.clone(), r.id.clone());
            } else {
                self.pulses.remove(&pulse.0);
            }
        }
    }
}

impl crate::jsonl::LogFold for Tasks {
    fn apply(&mut self, line: &str, _: u64) {
        if let Ok(event) = serde_json::from_str::<LedgerEvent>(line) {
            let keys = Arc::make_mut(&mut self.1);
            let id = event.task().clone();
            let links = matches!(
                event,
                LedgerEvent::Created { .. }
                    | LedgerEvent::Workspace { .. }
                    | LedgerEvent::Campaign { .. }
                    | LedgerEvent::Reopened { .. }
                    | LedgerEvent::Resumed { .. }
            );
            if let Some(old) = self.0.get(&id) {
                let time = (TaskKeys::time(old), id.clone());
                keys.times.remove(&time);
                if old.trace_id.is_none() {
                    keys.legacy.remove(&time);
                }
                if links {
                    keys.links(old, false);
                }
            }
            match &event {
                LedgerEvent::Reopened { at, round, .. } if self.0.contains_key(&id) => {
                    if let Some(time) = crate::read_model::audit::ms_of(at) {
                        keys.rounds.entry(id.clone()).or_default().push((time, *round));
                    }
                }
                LedgerEvent::Created { .. } => {
                    keys.rounds.remove(&id);
                }
                _ => {}
            }
            apply(Arc::make_mut(&mut self.0), event);
            if let Some(new) = self.0.get(&id) {
                if new.state.is_terminal() {
                    keys.open.remove(&id);
                } else {
                    keys.open.insert(id.clone());
                }
                let time = (TaskKeys::time(new), id);
                if new.trace_id.is_none() {
                    keys.legacy.insert(time.clone());
                }
                keys.times.insert(time);
                if links {
                    keys.links(new, true);
                }
            }
        }
    }
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn new_task_id() -> TaskId {
    // UUIDv7 sorts by creation time; the tail keeps it unique.
    let id = uuid::Uuid::now_v7().simple().to_string();
    TaskId(format!("t-{}", &id[id.len() - 12..]))
}

pub fn excerpt(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= EXCERPT_CHARS {
        return text.to_string();
    }
    format!("{}…", text.chars().take(EXCERPT_CHARS).collect::<String>())
}

/// How wide a task's name may be, a CJK character counting two: one line of a list.
const TITLE_WIDTH: usize = 48;

/// How the paragraph a coding agent's envelope opens with begins (`worker-agy-envelope`): the same
/// for every task it is given.
const AGENT_OPENING: &str = "You are carrying out a task for the user";

/// The first words of paragraphs the harness puts before a task's own text: a coding agent's
/// envelope and a fired schedule's note (nypi-hub's scheduler).
const STANDING_OPENINGS: &[&str] = &[AGENT_OPENING, "This task was scheduled ("];

/// A task's text past a coding agent's standing first paragraph: what this task was given, for a
/// reader shown its brief (decision D148). Text that does not open with that paragraph is all of
/// it.
pub fn own_brief(text: &str) -> &str {
    let text = text.trim();
    match text.split_once("\n\n") {
        Some((first, rest)) if first.starts_with(AGENT_OPENING) => rest.trim_start(),
        _ => text,
    }
}

/// Words in a task's text that say how it is to be done, not what it is: left out of its name.
const HOW_WORDS: &[&str] =
    &["fast", "quick", "quickly", "strictly", "single-step", "comprehensive", "proactively", "thoroughly", "precise"];

/// A task's name for lists, made from its text (decision D116): the task's first paragraph (past
/// a coding agent's standing preamble and a `Topic:` label), its first sentence, at most one
/// line wide, cut at a word, with no "please" and no closing full stop. The Principal's own title
/// goes through it too, so a long one is cut the same way.
pub fn short_title(text: &str) -> String {
    let paragraph = text
        .trim()
        .split("\n\n")
        .map(str::trim)
        .find(|p| !p.is_empty() && !STANDING_OPENINGS.iter().any(|opening| p.starts_with(opening)))
        .unwrap_or_default();
    let paragraph = paragraph.strip_prefix("Topic:").unwrap_or(paragraph).trim();
    let first_line = paragraph.lines().next().unwrap_or_default();
    // A path or an aside in brackets is detail, not the name.
    let mut plain = String::new();
    let mut depth = 0usize;
    for ch in first_line.chars() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' if depth > 0 => depth -= 1,
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
    }
    // `/a/long/path` names its last part; words that say how, not what, go.
    let words: Vec<String> = plain
        .split_whitespace()
        .filter_map(|word| {
            let bare = word.trim_matches('`');
            let path = (word.starts_with('`') && bare.contains('/')) || bare.starts_with('/') || bare.starts_with("~/");
            let named = if path && bare.len() > 1 {
                let tail = bare.trim_end_matches('/').rsplit('/').next().unwrap_or(bare);
                word.replace(bare, tail).replace('`', "")
            } else {
                word.replace('`', "")
            };
            let key = named.trim_end_matches(',').to_lowercase();
            (!HOW_WORDS.contains(&key.as_str())).then_some(named)
        })
        .collect();
    let mut line = words.join(" ").replace(" ,", ",").replace(" :", ":").replace(",,", ",");
    line = line.trim_start_matches(['#', '-', '*', '>', '[', ' ']).to_string();
    for filler in ["Please ", "please ", "Can you ", "Could you ", "请帮我", "帮我", "请"] {
        if let Some(rest) = line.strip_prefix(filler) {
            line = rest.to_string();
            break;
        }
    }
    // The first sentence: a full stop followed by a space (not one inside `1.5` or `a.rs`), or
    // a CJK one anywhere.
    let mut end = line.len();
    for (at, ch) in line.char_indices() {
        let next = line[at + ch.len_utf8()..].chars().next();
        let ends = match ch {
            '。' | '？' | '！' | '；' | '\n' => true,
            '.' | '?' | '!' | ';' => next.is_none_or(char::is_whitespace),
            _ => false,
        };
        if ends && at > 0 {
            end = at;
            break;
        }
    }
    let sentence = line[..end].trim().trim_end_matches([':', ',', '，', '：', ' ']);
    let mut title = fit(sentence, TITLE_WIDTH);
    if let Some(first) = title.chars().next()
        && first.is_lowercase()
    {
        title = first.to_uppercase().chain(title.chars().skip(1)).collect();
    }
    title
}

/// `text` cut to `width` (a wide character counting two): at the last clause that fits when
/// that keeps most of it, else at the last word, with `…`.
fn fit(text: &str, width: usize) -> String {
    let wide = |c: char| if c as u32 >= 0x2E80 { 2 } else { 1 };
    let measure = |s: &str| s.chars().map(wide).sum::<usize>();
    if measure(text) <= width {
        return text.to_string();
    }
    let clause = text
        .char_indices()
        .filter(|(at, ch)| {
            matches!(ch, '，' | '、' | '：') || (matches!(ch, ',' | ':') && text[at + 1..].starts_with(' '))
        })
        .map(|(at, _)| at)
        .take_while(|at| measure(&text[..*at]) <= width)
        .last();
    if let Some(at) = clause
        && measure(&text[..at]) * 2 >= width
    {
        return text[..at].trim_end().to_string();
    }
    let mut used = 0;
    let mut cut = 0;
    let mut last_space = None;
    for (at, ch) in text.char_indices() {
        used += wide(ch);
        if used > width - 1 {
            break;
        }
        if ch == ' ' {
            last_space = Some(at);
        }
        cut = at + ch.len_utf8();
    }
    // At a word, unless that would leave too little (CJK has no spaces).
    let cut = match last_space {
        Some(space) if space * 2 >= cut => space,
        _ => cut,
    };
    format!("{}…", text[..cut].trim_end_matches([' ', ',', '，', ':', '：', '-']))
}

impl Ledger {
    pub fn new(path: PathBuf) -> Self {
        let tasks = crate::jsonl::Folded::shared(&path);
        Ledger { path, tasks }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one event and sync it to disk before returning. Each event is a single write of
    /// one line, so processes sharing the file (bridge and terminal) do not interleave lines.
    pub fn append(&self, event: &LedgerEvent) -> std::io::Result<()> {
        self.append_all(std::slice::from_ref(event))
    }

    /// Append several events as one write and one sync (decision D120): a task's start is up to
    /// five events, and a sync on this Mac costs milliseconds each.
    pub fn append_all(&self, events: &[LedgerEvent]) -> std::io::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        // One write of whole lines after a fresh line when a crash left a partial one, under the
        // file's write lock (jsonl.rs).
        crate::jsonl::append_all(&self.path, events)?;
        // The board reads the tasks now rather than at its next look (decision D122).
        let mut ids: Vec<String> = Vec::new();
        for event in events {
            if !ids.contains(&event.task().0) {
                ids.push(event.task().0.clone());
            }
        }
        crate::board_link::committed(&self.path, crate::board_link::CommittedLog::Ledger, ids);
        Ok(())
    }

    /// Append an event only while the current record authorizes it. The check and append
    /// share the ledger's write lock; the board hears only of a committed transition.
    pub fn append_when(&self, event: LedgerEvent, applies: impl FnOnce(&TaskRecord) -> bool) -> std::io::Result<bool> {
        let id = event.task().clone();
        self.append_all_when(&id, vec![event], applies)
    }

    /// `append_when` for several events of one task, written as one (a send-back round's start).
    pub fn append_all_when(
        &self,
        id: &TaskId,
        events: Vec<LedgerEvent>,
        applies: impl FnOnce(&TaskRecord) -> bool,
    ) -> std::io::Result<bool> {
        let id = id.clone();
        let changed = self.tasks.append_with(|tasks| {
            let applies = tasks.0.get(&id).is_some_and(applies);
            (if applies { events } else { Vec::new() }, applies)
        })?;
        if changed {
            crate::board_link::committed(&self.path, crate::board_link::CommittedLog::Ledger, vec![id.0]);
        }
        Ok(changed)
    }

    /// Write how a task's run left it (decision D221), only while the record is not already
    /// settled: a run that ends after its task was cancelled, or after another settlement, never
    /// writes over it. False when the record was settled already, or there is none.
    pub fn settle(&self, event: LedgerEvent) -> std::io::Result<bool> {
        self.append_when(event, |task| !task.state.is_terminal())
    }

    /// The user cancels a task (decision D221): recorded only while it has not settled, so a
    /// cancel never closes work already done, failed, or cancelled. False when it had.
    pub fn cancel(&self, id: &TaskId) -> std::io::Result<bool> {
        let event = LedgerEvent::State {
            task: id.clone(),
            at: now(),
            state: TaskState::Cancelled,
            note: "cancelled by the user".into(),
        };
        self.settle(event)
    }

    /// A stale board action must never close work that resumed or became blocked again.
    pub fn cancel_blocked(&self, id: TaskId, since: &str) -> std::io::Result<bool> {
        let event = LedgerEvent::State {
            task: id,
            at: now(),
            state: TaskState::Cancelled,
            note: "cancelled by the user".into(),
        };
        self.append_when(event, |task| task.state == TaskState::BlockedOnUser && task.heartbeat_at == since)
    }

    /// Look at every task, by id, without copying them. Only what was appended to the log since
    /// the last look is read. Unreadable lines (a crash mid-write) are skipped. `look` must not
    /// come back to the ledger.
    pub fn read<R>(&self, look: impl FnOnce(&BTreeMap<TaskId, TaskRecord>) -> R) -> R {
        self.tasks.last_good(|tasks| look(&tasks.0))
    }

    /// Every task, by id, as a copy to keep.
    pub fn load(&self) -> BTreeMap<TaskId, TaskRecord> {
        self.read(|tasks| tasks.clone())
    }

    /// Every task, by id, as the log stands now, shared rather than copied (decision D157): what
    /// the read model and the board read many times a minute. Only what was appended since the
    /// last read is folded, and a log replaced or cut short is folded again from its start.
    pub fn snapshot(&self) -> Arc<BTreeMap<TaskId, TaskRecord>> {
        self.tasks.last_good(|tasks| tasks.0.clone())
    }

    /// Recovery must prove whether a task exists before deciding to start work again.
    pub fn try_snapshot(&self) -> std::io::Result<Arc<BTreeMap<TaskId, TaskRecord>>> {
        self.tasks.read(|tasks| tasks.0.clone())
    }

    /// Index candidates for the work graph by standing and time. A review retains its exact task.
    pub fn open_and_recent(
        &self,
        since: i64,
        review: &std::collections::HashSet<String>,
    ) -> BTreeMap<TaskId, TaskRecord> {
        self.tasks.last_good(|s| {
            s.1.open
                .iter()
                .cloned()
                .chain(s.1.times.range((since, TaskId(String::new()))..).map(|(_, id)| id.clone()))
                .chain(review.iter().cloned().map(TaskId))
                .filter_map(|id| s.0.get(&id).map(|r| (id, r.clone())))
                .collect()
        })
    }

    /// Only tasks explicitly serving this goal contribute to its project location and count.
    pub fn for_goal(&self, goal: &str) -> std::io::Result<Vec<TaskRecord>> {
        self.tasks.read(|s| s.1.goals.get(goal).into_iter().flatten().filter_map(|id| s.0.get(id).cloned()).collect())
    }

    /// One story needs only its task, parent and children, all at the same ledger position.
    pub fn family(&self, id: &TaskId) -> std::io::Result<BTreeMap<TaskId, TaskRecord>> {
        self.tasks.read(|s| {
            std::iter::once(id)
                .chain(s.0.get(id).and_then(|r| r.parent.as_ref()))
                .chain(s.1.children.get(id).into_iter().flatten())
                .filter_map(|id| s.0.get(id).map(|r| (id.clone(), r.clone())))
                .collect()
        })
    }

    /// Tasks named by an older stimulus through its activation.
    pub fn spawned_by(&self, activation: &str) -> Vec<TaskId> {
        self.tasks.last_good(|s| s.1.by_activation.get(activation).into_iter().flatten().cloned().collect())
    }

    /// Workspace membership for archive maintenance; a workspace can belong to several tasks.
    pub fn workspace_tasks(&self, path: &str) -> std::io::Result<Vec<TaskRecord>> {
        self.tasks
            .read(|s| s.1.workspace.get(path).into_iter().flatten().filter_map(|id| s.0.get(id).cloned()).collect())
    }

    /// Pre-D165 stimuli omitted the round. Reconstruct it from the ledger's reopen events.
    pub fn round_at(&self, id: &TaskId, at: i64) -> u32 {
        self.tasks.last_good(|s| {
            s.1.rounds.get(id).into_iter().flatten().rev().find(|(time, _)| *time <= at).map_or(0, |(_, round)| *round)
        })
    }

    pub(crate) fn indexed(&self) -> std::io::Result<Tasks> {
        self.tasks.read(Clone::clone)
    }

    pub fn get(&self, id: &TaskId) -> Option<TaskRecord> {
        self.read(|tasks| tasks.get(id).cloned())
    }

    /// Interrupted tasks of one session, oldest first.
    pub fn interrupted(&self, session_id: &str) -> Vec<TaskRecord> {
        self.read(|tasks| {
            tasks.values().filter(|t| t.session_id == session_id && t.is_interrupted()).cloned().collect()
        })
    }
}

/// A stalled task that shows life again is running.
fn recover(record: &mut TaskRecord) {
    if record.state == TaskState::Stalled {
        record.state = TaskState::Running;
    }
}

fn apply(tasks: &mut BTreeMap<TaskId, TaskRecord>, event: LedgerEvent) {
    if let LedgerEvent::Created {
        task,
        at,
        goal,
        prompt,
        owner,
        origin,
        parent,
        session_id,
        session_path,
        cwd,
        remote,
        pid,
        pulse,
    } = event
    {
        tasks.insert(
            task.clone(),
            TaskRecord {
                id: task,
                goal,
                prompt,
                owner,
                origin,
                parent,
                session_id,
                session_path,
                cwd,
                remote,
                pulses: pulse.iter().cloned().collect(),
                pulse,
                created: at.clone(),
                heartbeat_at: at,
                state: TaskState::Planned,
                note: String::new(),
                pid,
                attempts: 1,
                open_tools: Vec::new(),
                interrupted_calls: Vec::new(),
                dispatched_at: None,
                harness: None,
                session_round: None,
                dispatches: 0,
                wake: Vec::new(),
                created_schedules: Vec::new(),
                workspace: None,
                goal_id: None,
                spawned_by_activation: None,
                title: None,
                trace_id: None,
                round: 0,
                review_policy: ReviewPolicy::default(),
            },
        );
        return;
    }
    let Some(record) = tasks.get_mut(event.task()) else { return };
    match event {
        LedgerEvent::Created { .. } => {}
        LedgerEvent::Reopened { at, round, prompt, pid, pulse, .. } => {
            record.heartbeat_at = at;
            record.round = round;
            record.session_round = None;
            record.prompt = prompt;
            record.pid = pid;
            record.began(pulse.as_ref());
            record.pulse = pulse.or(record.pulse.take());
            // What the last round was interrupted by is not held against this one.
            record.attempts = 0;
            record.dispatches = 0;
            record.dispatched_at = None;
            record.open_tools.clear();
            record.interrupted_calls.clear();
            record.created_schedules.clear();
            record.wake.clear();
        }
        LedgerEvent::Resumed { at, pid, pulse, .. } => {
            record.began(pulse.as_ref());
            record.heartbeat_at = at;
            record.pid = pid;
            record.attempts += 1;
            record.dispatches = 0;
            // The process is gone. Its dispatches are still owed evidence even if this
            // replacement also dies before it can persist their interruption results.
            record.interrupted_calls.extend(record.open_tools.drain(..).map(|tool| tool.call_id));
            // A process took the round over: it runs again, whether it was planned or stalled,
            // and the watchdog's dispatch and any wait are spent. A settled task stays settled
            // (decision D221): `resume_in_scope` appends this only under `append_when`, but an
            // older ledger is folded line by line and must never be revived by it.
            if !record.state.is_terminal() {
                record.state = TaskState::Running;
            }
            record.dispatched_at = None;
            record.wake.clear();
        }
        LedgerEvent::State { at, state, note, .. } => {
            record.heartbeat_at = at;
            record.state = state;
            record.note = note;
            record.wake.clear();
        }
        LedgerEvent::Waiting { at, schedules, note, .. } => {
            record.heartbeat_at = at;
            record.state = TaskState::Waiting;
            record.note = note;
            record.wake = schedules;
        }
        LedgerEvent::Workspace { workspace, .. } => record.workspace = Some(workspace),
        LedgerEvent::Titled { title, .. } => record.title = Some(title),
        LedgerEvent::Campaign { goal, activation, trace_id, review_policy, .. } => {
            record.review_policy = review_policy;
            record.goal_id = goal.or(record.goal_id.take());
            record.spawned_by_activation = activation.or(record.spawned_by_activation.take());
            record.trace_id = trace_id.or(record.trace_id.take());
        }
        LedgerEvent::InterruptionsSaved { .. } => record.interrupted_calls.clear(),
        LedgerEvent::SessionRound { start, .. } => record.session_round = Some(start),
        LedgerEvent::Harness { agent, .. } => record.harness = agent,
        LedgerEvent::Dispatched { at, .. } => {
            record.dispatched_at = Some(at);
            record.dispatches += 1;
        }
        LedgerEvent::Heartbeat { at, .. } => {
            record.heartbeat_at = at;
            recover(record);
        }
        LedgerEvent::ToolStarted { at, call_id, tool, summary, .. } => {
            record.heartbeat_at = at;
            record.open_tools.push(OpenTool { call_id, tool, summary });
            recover(record);
        }
        LedgerEvent::ToolFinished { at, call_id, schedule, .. } => {
            if let Some(created) = schedule
                && created.round == record.round
            {
                record.created_schedules.push(created.id);
            }
            record.heartbeat_at = at;
            record.open_tools.retain(|t| t.call_id != call_id);
            recover(record);
        }
        // An older ledger's line (decision D151). Not a sign of life: the task stays as it was.
        LedgerEvent::Rated { .. } => {}
    }
}

/// A task's record for the tests of whoever reads one.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A running task just begun, of no process: what a test is about, it sets itself.
    pub(crate) fn record(id: &str) -> TaskRecord {
        let at = now();
        TaskRecord {
            id: TaskId(id.into()),
            goal: format!("goal of {id}"),
            prompt: String::new(),
            owner: "lucia".into(),
            origin: "cli".into(),
            parent: None,
            session_id: "s".into(),
            session_path: None,
            cwd: "/".into(),
            remote: None,
            pulse: None,
            pulses: Vec::new(),
            created: at.clone(),
            heartbeat_at: at,
            state: TaskState::Running,
            note: String::new(),
            pid: 0,
            attempts: 1,
            open_tools: Vec::new(),
            interrupted_calls: Vec::new(),
            dispatched_at: None,
            harness: None,
            session_round: None,
            dispatches: 0,
            wake: Vec::new(),
            created_schedules: Vec::new(),
            workspace: None,
            goal_id: None,
            spawned_by_activation: None,
            title: None,
            trace_id: None,
            round: 0,
            review_policy: ReviewPolicy::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn event(line: &str) -> LedgerEvent {
        serde_json::from_str(line).unwrap()
    }

    /// A task sent back keeps every pulse that began a run of it, counts its interruptions
    /// afresh, and stays as its brief said it is reviewed (decision D135).
    #[test]
    fn a_task_sent_back_keeps_its_pulses_and_counts_its_attempts_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("ledger.jsonl"));
        let (id, pulse) = (TaskId("t-1".into()), |id: &str| Some(PulseId(id.into())));
        for line in [
            r#"{"event":"created","task":"t-1","at":"x","goal":"g","prompt":"g","owner":"o","origin":"cli","parent":null,"sessionId":"s","sessionPath":null,"cwd":"/","pid":1,"pulse":"p-1"}"#,
            r#"{"event":"campaign","task":"t-1","at":"x","reviewPolicy":"direct"}"#,
        ] {
            ledger.append(&event(line)).unwrap();
        }
        for n in 2..=RESTART_LIMIT {
            let (task, pulse) = (id.clone(), pulse(&format!("p-{n}")));
            ledger.append(&LedgerEvent::Dispatched { task: task.clone(), at: now() }).unwrap();
            ledger.append(&LedgerEvent::Resumed { task, at: now(), pid: 7, pulse }).unwrap();
        }
        ledger.append(&LedgerEvent::Dispatched { task: id.clone(), at: now() }).unwrap();
        let spent = ledger.get(&id).unwrap();
        assert_eq!((spent.attempt(), spent.dispatches), (RESTART_LIMIT, 1));
        assert_eq!(spent.pulse, pulse("p-1"), "a resume keeps the pulse that began the task");

        let reopened = |pulse| LedgerEvent::Reopened {
            task: id.clone(),
            at: now(),
            round: 1,
            prompt: "again".into(),
            pid: 8,
            pulse,
        };
        ledger.append(&reopened(pulse("p-6"))).unwrap();
        let again = ledger.get(&id).unwrap();
        assert_eq!((again.attempts, again.attempt()), (0, 1));
        assert_eq!((again.dispatches, &again.dispatched_at, again.round), (0, &None, 1));
        assert_eq!((&again.pulse, again.review_policy), (&pulse("p-6"), ReviewPolicy::Direct));
        // The same pulse, or none, adds nothing.
        ledger.append(&reopened(pulse("p-6"))).unwrap();
        ledger.append(&reopened(None)).unwrap();
        let resumed = LedgerEvent::Resumed { task: id.clone(), at: now(), pid: 9, pulse: pulse("p-7") };
        ledger.append(&resumed).unwrap();
        let last = ledger.get(&id).unwrap();
        let pulses: Vec<&str> = last.pulses.iter().map(|pulse| pulse.0.as_str()).collect();
        assert_eq!(pulses, ["p-1", "p-2", "p-3", "p-4", "p-5", "p-6", "p-7"]);
        assert_eq!((last.attempt(), last.pulse), (2, pulse("p-6")));
    }

    /// Lines written before decision D135 read as they did, and a line that has nothing new to
    /// say is written as before.
    #[test]
    fn ledger_lines_without_the_newer_fields_still_read() {
        let mut tasks = BTreeMap::new();
        for line in [
            r#"{"event":"created","task":"t-1","at":"x","goal":"g","prompt":"g","owner":"o","origin":"cli","parent":null,"sessionId":"s","sessionPath":null,"cwd":"/","pid":1,"pulse":"p-1"}"#,
            r#"{"event":"campaign","task":"t-1","at":"x","goal":"g-1"}"#,
            r#"{"event":"resumed","task":"t-1","at":"x","pid":2}"#,
            r#"{"event":"reopened","task":"t-1","at":"x","round":1,"prompt":"again","pid":2}"#,
        ] {
            apply(&mut tasks, event(line));
            let written = serde_json::to_string(&event(line)).unwrap();
            assert!(!written.contains("reviewPolicy") && !written.contains(r#""pulse":null"#), "{written}");
        }
        let task = &tasks[&TaskId("t-1".into())];
        assert_eq!((task.pulses.len(), task.review_policy), (1, ReviewPolicy::Immediate));
        assert_eq!((task.round, task.attempts), (1, 0));
    }

    /// A task's name is one line: its first sentence, cut at a word, CJK counting double.
    #[test]
    fn a_short_title_is_the_first_sentence_on_one_line() {
        assert_eq!(short_title("Count the files in ~/src. Then list the biggest ones."), "Count the files in src");
        assert_eq!(
            short_title("You are carrying out a task for the user.\n\nTopic: please check whether v1.5 shipped"),
            "Check whether v1.5 shipped"
        );
        let long = short_title(
            "Research the current state of the art in retrieval augmented generation for long codebases and compare",
        );
        assert!(long.ends_with('…') && long.chars().count() <= 48, "{long}");
        assert!(!long.contains("compar"), "cut at a word: {long}");
        let cjk = short_title("帮我调查一下最近三个月里所有开源的代码智能体框架的发展情况并写一份详细的报告。另外还有");
        assert!(cjk.ends_with('…') && cjk.chars().count() <= 25, "{cjk}");
        assert_eq!(short_title("Fix the importer"), "Fix the importer");
        assert_eq!(
            short_title(
                "This task was scheduled (every day at 09:00), set by lucia. Nobody is watching.\n\nrun the backup"
            ),
            "Run the backup"
        );
        assert_eq!(
            short_title("Audit the paper workspace (`/work/paper`):\n1. Inspect `main.tex`"),
            "Audit the paper workspace"
        );
        assert_eq!(short_title("对项目做一次快速盘点（只读），回答问题。\n\n请合并"), "对项目做一次快速盘点，回答问题");
        assert_eq!(
            short_title("Run a fast, strictly read-only check on `/home/me/src/NyPi`"),
            "Run a read-only check on NyPi"
        );
    }

    /// A task's brief is shown past the paragraph a coding agent's envelope opens with, as the
    /// built-in envelope still does; text that opens otherwise is whole.
    #[test]
    fn a_brief_leaves_out_the_agents_standing_paragraph() {
        let envelope = crate::prompt_book::info("worker-agy-envelope").expect("registered").builtin_text();
        let handed = envelope.replace("{{brief}}", "Topic: Fix the importer\n\nThe rows repeat.");
        assert!(handed.starts_with(AGENT_OPENING), "the envelope opens as `AGENT_OPENING` says");
        let own = own_brief(&handed);
        assert!(
            own.starts_with("Topic: Fix the importer\n\nThe rows repeat.\n\nOperating facts and boundaries:"),
            "{own}"
        );
        assert_eq!(own_brief("Count the files.\n\nDone when: listed\n"), "Count the files.\n\nDone when: listed");
        let alone = "You are carrying out a task for the user, and that is all.";
        assert_eq!(own_brief(alone), alone, "a paragraph with nothing after it is the brief");
    }

    #[test]
    fn cancellation_only_closes_the_blocked_record_the_user_saw() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("ledger.jsonl"));
        let id = created(&ledger, 0);
        let change = |state, at: &str| {
            ledger.append(&LedgerEvent::State { task: id.clone(), at: at.into(), state, note: String::new() }).unwrap()
        };
        change(TaskState::BlockedOnUser, "first");
        change(TaskState::Running, "second");
        assert!(!ledger.cancel_blocked(id.clone(), "first").unwrap());
        change(TaskState::BlockedOnUser, "third");
        assert!(!ledger.cancel_blocked(id.clone(), "first").unwrap());
        assert!(ledger.cancel_blocked(id.clone(), "third").unwrap());
        assert!(!ledger.cancel_blocked(id.clone(), "third").unwrap());
        assert_eq!(ledger.get(&id).unwrap().state, TaskState::Cancelled);
    }

    fn created(ledger: &Ledger, pid: u32) -> TaskId {
        let task = new_task_id();
        ledger
            .append(&LedgerEvent::Created {
                task: task.clone(),
                at: now(),
                goal: "count files".into(),
                prompt: "count files".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "s1".into(),
                session_path: None,
                cwd: "/".into(),
                remote: None,
                pid,
                pulse: None,
            })
            .unwrap();
        task
    }

    /// Decision D127: how a task stands is read one way for every view: a run of a live process
    /// is running, a task whose process is gone is interrupted, one that waits by design or names
    /// no process is as recorded, and this process's own tasks live.
    #[test]
    fn a_tasks_standing_is_read_one_way() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("ledger.jsonl"));
        let gone = created(&ledger, 999_999);
        let own = created(&ledger, std::process::id());
        let none = created(&ledger, 0);
        let blocked = created(&ledger, 999_999);
        for (task, state) in
            [(&gone, TaskState::Running), (&own, TaskState::Running), (&blocked, TaskState::BlockedOnUser)]
        {
            ledger.append(&LedgerEvent::State { task: task.clone(), at: now(), state, note: String::new() }).unwrap();
        }
        let tasks = ledger.load();
        let dead = |_: u32| false;
        assert_eq!(tasks[&gone].standing(dead), Standing::Interrupted);
        assert!(tasks[&gone].is_interrupted());
        assert_eq!(tasks[&gone].standing(|_| true), Standing::Running);
        assert_eq!(tasks[&own].standing(dead), Standing::Running, "this process's own run lives");
        assert_eq!(tasks[&none].standing(dead), Standing::Recorded(TaskState::Planned), "no process named yet");
        assert_eq!(tasks[&blocked].standing(dead), Standing::Recorded(TaskState::BlockedOnUser));
        assert_eq!(Standing::Interrupted.label(), "interrupted");
    }

    #[test]
    fn folds_events_and_finds_interrupted_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("tasks/ledger.jsonl"));
        // A pid that cannot exist stands for a crashed process.
        let dead = created(&ledger, i32::MAX as u32 - 1);
        let state =
            |task: &TaskId, state| LedgerEvent::State { task: task.clone(), at: now(), state, note: String::new() };
        ledger.append(&state(&dead, TaskState::Running)).unwrap();
        let tool = |task: &TaskId, id: &str| LedgerEvent::ToolStarted {
            task: task.clone(),
            at: now(),
            call_id: id.into(),
            tool: "bash".into(),
            summary: "make".into(),
        };
        ledger.append(&tool(&dead, "c1")).unwrap();
        ledger.append(&tool(&dead, "c2")).unwrap();
        ledger
            .append(&LedgerEvent::ToolFinished {
                task: dead.clone(),
                at: now(),
                call_id: "c1".into(),
                is_error: false,
                schedule: None,
            })
            .unwrap();
        let done = created(&ledger, i32::MAX as u32 - 1);
        ledger.append(&state(&done, TaskState::Done)).unwrap();
        let mine = created(&ledger, std::process::id());
        ledger.append(&state(&mine, TaskState::Running)).unwrap();
        std::fs::OpenOptions::new().append(true).open(ledger.path()).unwrap().write_all(b"{\"event\":\"sta").unwrap();

        let interrupted = ledger.interrupted("s1");
        assert_eq!(interrupted.len(), 1, "finished and live tasks are not interrupted");
        let task = &interrupted[0];
        assert_eq!(task.id, dead);
        assert_eq!(task.open_tools.iter().map(|t| t.call_id.as_str()).collect::<Vec<_>>(), ["c1", "c2"][1..]);
        ledger
            .append(&LedgerEvent::Resumed { task: dead.clone(), at: now(), pid: std::process::id(), pulse: None })
            .unwrap();
        let resumed = ledger.get(&dead).unwrap();
        assert_eq!((resumed.attempts, resumed.open_tools.len()), (2, 0));
        assert!(!resumed.is_interrupted(), "this process owns it now");
        assert!(process_alive(std::process::id()));
    }

    #[test]
    fn a_waiting_task_has_no_process_by_design_and_dispatches_count_until_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("tasks/ledger.jsonl"));
        let dead = i32::MAX as u32 - 1;
        let waiting = created(&ledger, dead);
        ledger
            .append(&LedgerEvent::Waiting {
                task: waiting.clone(),
                at: now(),
                schedules: vec!["s-1".into()],
                note: "Continuing: the build runs until 18:00".into(),
            })
            .unwrap();
        let record = ledger.get(&waiting).unwrap();
        assert_eq!((record.state, record.wake.as_slice()), (TaskState::Waiting, &["s-1".to_string()][..]));
        assert!(!record.is_interrupted() && !record.state.is_terminal());
        let done = LedgerEvent::State { task: waiting.clone(), at: now(), state: TaskState::Done, note: String::new() };
        ledger.append(&done).unwrap();
        assert!(ledger.get(&waiting).unwrap().wake.is_empty(), "a later state ends the wait");

        let lost = created(&ledger, dead);
        for _ in 0..2 {
            ledger.append(&LedgerEvent::Dispatched { task: lost.clone(), at: now() }).unwrap();
        }
        assert_eq!(ledger.get(&lost).unwrap().dispatches, 2);
        ledger
            .append(&LedgerEvent::Resumed { task: lost.clone(), at: now(), pid: std::process::id(), pulse: None })
            .unwrap();
        assert_eq!(ledger.get(&lost).unwrap().dispatches, 0, "a process took it over");
    }

    /// Decision D150: a `Waiting` line written while the ledger kept a predicate beside the ids
    /// (`on`: one schedule, a join of specialists, a race, an approval) still folds, by the ids
    /// it names; the predicate is not read, and what is written now has none.
    #[test]
    fn a_waiting_line_that_names_a_predicate_folds_by_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("tasks/ledger.jsonl"));
        let older = [
            (r#"{"type":"schedule","id":"s-1"}"#, vec!["s-1"]),
            (
                r#"{"type":"allOf","tokens":[{"kind":"delegation","id":"d-1"},{"kind":"task","id":"t-9"}]}"#,
                vec!["d-1", "t-9"],
            ),
            (r#"{"type":"anyOf","tokens":[{"kind":"delegation","id":"d-1"}]}"#, vec!["d-1"]),
            (r#"{"type":"approval","id":"a1"}"#, vec!["a1"]),
            (r#"{"type":"somethingLater","with":[1,2]}"#, vec!["s-2"]),
        ];
        for (on, ids) in older {
            let task = created(&ledger, i32::MAX as u32 - 1);
            let line = serde_json::json!({
                "event": "waiting", "task": task.0, "at": now(), "schedules": ids, "note": "Continuing: later",
                "on": serde_json::from_str::<serde_json::Value>(on).unwrap(),
            });
            crate::jsonl::append(ledger.path(), &line).unwrap();
            let record = ledger.get(&task).unwrap();
            assert_eq!(record.state, TaskState::Waiting, "{on}");
            assert_eq!(record.wake, ids, "{on}");
            assert_eq!(record.note, "Continuing: later");
        }
        assert_eq!(ledger.load().len(), 5, "no line was dropped for what it carries");

        let written = serde_json::to_value(LedgerEvent::Waiting {
            task: TaskId("t-1".into()),
            at: now(),
            schedules: vec!["s-1".into()],
            note: String::new(),
        })
        .unwrap();
        assert!(written.get("on").is_none(), "{written}");
    }

    /// Decision D151: `nypi rate` is gone, and the verdicts it wrote are still in the ledgers of
    /// the homes that used it. Such a line reads, whatever it says, and changes nothing: the
    /// task's state and its heartbeat stay where the work left them, the lines after it fold as
    /// before, and a verdict on a task the ledger does not know makes no task.
    #[test]
    fn a_ledger_that_holds_verdicts_folds_as_it_did() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks/ledger.jsonl");
        let ledger = Ledger::new(path.clone());
        let task = created(&ledger, std::process::id());
        let done = LedgerEvent::State { task: task.clone(), at: now(), state: TaskState::Done, note: "Done: x".into() };
        ledger.append(&done).unwrap();
        let before = ledger.get(&task).unwrap();
        assert_eq!(before.state, TaskState::Done);

        // As `nypi rate` wrote them, with a verdict nobody defined then or since among them.
        let rated = |task: &str, verdict: &str, note: &str| {
            let at = "2026-11-10T10:00:00+00:00";
            format!(
                "{}\n",
                serde_json::json!({ "event": "rated", "task": task, "at": at, "verdict": verdict, "note": note })
            )
        };
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        for line in [
            rated(&task.0, "good", ""),
            rated(&task.0, "wrong", "the file was never written"),
            rated(&task.0, "superb", ""),
            rated("t-nobody", "good", ""),
        ] {
            std::io::Write::write_all(&mut file, line.as_bytes()).unwrap();
        }
        let titled = LedgerEvent::Titled { task: task.clone(), at: now(), title: "Book the room".into() };
        ledger.append(&titled).unwrap();

        // Read by a ledger that never saw the file, as a process started after the update does.
        let after = Ledger::new(path.clone()).load();
        assert_eq!(after.len(), 1, "a verdict on an unknown task makes no task");
        let after = &after[&task];
        assert_eq!(
            (after.state, &after.heartbeat_at, &after.note),
            (TaskState::Done, &before.heartbeat_at, &before.note)
        );
        assert_eq!(after.title.as_deref(), Some("Book the room"), "the lines after a verdict still fold");
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.contains(r#""verdict":"wrong""#) && kept.contains("the file was never written"), "{kept}");
    }

    #[test]
    fn a_write_torn_inside_a_character_costs_one_line_not_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("tasks/ledger.jsonl"));
        let first = created(&ledger, std::process::id());
        // A crash mid-write, cut inside a multibyte character of a Chinese prompt.
        let torn = b"{\"event\":\"created\",\"task\":\"t-x\",\"goal\":\"\xe6\x8a";
        std::fs::OpenOptions::new().append(true).open(ledger.path()).unwrap().write_all(torn).unwrap();
        let second = created(&ledger, std::process::id());
        let ids: Vec<TaskId> = ledger.load().into_keys().collect();
        assert_eq!(ids.len(), 2, "the torn line is skipped; the tasks around it survive");
        assert!(ids.contains(&first) && ids.contains(&second));
    }

    #[test]
    fn a_long_ledger_is_read_once_and_then_only_what_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("ledger.jsonl"));
        // A few months of use: tasks, and a heartbeat every half minute while each ran.
        let mut lines = String::new();
        let mut ids = Vec::new();
        for n in 0..400 {
            let task = TaskId(format!("t-{n:05}"));
            let created = LedgerEvent::Created {
                task: task.clone(),
                at: now(),
                goal: "build the report".into(),
                prompt: "build the report, with the numbers from last week".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "s".into(),
                session_path: None,
                cwd: "/".into(),
                remote: None,
                pid: std::process::id(),
                pulse: None,
            };
            lines.push_str(&serde_json::to_string(&created).unwrap());
            lines.push('\n');
            for _ in 0..40 {
                lines.push_str(
                    &serde_json::to_string(&LedgerEvent::Heartbeat { task: task.clone(), at: now() }).unwrap(),
                );
                lines.push('\n');
            }
            ids.push(task);
        }
        std::fs::write(ledger.path(), &lines).unwrap();

        let started = std::time::Instant::now();
        assert_eq!(ledger.read(|tasks| tasks.len()), 400);
        let first = started.elapsed();
        let started = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(ledger.read(|tasks| tasks.len()), 400);
        }
        let later = started.elapsed() / 100;
        // What another process appends (to the same file, past this process's fold) is taken in
        // by the next look.
        let done = LedgerEvent::State { task: ids[7].clone(), at: now(), state: TaskState::Done, note: "built".into() };
        crate::jsonl::append(ledger.path(), &done).unwrap();
        assert_eq!(ledger.get(&ids[7]).unwrap().state, TaskState::Done);
        assert_eq!(ledger.get(&ids[8]).unwrap().state, TaskState::Planned);
        eprintln!("16,400 events: first read {first:?}, each later read {later:?}");
        assert!(later * 20 < first, "a later read does not read the file again: {later:?} against {first:?}");
    }

    /// A snapshot is shared by every reader while the log stands, a reader that holds one keeps
    /// what it read while events arrive, and a log replaced by another or cut short is folded again
    /// from its start (decision D157).
    #[test]
    fn a_snapshot_is_shared_until_the_log_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks/ledger.jsonl");
        let ledger = Ledger::new(path.clone());
        let first = created(&ledger, std::process::id());
        let (one, two) = (ledger.snapshot(), Ledger::new(path.clone()).snapshot());
        assert!(Arc::ptr_eq(&one, &two), "an unchanged log is one snapshot, never a copy");

        let second = created(&ledger, std::process::id());
        let three = ledger.snapshot();
        assert_eq!((one.len(), three.len()), (1, 2), "what was read stays as it was read");
        assert!(three.contains_key(&first) && three.contains_key(&second));

        // Another log written whole and renamed into place, as a restored copy is.
        let draft = dir.path().join("draft");
        let only = |id: &str| {
            format!(
                "{}\n",
                serde_json::json!({ "event": "created", "task": id, "at": now(), "goal": "g", "prompt": "g",
                    "owner": "lucia", "origin": "cli", "parent": null, "sessionId": "s", "sessionPath": null,
                    "cwd": "/", "pid": 1, "pulse": null })
            )
        };
        std::fs::write(&draft, only("t-restored")).unwrap();
        std::fs::rename(&draft, &path).unwrap();
        let restored = ledger.snapshot();
        assert_eq!(restored.keys().map(|id| id.0.as_str()).collect::<Vec<_>>(), ["t-restored"]);

        std::fs::write(&path, "").unwrap();
        assert!(ledger.snapshot().is_empty(), "a log cut short is read again from its start");
    }

    /// A process that takes a planned or stalled round over makes it run again: its standing
    /// reads Running in that process, and the watchdog's dispatch and any wait are spent. A
    /// settled task is never revived by an older ledger's `Resumed` line.
    #[test]
    fn a_resumed_task_runs_again_and_its_dispatch_and_wait_are_spent() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path().join("tasks/ledger.jsonl"));
        let dead = i32::MAX as u32 - 1;
        let resume = |task: &TaskId| {
            ledger
                .append(&LedgerEvent::Resumed { task: task.clone(), at: now(), pid: std::process::id(), pulse: None })
                .unwrap();
        };
        let state =
            |task: &TaskId, state| LedgerEvent::State { task: task.clone(), at: now(), state, note: String::new() };
        let stalled = created(&ledger, dead);
        let planned = created(&ledger, dead);
        ledger.append(&state(&stalled, TaskState::Stalled)).unwrap();
        for task in [&stalled, &planned] {
            ledger.append(&LedgerEvent::Dispatched { task: task.clone(), at: now() }).unwrap();
        }
        // A wait left on the record by an older line is spent with the takeover too.
        let mut tasks = ledger.load();
        tasks.get_mut(&stalled).unwrap().wake = vec!["s-1".into()];
        let mut folded = tasks.clone();
        apply(&mut folded, LedgerEvent::Resumed { task: stalled.clone(), at: now(), pid: 1, pulse: None });
        assert!(folded[&stalled].wake.is_empty());
        assert_eq!(ledger.get(&planned).unwrap().state, TaskState::Planned);
        for task in [&stalled, &planned] {
            assert!(ledger.get(task).unwrap().dispatched_at.is_some());
            resume(task);
            let record = ledger.get(task).unwrap();
            assert_eq!(record.state, TaskState::Running, "{task}");
            assert_eq!(record.standing(process_alive), Standing::Running, "{task}");
            assert_eq!((record.dispatched_at.as_deref(), record.wake.len()), (None, 0), "{task}");
            assert!(!record.is_interrupted());
        }
        let done = created(&ledger, dead);
        ledger.append(&state(&done, TaskState::Cancelled)).unwrap();
        resume(&done);
        assert_eq!(ledger.get(&done).unwrap().state, TaskState::Cancelled, "a settled task stays settled");
    }
}
