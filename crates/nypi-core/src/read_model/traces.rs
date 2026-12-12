//! Causal traces (decisions D107, D121): one piece of work followed across the planes, from what
//! they keep on disk, with no store of its own. The board draws a trace's spans from this graph,
//! `inspect_system` and `nypi trace` describe it in text; neither stitches traces itself.
//!
//! The links, all written by the planes: a user's chat turn names the activations its signals
//! became; a lookup names the turn it follows; a task names the activation that started it
//! (`spawned_by_activation`) and the task it works for (`parent`); a review activation names the
//! tasks it settled in its trigger; a stimulus turn names the activation that asked for it, and a
//! `direct` task's answer (decision D105) names its delivery (`Stimulus::direct`) and its task.
//! Every record written since decision D121 also carries the trace it belongs to (`trace_id`):
//! the id of the user's turn that began it, or of the activation a schedule, inbound material,
//! or a review began, or of a task started from a terminal. Where a record's links above it
//! are gone (a log cut short, an activation's story lost), its `trace_id` still puts it in its
//! trace. Whatever has no link above it begins a trace of its own, called by its id (`c-…`,
//! `a-…`, `t-…`), which is URL-safe as it is.
//!
//! Records written before D121 have neither `trace_id` nor the direct marker: a direct task's
//! answer among them is matched to its line in the decision journal by time and headline, as
//! before, and nothing newer is ever matched that way.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use super::activations::{self, Act};
use super::audit::{AuditScan, Origin, ms_of};
use super::cache::{Inputs, ReadCache};
use super::usage::Usage;
use crate::chat::TurnRecord;
use crate::config::Paths;
use crate::ledger::{Ledger, TaskId, TaskRecord, process_alive};
use crate::principal::{self, ActivationLine, Decision, Settled, Trigger};

/// How long before its journal line a direct task's stimulus turn of a log before D121 may have
/// been logged.
const LEGACY_DELIVERY_SLACK_MS: i64 = 5_000;

// ---------------------------------------------------------------------------------------------
// What links what.

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Node {
    Turn(usize),
    Act(String),
    Task(String),
}

/// Where a trace began.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TraceOrigin {
    /// A chat turn of the user's.
    User,
    Schedule,
    /// Material on the inbound webhook.
    Webhook,
    /// A Global Duty Review.
    Dmn,
    /// Anything else: a task from a terminal, a stimulus with nothing above it.
    Direct,
}

impl TraceOrigin {
    /// As a model reads it (`inspect_system`), and as the board's addresses name it (`?origin=`).
    pub fn label(self) -> &'static str {
        match self {
            TraceOrigin::User => "user",
            TraceOrigin::Schedule => "schedule",
            TraceOrigin::Webhook => "webhook",
            TraceOrigin::Dmn => "dmn",
            TraceOrigin::Direct => "direct",
        }
    }
}

/// A stimulus turn that carried a `direct` task's answer (decision D105): the task, and the
/// journal's line of the delivery when there is one.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    pub task: String,
    pub line: Option<usize>,
}

/// What links, as the planes' logs stand: the turns and the activations that their signals
/// became, the activation index, the ledger, the decision journal, and the direct deliveries
/// among them. Kept in the reader's `ReadCache` as a view of those four logs (decision D157), so
/// a look at logs nothing was appended to indexes none of it again; any of them appended to,
/// replaced, or cut short, and it is made again from what they hold.
pub struct Links {
    pub turns: Arc<Vec<TurnRecord>>,
    pub turn_index: HashMap<String, usize>,
    /// The turn whose signal became each activation.
    pub signalled: HashMap<String, usize>,
    /// A user's activation that joined one already running, and that one (decision D84).
    pub joined: HashMap<String, String>,
    pub lines: Arc<Vec<ActivationLine>>,
    /// The ledger's shared snapshot: read, never copied.
    pub tasks: Arc<BTreeMap<TaskId, TaskRecord>>,
    /// The journal's shared snapshot: read, never copied.
    pub decisions: Arc<Vec<Decision>>,
    /// Stimulus turns that carried a `direct` task's answer.
    pub delivered: HashMap<usize, Delivery>,
}

/// Everything the planes keep that links, for one answer: the links as kept, and what is read
/// afresh each time (the Principal's status and which of its activations a process holds).
pub struct Store<'p> {
    pub paths: &'p Paths,
    reads: &'p ReadCache,
    pub now: i64,
    links: Arc<Links>,
    /// The stories asked for so far: one answer sees one state of each.
    acts: RefCell<HashMap<String, Option<Arc<Act>>>>,
    /// The activations whose process says they run now.
    pub alive: HashSet<String>,
    /// The activation the Principal is on now (not set aside or waiting).
    pub active: Option<String>,
}

impl std::ops::Deref for Store<'_> {
    type Target = Links;

    fn deref(&self) -> &Links {
        &self.links
    }
}

pub fn turn_end(turn: &TurnRecord) -> i64 {
    ms_of(&turn.at).unwrap_or(0)
}

