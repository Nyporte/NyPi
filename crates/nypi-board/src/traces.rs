//! Causal traces (decision D107) as the board draws them: spans on one clock with what is in
//! flight now laid over them. Read-only. Which turn, activation, and task belong to which trace,
//! and in what order, is the read model's (decision D121, `nypi_core::read_model::traces`): the
//! board, `inspect_system`, and `nypi trace` follow the same graph, keyed by the `trace_id` the
//! planes write, and the board only turns it into spans.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    ApprovalDecision, Busy, ChatTurn, OriginKind, Plane, PlaneLive, SpanKind, SpanLabel, SpanPayload, Step, ToolStatus,
    TraceDetail, TraceList, TraceOrigin, TraceSpan, TraceStatus, TraceSummary, TurnOrigin, known_tag, read_tag,
};
use nypi_core::config::Paths;
use nypi_core::ledger::{self, Standing, TaskRecord, TaskState};
use nypi_core::principal::ActivationEvent;
use nypi_core::read_model::activations::Act;
pub(super) use nypi_core::read_model::audit::ms_of;
use nypi_core::read_model::audit::{AuditScan, HarnessNote, Note};
use nypi_core::read_model::story::LEAD;
use nypi_core::read_model::traces::{self as model, Graph, Node, Store, Work, assign, turn_end, turn_start};
use nypi_core::read_model::{Inputs, ReadCache, Usage};

use super::story::{self, Known};

/// A trace longer than this from start to end is `slow`.
const SLOW_MS: i64 = 30_000;
/// A trace whose cache hit is under this is `low_cache`.
const LOW_CACHE_PCT: f64 = 50.0;
/// A tool's output, as the inspector shows it.
const OUTPUT_CHARS: usize = 4000;
/// How far back `/api/trace/:id` reads, at most.
const DETAIL_DAYS: i64 = 30;

/// Traces `/api/traces` sends at most, whatever was asked (decision D135): the page asks for 200
/// more at a time.
pub const TRACES_SHOWN: usize = 2000;

/// The traces `?origin=` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginAsked {
    /// `autonomous`: everything no user turn began.
    Autonomous,
    /// One origin by its tag (`dmn`, `schedule`); None for a tag that names none, which no trace
    /// has.
    Is(Option<TraceOrigin>),
}

/// What `/api/traces` was asked for. An origin or a status is named by its tag on the wire, as an
/// address kept from before the tags were typed names it (decision D148).
#[derive(Clone, Debug, Default)]
pub struct TraceQuery {
    pub hours: u32,
    pub q: Option<String>,
    pub origin: Option<OriginAsked>,
    /// `Some(None)` for a tag that names no status, which no trace has.
    pub status: Option<Option<TraceStatus>>,
    pub anomaly: Option<String>,
    pub turn: Option<String>,
    pub limit: usize,
}

impl TraceQuery {
    pub fn from_query(query: &str) -> TraceQuery {
        let get = |key: &str| {
            super::web::pairs(query).into_iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
        };
        TraceQuery {
            hours: get("hours").and_then(|n| n.parse().ok()).unwrap_or(72),
            q: get("q"),
            origin: get("origin").map(|tag| match tag.as_str() {
                "autonomous" => OriginAsked::Autonomous,
                tag => OriginAsked::Is(known_tag(tag)),
            }),
            status: get("status").map(|tag| known_tag(&tag)),
            anomaly: get("anomaly"),
            turn: get("turn"),
            limit: get("limit").and_then(|n| n.parse().ok()).unwrap_or(120).clamp(1, TRACES_SHOWN),
        }
    }

    fn admits(&self, summary: &TraceSummary, text: &str) -> bool {
        let q = self.q.as_ref().is_none_or(|q| text.contains(&q.to_lowercase()));
        let origin = self.origin.is_none_or(|origin| match origin {
            OriginAsked::Autonomous => summary.origin != TraceOrigin::User,
            OriginAsked::Is(origin) => origin == Some(summary.origin),
        });
        let status = self.status.is_none_or(|status| status == Some(summary.status));
        let turn = self.turn.as_ref().is_none_or(|turn| summary.turn_ids.contains(turn));
        let anomaly = self.anomaly.as_ref().is_none_or(|anomaly| match anomaly.as_str() {
            "error" => summary.has_error || summary.status == TraceStatus::Error,
            "retry" => summary.has_retry,
            "slow" => summary.slow,
            "low_cache" | "lowCache" => summary.cache_hit_pct.is_some_and(|pct| pct < LOW_CACHE_PCT),
            "unchecked" => summary.unchecked_change,
            "running" => summary.status == TraceStatus::Running,
            _ => true,
        });
        q && origin && status && turn && anomaly
    }
}

/// `/api/traces`: the traces with anything in the last `hours`, newest first.
pub fn list(reads: &ReadCache, paths: &Paths, ask: &TraceQuery, live: &[PlaneLive]) -> std::io::Result<TraceList> {
    let now = Utc::now().timestamp_millis();
    let cutoff = now - i64::from(ask.hours.clamp(1, 24 * 90)) * 3_600_000;
    let store = Store::open(reads, paths, now)?;
    let audit = reads.audit_scan(&paths.audit(), now, cutoff)?;
    let unread = nypi_vault::secrets::SecretScrubber::default();
    let built = Built::new(reads, &store, &audit, &unread, Graph::new(&store, cutoff), live, false);
    let mut traces: Vec<(TraceSummary, String)> = built
        .traces()
        .into_iter()
        .filter(|trace| trace.end >= cutoff)
        .map(|trace| (trace.summary, trace.text))
        .collect();
    // A turn whose record is written already is its trace; the flight still ending adds nothing.
    let stored: HashSet<String> = traces.iter().map(|(summary, _)| summary.id.clone()).collect();
    traces.extend(
        built
            .live_traces()
            .into_iter()
            .filter(|trace| !stored.contains(&trace.summary.id))
            .map(|trace| (trace.summary, trace.text)),
    );
    traces.retain(|(summary, text)| ask.admits(summary, text));
    traces.sort_by(|a, b| b.0.started_at.cmp(&a.0.started_at));
    let total = traces.len() as u32;
    traces.truncate(ask.limit.max(1));
    Ok(TraceList { traces: traces.into_iter().map(|(summary, _)| summary).collect(), total })
}

/// The summaries of the traces that `ids` (turns, activations, tasks) are in, and of the turn in
/// flight, as `list` gives them over `hours` (decision D127): what the trace feed reads when a
/// plane says which records it wrote, instead of every trace of the window.
pub fn summaries_of(
    reads: &ReadCache,
    paths: &Paths,
    hours: u32,
    ids: &HashSet<String>,
    live: &[PlaneLive],
) -> std::io::Result<Vec<TraceSummary>> {
    let now = Utc::now().timestamp_millis();
    let cutoff = now - i64::from(hours.clamp(1, 24 * 90)) * 3_600_000;
    let store = Store::open(reads, paths, now)?;
    let audit = reads.audit_scan(&paths.audit(), now, cutoff)?;
    let unread = nypi_vault::secrets::SecretScrubber::default();
    let built =
        Built::new(reads, &store, &audit, &unread, Graph::for_ids(&store, ids.iter().cloned(), cutoff), live, false);
    let mut roots: Vec<Node> = Vec::new();
    for id in ids {
        if let Some(node) = store.node_of(id) {
            let root = store.root_of(&node);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    let mut summaries: Vec<TraceSummary> = roots
        .iter()
        .filter_map(|root| built.trace(root))
        .filter(|trace| trace.end >= cutoff)
        .map(|trace| trace.summary)
        .collect();
    let stored: HashSet<String> = summaries.iter().map(|summary| summary.id.clone()).collect();
    summaries.extend(
        built.live_traces().into_iter().map(|trace| trace.summary).filter(|summary| !stored.contains(&summary.id)),
    );
    Ok(summaries)
}

/// `/api/trace/:id`: the trace `id` names, or the one a turn, activation, or task of it is in.
pub fn detail(
    reads: &ReadCache,
    paths: &Paths,
    id: &str,
    live: &[PlaneLive],
    secrets: &nypi_vault::secrets::SecretScrubber,
) -> std::io::Result<Option<TraceDetail>> {
    let now = Utc::now().timestamp_millis();
    let floor = now - DETAIL_DAYS * 86_400_000;
    let store = Store::open(reads, paths, now)?;
    // Read from before the trace the thing named is in began, so every task of it is whole; the
    // audit log once, for the spans and for every task's story.
    let root = store.node_of(id).map(|node| store.root_of(&node));
    let began = root.as_ref().map(|root| store.start(root) - LEAD.num_milliseconds());
    let from = began.unwrap_or(now - 7 * 86_400_000).max(floor);
    let days = ((now - from).max(0) / 86_400_000) as usize + 2;
    let mut inputs = Inputs::default();
    nypi_core::audit_log::audit_files(&paths.audit(), 1)?.into_iter().for_each(|file| inputs.read(file));
    // Whole records, as the spans and stories read them, but only from the trace's start on.
    let records = reads.load_window(&paths.audit(), days, &rfc(from), nypi_core::read_model::audit::parse)?;
    let audit = nypi_core::read_model::audit::scan(&records, from);
    let known = Known { records: &records, from, tasks: &store.tasks, inputs: &inputs };
    let built = Built {
        known: Some(known),
        ..Built::new(reads, &store, &audit, secrets, Graph::for_ids(&store, [id.to_string()], from), live, true)
    };
    let stored = root.and_then(|root| built.trace(&root));
    let trace = stored.or_else(|| built.live_traces().into_iter().find(|trace| trace.summary.id == id));
    Ok(trace.map(|trace| TraceDetail { summary: trace.summary, spans: trace.spans }))
}

/// Put each turn's trace on it, for the conversation's trace cards.
pub fn attach(reads: &ReadCache, paths: &Paths, turns: &mut [ChatTurn]) -> std::io::Result<()> {
    if turns.is_empty() {
        return Ok(());
    }
    let store = Store::open(reads, paths, Utc::now().timestamp_millis())?;
    for turn in turns.iter_mut() {
        turn.trace_id = store.trace_of(&turn.turn_id);
    }
    Ok(())
}

/// The trace of tasks and activations, for the Brain view's links. Built once, asked many times.
pub(super) struct Roots<'p>(Store<'p>);

impl<'p> Roots<'p> {
    pub(super) fn open(reads: &'p ReadCache, paths: &'p Paths) -> std::io::Result<Roots<'p>> {
        Ok(Roots(Store::open(reads, paths, Utc::now().timestamp_millis())?))
    }

    pub(super) fn idle_near(&self, at: i64, slack: i64) -> Option<String> {
        self.0.idle_near(at, slack).and_then(|id| self.of_activation(id))
    }

    pub(super) fn of_task(&self, id: &str) -> Option<String> {
        let node = Node::Task(id.to_string());
        self.0.task(id).is_some().then(|| self.0.trace_id(&self.0.root_of(&node)))
    }

    pub(super) fn of_activation(&self, id: &str) -> Option<String> {
        let node = Node::Act(id.to_string());
        self.0.act(id).map(|_| self.0.trace_id(&self.0.root_of(&node)))
    }
}

