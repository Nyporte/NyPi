//! Causal traces (decision D107) as the board draws them: spans on one clock with what is in
//! flight now laid over them. Read-only. Which turn, activation, and task belong to which trace,
//! and in what order, is the read model's (decision D121, `nypi_core::read_model::traces`): the
//! board, `inspect_system`, and `nypi trace` follow the same graph, keyed by the `trace_id` the
//! planes write, and the board only turns it into spans.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use nypi_board_proto::{ChatTurn, OriginKind, PlaneLive, SpanPayload, TraceDetail, TraceList, TraceSpan, TraceSummary};
use nypi_core::config::{Paths, Settings};
use nypi_core::ledger::{self, Standing, TaskRecord, TaskState};
use nypi_core::principal::ActivationEvent;
pub(super) use nypi_core::read_model::audit::ms_of;
use nypi_core::read_model::audit::{AuditScan, HarnessNote, Note};
use nypi_core::read_model::traces::{Act, Graph, Node, Store, Work, assign, turn_end, turn_start};
use nypi_core::read_model::{ReadCache, Usage};

/// A trace longer than this from start to end is `slow`.
const SLOW_MS: i64 = 30_000;
/// A trace whose cache hit is under this is `low_cache`.
const LOW_CACHE_PCT: f64 = 50.0;
/// A tool's output, as the inspector shows it.
const OUTPUT_CHARS: usize = 4000;
/// How far back `/api/trace/:id` reads, at most.
const DETAIL_DAYS: i64 = 30;

/// What `/api/traces` was asked for.
#[derive(Clone, Debug, Default)]
pub struct TraceQuery {
    pub hours: u32,
    pub q: Option<String>,
    pub origin: Option<String>,
    pub status: Option<String>,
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
            origin: get("origin"),
            status: get("status"),
            anomaly: get("anomaly"),
            turn: get("turn"),
            limit: get("limit").and_then(|n| n.parse().ok()).unwrap_or(120),
        }
    }

    fn admits(&self, summary: &TraceSummary, text: &str) -> bool {
        let q = self.q.as_ref().is_none_or(|q| text.contains(&q.to_lowercase()));
        let origin = self.origin.as_ref().is_none_or(|origin| match origin.as_str() {
            // Everything no user turn began.
            "autonomous" => summary.origin != "user",
            origin => summary.origin == origin,
        });
        let status = self.status.as_ref().is_none_or(|status| summary.status == *status);
        let turn = self.turn.as_ref().is_none_or(|turn| summary.turn_ids.contains(turn));
        let anomaly = self.anomaly.as_ref().is_none_or(|anomaly| match anomaly.as_str() {
            "error" => summary.has_error || summary.status == "error",
            "retry" => summary.has_retry,
            "slow" => summary.slow,
            "low_cache" | "lowCache" => summary.cache_hit_pct.is_some_and(|pct| pct < LOW_CACHE_PCT),
            "unchecked" => summary.unchecked_change,
            "running" => summary.status == "running",
            _ => true,
        });
        q && origin && status && turn && anomaly
    }
}

/// `/api/traces`: the traces with anything in the last `hours`, newest first.
pub fn list(reads: &ReadCache, paths: &Paths, _settings: &Settings, ask: &TraceQuery, live: &[PlaneLive]) -> TraceList {
    let now = Utc::now().timestamp_millis();
    let cutoff = now - i64::from(ask.hours.clamp(1, 24 * 90)) * 3_600_000;
    let store = Store::open(paths, now, cutoff);
    let audit = reads.audit_scan(&paths.audit(), now, cutoff);
    let unread = nypi_vault::secrets::SecretScrubber::default();
    let built = Built::new(reads, &store, &audit, &unread, cutoff, live, false);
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
    TraceList { traces: traces.into_iter().map(|(summary, _)| summary).collect(), total }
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
) -> Vec<TraceSummary> {
    let now = Utc::now().timestamp_millis();
    let cutoff = now - i64::from(hours.clamp(1, 24 * 90)) * 3_600_000;
    let store = Store::open(paths, now, cutoff);
    let audit = reads.audit_scan(&paths.audit(), now, cutoff);
    let unread = nypi_vault::secrets::SecretScrubber::default();
    let built = Built::new(reads, &store, &audit, &unread, cutoff, live, false);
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
    summaries
}

/// `/api/trace/:id`: the trace `id` names, or the one a turn, activation, or task of it is in.
pub fn detail(
    reads: &ReadCache,
    paths: &Paths,
    _settings: &Settings,
    id: &str,
    live: &[PlaneLive],
    secrets: &nypi_vault::secrets::SecretScrubber,
) -> Option<TraceDetail> {
    let now = Utc::now().timestamp_millis();
    let floor = now - DETAIL_DAYS * 86_400_000;
    let store = Store::open(paths, now, floor);
    // Read from a little before the thing named, so the trace it starts is whole; the audit log
    // once, for the spans and for every task's story.
    let from = store.time_of(id).map_or(now - 7 * 86_400_000, |at| at - 60_000).max(floor);
    // Whole records, as the spans and stories read them, but only from the trace's start on.
    let records = reads.load_window(
        &paths.audit(),
        ((now - from).max(0) / 86_400_000) as usize + 2,
        &rfc(from),
        nypi_core::read_model::audit::parse,
    );
    let audit = nypi_core::read_model::audit::scan(&records, from);
    let built = Built::new(reads, &store, &audit, secrets, from, live, true);
    let stored = store.node_of(id).and_then(|node| built.trace(&store.root_of(&node)));
    let trace = stored.or_else(|| built.live_traces().into_iter().find(|trace| trace.summary.id == id))?;
    Some(TraceDetail { summary: trace.summary, spans: trace.spans })
}

/// Put each turn's trace on it, for the conversation's trace cards.
pub fn attach(paths: &Paths, _settings: &Settings, turns: &mut [ChatTurn]) {
    let Some(earliest) = turns.iter().filter_map(|turn| ms_of(&turn.at)).min() else { return };
    let now = Utc::now().timestamp_millis();
    let store = Store::open(paths, now, earliest - 86_400_000);
    for turn in turns.iter_mut() {
        turn.trace_id = store.trace_of(&turn.turn_id);
    }
}

/// The trace of tasks and activations, for the Brain view's links. Built once, asked many times.
pub(super) struct Roots<'p>(Store<'p>);