pub fn turn_start(turn: &TurnRecord) -> i64 {
    turn_end(turn) - turn.duration_ms as i64
}

impl Links {
    /// The links of `paths`' logs as they stand, each log recorded in `inputs` before it is read.
    fn read(paths: &Paths, inputs: &mut Inputs) -> std::io::Result<Links> {
        inputs.read(paths.chat_turns());
        let turns = crate::chat::turn_log(paths).read(crate::chat::ChatLog::snapshot)?;
        let turn_index = turns.iter().enumerate().map(|(index, turn)| (turn.turn_id.clone(), index)).collect();
        let mut signalled = HashMap::new();
        for (index, turn) in turns.iter().enumerate() {
            for signal in &turn.signals_fired {
                signalled.entry(signal.activation_id.clone()).or_insert(index);
            }
        }
        inputs.read(paths.activations_index());
        let lines = crate::jsonl::records::<ActivationLine>(&paths.activations_index())?;
        let joined = lines
            .iter()
            .filter(|line| line.state == "joined" && line.kind == "userSignal" && !line.summary.is_empty())
            .map(|line| (line.id.clone(), line.summary.clone()))
            .collect();
        inputs.read(paths.ledger());
        let tasks = Ledger::new(paths.ledger()).try_snapshot()?;
        inputs.read(paths.decisions());
        let decisions = crate::jsonl::records::<Decision>(&paths.decisions())?;
        let mut links =
            Links { turns, turn_index, signalled, joined, lines, tasks, decisions, delivered: HashMap::new() };
        links.link_deliveries();
        links.match_legacy_deliveries();
        Ok(links)
    }

    /// Each `direct` task's answer marked as such (decision D121): its task by the stimulus's own
    /// `task_ids`, its journal line by the delivery's id.
    fn link_deliveries(&mut self) {
        for (index, turn) in self.turns.iter().enumerate() {
            let Some(stimulus) = turn.stimulus.as_ref().filter(|_| turn.origin == "principalStimulus") else {
                continue;
            };
            let (Some(delivery), Some(task)) = (&stimulus.direct, stimulus.task_ids.first()) else { continue };
            let line = self
                .decisions
                .iter()
                .position(|decision| decision.activation_id == *delivery && decision.disposition == "delivered_direct");
            self.delivered.insert(index, Delivery { task: task.clone(), line });
        }
    }

    /// Each `direct` task's answer of a log before D121, which said neither its trace nor that it
    /// was a delivery: the stimulus turn for the activation above the task, about its headline,
    /// logged next after its journal line. Only records without a `trace_id` are matched, so a
    /// newer stimulus is never taken for an older delivery. Every such line is matched, whatever
    /// window is asked for: no line written since D121 is one, so they are a closed set, and the
    /// links are kept for every window alike (decision D157).
    fn match_legacy_deliveries(&mut self) {
        for (line, decision) in self.decisions.iter().enumerate() {
            if decision.disposition != "delivered_direct" || decision.trace_id.is_some() {
                continue;
            }
            let Some(at) = ms_of(&decision.at) else { continue };
            let Some(task) = decision.tasks_touched.first() else { continue };
            let activation = self
                .tasks
                .get(&TaskId(task.clone()))
                .and_then(|task| task.spawned_by_activation.clone())
                .unwrap_or_else(|| decision.activation_id.clone());
            let turn = self
                .turns
                .iter()
                .enumerate()
                .filter(|(index, turn)| {
                    let Some(stimulus) = &turn.stimulus else { return false };
                    turn.origin == "principalStimulus"
                        && turn.trace_id.is_none()
                        && stimulus.direct.is_none()
                        && !self.delivered.contains_key(index)
                        && stimulus.activation == activation
                        && turn_end(turn) >= at - LEGACY_DELIVERY_SLACK_MS
                        && (stimulus.headline.is_empty() || decision.topic.contains(&stimulus.headline))
                })
                .min_by_key(|(_, turn)| turn_end(turn))
                .map(|(index, _)| index);
            if let Some(turn) = turn {
                self.delivered.insert(turn, Delivery { task: task.clone(), line: Some(line) });
            }
        }
    }
}