// ---------------------------------------------------------------------------------------------
// Times.

pub(super) fn rfc(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339()
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    format!("{}…", text.chars().take(limit).collect::<String>())
}

fn one_line(text: &str, limit: usize) -> String {
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), limit)
}

/// A tool call's span, named by the tool and its arguments in brief.
fn tool_label(name: &str, summary: &str) -> SpanLabel {
    SpanLabel::Tool { name: name.to_string(), summary: one_line(summary, 80) }
}

/// The words of a label that `?q=` finds it by: what somebody wrote, and the names and ids in it.
/// The words the page puts around them are the page's, in the page's language, and are not here.
fn searchable(label: &SpanLabel) -> String {
    let topic = |topic: &nypi_board_proto::Topic| -> Vec<String> {
        use nypi_board_proto::Topic;
        match topic {
            Topic::Said { text } => vec![text.clone()],
            Topic::Review { task, name, .. } => vec![task.clone(), name.clone()],
            Topic::ReviewBatch { tasks, goal } => tasks.iter().cloned().chain(goal.clone()).collect(),
            Topic::Material { note } => vec![note.clone()],
            Topic::Schedule { text } => vec![text.clone()],
            Topic::GlobalReview { .. } => Vec::new(),
        }
    };
    let words: Vec<String> = match label {
        SpanLabel::Said { text } => vec![text.clone()],
        SpanLabel::Activation { topic: about, .. } => topic(about),
        SpanLabel::Model { tools, .. } => tools.clone(),
        SpanLabel::Tool { name, summary } => vec![name.clone(), summary.clone()],
        SpanLabel::Review { sent_back } => sent_back.clone(),
        SpanLabel::ReviewedWith { activation } => vec![activation.clone()],
        SpanLabel::Approval { tool } => vec![tool.clone()],
        SpanLabel::Delivery { headline } => vec![headline.clone()],
        SpanLabel::Turn { .. }
        | SpanLabel::Briefing { .. }
        | SpanLabel::Evidence { .. }
        | SpanLabel::Retry { .. }
        | SpanLabel::GaveUp { .. }
        | SpanLabel::Compaction { .. } => Vec::new(),
    };
    words.join(" ").to_lowercase()
}

// ---------------------------------------------------------------------------------------------
// Building the traces.

/// One trace, built.
struct Trace {
    summary: TraceSummary,
    spans: Vec<TraceSpan>,
    /// Every label, lowercased, for `?q=`.
    text: String,
    end: i64,
}

/// A span with its times as they are, before they are made relative to the trace's start.
#[derive(Clone)]
struct Draft {
    start: i64,
    end: i64,
    span: TraceSpan,
}

/// A finished activation's compact list rows contain no raw event payloads. Changes in
/// its journal position, the journal generation or its parent invalidate the projection.
#[derive(Clone)]
struct ClosedRows {
    generation: Arc<()>,
    position: usize,
    activation: Draft,
    steps: Vec<Draft>,
    sent_back: Vec<String>,
}

/// Whether a flight is under way: one that ended is kept a moment with its step idle.
fn flying(flight: &PlaneLive) -> bool {
    flight.step != Step::Idle
}

/// Where a trace began (`read_model::traces::TraceOrigin`), on the wire.
fn origin(origin: model::TraceOrigin) -> TraceOrigin {
    match origin {
        model::TraceOrigin::User => TraceOrigin::User,
        model::TraceOrigin::Schedule => TraceOrigin::Schedule,
        model::TraceOrigin::Webhook => TraceOrigin::Webhook,
        model::TraceOrigin::Dmn => TraceOrigin::Dmn,
        model::TraceOrigin::Direct => TraceOrigin::Direct,
    }
}

/// Chat's turn under way for the user, and the id of the trace it is shown as until its record
/// is written: under the trace id that record will carry (decision D127), so the trace in flight
/// becomes the settled one in place; a flight of a board before D127 has none.
fn live_user_turn(live: &[PlaneLive]) -> Option<(&PlaneLive, String)> {
    let live = live
        .iter()
        .find(|flight| flight.plane == Plane::Chat && flying(flight) && flight.origin_kind == OriginKind::UserSay)?;
    let id = match &live.trace_id {
        Some(trace) => trace.clone(),
        None => format!("live-{}", live.id),
    }
    .chars()
    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
    .collect();
    Some((live, id))
}

/// The ids of the traces that only `live` makes (chat's turn for the user in flight), for the
/// trace feed to tell when one went without becoming a record.
pub fn live_trace_ids(live: &[PlaneLive]) -> HashSet<String> {
    live_user_turn(live).map(|(_, id)| id).into_iter().collect()
}

struct Built<'s, 'p> {
    reads: &'s ReadCache,
    store: &'s Store<'p>,
    audit: &'s AuditScan,
    /// The secrets as the store read when the answer began, for the tasks' stories.
    secrets: &'s nypi_vault::secrets::SecretScrubber,
    /// The records the answer read, for the tasks' stories (a trace's detail).
    known: Option<Known<'s>>,
    work: HashMap<String, Work>,
    graph: Graph,
    full: bool,
    /// Tasks a worker's flight is in now, by a tool call it is carrying out.
    flying_tasks: HashSet<String>,
    flying_calls: HashSet<String>,
    live: Vec<PlaneLive>,
    closed: Arc<Mutex<HashMap<String, ClosedRows>>>,
    sent_back: RefCell<HashMap<String, Vec<String>>>,
    /// Done tasks that changed a file nothing checked afterwards.
    unchecked: RefCell<HashMap<String, bool>>,
}

impl<'s, 'p> Built<'s, 'p> {
    fn new(
        reads: &'s ReadCache,
        store: &'s Store<'p>,
        audit: &'s AuditScan,
        secrets: &'s nypi_vault::secrets::SecretScrubber,
        graph: Graph,
        live: &[PlaneLive],
        full: bool,
    ) -> Self {
        let work = assign(audit, store);
        let workers = live.iter().filter(|flight| flight.plane == Plane::Worker);
        let mut flying_calls = HashSet::new();
        let mut flying_tasks = HashSet::new();
        // A run's flight names its task (decision D127): nothing is matched by its tool calls.
        for flight in workers {
            flying_calls.extend(
                flight.tools.iter().filter(|tool| tool.status == ToolStatus::Running).map(|tool| tool.call_id.clone()),
            );
            flying_tasks.extend(flight.task_id.clone());
        }
        Built {
            reads,
            store,
            audit,
            secrets,
            known: None,
            work,
            graph,
            full,
            flying_tasks,
            flying_calls,
            live: live.to_vec(),
            // One projection per UTC day bounds retention across months of daemon uptime.
            closed: reads
                .view(&store.paths.home, "closed-activation-spans", &(store.now / 86_400_000).to_string(), |_| {
                    Some(Arc::new(Mutex::new(HashMap::new())))
                })
                .expect("always initialized"),
            sent_back: RefCell::default(),
            unchecked: RefCell::default(),
        }
    }

    fn traces(&self) -> Vec<Trace> {
        self.graph.roots.iter().filter_map(|root| self.trace(root)).collect()
    }

    fn live_of(&self, plane: Plane) -> Option<&PlaneLive> {
        self.live.iter().find(|flight| flight.plane == plane && flying(flight))
    }

    fn act_running(&self, act: &Act) -> bool {
        act.finished.is_none()
            && (self.store.alive.contains(&act.id)
                || self.live_of(Plane::Principal).is_some_and(|live| live.id == act.id))
    }

    /// How a task's span stands, from the one reading every view shares (`TaskRecord::standing`,
    /// decision D127), with a run in flight counted as running whatever the ledger says yet.
    fn task_status(&self, task: &TaskRecord) -> TraceStatus {
        if self.flying_tasks.contains(&task.id.0) {
            return TraceStatus::Running;
        }
        match task.standing(ledger::process_alive) {
            Standing::Running => TraceStatus::Running,
            Standing::Interrupted => TraceStatus::Interrupted,
            Standing::Recorded(TaskState::Done) => TraceStatus::Ok,
            Standing::Recorded(TaskState::Failed | TaskState::Stalled) => TraceStatus::Error,
            Standing::Recorded(TaskState::BlockedOnUser | TaskState::Waiting | TaskState::Planned) => {
                TraceStatus::Waiting
            }
            Standing::Recorded(TaskState::Cancelled | TaskState::Running) => TraceStatus::Cancelled,
        }
    }

    fn unchecked_change(&self, task: &TaskRecord) -> bool {
        if task.state != TaskState::Done {
            return false;
        }
        if let Some(known) = self.unchecked.borrow().get(&task.id.0) {
            return *known;
        }
        let unchecked = nypi_core::evidence::unchecked_change(self.reads, task);
        self.unchecked.borrow_mut().insert(task.id.0.clone(), unchecked);
        unchecked
    }