impl<'p> Roots<'p> {
    pub(super) fn open(paths: &'p Paths, from: i64) -> Roots<'p> {
        Roots(Store::open(paths, Utc::now().timestamp_millis(), from))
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
struct Draft {
    start: i64,
    end: i64,
    span: TraceSpan,
}

/// Chat's turn under way for the user, and the id of the trace it is shown as until its record
/// is written: under the trace id that record will carry (decision D127), so the trace in flight
/// becomes the settled one in place; a flight of a board before D127 has none.
fn live_user_turn(live: &[PlaneLive]) -> Option<(&PlaneLive, String)> {
    let live = live
        .iter()
        .find(|flight| flight.plane == "chat" && flight.step != "idle" && flight.origin_kind == OriginKind::UserSay)?;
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
    work: HashMap<String, Work>,
    graph: Graph,
    full: bool,
    /// Tasks a worker's flight is in now, by a tool call it is carrying out.
    flying_tasks: HashSet<String>,
    flying_calls: HashSet<String>,
    live: Vec<PlaneLive>,
    /// Done tasks that changed a file nothing checked afterwards.
    unchecked: RefCell<HashMap<String, bool>>,
}

impl<'s, 'p> Built<'s, 'p> {
    fn new(
        reads: &'s ReadCache,
        store: &'s Store<'p>,
        audit: &'s AuditScan,
        secrets: &'s nypi_vault::secrets::SecretScrubber,
        cutoff: i64,
        live: &[PlaneLive],
        full: bool,
    ) -> Self {
        let graph = Graph::new(store, cutoff);
        let work = assign(audit, &store.tasks);
        let workers = live.iter().filter(|flight| flight.plane == "worker");
        let mut flying_calls = HashSet::new();
        let mut flying_tasks = HashSet::new();
        // A run's flight names its task (decision D127): nothing is matched by its tool calls.
        for flight in workers {
            flying_calls
                .extend(flight.tools.iter().filter(|tool| tool.status == "running").map(|tool| tool.call_id.clone()));
            flying_tasks.extend(flight.task_id.clone());
        }
        Built {
            reads,
            store,
            audit,
            secrets,
            work,
            graph,
            full,
            flying_tasks,
            flying_calls,
            live: live.to_vec(),
            unchecked: RefCell::default(),
        }
    }

    fn traces(&self) -> Vec<Trace> {
        self.graph.roots.iter().filter_map(|root| self.trace(root)).collect()
    }

    fn live_of(&self, plane: &str) -> Option<&PlaneLive> {
        self.live.iter().find(|flight| flight.plane == plane && flight.step != "idle")
    }

    fn act_running(&self, act: &Act) -> bool {
        act.finished.is_none()
            && (self.store.alive.contains(&act.id) || self.live_of("principal").is_some_and(|live| live.id == act.id))
    }

    /// How a task's span stands, from the one reading every view shares (`TaskRecord::standing`,
    /// decision D127), with a run in flight counted as running whatever the ledger says yet.
    fn task_status(&self, task: &TaskRecord) -> &'static str {
        if self.flying_tasks.contains(&task.id.0) {
            return "running";
        }
        match task.standing(ledger::process_alive) {
            Standing::Running => "running",
            Standing::Interrupted => "interrupted",
            Standing::Recorded(TaskState::Done) => "ok",
            Standing::Recorded(TaskState::Failed | TaskState::Stalled) => "error",
            Standing::Recorded(TaskState::BlockedOnUser | TaskState::Waiting | TaskState::Planned) => "waiting",
            Standing::Recorded(TaskState::Cancelled | TaskState::Running) => "cancelled",
        }
    }

    fn unchecked_change(&self, task: &TaskRecord) -> bool {
        if task.state != TaskState::Done {
            return false;
        }
        if let Some(known) = self.unchecked.borrow().get(&task.id.0) {
            return *known;
        }
        let unchecked = nypi_core::evidence::task_steps(self.reads, self.store.paths, &task.id)
            .is_some_and(|steps| nypi_core::evidence::manifest(&steps, "").unchecked_change());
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
        Some(self.finish(self.store.trace_id(root), self.store.origin(root), drafts, root_turn))
    }

    fn span(&self, id: String, parent: Option<&str>, depth: u32, plane: &str, kind: &str, label: String) -> TraceSpan {
        TraceSpan {
            id,
            parent_id: parent.map(str::to_string),
            depth,
            plane: plane.into(),
            kind: kind.into(),
            label,
            status: "ok".into(),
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
            Node::Act(id) => match self.store.act(id) {
                Some(act) => self.act_span(&act, parent, depth),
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
                        && let Some(delivery) = self.store.delivered.get(index)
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
                "chat",
                "turn",
                one_line(&live.origin, 120),
            );
            span.status = "running".into();
            span.model = live.model.clone();
            if self.full {
                span.detail = SpanPayload::Chat {
                    origin: "principalStimulus".into(),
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
        let live = self.live_of("chat").filter(|live| {
            live.origin_kind == OriginKind::PrincipalStimulus && live.activation_id.as_deref() == Some(id)
        })?;
        let answered = live.turn_id.as_deref().is_some_and(|turn| self.store.node_of(turn).is_some());
        (!answered).then_some(live)
    }

    fn turn_span(&self, index: usize, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let turn = &self.store.turns[index];
        let (start, end) = (turn_start(turn), turn_end(turn));
        let label = match (&turn.user_text, &turn.stimulus) {
            (Some(text), _) => one_line(text, 120),
            (None, Some(stimulus)) => one_line(&stimulus.headline, 120),
            _ if turn.origin == "chatLookup" => "Chat lookup".to_string(),
            _ => "Chat turn".to_string(),
        };
        let id = format!("turn:{}", turn.turn_id);
        let mut span = self.span(id.clone(), parent, depth, "chat", "turn", label);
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
            let summary = nypi_core::flight::argument_summary(&call.arguments);
            let label = if summary.is_empty() {
                call.name.clone()
            } else {
                format!("{}: {}", call.name, one_line(&summary, 80))
            };
            let mut tool = self.span(format!("{id}/tool{n}"), Some(&id), depth + 1, "chat", "tool", label);
            tool.is_error = call.is_error || call.timed_out;
            tool.status = if tool.is_error { "error" } else { "ok" }.into();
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
    /// on (`model_label`, with the flight's step, "Thinking" or "Writing", when there is one).
    #[allow(clippy::too_many_arguments)]
    fn in_flight(
        &self,
        id: &str,
        depth: u32,
        plane: &str,
        live: Option<&PlaneLive>,
        done: &HashSet<&str>,
        from: i64,
        model_label: &str,
    ) -> Vec<Draft> {
        let now = self.store.now.max(from);
        let tools: Vec<Draft> = live
            .into_iter()
            .flat_map(|live| live.tools.iter())
            .filter(|tool| tool.status == "running" && !done.contains(tool.call_id.as_str()))
            .map(|tool| {
                let label = if tool.summary.is_empty() {
                    tool.name.clone()
                } else {
                    format!("{}: {}", tool.name, one_line(&tool.summary, 80))
                };
                let mut span = self.span(format!("{id}/tool:{}", tool.call_id), Some(id), depth, plane, "tool", label);
                span.status = "running".into();
                span.at = rfc(from);
                span.ref_id = Some(tool.call_id.clone());
                Draft { start: from, end: now, span }
            })
            .collect();
        if !tools.is_empty() {
            return tools;
        }
        let label = match live.map(|live| live.step.as_str()).filter(|step| !step.is_empty() && *step != "idle") {
            Some(step) => format!("{model_label} · {step}"),
            None => model_label.to_string(),
        };
        let mut span = self.span(format!("{id}/now"), Some(id), depth, plane, "model", label);
        span.status = "running".into();
        span.at = rfc(from);
        span.model = live.map(|live| live.model.clone()).unwrap_or_default();
        vec![Draft { start: from, end: now, span }]
    }

    fn act_span(&self, act: &Act, parent: Option<&str>, depth: u32) -> (Draft, Vec<Draft>) {
        let running = self.act_running(act);
        let end = act.finished.unwrap_or(if running { self.store.now } else { act.last });
        let short = act.priority.split_whitespace().next().unwrap_or_default();
        let label = if short.is_empty() { act.topic.clone() } else { format!("{short} {}", one_line(&act.topic, 120)) };
        let id = format!("act:{}", act.id);
        let mut span = self.span(id.clone(), parent, depth, "principal", "activation", label);
        span.at = rfc(act.created);
        span.model = act.model.clone();
        span.status = if running {
            "running"
        } else if act.finished.is_none() {
            "cancelled"
        } else if act.error {
            "error"
        } else {
            "ok"
        }
        .into();
        span.is_error = act.error;
        set_usage(&mut span, &act.usage);
        span.ref_id = Some(act.id.clone());
        let detail = self.full.then(|| super::planes::activation_detail_in(self.store, &act.id)).flatten();
        if let Some(detail) = &detail {
            span.detail = SpanPayload::Principal {
                priority: act.priority.clone(),
                trigger_kind: act.kind.clone(),
                topic: act.topic.clone(),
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
                        "principal",
                        "briefing",
                        format!("Briefing pack · {} items", pack.items.len()),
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
                    let calls: Vec<&str> = tool_calls.iter().filter_map(|call| call["name"].as_str()).collect();
                    let label = if calls.is_empty() {
                        format!("Model call {turns}")
                    } else {
                        format!("Model call {turns} → {}", calls.join(", "))
                    };
                    let mut call =
                        self.span(format!("{id}/m{turns}"), Some(&id), depth + 1, "principal", "model", label);
                    call.model = model.clone();
                    call.is_error = stop_reason == "error";
                    call.status = if call.is_error {
                        "error"
                    } else if stop_reason == "aborted" {
                        "cancelled"
                    } else {
                        "ok"
                    }
                    .into();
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
                ActivationEvent::ToolResult { at, tool, call_id, arguments, output, duration_ms, is_error } => {
                    let at = ms_of(at).unwrap_or(act.created);
                    let start = at - *duration_ms as i64;
                    let summary = nypi_core::flight::argument_summary(arguments);
                    let label =
                        if summary.is_empty() { tool.clone() } else { format!("{tool}: {}", one_line(&summary, 80)) };
                    let mut span =
                        self.span(format!("{id}/tool:{call_id}"), Some(&id), depth + 1, "principal", "tool", label);
                    span.is_error = *is_error;
                    span.status = if *is_error { "error" } else { "ok" }.into();
                    span.at = rfc(start);
                    span.ref_id = super::planes::task_of(tool, arguments, output).or_else(|| Some(call_id.clone()));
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
        // The Principal's own retries, from the audit log.
        for (n, note) in self.audit.harness.iter().enumerate() {
            if note.plane == "principal" && note.activation.as_deref() == Some(act.id.as_str()) {
                steps.extend(self.harness_span(note, &format!("{id}/h{n}"), &id, depth + 1));
            }
        }
        // What it is doing now has no event yet: a row for it, open to now, so the waterfall shows
        // the step under way and not only the activation growing.
        let live = self.live_of("principal").filter(|live| live.id == act.id);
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
            steps.extend(self.in_flight(
                &id,
                depth + 1,
                "principal",
                live,
                &done,
                from,
                &format!("Model call {}", turns + 1),
            ));
        }
        if act.is_review() && act.finished.is_some() {
            let sent_back = act.sent_back();
            let accepted = sent_back.is_empty();
            let label = if accepted {
                "Review: accepted".to_string()
            } else {
                format!("Review: sent back {}", sent_back.join(", "))
            };
            let mut review = self.span(format!("{id}/review"), Some(&id), depth + 1, "principal", "review", label);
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
        let end =
            if status == "running" { self.store.now } else { ms_of(&task.heartbeat_at).unwrap_or(start).max(start) };
        let id = format!("task:{}", task.id.0);
        let mut span = self.span(id.clone(), parent, depth, "worker", "task", task.title());
        span.at = rfc(start);
        span.status = status.into();
        span.is_error = status == "error";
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
                state: story.state.clone(),
                prompt: story.prompt.clone(),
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
            let summary = nypi_core::flight::argument_summary(&tool.arguments);
            let label = if summary.is_empty() {
                tool.name.clone()
            } else {
                format!("{}: {}", tool.name, one_line(&summary, 80))
            };
            let mut call =
                self.span(format!("{id}/tool:{}", tool.call_id), Some(&id), depth + 1, "worker", "tool", label);
            let running = tool.output.is_none() && (self.flying_calls.contains(&tool.call_id) || status == "running");
            let finish = match (tool.duration_ms, tool.ended) {
                (Some(ms), _) => tool.at + ms as i64,
                (None, Some(ended)) => ended,
                (None, None) if running => self.store.now,
                (None, None) => tool.at,
            };
            call.at = rfc(tool.at);
            call.is_error = tool.is_error || tool.timed_out;
            call.status = if running {
                "running"
            } else if call.is_error {
                "error"
            } else {
                "ok"
            }
            .into();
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
        if status == "running" && !steps.iter().any(|draft| draft.span.status == "running") {
            let from = steps.iter().map(|draft| draft.end).max().unwrap_or(start).min(self.store.now);
            steps.extend(self.in_flight(&id, depth + 1, "worker", None, &HashSet::new(), from, "Model call"));
        }
        for &index in &work.harness {
            steps.extend(self.harness_span(&self.audit.harness[index], &format!("{id}/h{index}"), &id, depth + 1));
        }
        // Reviewed together with tasks of other traces (decision D121): the review hangs in the
        // first task's trace; this one shows where it went.
        for review in self.graph.reviewed_elsewhere.get(&task.id.0).into_iter().flatten() {
            let Some(act) = self.store.act(review) else { continue };
            let at = act.finished.unwrap_or(act.last);
            let sent_back = act.sent_back();
            // `continue_task` names a task by the pool's key, which its settlement gives.
            let key = act
                .trigger
                .as_ref()
                .and_then(|trigger| {
                    trigger.settled_tasks().into_iter().find(|settled| settled.ledger_id() == task.id.0)
                })
                .map_or_else(|| task.id.0.clone(), |settled| settled.task.clone());
            let accepted = !sent_back.contains(&key);
            let mut span = self.span(
                format!("{id}/batch:{review}"),
                Some(&id),
                depth + 1,
                "principal",
                "review",
                format!("Reviewed with other tasks in {review}"),
            );
            span.at = rfc(at);
            span.ref_id = Some(review.clone());
            if self.full {
                let summary = self
                    .store
                    .decisions
                    .iter()
                    .rev()
                    .find(|decision| decision.activation_id == *review)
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
            let label = if unchecked { "Evidence: a change nothing checked" } else { "Evidence" };
            let mut evidence =
                self.span(format!("{id}/evidence"), Some(&id), depth + 1, "worker", "evidence", label.into());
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
    /// `ReadCache` for each state of what it is read from (decision D127), not built again here.
    fn story(&self, task: &TaskRecord) -> Option<nypi_board_proto::TaskDetail> {
        super::web::kept_story(self.reads, self.store.paths, &task.id.0, self.secrets)
    }

    fn harness_span(&self, note: &HarnessNote, id: &str, parent: &str, depth: u32) -> Option<Draft> {
        let (kind, label, end, mut is_error, status, detail) = match &note.note {
            Note::Retry { attempt, max_attempts, delay_ms, error } => (
                "retry",
                format!("Retry {attempt}/{max_attempts} in {:.0} s", *delay_ms as f64 / 1000.0),
                note.at + *delay_ms as i64,
                false,
                "ok",
                SpanPayload::Retry {
                    attempt: *attempt,
                    max_attempts: *max_attempts,
                    delay_ms: *delay_ms,
                    error: error.clone(),
                },
            ),
            Note::RetryEnd { success: true, .. } => return None,
            Note::RetryEnd { attempt, error, .. } => (
                "retry",
                format!("Gave up after {attempt} retries"),
                note.at,
                true,
                "error",
                SpanPayload::Retry { attempt: *attempt, max_attempts: *attempt, delay_ms: 0, error: error.clone() },
            ),
            Note::Compaction { reason, tokens_before } => (
                "compaction",
                format!("Compacted about {tokens_before} tokens"),
                note.at,
                false,
                "ok",
                SpanPayload::Compaction {
                    reason: reason.clone(),
                    detail: format!("about {tokens_before} tokens before"),
                },
            ),
            Note::Approval { tool, summary, decided } => {
                let (end, decision, status) = match decided {
                    Some((at, true, _)) => (*at, "approved".to_string(), "ok"),
                    Some((at, false, note)) if note.is_empty() => (*at, "denied".to_string(), "ok"),
                    Some((at, false, note)) => (*at, format!("denied: {note}"), "ok"),
                    None => (self.store.now, "waiting".to_string(), "waiting"),
                };
                (
                    "approval",
                    format!("Approval: {tool}"),
                    end,
                    false,
                    status,
                    SpanPayload::Approval { tool: tool.clone(), summary: summary.clone(), decision },
                )
            }
        };
        if matches!(note.note, Note::Approval { decided: Some((_, false, _)), .. }) {
            is_error = false;
        }
        let mut span = self.span(id.to_string(), Some(parent), depth, "harness", kind, label);
        span.at = rfc(note.at);
        span.is_error = is_error;
        span.status = status.into();
        if self.full {
            span.detail = detail;
        }
        Some(Draft { start: note.at, end: end.max(note.at), span })
    }

    fn delivery_span(&self, turn: usize, line: Option<usize>, parent: &str, depth: u32) -> Draft {
        let turn = &self.store.turns[turn];
        let decided = line.and_then(|line| ms_of(&self.store.decisions[line].at));
        let at = decided.unwrap_or(turn_start(turn)).min(turn_start(turn));
        let stimulus = turn.stimulus.clone().unwrap_or_default();
        let mut span = self.span(
            format!("delivery:{}", turn.turn_id),
            Some(parent),
            depth,
            "principal",
            "delivery",
            format!("Delivered direct: {}", one_line(&stimulus.headline, 100)),
        );
        span.at = rfc(at);
        span.ref_id = Some(turn.turn_id.clone());
        if self.full {
            span.detail = SpanPayload::Delivery { headline: stimulus.headline, must_convey: stimulus.must_convey };
        }
        Draft { start: at, end: turn_end(turn).max(at), span }
    }

    fn finish(&self, id: String, origin: &str, drafts: Vec<Draft>, root_turn: Option<String>) -> Trace {
        let base = drafts.iter().map(|draft| draft.start).min().unwrap_or(self.store.now);
        let running = drafts.iter().any(|draft| draft.span.status == "running");
        let end = drafts.iter().map(|draft| draft.end).max().unwrap_or(base).max(base);
        let end = if running { self.store.now.max(end) } else { end };
        let mut summary = TraceSummary {
            id,
            title: drafts.first().map(|draft| draft.span.label.clone()).unwrap_or_default(),
            origin: origin.to_string(),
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
            text.push_str(&span.label.to_lowercase());
            text.push('\n');
            if span.plane != "harness" && !summary.planes.contains(&span.plane) {
                summary.planes.push(span.plane.clone());
            }
            match span.kind.as_str() {
                "turn" | "activation" | "task" => usage.add(&Usage {
                    input_tokens: span.input_tokens,
                    cache_read_tokens: span.cache_read_tokens,
                    cache_write_tokens: span.cache_write_tokens,
                    output_tokens: span.output_tokens,
                    cost: span.cost,
                }),
                _ => {}
            }
            match span.kind.as_str() {
                "turn" => summary.turn_ids.extend(span.ref_id.clone()),
                "activation" => {
                    summary.activations_count += 1;
                    if let Some(act) = span.ref_id.as_deref().and_then(|id| self.store.act(id)) {
                        for task in act.sent_back() {
                            *sent_back.entry(task).or_default() += 1;
                        }
                    }
                }
                "task" => {
                    summary.tasks_count += 1;
                    let task = span.ref_id.as_deref().and_then(|id| self.store.task(id));
                    summary.unchecked_change |=
                        task.is_some_and(|task| self.unchecked.borrow().get(&task.id.0).copied().unwrap_or(false));
                }
                "retry" => summary.has_retry = true,
                _ => {}
            }
            // A tool that failed is something the model reads and goes on from; the trace fails
            // when a model call, a task, or the retries do.
            if span.kind != "tool" && (span.is_error || span.status == "error") {
                summary.has_error = true;
            }
            waiting |= span.status == "waiting";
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
        let root_status = drafts.first().map(|draft| draft.span.status.as_str()).unwrap_or("ok");
        summary.status = if running {
            "running"
        } else if summary.has_error {
            "error"
        } else if waiting {
            "waiting"
        } else if root_status == "cancelled" {
            "cancelled"
        } else {
            "ok"
        }
        .into();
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
        let mut span = self.span(format!("live:{}", live.id), None, 0, "chat", "turn", "Chat turn in progress".into());
        span.status = "running".into();
        span.model = live.model.clone();
        if self.full {
            span.detail = SpanPayload::Chat {
                origin: "userSay".into(),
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
        vec![self.finish(id, "user", vec![draft], None)]
    }
}

fn set_usage(span: &mut TraceSpan, usage: &Usage) {
    span.cost = usage.cost;
    span.input_tokens = usage.input_tokens;
    span.cache_read_tokens = usage.cache_read_tokens;
    span.cache_write_tokens = usage.cache_write_tokens;
    span.output_tokens = usage.output_tokens;
}

/// A NyPi home in a temporary folder, written line by line as the planes write their logs.
#[cfg(test)]
pub(super) mod fixture {
    use serde_json::Value;
    use std::io::Write;

    use nypi_core::principal::{self, Settled, Trigger};
    use serde_json::json;

    use super::*;

    pub struct Home {
        _dir: tempfile::TempDir,
        pub paths: Paths,
        pub now: DateTime<Utc>,
    }

    /// A task as the ledger keeps it; times are seconds before now.
    #[derive(Default)]
    pub struct TaskSpec<'a> {
        pub id: &'a str,
        pub goal: &'a str,
        pub created: i64,
        pub ended: Option<i64>,
        /// `done`, `failed`, `running`, ...
        pub state: &'a str,
        pub parent: Option<&'a str>,
        pub activation: Option<&'a str>,
        pub pulse: &'a str,
        pub session: &'a str,
        pub origin: &'a str,
    }

    pub fn usage(input: u64, read: u64, write: u64, output: u64, cost: f64) -> Usage {
        Usage { input_tokens: input, cache_read_tokens: read, cache_write_tokens: write, output_tokens: output, cost }
    }

    impl Home {
        pub fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths { home: dir.path().to_path_buf() };
            Home { _dir: dir, paths, now: Utc::now() }
        }

        /// `secs` seconds before now, as the logs write times.
        pub fn ago(&self, secs: i64) -> String {
            (self.now - chrono::Duration::milliseconds(secs * 1000)).to_rfc3339()
        }

        pub fn append(&self, path: &std::path::Path, line: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            writeln!(file, "{line}").unwrap();
        }

        pub fn turn(&self, turn: Value) {
            self.append(&self.paths.chat_turns(), &turn.to_string());
        }

        pub fn decision(&self, decision: Value) {
            self.append(&self.paths.decisions(), &decision.to_string());
        }

        /// An activation's log, and its lines in the index.
        pub fn activation(&self, id: &str, events: &[ActivationEvent]) {
            let lines: Vec<String> = events.iter().map(|event| serde_json::to_string(event).unwrap()).collect();
            self.activation_lines(id, &lines);
        }

        /// The same from lines as they are, for logs written before a field existed.
        pub fn activation_lines(&self, id: &str, lines: &[String]) {
            for line in lines {
                self.append(&self.paths.activation_log(id), line);
            }
            let events: Vec<Value> = lines.iter().map(|line| serde_json::from_str(line).unwrap()).collect();
            let created = &events[0];
            let kind = created["trigger"]["kind"].as_str().unwrap_or_default();
            let index = |state: &str, at: &Value| {
                json!({ "id": id, "at": at, "state": state, "priority": created["priority"], "kind": kind,
                    "topic": created["topic"], "summary": "" })
                .to_string()
            };
            self.append(&self.paths.activations_index(), &index("created", &created["at"]));
            if let Some(end) = events.iter().find(|event| event["event"] == "finished") {
                self.append(&self.paths.activations_index(), &index("finished", &end["at"]));
            }
        }

        pub fn task(&self, task: TaskSpec) {
            let ledger = self.paths.ledger();
            let created = json!({ "event": "created", "task": task.id, "at": self.ago(task.created), "goal": task.goal,
                "prompt": task.goal, "owner": "lucia", "origin": if task.origin.is_empty() { "principal" } else { task.origin },
                "parent": task.parent, "sessionId": task.session, "sessionPath": null, "cwd": "/work", "pid": 0,
                "pulse": task.pulse });
            self.append(&ledger, &created.to_string());
            if let Some(activation) = task.activation {
                let campaign = json!({ "event": "campaign", "task": task.id, "at": self.ago(task.created), "activation": activation });
                self.append(&ledger, &campaign.to_string());
            }
            if let Some(ended) = task.ended {
                let state = json!({ "event": "state", "task": task.id, "at": self.ago(ended), "state": task.state, "note": "" });
                self.append(&ledger, &state.to_string());
            }
        }

        pub fn audit(&self, records: &[Value]) {
            let file = self.paths.audit().join(format!("{}.jsonl", self.now.format("%Y-%m-%d")));
            for record in records {
                self.append(&file, &record.to_string());
            }
        }

        /// One audit record.
        pub fn record(&self, ago: i64, source: &str, cause: &str, session: &str, payload: Value) -> Value {
            json!({ "ts": self.ago(ago), "session": session, "seq": ago, "source": source, "cause": cause, "payload": payload })
        }

        pub fn pulse(&self, ago: i64, id: &str, causation: Option<&str>, payload: Value) -> Value {
            json!({ "ts": self.ago(ago), "session": "", "seq": 0, "source": "pulse",
                "payload": { "id": id, "causation": causation, "payload": payload } })
        }

        /// A worker's model call that asks for tools `calls` (id, name, arguments).
        pub fn assistant(
            &self,
            ago: i64,
            cause: &str,
            session: &str,
            used: Usage,
            calls: &[(&str, &str, Value)],
        ) -> Value {
            let mut content = vec![json!({ "type": "text", "text": "Working." })];
            for (id, name, arguments) in calls {
                content.push(json!({ "type": "toolCall", "id": id, "name": name, "arguments": arguments }));
            }
            let usage = json!({ "input": used.input_tokens, "cacheRead": used.cache_read_tokens,
                "cacheWrite": used.cache_write_tokens, "output": used.output_tokens, "cost": { "total": used.cost } });
            self.record(
                ago,
                "agent",
                cause,
                session,
                json!({ "type": "message_end", "message": {
                "role": "assistant", "provider": "faux", "model": "worker-1", "usage": usage,
                "stopReason": if calls.is_empty() { "stop" } else { "toolUse" }, "content": content } }),
            )
        }

        pub fn tool_result(&self, ago: i64, cause: &str, session: &str, call: &str, text: &str, error: bool) -> Value {
            self.record(ago, "agent", cause, session, json!({ "type": "message_end", "message": {
                "role": "toolResult", "toolCallId": call, "isError": error, "content": [ { "type": "text", "text": text } ] } }))
        }
    }

    pub fn created(
        home: &Home,
        ago: i64,
        priority: principal::Priority,
        topic: &str,
        trigger: Trigger,
    ) -> ActivationEvent {
        ActivationEvent::Created {
            at: home.ago(ago),
            priority,
            topic: topic.into(),
            trigger: Box::new(trigger),
            trace_id: None,
        }
    }

    pub fn said(home: &Home, ago: i64, duration_ms: u64, used: Usage, calls: &[&str]) -> ActivationEvent {
        ActivationEvent::AssistantTurn {
            at: home.ago(ago),
            thinking: String::new(),
            text: "Deciding.".into(),
            tool_calls: calls.iter().map(|name| json!({ "name": name })).collect(),
            stop_reason: "stop".into(),
            model: "faux/principal-1".into(),
            duration_ms,
            input_tokens: used.input_tokens,
            cache_read_tokens: used.cache_read_tokens,
            cache_write_tokens: used.cache_write_tokens,
            output_tokens: used.output_tokens,
            cost: used.cost,
        }
    }

    pub fn tool(home: &Home, ago: i64, name: &str, arguments: Value, output: &str) -> ActivationEvent {
        ActivationEvent::ToolResult {
            at: home.ago(ago),
            tool: name.into(),
            call_id: format!("call-{name}-{ago}"),
            arguments,
            output: output.into(),
            duration_ms: 50,
            is_error: false,
        }
    }

    pub fn finished(home: &Home, ago: i64, summary: &str, cost: f64) -> ActivationEvent {
        ActivationEvent::Finished {
            at: home.ago(ago),
            summary: summary.into(),
            tokens: 0,
            cost,
            model: "faux/principal-1".into(),
            duration_ms: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
        }
    }

    pub fn user_signal(topic: &str) -> Trigger {
        Trigger::user_signal(topic, "normal", String::new(), String::new(), None)
    }

    pub fn settled(task: &str) -> Trigger {
        Trigger::TaskSettled(Box::new(Settled {
            task: task.into(),
            ledger_task: None,
            round: 0,
            workspace: None,
            brief: Default::default(),
            status: "Done: it works".into(),
            answer: "It works.".into(),
            evidence: String::new(),
            review_attempts: 0,
        }))
    }

    /// The whole chain: the user's turn, the Principal's activation that starts a task, its
    /// child task, the review, and the turn that tells the user. Returns nothing: the ids are
    /// `c-1`, `a-p0`, `t-1`, `t-2`, `a-p1`, `c-2`. `secret` is written into its texts.
    pub fn chain(home: &Home, secret: &str) {
        chain_through(home, secret, false);
    }

    /// The same chain, with the request handed up by chat's lookup (decision D114): `c-1`
    /// promises it, `c-1l` (a `chatLookup` turn following `c-1`) reads and hands it up.
    pub fn chain_through(home: &Home, secret: &str, lookup: bool) {
        use principal::Priority::{P0, P1};
        if lookup {
            home.turn(json!({ "turnId": "c-1", "at": home.ago(310), "origin": "userSay",
                "userText": format!("Run the tests, the key is {secret}"), "replyText": "Let me look first.",
                "tokens": 10, "cost": 0.0001, "model": "faux/chat-1", "durationMs": 1_000, "ttftMs": 400 }));
            home.turn(json!({ "turnId": "c-1l", "at": home.ago(300), "origin": "chatLookup", "parentTurnId": "c-1",
                "replyText": "Nothing runs them now; handing it on.",
                "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
                "toolCalls": [ { "name": "inspect_task", "arguments": {}, "durationMs": 5,
                    "outputExcerpt": "## Task pool", "timedOut": false, "isError": false } ],
                "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 9_000, "ttftMs": 800 }));
        } else {
            home.turn(json!({ "turnId": "c-1", "at": home.ago(300), "origin": "userSay",
                "userText": format!("Run the tests, the key is {secret}"), "replyText": "On it.",
                "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
                "toolCalls": [ { "name": "signal_principal", "arguments": { "topic": "Run the tests" }, "durationMs": 5,
                    "outputExcerpt": "ok", "timedOut": false, "isError": false } ],
                "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 10_000,
                "inputTokens": 40, "cacheReadTokens": 60, "cacheWriteTokens": 0, "outputTokens": 10 }));
        }
        home.activation(
            "a-p0",
            &[
                created(home, 305, P0, "Run the tests", user_signal("Run the tests")),
                ActivationEvent::Started { at: home.ago(305) },
                said(home, 303, 1500, usage(200, 800, 50, 30, 0.01), &["start_task"]),
                tool(
                    home,
                    302,
                    "start_task",
                    json!({ "instruction": "Run the tests" }),
                    "Started task t-1 (pulse p-1).",
                ),
                finished(home, 301, &format!("Started the tests; {secret}"), 0.01),
            ],
        );
        home.task(TaskSpec {
            id: "t-1",
            goal: "Run the tests",
            created: 302,
            ended: Some(200),
            state: "done",
            activation: Some("a-p0"),
            pulse: "p-1",
            session: "s1",
            ..Default::default()
        });
        home.task(TaskSpec {
            id: "t-2",
            goal: "Check the flaky one",
            created: 290,
            ended: Some(250),
            state: "done",
            parent: Some("t-1"),
            pulse: "p-2",
            session: "s2",
            ..Default::default()
        });
        home.audit(&[
            home.pulse(302, "p-1", None, json!({ "kind": "userMessage", "text": "Run the tests" })),
            home.assistant(295, "p-1", "s1", usage(100, 300, 10, 20, 0.02), &[("w1", "bash", json!({ "command": "cargo test" }))]),
            home.pulse(293, "p-w1", Some("p-1"), json!({ "kind": "toolFinished", "callId": "w1", "durationMs": 1200, "isError": false })),
            home.tool_result(293, "p-1", "s1", "w1", &format!("test result: ok, {secret}"), false),
            home.record(292, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded" } })),
            home.record(289, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_end", "attempt": 1, "success": true } })),
            home.pulse(290, "p-2", Some("p-1"), json!({ "kind": "delegated", "text": "Check the flaky one" })),
            home.assistant(270, "p-2", "s2", usage(50, 0, 0, 5, 0.005), &[]),
        ]);
        home.activation(
            "a-p1",
            &[
                created(home, 199, P1, "Task settled: Run the tests", settled("t-1")),
                ActivationEvent::Started { at: home.ago(199) },
                said(home, 195, 1000, usage(100, 900, 0, 20, 0.004), &["stimulate_chat"]),
                ActivationEvent::StimulatedChat {
                    at: home.ago(194),
                    stimulus: principal::Stimulus {
                        activation: "a-p1".into(),
                        kind: "result".into(),
                        headline: "Tests pass".into(),
                        must_convey: vec!["All tests pass.".into()],
                        ..Default::default()
                    },
                },
                finished(home, 193, "Accepted.", 0.004),
            ],
        );
        home.turn(json!({ "turnId": "c-2", "at": home.ago(180), "origin": "principalStimulus",
            "stimulus": { "activation": "a-p1", "kind": "result", "headline": "Tests pass", "mustConvey": ["All tests pass."] },
            "replyText": "All tests pass.", "tokens": 30, "cost": 0.0005, "model": "faux/chat-1", "durationMs": 2000,
            "inputTokens": 10, "cacheReadTokens": 90, "outputTokens": 8 }));
        home.decision(json!({ "seq": 1, "activationId": "a-p0", "at": home.ago(301), "triggerKind": "userSignal",
            "summary": "Started the tests", "tasksTouched": ["t-1"], "disposition": "tasks_touched", "cost": 0.01,
            "model": "faux/principal-1", "durationMs": 1500, "inputTokens": 200, "cacheReadTokens": 800,
            "cacheWriteTokens": 50, "outputTokens": 30 }));
        home.decision(json!({ "seq": 2, "activationId": "a-p1", "at": home.ago(193), "triggerKind": "taskSettled",
            "summary": "Accepted", "tasksTouched": ["t-1"], "stimulatedChat": true, "disposition": "stimulated_chat",
            "cost": 0.004, "model": "faux/principal-1", "durationMs": 1000, "inputTokens": 100, "cacheReadTokens": 900,
            "outputTokens": 20 }));
    }
}

#[cfg(test)]
mod tests {
    use nypi_core::principal::{self, ActivationEvent, DecisionJournal, Trigger};
    use serde_json::json;

    use super::fixture::*;
    use super::*;

    fn settings() -> Settings {
        Settings::default()
    }

    fn query(text: &str) -> TraceQuery {
        TraceQuery::from_query(text)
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
        let list = list(&ReadCache::new(), &home.paths, &settings(), &query(""), &[]);
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        let trace = &list.traces[0];
        assert_eq!((trace.id.as_str(), trace.origin.as_str()), ("c-1", "user"));
        assert_eq!(trace.turn_ids, ["c-1", "c-1l", "c-2"]);
        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "c-1l",
            &[],
            &nypi_vault::secrets::SecretScrubber::default(),
        )
        .unwrap();
        let parent = |id: &str| span(&detail, id).parent_id.clone();
        assert_eq!(parent("turn:c-1l").as_deref(), Some("turn:c-1"));
        assert_eq!(parent("act:a-p0").as_deref(), Some("turn:c-1l"));
        assert_eq!(parent("turn:c-2").as_deref(), Some("act:a-p1"));
        assert_eq!(span(&detail, "turn:c-1l").label, "Chat lookup");
    }

    #[test]
    fn a_users_request_is_one_trace_from_chat_to_the_workers_and_back() {
        let home = Home::new();
        chain(&home, "nothing-secret");
        let list = list(&ReadCache::new(), &home.paths, &settings(), &query(""), &[]);
        let trace = list.traces.iter().find(|trace| trace.id == "c-1").expect("the user's trace");
        assert_eq!(list.total, 1, "one trace: {:#?}", list.traces);
        assert_eq!(trace.origin, "user");
        assert_eq!(trace.status, "ok");
        assert_eq!(trace.planes, ["chat", "principal", "worker"]);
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

        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "c-1",
            &[],
            &nypi_vault::secrets::SecretScrubber::default(),
        )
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
        let retry = detail.spans.iter().find(|span| span.kind == "retry").unwrap();
        assert_eq!((retry.plane.as_str(), retry.duration_ms), ("harness", 2000));
        assert!(matches!(&retry.detail, SpanPayload::Retry { attempt: 1, max_attempts: 3, .. }));
        let review = span(&detail, "act:a-p1/review");
        assert!(matches!(&review.detail, SpanPayload::Review { accepted: true, .. }));
        let model = span(&detail, "act:a-p0/m1");
        assert_eq!((model.kind.as_str(), model.cache_read_tokens, model.duration_ms), ("model", 800, 1500));
        assert!(matches!(&span(&detail, "turn:c-1").detail, SpanPayload::Chat { signals, .. } if signals.len() == 1));
        assert!(matches!(&span(&detail, "task:t-1").detail, SpanPayload::Worker { task_id, .. } if task_id == "t-1"));
        assert!(
            matches!(&span(&detail, "act:a-p0").detail, SpanPayload::Principal { trigger_kind, .. } if trigger_kind == "userSignal")
        );
        assert_eq!(detail.summary.span_count as usize, detail.spans.len());
        // Asked by any id in it, the same trace.
        assert_eq!(
            super::detail(
                &ReadCache::new(),
                &home.paths,
                &settings(),
                "t-2",
                &[],
                &nypi_vault::secrets::SecretScrubber::default()
            )
            .unwrap()
            .summary
            .id,
            "c-1"
        );

        // `?turn=` finds the trace a turn is in, and each turn carries its trace.
        let found = super::list(&ReadCache::new(), &home.paths, &settings(), &query("turn=c-2"), &[]);
        assert_eq!(found.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["c-1"]);
        let mut view = super::super::planes::chat_view(&home.paths, &settings(), 50);
        attach(&home.paths, &settings(), &mut view.turns);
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
        assert_eq!(principal::read_activation(&home.paths, "a-old").len(), 4, "every old line parses");
        assert_eq!(DecisionJournal::new(&home.paths).load()[0].input_tokens, 0);
        assert_eq!(nypi_core::chat::read_turns(&home.paths)[0].duration_ms, 0);

        let list = list(&ReadCache::new(), &home.paths, &settings(), &query(""), &[]);
        let by_id = |id: &str| list.traces.iter().find(|trace| trace.id == id).unwrap();
        assert_eq!((by_id("c-old").origin.as_str(), by_id("c-old").total_cost), ("user", 0.1));
        let old = by_id("a-old");
        assert_eq!((old.origin.as_str(), old.total_cost, old.cache_hit_pct), ("schedule", 0.03, None));
        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "a-old",
            &[],
            &nypi_vault::secrets::SecretScrubber::default(),
        )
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

        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "c-3",
            &[],
            &nypi_vault::secrets::SecretScrubber::default(),
        )
        .unwrap();
        let delivery = span(&detail, "delivery:c-4");
        assert_eq!((delivery.kind.as_str(), delivery.parent_id.as_deref()), ("delivery", Some("task:t-3")));
        assert_eq!(delivery.ref_id.as_deref(), Some("c-4"));
        assert!(
            matches!(&delivery.detail, SpanPayload::Delivery { must_convey, .. } if must_convey == &["The answer"])
        );
        assert_eq!(span(&detail, "turn:c-4").parent_id.as_deref(), Some("delivery:c-4"));
        assert_eq!(detail.summary.turn_ids, ["c-3", "c-4"]);
        let mut view = super::super::planes::chat_view(&home.paths, &settings(), 50);
        attach(&home.paths, &settings(), &mut view.turns);
        assert!(view.turns.iter().all(|turn| turn.trace_id.as_deref() == Some("c-3")));
    }

    /// Schedules, the webhook, idle time, and a task from a terminal begin traces of their own;
    /// the filters pick them out.
    #[test]
    fn traces_without_a_user_turn_and_the_filters() {
        use principal::Priority::{P1, P2};
        let home = Home::new();
        let schedule =
            Trigger::SchedulePrompt { schedule: "s-1".into(), text: "Morning check".into(), goal: None, focus: None };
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
                created(&home, 800, P2, "Idle pass", Trigger::Idle { why: "idle".into(), digest: String::new() }),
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

        let all = list(&ReadCache::new(), &home.paths, &settings(), &query(""), &[]);
        let origin = |id: &str| all.traces.iter().find(|trace| trace.id == id).map(|trace| trace.origin.clone());
        assert_eq!(origin("a-s").as_deref(), Some("schedule"));
        assert_eq!(origin("a-w").as_deref(), Some("webhook"));
        assert_eq!(origin("a-i").as_deref(), Some("dmn"));
        assert_eq!(origin("t-9").as_deref(), Some("direct"));
        // Newest first.
        assert_eq!(all.traces.iter().map(|trace| trace.id.as_str()).collect::<Vec<_>>(), ["t-9", "a-i", "a-w", "a-s"]);

        let ids = |ask: &str| {
            list(&ReadCache::new(), &home.paths, &settings(), &query(ask), &[])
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
        assert_eq!(ids("origin=autonomous").len(), 4);
        assert_eq!(ids("q=morning"), ["a-s"]);
        let cut = list(&ReadCache::new(), &home.paths, &settings(), &query("limit=2"), &[]);
        assert_eq!((cut.traces.len(), cut.total), (2, 4));
        // Only what is within the hours asked for.
        assert!(ids("hours=1").contains(&"a-s".to_string()));
        assert!(
            detail(
                &ReadCache::new(),
                &home.paths,
                &settings(),
                "a-none",
                &[],
                &nypi_vault::secrets::SecretScrubber::default()
            )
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
            plane: "worker".into(),
            id: "process-2".into(),
            step: "Thinking".into(),
            task_id: Some("t-think".into()),
            tools: vec![nypi_board_proto::ToolLive {
                call_id: "w-1".into(),
                name: "ls".into(),
                status: "ok".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "t-think",
            &flights,
            &nypi_vault::secrets::SecretScrubber::default(),
        )
        .unwrap();
        assert_eq!(span(&detail, "task:t-think").status, "running");
        assert_eq!(span(&detail, "task:t-think/tool:w-1").status, "ok");
        let now = span(&detail, "task:t-think/now");
        assert_eq!((now.status.as_str(), now.label.as_str()), ("running", "Model call"));
        assert!(now.duration_ms >= 30_000, "{}", now.duration_ms);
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
                ActivationEvent::Started { at: home.ago(62) },
                tool(&home, 50, "start_task", json!({}), "Started task t-run (pulse p-run)."),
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
            PlaneLive { plane: "principal".into(), id: "a-run".into(), step: "Thinking".into(), ..Default::default() },
            PlaneLive {
                plane: "worker".into(),
                id: "process-1".into(),
                step: "Calling bash".into(),
                task_id: Some("t-run".into()),
                tools: vec![nypi_board_proto::ToolLive {
                    call_id: "w-run".into(),
                    name: "bash".into(),
                    status: "running".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            PlaneLive {
                plane: "chat".into(),
                id: "p-chat".into(),
                step: "Writing".into(),
                origin: "the user".into(),
                origin_kind: nypi_board_proto::OriginKind::UserSay,
                started_at: home.ago(2),
                ..Default::default()
            },
        ];
        let list = list(&ReadCache::new(), &home.paths, &settings(), &query(""), &flights);
        let trace = list.traces.iter().find(|trace| trace.id == "c-5").unwrap();
        assert_eq!((trace.status.as_str(), trace.ended_at.as_ref()), ("running", None));
        assert!(trace.duration_ms >= 60_000);
        let detail = detail(
            &ReadCache::new(),
            &home.paths,
            &settings(),
            "c-5",
            &flights,
            &nypi_vault::secrets::SecretScrubber::default(),
        )
        .unwrap();
        assert_eq!(span(&detail, "act:a-run").status, "running");
        assert_eq!(span(&detail, "task:t-run").status, "running");
        assert_eq!(span(&detail, "task:t-run/tool:w-run").status, "running");
        // The activation's step under way is a row of its own, open from its last step to now.
        let now = span(&detail, "act:a-run/now");
        assert_eq!((now.status.as_str(), now.label.as_str()), ("running", "Model call 1 · Thinking"));
        assert_eq!(now.parent_id.as_deref(), Some("act:a-run"));
        let tool = span(&detail, "act:a-run/tool:call-start_task-50");
        assert_eq!(now.start_ms, tool.start_ms + tool.duration_ms, "it starts where the last step ended");
        assert!(now.duration_ms >= 49_000, "{}", now.duration_ms);
        // A task with a command running needs no row for its model.
        assert!(!detail.spans.iter().any(|span| span.id == "task:t-run/now"));
        // Chat's turn for the user, not logged yet, is a trace of its own.
        let live = list.traces.iter().find(|trace| trace.id == "live-p-chat").expect("the turn in flight");
        assert_eq!((live.status.as_str(), live.origin.as_str()), ("running", "user"));
        assert!(
            super::detail(
                &ReadCache::new(),
                &home.paths,
                &settings(),
                "live-p-chat",
                &flights,
                &nypi_vault::secrets::SecretScrubber::default()
            )
            .is_some()
        );
        assert!(list.traces.iter().filter(|trace| trace.status == "running").count() == 2);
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
                    ActivationEvent::Started { at: home.ago(30) },
                    stimulated(id),
                ],
            );
        }
        let flight = PlaneLive {
            plane: "chat".into(),
            id: "p-s".into(),
            step: "Writing".into(),
            origin: "Telling the user what the Principal found".into(),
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
                &settings(),
                id,
                std::slice::from_ref(&flight),
                &nypi_vault::secrets::SecretScrubber::default(),
            )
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
                ActivationEvent::Started { at: home.ago(198) },
                finished(&home, 190, "Both through.", 0.001),
            ],
        );
        let reads = ReadCache::new();
        let first =
            detail(&reads, &home.paths, &settings(), "t-a", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap();
        assert!(first.spans.iter().any(|span| span.kind == "activation" && span.ref_id.as_deref() == Some("a-batch")));
        let second =
            detail(&reads, &home.paths, &settings(), "t-b", &[], &nypi_vault::secrets::SecretScrubber::default())
                .unwrap();
        assert_eq!(second.summary.id, "t-b", "a trace of its own");
        assert!(!second.spans.iter().any(|span| span.kind == "activation"));
        let review = second.spans.iter().find(|span| span.kind == "review").expect("where it was reviewed");
        assert_eq!(
            (review.ref_id.as_deref(), review.label.as_str()),
            (Some("a-batch"), "Reviewed with other tasks in a-batch")
        );
        assert!(matches!(&review.detail, SpanPayload::Review { accepted: true, .. }), "{:?}", review.detail);
        let list = list(&reads, &home.paths, &settings(), &query(""), &[]);
        assert_eq!(list.traces.len(), 2);
    }
}