impl<'p> Store<'p> {
    /// Everything that links: the links as `reads` keeps them for `paths`' logs as they stand,
    /// and the Principal's status read now.
    pub fn open(reads: &'p ReadCache, paths: &'p Paths, now: i64) -> std::io::Result<Store<'p>> {
        let links = reads
            .try_view(&paths.home, "trace-links", "", |inputs| {
                Links::read(paths, inputs).map(|links| Some(Arc::new(links)))
            })?
            .expect("a successful links read supplies its view");
        let saved = principal::saved_status(paths);
        let active = saved.as_ref().and_then(|saved| saved.status.active.as_ref().map(|view| view.id.clone()));
        let alive = saved.map(|saved| activations::held(&saved.status)).unwrap_or_default();
        Ok(Store { paths, reads, now, links, acts: RefCell::default(), alive, active })
    }

    pub fn act(&self, id: &str) -> Option<Arc<Act>> {
        if let Some(known) = self.acts.borrow().get(id) {
            return known.clone();
        }
        let act = activations::act(self.reads, self.paths, id);
        self.acts.borrow_mut().insert(id.to_string(), act.clone());
        act
    }

    pub fn task(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.get(&TaskId(id.to_string()))
    }

    fn settled_task(&self, settled: &Settled) -> Option<Node> {
        [settled.ledger_id(), settled.task.as_str()]
            .into_iter()
            .find(|id| self.task(id).is_some())
            .map(|id| Node::Task(id.to_string()))
    }

    /// The trace a node's own record says it is of, when it says (decision D121).
    pub fn written_trace(&self, node: &Node) -> Option<String> {
        match node {
            Node::Turn(index) => self.turns[*index].trace_id.clone(),
            Node::Act(id) => self.act(id).and_then(|act| act.trace_id.clone()),
            Node::Task(id) => self.task(id).and_then(|task| task.trace_id.clone()),
        }
    }

    /// What a node hangs from: the link its record names, or, where that is gone, the root of
    /// the trace it says it is of.
    pub fn parent(&self, node: &Node) -> Option<Node> {
        self.linked_parent(node).or_else(|| {
            let trace = self.written_trace(node)?;
            let root = self.node_of(&trace)?;
            (root != *node).then_some(root)
        })
    }

    fn linked_parent(&self, node: &Node) -> Option<Node> {
        match node {
            Node::Turn(index) => {
                let turn = &self.turns[*index];
                if turn.origin == "principalStimulus" {
                    if let Some(delivery) = self.delivered.get(index)
                        && self.task(&delivery.task).is_some()
                    {
                        return Some(Node::Task(delivery.task.clone()));
                    }
                    let id = &turn.stimulus.as_ref()?.activation;
                    return self.act(id).map(|_| Node::Act(id.clone()));
                }
                // A lookup follows the reply that promised it (decision D114): one trace.
                if let Some(parent) = turn.parent_turn_id.as_ref().and_then(|id| self.turn_index.get(id)) {
                    return Some(Node::Turn(*parent));
                }
                // A turn whose every signal joined an activation already running is part of
                // that activation's work.
                let signals = &turn.signals_fired;
                let host = signals.first().and_then(|signal| self.joined.get(&signal.activation_id))?;
                let all_joined = signals.iter().all(|signal| self.joined.contains_key(&signal.activation_id));
                (all_joined && self.signalled.get(host) != Some(index) && self.act(host).is_some())
                    .then(|| Node::Act(host.clone()))
            }
            Node::Act(id) => {
                let act = self.act(id)?;
                match act.trigger.as_ref()? {
                    Trigger::UserSignal { .. } => self.signalled.get(id).map(|index| Node::Turn(*index)),
                    Trigger::TaskSettled(settled) => self.settled_task(settled),
                    Trigger::TaskSettledBatch { tasks } => tasks.iter().find_map(|settled| self.settled_task(settled)),
                    _ => None,
                }
            }
            Node::Task(id) => {
                let task = self.task(id)?;
                if let Some(parent) = &task.parent
                    && self.tasks.contains_key(parent)
                {
                    return Some(Node::Task(parent.0.clone()));
                }
                let activation = task.spawned_by_activation.as_ref()?;
                self.act(activation).map(|_| Node::Act(activation.clone()))
            }
        }
    }

    pub fn root_of(&self, node: &Node) -> Node {
        let mut seen = HashSet::new();
        let mut at = node.clone();
        while seen.insert(at.clone()) {
            match self.parent(&at) {
                Some(parent) if !seen.contains(&parent) => at = parent,
                _ => break,
            }
        }
        at
    }

    /// A node's id: a trace is called by its root's.
    pub fn trace_id(&self, node: &Node) -> String {
        match node {
            Node::Turn(index) => self.turns[*index].turn_id.clone(),
            Node::Act(id) | Node::Task(id) => id.clone(),
        }
    }

    /// The trace a turn, activation, or task is in.
    pub fn trace_of(&self, id: &str) -> Option<String> {
        self.node_of(id).map(|node| self.trace_id(&self.root_of(&node)))
    }

    /// What an id names: a turn, an activation, or a task.
    pub fn node_of(&self, id: &str) -> Option<Node> {
        if let Some(index) = self.turn_index.get(id) {
            return Some(Node::Turn(*index));
        }
        if self.task(id).is_some() {
            return Some(Node::Task(id.to_string()));
        }
        self.act(id).map(|_| Node::Act(id.to_string()))
    }

    pub fn start(&self, node: &Node) -> i64 {
        match node {
            Node::Turn(index) => turn_start(&self.turns[*index]),
            Node::Act(id) => self.act(id).map_or(self.now, |act| act.created),
            Node::Task(id) => self.task(id).and_then(|task| ms_of(&task.created)).unwrap_or(self.now),
        }
    }

    /// Everything with something in it from `cutoff` on.
    pub fn nodes(&self, cutoff: i64) -> Vec<Node> {
        let mut nodes: Vec<Node> = Vec::new();
        for (index, turn) in self.turns.iter().enumerate() {
            if turn_end(turn) >= cutoff {
                nodes.push(Node::Turn(index));
            }
        }
        let mut acts: HashSet<&str> = HashSet::new();
        for line in self.lines.iter() {
            if ms_of(&line.at).is_some_and(|at| at >= cutoff) && acts.insert(&line.id) {
                nodes.push(Node::Act(line.id.clone()));
            }
        }
        for task in self.tasks.values() {
            let recent = [&task.created, &task.heartbeat_at].iter().any(|at| ms_of(at).is_some_and(|at| at >= cutoff));
            if recent {
                nodes.push(Node::Task(task.id.0.clone()));
            }
        }
        nodes
    }

    /// Where a trace began.
    pub fn origin(&self, root: &Node) -> TraceOrigin {
        match root {
            Node::Turn(index) if self.turns[*index].origin == "userSay" => TraceOrigin::User,
            Node::Turn(_) => TraceOrigin::Direct,
            Node::Act(id) => match self.act(id).map(|act| act.kind.clone()).unwrap_or_default().as_str() {
                "userSignal" => TraceOrigin::User,
                "schedulePrompt" => TraceOrigin::Schedule,
                "inbound" => TraceOrigin::Webhook,
                "idle" => TraceOrigin::Dmn,
                _ => TraceOrigin::Direct,
            },
            Node::Task(id) => {
                let origin = self.task(id).map(|task| task.origin.to_lowercase()).unwrap_or_default();
                if origin.contains("schedul") {
                    TraceOrigin::Schedule
                } else if origin.contains("dmn") || origin.contains("idle") {
                    TraceOrigin::Dmn
                } else if origin.contains("webhook") || origin.contains("inbound") {
                    TraceOrigin::Webhook
                } else {
                    TraceOrigin::Direct
                }
            }
        }
    }

    /// The activations that reviewed a task together with others (`TaskSettledBatch`), when the
    /// task's own trace is not where the review hangs: the review is in the first task's trace,
    /// and each other task's trace shows where it was reviewed.
    pub fn reviewed_elsewhere(&self, nodes: &[Node]) -> HashMap<String, Vec<String>> {
        let mut elsewhere: HashMap<String, Vec<String>> = HashMap::new();
        for node in nodes {
            let Node::Act(id) = node else { continue };
            let Some(act) = self.act(id) else { continue };
            let Some(Trigger::TaskSettledBatch { tasks }) = &act.trigger else { continue };
            let host = self.parent(node);
            for settled in tasks {
                if let Some(task) = self.settled_task(settled)
                    && Some(&task) != host.as_ref()
                    && let Node::Task(task) = task
                {
                    elsewhere.entry(task).or_default().push(id.clone());
                }
            }
        }
        elsewhere
    }
}