    fn trace(&self, root: &Node) -> Option<Trace> {
        let mut drafts: Vec<Draft> = Vec::new();
        let mut seen = HashSet::new();
        self.emit(root, None, 0, &mut drafts, &mut seen);
        if drafts.is_empty() {
            return None;
        }
        let root_turn = match root {
            Node::Turn(index) => Some(self.store.turns[*index].turn_id.clone()),
            _ => None,
        };
        Some(self.finish(self.store.trace_id(root), origin(self.store.origin(root)), drafts, root_turn))
    }

    fn span(
        &self,
        id: String,
        parent: Option<&str>,
        depth: u32,
        plane: Plane,
        kind: SpanKind,
        label: SpanLabel,
    ) -> TraceSpan {
        TraceSpan {
            id,
            parent_id: parent.map(str::to_string),
            depth,
            plane,
            kind,
            label,
            status: TraceStatus::Ok,
            ..Default::default()
        }
    }

    fn emit(&self, node: &Node, parent: Option<&str>, depth: u32, out: &mut Vec<Draft>, seen: &mut HashSet<Node>) {
        if !seen.insert(node.clone()) {
            return;
        }
        // What the node itself adds: its span, and the steps of its own (tools, model calls).
        let (own, mut steps) = match node {
            Node::Turn(index) => self.turn_span(*index, parent, depth),
            Node::Act(id) => match self.activation_rows(id, parent, depth) {
                Some(rows) => rows,
                None => return,
            },
            Node::Task(id) => match self.store.task(id) {
                Some(task) => self.task_span(task, parent, depth),
                None => return,
            },
        };
        let own_id = own.span.id.clone();
        out.push(own);
        // Its steps and the nodes under it, in the order they began.
        enum Next<'a> {
            Step(Box<Draft>),
            Node(&'a Node),
        }
        let mut next: Vec<(i64, Next)> =
            steps.drain(..).map(|draft| (draft.start, Next::Step(Box::new(draft)))).collect();
        for child in self.graph.children.get(node).into_iter().flatten() {
            next.push((self.store.start(child), Next::Node(child)));
        }
        next.sort_by_key(|(start, _)| *start);
        for (_, item) in next {
            match item {
                Next::Step(draft) => out.push(*draft),
                Next::Node(child) => {
                    // A direct task's answer sits under its task through a span of its own.
                    if let Node::Turn(index) = child
                        && let Some(delivery) = self.store.delivery(*index)
                    {
                        let delivery = self.delivery_span(*index, delivery.line, &own_id, depth + 1);
                        let delivery_id = delivery.span.id.clone();
                        out.push(delivery);
                        self.emit(child, Some(&delivery_id), depth + 2, out, seen);
                    } else {
                        self.emit(child, Some(&own_id), depth + 1, out, seen);
                    }
                }
            }
        }
        // A running stimulus turn of this activation's, not yet in the log.
        if let Node::Act(id) = node
            && let Some(live) = self.live_turn_for(id)
        {
            let start = ms_of(&live.started_at).unwrap_or(self.store.now);
            let mut span = self.span(
                format!("live:{}", live.id),
                Some(&own_id),
                depth + 1,
                Plane::Chat,
                SpanKind::Turn,
                SpanLabel::Turn { origin: TurnOrigin::PrincipalStimulus, live: true },
            );
            span.status = TraceStatus::Running;
            span.model = live.model.clone();
            if self.full {
                span.detail = SpanPayload::Chat {
                    origin: TurnOrigin::PrincipalStimulus,
                    focus: None,
                    user_text: None,
                    stimulus: None,
                    recalled_memories: Vec::new(),
                    thinking: live.thinking.clone(),
                    tool_calls: Vec::new(),
                    signals: Vec::new(),
                    reply_text: live.text.clone(),
                    skipped: false,
                };
            }
            out.push(Draft { start, end: self.store.now, span });
        }
    }

    /// Chat's flight, when it answers a stimulus of activation `id`'s and its turn is not in the
    /// log yet. Told by what the flight says it is (decision D127: its kind and its activation),
    /// never by the words of its origin, which two stimuli may share.
    fn live_turn_for(&self, id: &str) -> Option<&PlaneLive> {
        let live = self.live_of(Plane::Chat).filter(|live| {
            live.origin_kind == OriginKind::PrincipalStimulus && live.activation_id.as_deref() == Some(id)
        })?;
        let answered = live.turn_id.as_deref().is_some_and(|turn| self.store.node_of(turn).is_some());
        (!answered).then_some(live)
    }

    fn turn_span(&self, index: usize, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let turn = &self.store.turns[index];
        let (start, end) = (turn_start(turn), turn_end(turn));
        let label = match (&turn.user_text, &turn.stimulus) {
            (Some(text), _) => SpanLabel::Said { text: one_line(text, 120) },
            (None, Some(stimulus)) => SpanLabel::Said { text: one_line(&stimulus.headline, 120) },
            _ => SpanLabel::Turn { origin: read_tag(&turn.origin), live: false },
        };
        let id = format!("turn:{}", turn.turn_id);
        let mut span = self.span(id.clone(), parent, depth, Plane::Chat, SpanKind::Turn, label);
        span.at = rfc(start);
        span.model = turn.model.clone();
        span.cost = turn.cost;
        span.input_tokens = turn.input_tokens;
        span.cache_read_tokens = turn.cache_read_tokens;
        span.cache_write_tokens = turn.cache_write_tokens;
        span.output_tokens = turn.output_tokens;
        span.ref_id = Some(turn.turn_id.clone());
        if self.full {
            let view = super::planes::chat_turn(turn);
            span.detail = SpanPayload::Chat {
                origin: view.origin,
                focus: view.focus,
                user_text: view.user_text,
                stimulus: view.stimulus,
                recalled_memories: view.recalled_memories,
                thinking: view.thinking,
                tool_calls: view.tool_calls,
                signals: view.signals,
                reply_text: view.reply_text,
                skipped: view.skipped,
            };
        }
        // Chat's lookups have no times of their own in the log: laid end to end from the start.
        let mut steps = Vec::new();
        let mut cursor = start;
        for (n, call) in turn.tool_calls.iter().enumerate() {
            let label = tool_label(&call.name, &nypi_core::flight::argument_summary(&call.arguments));
            let mut tool = self.span(format!("{id}/tool{n}"), Some(&id), depth + 1, Plane::Chat, SpanKind::Tool, label);
            tool.is_error = call.is_error || call.timed_out;
            tool.status = if tool.is_error { TraceStatus::Error } else { TraceStatus::Ok };
            if self.full {
                tool.detail = SpanPayload::Tool {
                    name: call.name.clone(),
                    arguments: serde_json::to_string_pretty(&call.arguments).unwrap_or_default(),
                    output: clip(&call.output_excerpt, OUTPUT_CHARS),
                    is_error: call.is_error,
                    timed_out: call.timed_out,
                    device: None,
                };
            }
            let finish = (cursor + call.duration_ms as i64).min(end.max(cursor));
            tool.at = rfc(cursor);
            steps.push(Draft { start: cursor, end: finish, span: tool });
            cursor = finish;
        }
        (Draft { start, end, span }, steps)
    }

    /// The step under way of a running activation or task, open from `from` to now: the tools
    /// its live flight shows running that have no result yet, or else the model call it waits
    /// on (`call`, its number in an activation, with whether the flight thinks or writes, when
    /// there is one).
    #[allow(clippy::too_many_arguments)]
    fn in_flight(
        &self,
        id: &str,
        depth: u32,
        plane: Plane,
        live: Option<&PlaneLive>,
        done: &HashSet<&str>,
        from: i64,
        call: Option<u32>,
    ) -> Vec<Draft> {
        let now = self.store.now.max(from);
        let tools: Vec<Draft> = live
            .into_iter()
            .flat_map(|live| live.tools.iter())
            .filter(|tool| tool.status == ToolStatus::Running && !done.contains(tool.call_id.as_str()))
            .map(|tool| {
                let label = tool_label(&tool.name, &tool.summary);
                let mut span =
                    self.span(format!("{id}/tool:{}", tool.call_id), Some(id), depth, plane, SpanKind::Tool, label);
                span.status = TraceStatus::Running;
                span.at = rfc(from);
                span.ref_id = Some(tool.call_id.clone());
                Draft { start: from, end: now, span }
            })
            .collect();
        if !tools.is_empty() {
            return tools;
        }
        let busy = match live.map(|live| &live.step) {
            Some(Step::Thinking { .. }) => Some(Busy::Thinking),
            Some(Step::Writing { .. }) => Some(Busy::Writing),
            _ => None,
        };
        let label = SpanLabel::Model { call, tools: Vec::new(), now: busy };
        let mut span = self.span(format!("{id}/now"), Some(id), depth, plane, SpanKind::Model, label);
        span.status = TraceStatus::Running;
        span.at = rfc(from);
        span.model = live.map(|live| live.model.clone()).unwrap_or_default();
        vec![Draft { start: from, end: now, span }]
    }

    /// List requests reuse the closed activation even after unrelated canonical logs grow.
    /// A detail still reads its full source. Audit retries arrive independently of the story.
    fn activation_rows(&self, id: &str, parent: Option<&str>, depth: u32) -> Option<(Draft, Vec<Draft>)> {
        let revision = (!self.full).then(|| self.store.closed_revision(id)).flatten();
        let cached = revision.as_ref().and_then(|(epoch, pos)| {
            self.closed
                .lock()
                .unwrap()
                .get(id)
                .filter(|r| {
                    Arc::ptr_eq(epoch, &r.generation)
                        && r.position == *pos
                        && r.activation.span.parent_id.as_deref() == parent
                        && r.activation.span.depth == depth
                })
                .cloned()
        });
        let (own, mut steps, sent_back) = if let Some(rows) = cached {
            (rows.activation, rows.steps, rows.sent_back)
        } else {
            let act = self.store.act(id)?;
            let (own, steps) = self.act_span(&act, parent, depth);
            let sent_back = act.sent_back();
            if act.finished.is_some()
                && let Some((generation, position)) = revision
            {
                self.closed.lock().unwrap().insert(
                    id.to_owned(),
                    ClosedRows {
                        generation,
                        position,
                        activation: own.clone(),
                        steps: steps.clone(),
                        sent_back: sent_back.clone(),
                    },
                );
            }
            (own, steps, sent_back)
        };
        if !sent_back.is_empty() {
            self.sent_back.borrow_mut().insert(id.to_owned(), sent_back);
        }
        let span_id = &own.span.id;
        for (n, note) in self
            .audit
            .harness
            .iter()
            .enumerate()
            .filter(|(_, note)| note.plane == "principal" && note.activation.as_deref() == Some(id))
        {
            steps.extend(self.harness_span(note, &format!("{span_id}/h{n}"), span_id, depth + 1));
        }
        Some((own, steps))
    }

    fn act_span(&self, act: &Act, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let running = self.act_running(act);
        let end = act.finished.unwrap_or(if running { self.store.now } else { act.last });
        let topic = super::planes::topic_of(act.trigger.as_ref(), &one_line(&act.topic, 120));
        let label = SpanLabel::Activation { priority: read_tag(&act.priority), topic: topic.clone() };
        let id = format!("act:{}", act.id);
        let mut span = self.span(id.clone(), parent, depth, Plane::Principal, SpanKind::Activation, label);
        span.at = rfc(act.created);
        span.model = act.model.clone();
        span.status = if running {
            TraceStatus::Running
        } else if act.finished.is_none() {
            TraceStatus::Cancelled
        } else if act.error {
            TraceStatus::Error
        } else {
            TraceStatus::Ok
        };
        span.is_error = act.error;
        set_usage(&mut span, &act.usage);
        span.ref_id = Some(act.id.clone());
        let detail = self.full.then(|| super::planes::activation_detail_in(self.store, &act.id)).flatten();
        if let Some(detail) = &detail {
            span.detail = SpanPayload::Principal {
                priority: read_tag(&act.priority),
                trigger_kind: read_tag(&act.kind),
                topic,
                trigger: detail.trigger.clone(),
                summary: detail.row.summary.clone(),
                disposition: detail.row.disposition.clone(),
                steps: detail.steps.clone(),
            };
        }
        let mut steps = Vec::new();
        let mut turns = 0;
        for event in &act.events {
            match event {
                ActivationEvent::Briefed { at, pack } => {
                    let at = ms_of(at).unwrap_or(act.created);
                    let mut briefing = self.span(
                        format!("{id}/briefing"),
                        Some(&id),
                        depth + 1,
                        Plane::Principal,
                        SpanKind::Briefing,
                        SpanLabel::Briefing { items: pack.items.len() as u32 },
                    );
                    briefing.at = rfc(at - pack.took_ms as i64);
                    if let Some(view) = detail.as_ref().and_then(|detail| detail.briefing.clone()) {
                        briefing.detail = SpanPayload::Briefing { took_ms: view.took_ms, items: view.items };
                    }
                    steps.push(Draft { start: at - pack.took_ms as i64, end: at, span: briefing });
                }
                ActivationEvent::AssistantTurn {
                    at,
                    stop_reason,
                    model,
                    duration_ms,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    cost,
                    tool_calls,
                    ..
                } => {
                    turns += 1;
                    let at = ms_of(at).unwrap_or(act.created);
                    let tools =
                        tool_calls.iter().filter_map(|call| call["name"].as_str().map(str::to_string)).collect();
                    let label = SpanLabel::Model { call: Some(turns), tools, now: None };
                    let mut call = self.span(
                        format!("{id}/m{turns}"),
                        Some(&id),
                        depth + 1,
                        Plane::Principal,
                        SpanKind::Model,
                        label,
                    );
                    call.model = model.clone();
                    call.is_error = stop_reason == "error";
                    call.status = if call.is_error {
                        TraceStatus::Error
                    } else if stop_reason == "aborted" {
                        TraceStatus::Cancelled
                    } else {
                        TraceStatus::Ok
                    };
                    set_usage(
                        &mut call,
                        &Usage {
                            input_tokens: *input_tokens,
                            cache_read_tokens: *cache_read_tokens,
                            cache_write_tokens: *cache_write_tokens,
                            output_tokens: *output_tokens,
                            cost: *cost,
                        },
                    );
                    let start = at - *duration_ms as i64;
                    call.at = rfc(start);
                    steps.push(Draft { start, end: at, span: call });
                }
                ActivationEvent::ToolResult { at, tool, call_id, arguments, output, duration_ms, is_error, task } => {
                    let at = ms_of(at).unwrap_or(act.created);
                    let start = at - *duration_ms as i64;
                    let label = tool_label(tool, &nypi_core::flight::argument_summary(arguments));
                    let mut span = self.span(
                        format!("{id}/tool:{call_id}"),
                        Some(&id),
                        depth + 1,
                        Plane::Principal,
                        SpanKind::Tool,
                        label,
                    );
                    span.is_error = *is_error;
                    span.status = if *is_error { TraceStatus::Error } else { TraceStatus::Ok };
                    span.at = rfc(start);
                    span.ref_id =
                        super::planes::task_of(tool, arguments, task.as_deref()).or_else(|| Some(call_id.clone()));
                    if self.full {
                        span.detail = SpanPayload::Tool {
                            name: tool.clone(),
                            arguments: serde_json::to_string_pretty(arguments).unwrap_or_default(),
                            output: clip(output, OUTPUT_CHARS),
                            is_error: *is_error,
                            timed_out: output.to_lowercase().contains("timed out"),
                            device: None,
                        };
                    }
                    steps.push(Draft { start, end: at, span });
                }
                _ => {}
            }
        }
        // What it is doing now has no event yet: a row for it, open to now, so the waterfall shows
        // the step under way and not only the activation growing.
        let live = self.live_of(Plane::Principal).filter(|live| live.id == act.id);
        if running && (live.is_some() || self.store.active.as_deref() == Some(act.id.as_str())) {
            let from = steps.iter().map(|draft| draft.end).max().unwrap_or(act.created).min(self.store.now);
            let done: HashSet<&str> = act
                .events
                .iter()
                .filter_map(|event| match event {
                    ActivationEvent::ToolResult { call_id, .. } => Some(call_id.as_str()),
                    _ => None,
                })
                .collect();
            steps.extend(self.in_flight(&id, depth + 1, Plane::Principal, live, &done, from, Some(turns + 1)));
        }
        if act.is_review() && act.finished.is_some() {
            let sent_back = act.sent_back();
            let accepted = sent_back.is_empty();
            let label = SpanLabel::Review { sent_back };
            let mut review =
                self.span(format!("{id}/review"), Some(&id), depth + 1, Plane::Principal, SpanKind::Review, label);
            let at = act.finished.unwrap_or(act.last);
            review.at = rfc(at);
            if self.full {
                review.detail = SpanPayload::Review {
                    accepted,
                    summary: detail.as_ref().map(|detail| detail.row.summary.clone()).unwrap_or_default(),
                };
            }
            steps.push(Draft { start: at, end: at, span: review });
        }
        span.at = rfc(act.created);
        (Draft { start: act.created, end, span }, steps)
    }

    fn task_span(&self, task: &TaskRecord, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let start = ms_of(&task.created).unwrap_or(self.store.now);
        let status = self.task_status(task);
        let running = status == TraceStatus::Running;
        let end = if running { self.store.now } else { ms_of(&task.heartbeat_at).unwrap_or(start).max(start) };
        let id = format!("task:{}", task.id.0);
        let mut span =
            self.span(id.clone(), parent, depth, Plane::Worker, SpanKind::Task, SpanLabel::Said { text: task.title() });
        span.at = rfc(start);
        span.status = status;
        span.is_error = status == TraceStatus::Error;
        span.ref_id = Some(task.id.0.clone());
        let empty = Work::default();
        let work = self.work.get(&task.id.0).unwrap_or(&empty);
        span.model = work.model.clone();
        span.is_error |= work.error;
        set_usage(&mut span, &work.usage);
        let story = self.full.then(|| self.story(task)).flatten();
        if let Some(story) = &story {
            span.detail = SpanPayload::Worker {
                task_id: task.id.0.clone(),
                goal: story.goal.clone(),
                state: story.state,
                prompt: task.prompt.clone(),
                place: story.place.clone(),
                brief: story.brief.clone(),
                findings: story.findings.clone(),
                plan: story.plan.clone(),
                rounds: story.rounds,
                steps: story.steps.clone(),
            };
        }
        let mut steps = Vec::new();
        for &index in &work.tools {
            let tool = &self.audit.tools[index];
            let label = tool_label(&tool.name, &nypi_core::flight::argument_summary(&tool.arguments));
            let mut call = self.span(
                format!("{id}/tool:{}", tool.call_id),
                Some(&id),
                depth + 1,
                Plane::Worker,
                SpanKind::Tool,
                label,
            );
            let running = tool.output.is_none() && (self.flying_calls.contains(&tool.call_id) || running);
            let finish = match (tool.duration_ms, tool.ended) {
                (Some(ms), _) => tool.at + ms as i64,
                (None, Some(ended)) => ended,
                (None, None) if running => self.store.now,
                (None, None) => tool.at,
            };
            call.at = rfc(tool.at);
            call.is_error = tool.is_error || tool.timed_out;
            call.status = if running {
                TraceStatus::Running
            } else if call.is_error {
                TraceStatus::Error
            } else {
                TraceStatus::Ok
            };
            call.ref_id = Some(tool.call_id.clone());
            if self.full {
                call.detail = SpanPayload::Tool {
                    name: tool.name.clone(),
                    arguments: serde_json::to_string_pretty(&tool.arguments).unwrap_or_default(),
                    output: clip(tool.output.as_deref().unwrap_or_default(), OUTPUT_CHARS),
                    is_error: tool.is_error,
                    timed_out: tool.timed_out,
                    device: tool.arguments["device"].as_str().filter(|device| !device.is_empty()).map(str::to_string),
                };
            }
            steps.push(Draft { start: tool.at, end: finish.max(tool.at), span: call });
        }
        // A running task between tool calls is waiting on its model: a row for that, open to now.
        if running && !steps.iter().any(|draft| draft.span.status == TraceStatus::Running) {
            let from = steps.iter().map(|draft| draft.end).max().unwrap_or(start).min(self.store.now);
            steps.extend(self.in_flight(&id, depth + 1, Plane::Worker, None, &HashSet::new(), from, None));
        }
        for &index in &work.harness {
            steps.extend(self.harness_span(&self.audit.harness[index], &format!("{id}/h{index}"), &id, depth + 1));
        }
        // Reviewed together with tasks of other traces (decision D121): the review hangs in the
        // first task's trace; this one shows where it went.
        for review in self.graph.reviewed_elsewhere.get(&task.id.0).into_iter().flatten() {
            let Some(act) = self.store.act(review) else { continue };
            let at = act.finished.unwrap_or(act.last);
            let accepted = !act.sent_back_task(&task.id.0);
            let mut span = self.span(
                format!("{id}/batch:{review}"),
                Some(&id),
                depth + 1,
                Plane::Principal,
                SpanKind::Review,
                SpanLabel::ReviewedWith { activation: review.clone() },
            );
            span.at = rfc(at);
            span.ref_id = Some(review.clone());
            if self.full {
                let summary = self
                    .store
                    .decisions_of(review)
                    .next_back()
                    .map(|decision| decision.summary.clone())
                    .unwrap_or_default();
                span.detail = SpanPayload::Review { accepted, summary };
            }
            steps.push(Draft { start: at, end: at, span });
        }
        // What the Principal reviews it by (decision D87).
        if task.state == TaskState::Done || story.as_ref().is_some_and(|story| story.report.is_some()) {
            let unchecked = story.as_ref().map_or_else(|| self.unchecked_change(task), |story| story.unchecked_change);
            if unchecked {
                self.unchecked.borrow_mut().insert(task.id.0.clone(), true);
            }
            let mut evidence = self.span(
                format!("{id}/evidence"),
                Some(&id),
                depth + 1,
                Plane::Worker,
                SpanKind::Evidence,
                SpanLabel::Evidence { unchecked },
            );
            evidence.at = rfc(end);
            evidence.is_error = false;
            if let Some(story) = &story {
                evidence.detail = SpanPayload::Evidence {
                    report: story.report.clone(),
                    manifest: story.manifest.clone(),
                    verified_refs: story.verified_refs.clone(),
                    unknown_refs: story.unknown_refs.clone(),
                    unchecked_change: story.unchecked_change,
                };
            }
            steps.push(Draft { start: end, end, span: evidence });
        }
        (Draft { start, end, span }, steps)
    }