/// The traces of everything with something in it from a time on, as a forest.
pub struct Graph {
    pub children: BTreeMap<Node, Vec<Node>>,
    pub roots: Vec<Node>,
    /// The tasks reviewed in a batch whose review hangs in another trace, and those reviews.
    pub reviewed_elsewhere: HashMap<String, Vec<String>>,
}

impl Graph {
    /// Every node with something in it from `cutoff` on, and every node above one.
    pub fn new(store: &Store, cutoff: i64) -> Graph {
        let mut set: HashSet<Node> = HashSet::new();
        let mut queue: Vec<Node> = store.nodes(cutoff);
        let mut parents: HashMap<Node, Option<Node>> = HashMap::new();
        while let Some(node) = queue.pop() {
            if !set.insert(node.clone()) {
                continue;
            }
            let parent = store.parent(&node);
            if let Some(parent) = &parent
                && !set.contains(parent)
            {
                queue.push(parent.clone());
            }
            parents.insert(node, parent);
        }
        let mut children: BTreeMap<Node, Vec<Node>> = BTreeMap::new();
        let mut roots = Vec::new();
        let nodes: Vec<Node> = parents.keys().cloned().collect();
        for (node, parent) in parents {
            match parent {
                Some(parent) => children.entry(parent).or_default().push(node),
                None => roots.push(node),
            }
        }
        for list in children.values_mut() {
            list.sort_by_key(|node| (store.start(node), node.clone()));
        }
        roots.sort_by_key(|node| (store.start(node), node.clone()));
        Graph { reviewed_elsewhere: store.reviewed_elsewhere(&nodes), children, roots }
    }