    /// The task's whole story, as `/api/task/:id` tells it: the same view, kept in the board's
    /// `ReadCache` for each state of what it is read from (decision D127), and, where it is not kept
    /// yet, told from the records this answer read already (decision D135).
    fn story(&self, task: &TaskRecord) -> Option<nypi_board_proto::TaskDetail> {
        story::kept(self.reads, self.store.paths, &task.id.0, self.secrets, self.known.as_ref()).ok().flatten()
    }

    fn harness_span(&self, note: &HarnessNote, id: &str, parent: &str, depth: u32) -> Option<Draft> {
        let (kind, label, end, mut is_error, status, detail) = match &note.note {
            Note::Retry { attempt, max_attempts, delay_ms, error } => (
                SpanKind::Retry,
                SpanLabel::Retry { attempt: *attempt, max_attempts: *max_attempts, delay_ms: *delay_ms },
                note.at + *delay_ms as i64,
                false,
                TraceStatus::Ok,
                SpanPayload::Retry {
                    attempt: *attempt,
                    max_attempts: *max_attempts,
                    delay_ms: *delay_ms,
                    error: error.clone(),
                },
            ),
            Note::RetryEnd { success: true, .. } => return None,
            Note::RetryEnd { attempt, error, .. } => (
                SpanKind::Retry,
                SpanLabel::GaveUp { attempts: *attempt },
                note.at,
                true,
                TraceStatus::Error,
                SpanPayload::Retry { attempt: *attempt, max_attempts: *attempt, delay_ms: 0, error: error.clone() },
            ),
            Note::Compaction { reason, tokens_before } => (
                SpanKind::Compaction,
                SpanLabel::Compaction { tokens_before: *tokens_before },
                note.at,
                false,
                TraceStatus::Ok,
                SpanPayload::Compaction { reason: reason.clone(), tokens_before: *tokens_before },
            ),
            Note::Approval { tool, summary, decided } => {
                let (end, decision, said, status) = match decided {
                    Some((at, true, _)) => (*at, ApprovalDecision::Approved, "", TraceStatus::Ok),
                    Some((at, false, note)) => (*at, ApprovalDecision::Denied, note.as_str(), TraceStatus::Ok),
                    None => (self.store.now, ApprovalDecision::Waiting, "", TraceStatus::Waiting),
                };
                (
                    SpanKind::Approval,
                    SpanLabel::Approval { tool: tool.clone() },
                    end,
                    false,
                    status,
                    SpanPayload::Approval {
                        tool: tool.clone(),
                        summary: summary.clone(),
                        decision,
                        note: said.to_string(),
                    },
                )
            }
        };
        if matches!(note.note, Note::Approval { decided: Some((_, false, _)), .. }) {
            is_error = false;
        }
        let mut span = self.span(id.to_string(), Some(parent), depth, Plane::Harness, kind, label);
        span.at = rfc(note.at);
        span.is_error = is_error;
        span.status = status;
        if self.full {
            span.detail = detail;
        }
        Some(Draft { start: note.at, end: end.max(note.at), span })
    }

    fn delivery_span(&self, turn: usize, line: Option<usize>, parent: &str, depth: u32) -> Draft {
        let turn = &self.store.turns[turn];
        let decided = line.and_then(|line| ms_of(&self.store.decision(line).at));
        let at = decided.unwrap_or(turn_start(turn)).min(turn_start(turn));
        let stimulus = turn.stimulus.clone().unwrap_or_default();
        let mut span = self.span(
            format!("delivery:{}", turn.turn_id),
            Some(parent),
            depth,
            Plane::Principal,
            SpanKind::Delivery,
            SpanLabel::Delivery { headline: one_line(&stimulus.headline, 100) },
        );
        span.at = rfc(at);
        span.ref_id = Some(turn.turn_id.clone());
        if self.full {
            span.detail = SpanPayload::Delivery { headline: stimulus.headline, must_convey: stimulus.must_convey };
        }
        Draft { start: at, end: turn_end(turn).max(at), span }
    }

    fn finish(&self, id: String, origin: TraceOrigin, drafts: Vec<Draft>, root_turn: Option<String>) -> Trace {
        let base = drafts.iter().map(|draft| draft.start).min().unwrap_or(self.store.now);
        let running = drafts.iter().any(|draft| draft.span.status == TraceStatus::Running);
        let end = drafts.iter().map(|draft| draft.end).max().unwrap_or(base).max(base);
        let end = if running { self.store.now.max(end) } else { end };
        let mut summary = TraceSummary {
            id,
            title: drafts.first().map(|draft| draft.span.label.clone()).unwrap_or_default(),
            origin,
            started_at: rfc(base),
            ended_at: (!running).then(|| rfc(end)),
            duration_ms: (end - base).max(0) as u64,
            ..Default::default()
        };
        let mut usage = Usage::default();
        let mut text = String::new();
        let mut sent_back: HashMap<String, u32> = HashMap::new();
        let mut waiting = false;
        for draft in &drafts {
            let span = &draft.span;
            text.push_str(&searchable(&span.label));
            text.push('\n');
            if span.plane != Plane::Harness && !summary.planes.contains(&span.plane) {
                summary.planes.push(span.plane);
            }
            match span.kind {
                SpanKind::Turn | SpanKind::Activation | SpanKind::Task => usage.add(&Usage {
                    input_tokens: span.input_tokens,
                    cache_read_tokens: span.cache_read_tokens,
                    cache_write_tokens: span.cache_write_tokens,
                    output_tokens: span.output_tokens,
                    cost: span.cost,
                }),
                _ => {}
            }
            match span.kind {
                SpanKind::Turn => summary.turn_ids.extend(span.ref_id.clone()),
                SpanKind::Activation => {
                    summary.activations_count += 1;
                    if let Some(id) = &span.ref_id
                        && let Some(tasks) = self.sent_back.borrow().get(id)
                    {
                        for task in tasks {
                            *sent_back.entry(task.clone()).or_default() += 1;
                        }
                    }
                }
                SpanKind::Task => {
                    summary.tasks_count += 1;
                    let task = span.ref_id.as_deref().and_then(|id| self.store.task(id));
                    summary.unchecked_change |=
                        task.is_some_and(|task| self.unchecked.borrow().get(&task.id.0).copied().unwrap_or(false));
                }
                SpanKind::Retry => summary.has_retry = true,
                _ => {}
            }
            // A tool that failed is something the model reads and goes on from; the trace fails
            // when a model call, a task, or the retries do.
            if span.kind != SpanKind::Tool && (span.is_error || span.status == TraceStatus::Error) {
                summary.has_error = true;
            }
            waiting |= span.status == TraceStatus::Waiting;
        }
        summary.total_cost = usage.cost;
        summary.input_tokens = usage.input_tokens;
        summary.cache_read_tokens = usage.cache_read_tokens;
        summary.cache_write_tokens = usage.cache_write_tokens;
        summary.output_tokens = usage.output_tokens;
        summary.cache_hit_pct = usage.cache_hit_pct();
        summary.slow = (end - base) > SLOW_MS;
        summary.rounds = if summary.tasks_count > 0 { sent_back.values().copied().max().unwrap_or(0) + 1 } else { 0 };
        summary.span_count = drafts.len() as u32;
        summary.root_turn_id = root_turn;
        let root_cancelled = drafts.first().is_some_and(|draft| draft.span.status == TraceStatus::Cancelled);
        summary.status = if running {
            TraceStatus::Running
        } else if summary.has_error {
            TraceStatus::Error
        } else if waiting {
            TraceStatus::Waiting
        } else if root_cancelled {
            TraceStatus::Cancelled
        } else {
            TraceStatus::Ok
        };
        let spans = drafts
            .into_iter()
            .map(|draft| {
                let mut span = draft.span;
                span.start_ms = (draft.start - base).max(0) as u64;
                span.duration_ms = (draft.end - draft.start).max(0) as u64;
                if span.at.is_empty() {
                    span.at = rfc(draft.start);
                }
                span
            })
            .collect();
        Trace { summary, spans, text, end }
    }

    /// Chat's turn under way for the user, not in the log yet: a trace of its own.
    fn live_traces(&self) -> Vec<Trace> {
        let Some((live, id)) = live_user_turn(&self.live) else {
            return Vec::new();
        };
        let start = ms_of(&live.started_at).unwrap_or(self.store.now);
        let mut span = self.span(
            format!("live:{}", live.id),
            None,
            0,
            Plane::Chat,
            SpanKind::Turn,
            SpanLabel::Turn { origin: TurnOrigin::UserSay, live: true },
        );
        span.status = TraceStatus::Running;
        span.model = live.model.clone();
        if self.full {
            span.detail = SpanPayload::Chat {
                origin: TurnOrigin::UserSay,
                focus: None,
                user_text: None,
                stimulus: None,
                recalled_memories: Vec::new(),
                thinking: live.thinking.clone(),
                tool_calls: Vec::new(),
                signals: Vec::new(),
                reply_text: live.text.clone(),
                skipped: false,
            };
        }
        let draft = Draft { start, end: self.store.now, span };
        vec![self.finish(id, TraceOrigin::User, vec![draft], None)]
    }
}

fn set_usage(span: &mut TraceSpan, usage: &Usage) {
    span.cost = usage.cost;
    span.input_tokens = usage.input_tokens;
    span.cache_read_tokens = usage.cache_read_tokens;
    span.cache_write_tokens = usage.cache_write_tokens;
    span.output_tokens = usage.output_tokens;
}

#[cfg(test)]
mod tests {
    use nypi_board_proto::{ActivationKind, ActivationPriority};
    use nypi_core::principal::{self, ActivationEvent, DecisionJournal, Trigger};
    use serde_json::json;

    use super::super::fixture::*;
    use super::*;

    fn query(text: &str) -> TraceQuery {
        TraceQuery::from_query(text)
    }

    fn thinking() -> Step {
        Step::Thinking { since: String::new() }
    }

    fn writing() -> Step {
        Step::Writing { since: String::new() }
    }