    /// Every node of the trace under `root`, root first, in the order they began.
    pub fn members(&self, root: &Node) -> Vec<Node> {
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        let mut seen = HashSet::new();
        while let Some(node) = stack.pop() {
            if !seen.insert(node.clone()) {
                continue;
            }
            for child in self.children.get(&node).into_iter().flatten().rev() {
                stack.push(child.clone());
            }
            out.push(node);
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// The workers' records, by task.

/// What the workers' records say of each task.
#[derive(Default)]
pub struct Work {
    pub usage: Usage,
    pub model: String,
    pub error: bool,
    /// Indexes into the scan's tools and harness notes.
    pub tools: Vec<usize>,
    pub harness: Vec<usize>,
}

/// Which task each record of the audit log is of: the one it names (decision D135), else, for the
/// records written before they named one, by its cause, a pulse a run of the task hangs from (any
/// of its rounds', and every pulse that pulse led to), or by its session when that is a child
/// task's own.
pub fn assign(audit: &AuditScan, tasks: &BTreeMap<TaskId, TaskRecord>) -> HashMap<String, Work> {
    let mut by_pulse: HashMap<&str, &str> = HashMap::new();
    for task in tasks.values() {
        for pulse in &task.pulses {
            by_pulse.insert(&pulse.0, &task.id.0);
        }
    }
    for (id, causation) in &audit.pulses {
        if by_pulse.contains_key(id.as_str()) {
            continue;
        }
        if let Some(task) = causation.as_ref().and_then(|cause| by_pulse.get(cause.as_str())).copied() {
            by_pulse.insert(id, task);
        }
    }
    let mut by_session: HashMap<&str, Vec<&TaskRecord>> = HashMap::new();
    for task in tasks.values() {
        by_session.entry(task.session_id.as_str()).or_default().push(task);
    }
    for list in by_session.values_mut() {
        list.sort_by(|a, b| a.created.cmp(&b.created));
    }
    let older = |origin: &Origin, at: i64| -> Option<String> {
        let by_cause = by_pulse.get(origin.cause.as_str()).map(|task| task.to_string());
        // A delegated child runs in a session of its own, under its parent's pulses.
        let own = by_cause.as_ref().and_then(|id| tasks.get(&TaskId(id.clone()))).map(|task| task.session_id.as_str());
        if by_cause.is_some() && (own == Some(origin.session.as_str()) || origin.session.is_empty()) {
            return by_cause;
        }
        let in_session = by_session.get(origin.session.as_str()).and_then(|list| {
            list.iter().rev().find(|task| ms_of(&task.created).is_some_and(|created| created <= at + 60_000))
        });
        in_session.map(|task| task.id.0.clone()).or(by_cause)
    };
    let task_of = |origin: &Origin, at: i64| origin.task.clone().or_else(|| older(origin, at));
    let mut work: HashMap<String, Work> = HashMap::new();
    for call in &audit.calls {
        if let Some(task) = task_of(&call.origin, call.at) {
            let entry = work.entry(task).or_default();
            entry.usage.add(&call.usage);
            entry.error |= call.error;
            if !call.model.is_empty() {
                entry.model = call.model.clone();
            }
        }
    }
    for (index, tool) in audit.tools.iter().enumerate() {
        if let Some(task) = task_of(&tool.origin, tool.at) {
            work.entry(task).or_default().tools.push(index);
        }
    }
    for (index, note) in audit.harness.iter().enumerate().filter(|(_, note)| note.plane == "worker") {
        if let Some(task) = task_of(&note.origin, note.at) {
            work.entry(task).or_default().harness.push(index);
        }
    }
    work
}

// ---------------------------------------------------------------------------------------------
// In text: what `inspect_system` and `nypi trace` say of a trace.

fn one_line(text: &str, chars: usize) -> String {
    principal::one_line(text, chars)
}

/// A trace read in text, as Lucia's lookups and `nypi trace` see it.
pub struct Outline<'s, 'p> {
    store: &'s Store<'p>,
    graph: &'s Graph,
    work: HashMap<String, Work>,
}

impl<'s, 'p> Outline<'s, 'p> {
    /// The graph, with the workers' spending from the audit log of its window.
    pub fn new(store: &'s Store<'p>, graph: &'s Graph, reads: &ReadCache, since: i64) -> std::io::Result<Self> {
        let audit = reads.audit_scan(&store.paths.audit(), store.now, since)?;
        Ok(Outline { work: assign(&audit, &store.tasks), store, graph })
    }

    /// The trace under `root`: a head line (its id, where it began, its planes, its spending)
    /// and a line for each turn, activation, and task, indented under what it hangs from.
    /// `deep` adds what each turn replied and each activation concluded.
    pub fn trace(&self, root: &Node, deep: bool) -> String {
        let members = self.graph.members(root);
        let mut usage = Usage::default();
        let mut planes: Vec<&str> = Vec::new();
        for node in &members {
            let (plane, spent) = match node {
                Node::Turn(index) => {
                    let turn = &self.store.turns[*index];
                    let spent = Usage {
                        input_tokens: turn.input_tokens,
                        cache_read_tokens: turn.cache_read_tokens,
                        cache_write_tokens: turn.cache_write_tokens,
                        output_tokens: turn.output_tokens,
                        cost: turn.cost,
                    };
                    ("chat", spent)
                }
                Node::Act(id) => ("principal", self.store.act(id).map(|act| act.usage).unwrap_or_default()),
                Node::Task(id) => ("worker", self.work.get(id).map(|work| work.usage).unwrap_or_default()),
            };
            usage.add(&spent);
            if !planes.contains(&plane) {
                planes.push(plane);
            }
        }
        let hit = usage.cache_hit_pct().map(|pct| format!(", {pct:.0}% from cache")).unwrap_or_default();
        let mut text = format!(
            "### Trace {} ({}; {}): {} prompt token(s){hit}, {} out, ${:.4}",
            self.store.trace_id(root),
            self.store.origin(root).label(),
            planes.join(" → "),
            usage.prompt_tokens(),
            usage.output_tokens,
            usage.cost
        );
        self.node(root, 0, deep, &mut text, &mut HashSet::new());
        text
    }

    fn node(&self, node: &Node, depth: usize, deep: bool, text: &mut String, seen: &mut HashSet<Node>) {
        if !seen.insert(node.clone()) {
            return;
        }
        let pad = "  ".repeat(depth);
        match node {
            Node::Turn(index) => {
                let turn = &self.store.turns[*index];
                let said = turn
                    .user_text
                    .as_deref()
                    .map(|text| format!("\"{}\"", one_line(text, 100)))
                    .or_else(|| {
                        turn.stimulus.as_ref().map(|s| format!("(from the Principal) {}", one_line(&s.headline, 100)))
                    })
                    .unwrap_or_else(|| "(no words)".into());
                let delivered = if self.store.delivered.contains_key(index) { ", delivered direct" } else { "" };
                let _ = write!(
                    text,
                    "\n{pad}- chat {} {} [{}{delivered}] {said}: first reply in {} ms, turn {} ms, {} read(s)",
                    turn.turn_id,
                    turn.at.get(..19).unwrap_or_default(),
                    turn.origin,
                    turn.ttft_ms,
                    turn.duration_ms,
                    turn.tool_calls.len()
                );
                if turn.tool_calls.iter().any(|call| call.is_error) {
                    text.push_str(" (some failed)");
                }
                if deep {
                    let _ = write!(text, "\n{pad}  replied: {}", one_line(&turn.reply_text, 300));
                }
            }
            Node::Act(id) => {
                let Some(act) = self.store.act(id) else { return };
                let state = match act.finished {
                    Some(_) => "finished",
                    None if self.store.alive.contains(id) => "running",
                    None => "cut off",
                };
                let _ = write!(
                    text,
                    "\n{pad}- Principal {id} [{} {}] {}: {state}, ${:.4}",
                    act.priority.split_whitespace().next().unwrap_or_default(),
                    act.kind,
                    one_line(&act.topic, 100),
                    act.usage.cost
                );
                for decision in self.store.decisions.iter().filter(|d| d.activation_id == *id) {
                    let summary = one_line(&decision.summary, if deep { 400 } else { 140 });
                    let _ = write!(text, "\n{pad}  decided: {summary} [{}]", decision.disposition);
                }
                let sent_back = act.sent_back();
                if act.is_review() && act.finished.is_some() {
                    let _ = write!(
                        text,
                        "\n{pad}  review: {}",
                        if sent_back.is_empty() {
                            "accepted".to_string()
                        } else {
                            format!("sent back {}", sent_back.join(", "))
                        }
                    );
                }
            }
            Node::Task(id) => {
                let Some(task) = self.store.task(id) else { return };
                let work = self.work.get(id);
                let _ = write!(
                    text,
                    "\n{pad}- task {id} {}: {} ({} tool call(s), ${:.4})",
                    task.standing(process_alive).label(),
                    one_line(&task.title(), 100),
                    work.map_or(0, |work| work.tools.len()),
                    work.map_or(0.0, |work| work.usage.cost)
                );
                for review in self.graph.reviewed_elsewhere.get(id).into_iter().flatten() {
                    let _ = write!(text, "\n{pad}  reviewed with other tasks in {review}");
                }
                if deep && !task.note.trim().is_empty() {
                    let _ = write!(text, "\n{pad}  its last word: {}", one_line(&task.note, 300));
                }
            }
        }
        for child in self.graph.children.get(node).into_iter().flatten() {
            self.node(child, depth + 1, deep, text, seen);
        }
    }
}

/// The traces with anything in them from `since` on, newest first, at most `limit`, in text; or
/// the one trace `id` (a turn, an activation, or a task of it) is in, in depth.
pub fn describe(
    reads: &ReadCache,
    paths: &Paths,
    id: Option<&str>,
    since: i64,
    limit: usize,
) -> Result<String, String> {
    let now = chrono::Utc::now().timestamp_millis();
    match id {
        Some(id) => {
            let store = Store::open(reads, paths, now).map_err(|error| error.to_string())?;
            let node = store.node_of(id).ok_or_else(|| format!("No chat turn, activation, or task {id} is logged."))?;
            let root = store.root_of(&node);
            let from = store.start(&root).min(since);
            let graph = Graph::new(&store, from);
            Ok(Outline::new(&store, &graph, reads, from).map_err(|e| e.to_string())?.trace(&root, true))
        }
        None => {
            let store = Store::open(reads, paths, now).map_err(|error| error.to_string())?;
            let graph = Graph::new(&store, since);
            let outline = Outline::new(&store, &graph, reads, since).map_err(|e| e.to_string())?;
            let mut roots: Vec<&Node> = graph.roots.iter().collect();
            roots.sort_by_key(|root| std::cmp::Reverse(store.start(root)));
            let traces: Vec<String> = roots.into_iter().take(limit).map(|root| outline.trace(root, false)).collect();
            if traces.is_empty() {
                return Ok("No requests through the planes in that window.".into());
            }
            Ok(traces.join("\n\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::{Value, json};

    use super::*;

    struct Home {
        _dir: tempfile::TempDir,
        paths: Paths,
        now: chrono::DateTime<chrono::Utc>,
    }

    impl Home {
        fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths { home: dir.path().to_path_buf() };
            Home { _dir: dir, paths, now: chrono::Utc::now() }
        }

        fn ago(&self, secs: i64) -> String {
            (self.now - chrono::Duration::seconds(secs)).to_rfc3339()
        }

        fn append(&self, path: &std::path::Path, value: Value) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            writeln!(file, "{value}").unwrap();
        }

        fn turn(&self, turn: Value) {
            self.append(&self.paths.chat_turns(), turn);
        }

        /// A user's activation, as its log and index keep it; `trace` as written since D121.
        fn user_activation(&self, id: &str, ago: i64, trace: Option<&str>) {
            let trigger = json!({ "kind": "userSignal", "topic": "Weather", "urgency": "normal", "conversation": "", "gathered": "" });
            let mut created = json!({ "event": "created", "at": self.ago(ago), "priority": "P0", "topic": "Weather", "trigger": trigger });
            let mut line =
                json!({ "id": id, "at": self.ago(ago), "state": "created", "kind": "userSignal", "topic": "Weather" });
            if let Some(trace) = trace {
                created["traceId"] = json!(trace);
                line["traceId"] = json!(trace);
            }
            self.append(&self.paths.activation_log(id), created);
            self.append(&self.paths.activations_index(), line);
        }

        fn task(&self, id: &str, ago: i64, activation: &str, trace: Option<&str>) {
            self.append(
                &self.paths.ledger(),
                json!({ "event": "created", "task": id, "at": self.ago(ago), "goal": "Weather", "prompt": "Weather",
                    "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s", "sessionPath": null,
                    "cwd": "/work", "pid": 0, "pulse": null }),
            );
            let mut campaign =
                json!({ "event": "campaign", "task": id, "at": self.ago(ago), "activation": activation });
            if let Some(trace) = trace {
                campaign["traceId"] = json!(trace);
            }
            self.append(&self.paths.ledger(), campaign);
        }

        fn delivery(&self, id: &str, ago: i64, task: &str, topic: &str, trace: Option<&str>) {
            let mut decision = json!({ "seq": 0, "activationId": id, "at": self.ago(ago), "triggerKind": "taskDelivered",
                "topic": topic, "tasksTouched": [task], "stimulatedChat": true, "disposition": "delivered_direct" });
            if let Some(trace) = trace {
                decision["traceId"] = json!(trace);
            }
            self.append(&self.paths.decisions(), decision);
        }
    }

    /// Logs from before D121 (no `trace_id`, no delivery marker) are stitched as they were: a
    /// direct task's answer by its time and headline. Logs since are linked by ids alone: a marked
    /// delivery to its task however its time and headline read, an unmarked stimulus never to an
    /// older delivery, and a record whose link above is gone to the trace it names.
    #[test]
    fn old_logs_are_matched_as_before_and_new_ones_by_their_ids() {
        let home = Home::new();
        // Before D121.
        home.turn(json!({ "turnId": "c-1", "at": home.ago(600), "origin": "userSay", "userText": "Weather?",
            "signalsFired": [ { "topic": "Weather", "urgency": "normal", "activationId": "a-1" } ] }));
        home.user_activation("a-1", 599, None);
        home.task("t-1", 598, "a-1", None);
        home.delivery("a-d1", 500, "t-1", "Deliver task t-1: Weather", None);
        home.turn(json!({ "turnId": "c-2", "at": home.ago(497), "origin": "principalStimulus",
            "stimulus": { "activation": "a-1", "kind": "result", "headline": "Weather", "mustConvey": ["Sunny."], "taskIds": ["t-1"] } }));
        // Since D121.
        home.turn(json!({ "turnId": "c-3", "at": home.ago(400), "origin": "userSay", "userText": "Weather there?",
            "traceId": "c-3", "signalsFired": [ { "topic": "Weather", "urgency": "normal", "activationId": "a-3" } ] }));
        home.user_activation("a-3", 399, Some("c-3"));
        home.task("t-3", 398, "a-3", Some("c-3"));
        // Its line long before the turn, and about another headline: no window or words would match.
        home.delivery("a-d3", 390, "t-3", "Deliver task t-3: Forecast", Some("c-3"));
        home.turn(json!({ "turnId": "c-4", "at": home.ago(100), "origin": "principalStimulus", "traceId": "c-3",
            "stimulus": { "activation": "a-3", "kind": "result", "headline": "Weather", "mustConvey": ["Rain."],
                "taskIds": ["t-3"], "traceId": "c-3", "direct": "a-d3" } }));
        // A message of the old activation's written since, unmarked, about the old delivery's
        // headline and logged before its turn: the old window would take it for the delivery.
        home.turn(json!({ "turnId": "c-5", "at": home.ago(499), "origin": "principalStimulus", "traceId": "c-1",
            "stimulus": { "activation": "a-1", "kind": "update", "headline": "Weather", "mustConvey": [], "traceId": "c-1" } }));
        // A task whose activation's story is gone: the trace it names still holds it.
        home.task("t-9", 300, "a-gone", Some("c-3"));

        let now = home.now.timestamp_millis();
        let reads = ReadCache::new();
        let store = Store::open(&reads, &home.paths, now).unwrap();
        let turn = |id: &str| store.turn_index[id];
        assert_eq!(store.delivered[&turn("c-2")], Delivery { task: "t-1".into(), line: Some(0) }, "matched as before");
        assert_eq!(store.trace_of("c-2").as_deref(), Some("c-1"));
        assert_eq!(store.delivered[&turn("c-4")], Delivery { task: "t-3".into(), line: Some(1) }, "linked by its ids");
        assert_eq!(store.parent(&Node::Turn(turn("c-4"))), Some(Node::Task("t-3".into())));
        assert!(!store.delivered.contains_key(&turn("c-5")), "a newer stimulus is no older delivery");
        assert_eq!(store.parent(&Node::Turn(turn("c-5"))), Some(Node::Act("a-1".into())));
        assert_eq!(store.parent(&Node::Task("t-9".into())), Some(Node::Turn(turn("c-3"))));
        for id in ["c-3", "a-3", "t-3", "c-4", "t-9"] {
            assert_eq!(store.trace_of(id).as_deref(), Some("c-3"), "{id}");
        }
        for id in ["a-1", "t-1", "c-2", "c-5"] {
            assert_eq!(store.trace_of(id).as_deref(), Some("c-1"), "{id}");
        }
        let graph = Graph::new(&store, now - 3_600_000);
        assert_eq!(graph.roots.len(), 2);
        let text = describe(&reads, &home.paths, Some("t-9"), now - 3_600_000, 1).unwrap();
        assert!(text.starts_with("### Trace c-3 (user;"), "{text}");
        assert!(text.contains("[principalStimulus, delivered direct]"), "{text}");
    }

    /// A record is the task's it names, whatever its cause and session say, which a run of a later
    /// task in the same session within the minute used to confuse; one written before records named
    /// a task is placed by any of its rounds' pulses, else by its session (decision D135).
    #[test]
    fn a_record_is_of_the_task_it_names() {
        let home = Home::new();
        let created = |id: &str, ago: i64, pulse: &str| {
            json!({ "event": "created", "task": id, "at": home.ago(ago), "goal": id, "prompt": id, "owner": "lucia",
                "origin": "user", "parent": null, "sessionId": "s", "sessionPath": null, "cwd": "/", "pid": 0, "pulse": pulse })
        };
        home.append(&home.paths.ledger(), created("t-1", 100, "p-1"));
        home.append(&home.paths.ledger(), created("t-2", 70, "p-2"));
        home.append(
            &home.paths.ledger(),
            json!({ "event": "reopened", "task": "t-1", "at": home.ago(40), "round": 1, "prompt": "again", "pid": 0, "pulse": "p-3" }),
        );
        let call = |ago: i64, cause: &str, session: &str, task: Option<(&str, u32)>| {
            let mut record = json!({ "ts": home.ago(ago), "source": "agent", "session": session, "cause": cause,
                "payload": { "type": "message_end", "message": { "role": "assistant", "content": [],
                    "usage": { "input": 1 }, "stopReason": "stop" } } });
            if let Some((task, round)) = task {
                record["taskId"] = json!(task);
                record["round"] = json!(round);
            }
            record
        };
        let records = [
            call(99, "p-1", "s", None),
            call(39, "p-3", "s", None),
            call(95, "p-elsewhere", "s", Some(("t-1", 0))),
            call(38, "p-2", "s-2", Some(("t-1", 1))),
            call(60, "p-2", "s", None),
            // Untagged and of no known pulse: by its session, the newest begun by a minute later.
            call(50, "p-lost", "s", None),
        ];
        let audit = super::super::audit::scan(&records, 0);
        let tasks = Ledger::new(home.paths.ledger()).load();
        let work = assign(&audit, &tasks);
        assert_eq!((work["t-1"].usage.input_tokens, work["t-2"].usage.input_tokens), (4, 2));
    }
}