    fn span<'a>(detail: &'a TraceDetail, id: &str) -> &'a TraceSpan {
        detail.spans.iter().find(|span| span.id == id).unwrap_or_else(|| panic!("no span {id}: {:#?}", detail.spans))
    }

    /// A lookup follows the reply that promised it (decision D114): the user's turn, its
    /// lookup, the activation the lookup handed up, the task, the review, and the turn that
    /// tells the user are one trace, the lookup labelled as such.
    #[test]
    fn a_lookup_joins_its_first_reply_in_one_trace() {
        let home = Home::new();
        chain_through(&home, "nothing-secret", true);
        let list = list(&ReadCache::new(), &home.paths, &query(""), &[]).unwrap();
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        let trace = &list.traces[0];
        assert_eq!((trace.id.as_str(), trace.origin), ("c-1", TraceOrigin::User));
        assert_eq!(trace.turn_ids, ["c-1", "c-1l", "c-2"]);
        let detail =
            detail(&ReadCache::new(), &home.paths, "c-1l", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        let parent = |id: &str| span(&detail, id).parent_id.clone();
        assert_eq!(parent("turn:c-1l").as_deref(), Some("turn:c-1"));
        assert_eq!(parent("act:a-p0").as_deref(), Some("turn:c-1l"));
        assert_eq!(parent("turn:c-2").as_deref(), Some("act:a-p1"));
        assert_eq!(span(&detail, "turn:c-1l").label, SpanLabel::Turn { origin: TurnOrigin::ChatLookup, live: false });
    }

    #[test]
    fn a_users_request_is_one_trace_from_chat_to_the_workers_and_back() {
        let home = Home::new();
        chain(&home, "nothing-secret");
        let list = list(&ReadCache::new(), &home.paths, &query(""), &[]).unwrap();
        let trace = list.traces.iter().find(|trace| trace.id == "c-1").expect("the user's trace");
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        assert_eq!(trace.origin, TraceOrigin::User);
        assert_eq!(trace.status, TraceStatus::Ok);
        assert_eq!(trace.planes, [Plane::Chat, Plane::Principal, Plane::Worker]);
        assert_eq!(trace.turn_ids, ["c-1", "c-2"]);
        assert_eq!((trace.tasks_count, trace.activations_count, trace.rounds), (2, 2, 1));
        assert!(trace.has_retry && !trace.has_error);
        assert_eq!(trace.root_turn_id.as_deref(), Some("c-1"));
        // Every plane's spending once: the turns, the activations, and the tasks' model calls.
        assert_eq!(trace.input_tokens, 40 + 200 + 100 + 50 + 100 + 10);
        assert_eq!(trace.cache_read_tokens, 60 + 800 + 300 + 900 + 90);
        // The cache hit counts every prompt token, those written to the cache too (decision D121).
        assert_eq!(trace.cache_write_tokens, 50 + 10);
        let prompt = (trace.input_tokens + trace.cache_read_tokens + trace.cache_write_tokens) as f64;
        assert_eq!(trace.cache_hit_pct, Some(trace.cache_read_tokens as f64 * 100.0 / prompt));
        assert!((trace.total_cost - (0.001 + 0.01 + 0.02 + 0.005 + 0.004 + 0.0005)).abs() < 1e-9);

        let detail =
            detail(&ReadCache::new(), &home.paths, "c-1", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        let parent = |id: &str| span(&detail, id).parent_id.clone();
        assert_eq!(parent("turn:c-1"), None);
        assert_eq!(parent("act:a-p0").as_deref(), Some("turn:c-1"));
        assert_eq!(parent("task:t-1").as_deref(), Some("act:a-p0"));
        assert_eq!(parent("task:t-2").as_deref(), Some("task:t-1"));
        assert_eq!(parent("act:a-p1").as_deref(), Some("task:t-1"));
        assert_eq!(parent("turn:c-2").as_deref(), Some("act:a-p1"));
        assert_eq!(parent("task:t-1/tool:w1").as_deref(), Some("task:t-1"));
        assert_eq!(span(&detail, "act:a-p0").depth, 1);
        assert_eq!(span(&detail, "turn:c-2").depth, 4);
        // Pre-order: a span comes after its parent.
        for (at, span) in detail.spans.iter().enumerate() {
            if let Some(parent) = &span.parent_id {
                assert!(detail.spans[..at].iter().any(|before| before.id == *parent), "{} before {parent}", span.id);
            }
        }
        // Times are offsets from the trace's start, durations their own.
        let root = span(&detail, "turn:c-1");
        assert_eq!((root.start_ms, root.duration_ms), (0, 10_000));
        let tool = span(&detail, "task:t-1/tool:w1");
        assert_eq!(tool.duration_ms, 1200);
        assert_eq!(tool.start_ms, 15_000);
        let retry = detail.spans.iter().find(|span| span.kind == SpanKind::Retry).unwrap();
        assert_eq!((retry.plane, retry.duration_ms), (Plane::Harness, 2000));
        assert!(matches!(&retry.detail, SpanPayload::Retry { attempt: 1, max_attempts: 3, .. }));
        let review = span(&detail, "act:a-p1/review");
        assert!(matches!(&review.detail, SpanPayload::Review { accepted: true, .. }));
        let model = span(&detail, "act:a-p0/m1");
        assert_eq!((model.kind, model.cache_read_tokens, model.duration_ms), (SpanKind::Model, 800, 1500));
        assert!(matches!(&span(&detail, "turn:c-1").detail, SpanPayload::Chat { signals, .. } if signals.len() == 1));
        assert!(matches!(&span(&detail, "task:t-1").detail, SpanPayload::Worker { task_id, .. } if task_id == "t-1"));
        // What the journal wrote as `P0 User` and `userSignal` goes out as what they name.
        assert!(matches!(
            &span(&detail, "act:a-p0").detail,
            SpanPayload::Principal { priority: ActivationPriority::P0, trigger_kind: ActivationKind::UserSignal, .. }
        ));
        assert_eq!(detail.summary.span_count as usize, detail.spans.len());
        // Asked by any id in it, the same trace.
        assert_eq!(
            super::detail(&ReadCache::new(), &home.paths, "t-2", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap()
                .summary
                .id,
            "c-1"
        );

        // `?turn=` finds the trace a turn is in, and each turn carries its trace.
        let found = super::list(&ReadCache::new(), &home.paths, &query("turn=c-2"), &[]).unwrap();
        assert_eq!(found.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["c-1"]);
        let mut view = super::super::planes::chat_view(&home.paths, 50);
        attach(&ReadCache::new(), &home.paths, &mut view.turns).unwrap();
        let ids: Vec<Option<&str>> = view.turns.iter().map(|turn| turn.trace_id.as_deref()).collect();
        assert_eq!(ids, [Some("c-1"), Some("c-1")]);
    }

    #[test]
    fn logs_written_before_the_usage_fields_still_read() {
        let home = Home::new();
        home.turn(json!({ "turnId": "c-old", "at": home.ago(100), "origin": "userSay", "userText": "hello",
            "replyText": "hi", "tokens": 40, "cost": 0.1 }));
        let lines = [
            json!({ "event": "created", "at": home.ago(90), "priority": "P1", "topic": "Morning check",
                "trigger": { "kind": "schedulePrompt", "schedule": "s-1", "text": "check" } }),
            json!({ "event": "started", "at": home.ago(90) }),
            json!({ "event": "assistantTurn", "at": home.ago(85), "thinking": "", "text": "ok", "toolCalls": [], "stopReason": "stop" }),
            json!({ "event": "finished", "at": home.ago(80), "summary": "done", "tokens": 50, "cost": 0.03 }),
        ];
        home.activation_lines("a-old", &lines.iter().map(serde_json::Value::to_string).collect::<Vec<_>>());
        home.decision(json!({ "seq": 1, "activationId": "a-old", "at": home.ago(80), "triggerKind": "schedulePrompt",
            "summary": "done", "tokens": 50, "cost": 0.03 }));
        assert_eq!(principal::read_activation(&home.paths, "a-old").unwrap().len(), 4, "every old line parses");
        assert_eq!(DecisionJournal::new(&home.paths).load()[0].input_tokens, 0);
        assert_eq!(nypi_core::chat::read_turns(&home.paths)[0].duration_ms, 0);

        let list = list(&ReadCache::new(), &home.paths, &query(""), &[]).unwrap();
        let by_id = |id: &str| list.traces.iter().find(|trace| trace.id == id).unwrap();
        assert_eq!((by_id("c-old").origin, by_id("c-old").total_cost), (TraceOrigin::User, 0.1));
        let old = by_id("a-old");
        assert_eq!((old.origin, old.total_cost, old.cache_hit_pct), (TraceOrigin::Schedule, 0.03, None));
        let detail =
            detail(&ReadCache::new(), &home.paths, "a-old", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        assert_eq!(span(&detail, "act:a-old").duration_ms, 10_000);
    }

    #[test]
    fn a_direct_tasks_answer_hangs_under_its_task() {
        use principal::Priority::P0;
        let home = Home::new();
        home.turn(json!({ "turnId": "c-3", "at": home.ago(500), "origin": "userSay", "userText": "Look it up",
            "signalsFired": [ { "topic": "Look it up", "urgency": "normal", "activationId": "a-d0" } ] }));
        home.activation(
            "a-d0",
            &[
                created(&home, 505, P0, "Look it up", user_signal("Look it up")),
                finished(&home, 501, "Started a direct task", 0.0),
            ],
        );
        home.task(TaskSpec {
            id: "t-3",
            goal: "Look it up",
            created: 500,
            ended: Some(450),
            state: "done",
            activation: Some("a-d0"),
            pulse: "p-3",
            session: "s3",
            ..Default::default()
        });
        home.decision(json!({ "seq": 1, "activationId": "a-wake", "at": home.ago(449), "triggerKind": "taskDelivered",
            "topic": "Deliver task t-3: Look it up", "tasksTouched": ["t-3"], "stimulatedChat": true,
            "disposition": "delivered_direct" }));
        home.turn(json!({ "turnId": "c-4", "at": home.ago(445), "origin": "principalStimulus",
            "stimulus": { "activation": "a-d0", "kind": "result", "headline": "Look it up", "mustConvey": ["The answer"] },
            "replyText": "The answer" }));

        let detail =
            detail(&ReadCache::new(), &home.paths, "c-3", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        let delivery = span(&detail, "delivery:c-4");
        assert_eq!((delivery.kind, delivery.parent_id.as_deref()), (SpanKind::Delivery, Some("task:t-3")));
        assert_eq!(delivery.ref_id.as_deref(), Some("c-4"));
        assert!(
            matches!(&delivery.detail, SpanPayload::Delivery { must_convey, .. } if must_convey == &["The answer"])
        );
        assert_eq!(span(&detail, "turn:c-4").parent_id.as_deref(), Some("delivery:c-4"));
        assert_eq!(detail.summary.turn_ids, ["c-3", "c-4"]);
        let mut view = super::super::planes::chat_view(&home.paths, 50);
        attach(&ReadCache::new(), &home.paths, &mut view.turns).unwrap();
        assert!(view.turns.iter().all(|turn| turn.trace_id.as_deref() == Some("c-3")));
    }

    /// Schedules, the webhook, a review, and a task from a terminal begin traces of their own;
    /// the filters pick them out.
    #[test]
    fn traces_without_a_user_turn_and_the_filters() {
        use principal::Priority::{P1, P2};
        let home = Home::new();
        let schedule = Trigger::SchedulePrompt {
            occurrence: None,
            schedule: "s-1".into(),
            text: "Morning check".into(),
            goal: None,
            focus: None,
        };
        home.activation(
            "a-s",
            &[
                created(&home, 1000, P1, "Morning check", schedule),
                said(&home, 995, 500, usage(50, 50, 0, 5, 0.001), &[]),
                finished(&home, 990, "Checked", 0.001),
            ],
        );
        let inbound = Trigger::Inbound { source: "webhook".into(), note: String::new(), text: "a build failed".into() };
        home.activation(
            "a-w",
            &[
                created(&home, 900, P1, "Build failed", inbound),
                said(&home, 895, 500, usage(90, 10, 0, 5, 0.002), &[]),
                finished(&home, 890, "Noted", 0.002),
            ],
        );
        home.activation(
            "a-i",
            &[
                created(
                    &home,
                    800,
                    P2,
                    "Global Duty Review (work went quiet)",
                    Trigger::Idle { why: "quiet".into(), digest: String::new() },
                ),
                said(&home, 795, 500, usage(10, 90, 0, 5, 0.001), &[]),
                finished(&home, 790, "Nothing to do", 0.001),
            ],
        );
        home.task(TaskSpec {
            id: "t-9",
            goal: "Deploy",
            created: 700,
            ended: Some(600),
            state: "failed",
            pulse: "p-9",
            session: "s9",
            origin: "tui",
            ..Default::default()
        });

        let all = list(&ReadCache::new(), &home.paths, &query(""), &[]).unwrap();
        let origin = |id: &str| all.traces.iter().find(|trace| trace.id == id).map(|trace| trace.origin);
        assert_eq!(origin("a-s"), Some(TraceOrigin::Schedule));
        assert_eq!(origin("a-w"), Some(TraceOrigin::Webhook));
        assert_eq!(origin("a-i"), Some(TraceOrigin::Dmn));
        assert_eq!(origin("t-9"), Some(TraceOrigin::Direct));
        // Newest first.
        assert_eq!(all.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["t-9", "a-i", "a-w", "a-s"]);

        let ids = |ask: &str| {
            list(&ReadCache::new(), &home.paths, &query(ask), &[])
                .unwrap()
                .traces
                .into_iter()
                .map(|trace| trace.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("anomaly=error"), ["t-9"]);
        assert_eq!(ids("status=error"), ["t-9"]);
        assert_eq!(ids("anomaly=slow"), ["t-9"]);
        assert_eq!(ids("anomaly=low_cache"), ["a-w"]);
        assert!(ids("anomaly=retry").is_empty() && ids("anomaly=unchecked").is_empty());
        assert_eq!(ids("origin=dmn"), ["a-i"]);
        assert_eq!(ids("origin=direct"), ["t-9"]);
        assert_eq!(ids("origin=autonomous").len(), 4);
        assert_eq!(ids("status=ok").len(), 3);
        // An address written before the tags were typed names them as it did; a tag that names
        // nothing finds nothing, never everything.
        assert!(ids("origin=user").is_empty() && ids("origin=nowhere").is_empty() && ids("status=nothing").is_empty());
        assert_eq!(ids("q=morning"), ["a-s"]);
        let cut = list(&ReadCache::new(), &home.paths, &query("limit=2"), &[]).unwrap();
        assert_eq!((cut.traces.len(), cut.total), (2, 4));
        // Only what is within the hours asked for.
        assert!(ids("hours=1").contains(&"a-s".to_string()));
        assert!(
            detail(&ReadCache::new(), &home.paths, "a-none", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .is_none()
        );
    }

    /// A running task between commands is waiting on its model: that shows as a row of its own,
    /// open from its last command to now.
    #[test]
    fn a_task_between_commands_shows_its_model_call_under_way() {
        let home = Home::new();
        home.task(TaskSpec {
            id: "t-think",
            goal: "Think it over",
            created: 40,
            state: "running",
            pulse: "p-think",
            session: "s-think",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(40, "p-think", None, json!({ "kind": "userMessage" })),
            home.assistant(35, "p-think", "s-think", usage(10, 0, 0, 1, 0.0), &[("w-1", "ls", json!({}))]),
            home.tool_result(34, "p-think", "s-think", "w-1", "a b c", false),
        ]);
        let flights = [PlaneLive {
            plane: Plane::Worker,
            id: "process-2".into(),
            step: thinking(),
            task_id: Some("t-think".into()),
            tools: vec![nypi_board_proto::ToolLive {
                call_id: "w-1".into(),
                name: "ls".into(),
                status: ToolStatus::Ok,
                ..Default::default()
            }],
            ..Default::default()
        }];
        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            "t-think",
            &flights,
            &nypi_vault::secrets::SecretScrubber::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(span(&detail, "task:t-think").status, TraceStatus::Running);
        assert_eq!(span(&detail, "task:t-think/tool:w-1").status, TraceStatus::Ok);
        let now = span(&detail, "task:t-think/now");
        assert_eq!(
            (now.status, &now.label),
            (TraceStatus::Running, &SpanLabel::Model { call: None, tools: Vec::new(), now: None })
        );
        assert!(now.duration_ms >= 30_000, "{}", now.duration_ms);
    }

    /// What came of an approval is a fact with the words said beside it (decision D148), never
    /// one sentence of the two.
    #[test]
    fn an_approval_goes_out_as_its_decision_and_what_was_said() {
        let home = Home::new();
        home.task(TaskSpec {
            id: "t-ask",
            goal: "Clear the build",
            created: 40,
            state: "running",
            pulse: "p-ask",
            session: "s-ask",
            ..Default::default()
        });
        let asked = |ago: i64, call: &str| {
            let request = json!({ "callId": call, "tool": "bash", "summary": "rm -rf build/" });
            home.record(ago, "approval", "p-ask", "s-ask", json!({ "request": request }))
        };
        let answered = |ago: i64, call: &str, approved: bool, note: &str| {
            let decision = json!({ "callId": call, "approved": approved, "note": note });
            home.record(ago, "approval", "p-ask", "s-ask", json!({ "decision": decision }))
        };
        home.audit(&[
            home.pulse(40, "p-ask", None, json!({ "kind": "userMessage" })),
            asked(30, "w-1"),
            answered(28, "w-1", false, "not that folder"),
            asked(20, "w-2"),
            answered(19, "w-2", true, ""),
            asked(10, "w-3"),
        ]);
        let detail =
            detail(&ReadCache::new(), &home.paths, "t-ask", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        let approvals: Vec<_> = detail
            .spans
            .iter()
            .filter_map(|span| match &span.detail {
                SpanPayload::Approval { decision, note, .. } => Some((*decision, note.as_str(), span.status)),
                _ => None,
            })
            .collect();
        assert_eq!(
            approvals,
            [
                (ApprovalDecision::Denied, "not that folder", TraceStatus::Ok),
                (ApprovalDecision::Approved, "", TraceStatus::Ok),
                (ApprovalDecision::Waiting, "", TraceStatus::Waiting),
            ]
        );
    }

    #[test]
    fn what_is_in_flight_shows_as_running() {
        use principal::Priority::P0;
        let home = Home::new();
        home.turn(json!({ "turnId": "c-5", "at": home.ago(60), "origin": "userSay", "userText": "Build it",
            "signalsFired": [ { "topic": "Build it", "urgency": "normal", "activationId": "a-run" } ] }));
        home.activation(
            "a-run",
            &[
                created(&home, 62, P0, "Build it", user_signal("Build it")),
                ActivationEvent::Started { at: home.ago(62), guarded: false },
                started(&home, 50, json!({}), "t-run", "p-run"),
            ],
        );
        home.task(TaskSpec {
            id: "t-run",
            goal: "Build it",
            created: 50,
            state: "running",
            activation: Some("a-run"),
            pulse: "p-run",
            session: "s-run",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(50, "p-run", None, json!({ "kind": "userMessage" })),
            home.assistant(
                40,
                "p-run",
                "s-run",
                usage(10, 0, 0, 1, 0.0),
                &[("w-run", "bash", json!({ "command": "make" }))],
            ),
        ]);
        let flights = [
            PlaneLive { plane: Plane::Principal, id: "a-run".into(), step: thinking(), ..Default::default() },
            PlaneLive {
                plane: Plane::Worker,
                id: "process-1".into(),
                step: Step::Tool { since: String::new(), name: "bash".into(), summary: "make".into() },
                task_id: Some("t-run".into()),
                tools: vec![nypi_board_proto::ToolLive {
                    call_id: "w-run".into(),
                    name: "bash".into(),
                    status: ToolStatus::Running,
                    ..Default::default()
                }],
                ..Default::default()
            },
            PlaneLive {
                plane: Plane::Chat,
                id: "p-chat".into(),
                step: writing(),
                origin_kind: nypi_board_proto::OriginKind::UserSay,
                started_at: home.ago(2),
                ..Default::default()
            },
        ];
        let list = list(&ReadCache::new(), &home.paths, &query(""), &flights).unwrap();
        let trace = list.traces.iter().find(|trace| trace.id == "c-5").unwrap();
        assert_eq!((trace.status, trace.ended_at.as_ref()), (TraceStatus::Running, None));
        assert!(trace.duration_ms >= 60_000);
        let detail =
            detail(&ReadCache::new(), &home.paths, "c-5", &flights, &nypi_vault::secrets::SecretScrubber::default())
                .unwrap()
                .unwrap();
        assert_eq!(span(&detail, "act:a-run").status, TraceStatus::Running);
        assert_eq!(span(&detail, "task:t-run").status, TraceStatus::Running);
        assert_eq!(span(&detail, "task:t-run/tool:w-run").status, TraceStatus::Running);
        // The activation's step under way is a row of its own, open from its last step to now.
        let now = span(&detail, "act:a-run/now");
        assert_eq!(
            (now.status, &now.label),
            (TraceStatus::Running, &SpanLabel::Model { call: Some(1), tools: Vec::new(), now: Some(Busy::Thinking) })
        );
        assert_eq!(now.parent_id.as_deref(), Some("act:a-run"));
        let tool = span(&detail, "act:a-run/tool:call-start_task-50");
        assert_eq!(now.start_ms, tool.start_ms + tool.duration_ms, "it starts where the last step ended");
        assert!(now.duration_ms >= 49_000, "{}", now.duration_ms);
        // A task with a command running needs no row for its model.
        assert!(!detail.spans.iter().any(|span| span.id == "task:t-run/now"));
        // Chat's turn for the user, not logged yet, is a trace of its own.
        let live = list.traces.iter().find(|trace| trace.id == "live-p-chat").expect("the turn in flight");
        assert_eq!((live.status, live.origin), (TraceStatus::Running, TraceOrigin::User));
        assert!(
            super::detail(
                &ReadCache::new(),
                &home.paths,
                "live-p-chat",
                &flights,
                &nypi_vault::secrets::SecretScrubber::default()
            )
            .unwrap()
            .is_some()
        );
        assert!(list.traces.iter().filter(|trace| trace.status == TraceStatus::Running).count() == 2);
        // A flight that ended is kept a moment with its step idle, and is nothing under way.
        let ended: Vec<PlaneLive> =
            flights.iter().cloned().map(|flight| PlaneLive { step: Step::Idle, ..flight }).collect();
        let quiet = super::list(&ReadCache::new(), &home.paths, &query(""), &ended).unwrap();
        assert!(!quiet.traces.iter().any(|trace| trace.id == "live-p-chat"));
    }

    /// Decision D132: chat's flight conveying an activation's stimulus shows under that
    /// activation by what it says it is (its kind and activation), whatever its origin's words,
    /// and no longer once its turn is in the log.
    #[test]
    fn a_stimulus_in_flight_hangs_under_its_activation_by_its_ids() {
        use principal::Priority::P1;
        let home = Home::new();
        let stimulated = |activation: &str| ActivationEvent::StimulatedChat {
            at: home.ago(20),
            stimulus: principal::Stimulus {
                activation: activation.into(),
                kind: "result".into(),
                headline: "Tests pass".into(),
                ..Default::default()
            },
        };
        for id in ["a-s", "a-other"] {
            home.activation(
                id,
                &[
                    created(&home, 30, P1, "Task settled", user_signal("Tests")),
                    ActivationEvent::Started { at: home.ago(30), guarded: false },
                    stimulated(id),
                ],
            );
        }
        let flight = PlaneLive {
            plane: Plane::Chat,
            id: "p-s".into(),
            step: writing(),
            origin_kind: nypi_board_proto::OriginKind::PrincipalStimulus,
            activation_id: Some("a-s".into()),
            turn_id: Some("c-s".into()),
            started_at: home.ago(2),
            ..Default::default()
        };
        let read = |id: &str| {
            detail(
                &ReadCache::new(),
                &home.paths,
                id,
                std::slice::from_ref(&flight),
                &nypi_vault::secrets::SecretScrubber::default(),
            )
            .unwrap()
            .unwrap()
        };
        let shown = |detail: &TraceDetail| detail.spans.iter().any(|span| span.id.ends_with("live:p-s"));
        assert!(shown(&read("a-s")), "under its own activation, though its words name no Principal");
        assert!(!shown(&read("a-other")), "never under another activation with the same headline");
        home.turn(json!({ "turnId": "c-s", "at": home.ago(1), "origin": "principalStimulus",
            "stimulus": { "activation": "a-s", "kind": "result", "headline": "Tests pass", "mustConvey": [] },
            "replyText": "All tests pass." }));
        assert!(!shown(&read("a-s")), "its turn is in the log: shown once, as the turn");
    }

    /// Tasks of two traces reviewed in one pass (decision D121): the review hangs in the first
    /// task's trace, and the other's trace shows where it was reviewed, and that it went through.
    #[test]
    fn a_batch_review_shows_in_the_trace_of_every_task_it_reviewed() {
        use principal::Priority::P1;
        let home = Home::new();
        for (id, goal, ago) in [("t-a", "First", 300), ("t-b", "Second", 290)] {
            home.task(TaskSpec {
                id,
                goal,
                created: ago,
                ended: Some(200),
                state: "done",
                pulse: id,
                session: id,
                ..Default::default()
            });
        }
        let one = |id: &str| match settled(id) {
            Trigger::TaskSettled(settled) => *settled,
            _ => unreachable!(),
        };
        home.activation(
            "a-batch",
            &[
                created(
                    &home,
                    198,
                    P1,
                    "Review 2 tasks",
                    Trigger::TaskSettledBatch { tasks: vec![one("t-a"), one("t-b")] },
                ),
                ActivationEvent::Started { at: home.ago(198), guarded: false },
                finished(&home, 190, "Both through.", 0.001),
            ],
        );
        let reads = ReadCache::new();
        let first =
            detail(&reads, &home.paths, "t-a", &[], &nypi_vault::secrets::SecretScrubber::default()).unwrap().unwrap();
        assert!(
            first
                .spans
                .iter()
                .any(|span| span.kind == SpanKind::Activation && span.ref_id.as_deref() == Some("a-batch"))
        );
        let second =
            detail(&reads, &home.paths, "t-b", &[], &nypi_vault::secrets::SecretScrubber::default()).unwrap().unwrap();
        assert_eq!(second.summary.id, "t-b", "a trace of its own");
        assert!(!second.spans.iter().any(|span| span.kind == SpanKind::Activation));
        let review = second.spans.iter().find(|span| span.kind == SpanKind::Review).expect("where it was reviewed");
        assert_eq!(
            (review.ref_id.as_deref(), &review.label),
            (Some("a-batch"), &SpanLabel::ReviewedWith { activation: "a-batch".into() })
        );
        assert!(matches!(&review.detail, SpanPayload::Review { accepted: true, .. }), "{:?}", review.detail);
        let list = list(&reads, &home.paths, &query(""), &[]).unwrap();
        assert_eq!(list.traces.len(), 2);
    }
}
