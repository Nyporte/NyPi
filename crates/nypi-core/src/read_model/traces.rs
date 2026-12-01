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
//! or idle time began, or of a task started from a terminal. Where a record's links above it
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
use std::rc::Rc;

use super::audit::{AuditScan, ms_of};
use super::cache::ReadCache;
use super::usage::Usage;
use crate::chat::TurnRecord;
use crate::config::Paths;
use crate::ledger::{Ledger, TaskId, TaskRecord};
use crate::principal::{self, ActivationEvent, ActivationLine, Decision, DecisionJournal, Settled, Trigger};

/// How long before its journal line a direct task's stimulus turn of a log before D121 may have
/// been logged.
const LEGACY_DELIVERY_SLACK_MS: i64 = 5_000;

// ---------------------------------------------------------------------------------------------
// Activations.

/// One activation's story, read from its log once.
pub struct Act {
    pub id: String,
    pub created: i64,
    pub priority: String,
    pub kind: String,
    pub topic: String,
    pub trigger: Option<Trigger>,
    /// The trace its log says it is of (decision D121).
    pub trace_id: Option<String>,
    pub finished: Option<i64>,
    pub last: i64,
    pub usage: Usage,
    pub model: String,
    pub error: bool,
    pub events: Vec<ActivationEvent>,
}

pub fn event_at(event: &ActivationEvent) -> &str {
    match event {
        ActivationEvent::Created { at, .. }
        | ActivationEvent::Started { at }
        | ActivationEvent::AssistantTurn { at, .. }
        | ActivationEvent::ToolResult { at, .. }
        | ActivationEvent::Joined { at, .. }
        | ActivationEvent::Suspended { at, .. }
        | ActivationEvent::Resumed { at, .. }
        | ActivationEvent::StimulatedChat { at, .. }
        | ActivationEvent::Nudged { at, .. }
        | ActivationEvent::Briefed { at, .. }
        | ActivationEvent::Finished { at, .. } => at,
    }
}

pub fn trigger_kind(trigger: &Trigger) -> String {
    trigger.kind().to_string()
}

impl Act {
    pub fn of(id: &str, events: Vec<ActivationEvent>) -> Option<Act> {
        let first = events.first().and_then(|event| ms_of(event_at(event)))?;
        let mut act = Act {
            id: id.to_string(),
            created: first,
            priority: String::new(),
            kind: String::new(),
            topic: String::new(),
            trigger: None,
            trace_id: None,
            finished: None,
            last: first,
            usage: Usage::default(),
            model: String::new(),
            error: false,
            events: Vec::new(),
        };
        let mut finished_usage = Usage::default();
        for event in &events {
            if let Some(at) = ms_of(event_at(event)) {
                act.last = act.last.max(at);
            }
            match event {
                ActivationEvent::Created { at, priority, topic, trigger, trace_id } => {
                    act.created = ms_of(at).unwrap_or(first);
                    act.priority = priority.label().to_string();
                    // A fired schedule is named by what it asks: activations logged before named it
                    // by the scheduler's note in front of it.
                    act.topic = match &**trigger {
                        Trigger::SchedulePrompt { .. } => trigger.topic(),
                        _ => topic.clone(),
                    };
                    act.kind = trigger_kind(trigger);
                    act.trigger = Some((**trigger).clone());
                    act.trace_id = trace_id.clone();
                }
                ActivationEvent::AssistantTurn {
                    stop_reason,
                    model,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    cost,
                    ..
                } => {
                    act.usage.add(&Usage {
                        input_tokens: *input_tokens,
                        cache_read_tokens: *cache_read_tokens,
                        cache_write_tokens: *cache_write_tokens,
                        output_tokens: *output_tokens,
                        cost: *cost,
                    });
                    act.error = stop_reason == "error";
                    if !model.is_empty() {
                        act.model = model.clone();
                    }
                }
                ActivationEvent::Finished {
                    at,
                    cost,
                    model,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    ..
                } => {
                    act.finished = ms_of(at);
                    finished_usage = Usage {
                        input_tokens: *input_tokens,
                        cache_read_tokens: *cache_read_tokens,
                        cache_write_tokens: *cache_write_tokens,
                        output_tokens: *output_tokens,
                        cost: *cost,
                    };
                    if act.model.is_empty() {
                        act.model = model.clone();
                    }
                }
                _ => {}
            }
        }
        // Logs before D107 keep the spending only on the end, and only the cost of it.
        let tokens = act.usage.input_tokens + act.usage.cache_read_tokens + act.usage.output_tokens;
        if tokens == 0 {
            let cost = act.usage.cost;
            act.usage = finished_usage;
            if act.usage.cost == 0.0 {
                act.usage.cost = cost;
            }
        } else if act.usage.cost == 0.0 {
            act.usage.cost = finished_usage.cost;
        }
        act.events = events;
        Some(act)
    }

    /// The tasks (the pool's names for them) it sent back.
    pub fn sent_back(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| match event {
                ActivationEvent::ToolResult { tool, arguments, is_error: false, .. } if tool == "continue_task" => {
                    arguments["task_id"].as_str().map(|task| task.trim().to_string())
                }
                _ => None,
            })
            .collect()
    }

    pub fn is_review(&self) -> bool {
        matches!(self.trigger, Some(Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. }))
    }
}

// ---------------------------------------------------------------------------------------------
// What links what.

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Node {
    Turn(usize),
    Act(String),
    Task(String),
}

/// A stimulus turn that carried a `direct` task's answer (decision D105): the task, and the
/// journal's line of the delivery when there is one.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    pub task: String,
    pub line: Option<usize>,
}

/// Everything the planes keep that links, read once per answer.
pub struct Store<'p> {
    pub paths: &'p Paths,
    pub now: i64,
    pub turns: std::sync::Arc<Vec<TurnRecord>>,
    pub turn_index: HashMap<String, usize>,
    /// The turn whose signal became each activation.
    pub signalled: HashMap<String, usize>,
    /// A user's activation that joined one already running, and that one (decision D84).
    pub joined: HashMap<String, String>,
    pub lines: std::sync::Arc<Vec<ActivationLine>>,
    pub tasks: BTreeMap<TaskId, TaskRecord>,
    /// The journal's shared snapshot: read, never copied.
    pub decisions: std::sync::Arc<Vec<Decision>>,
    /// Stimulus turns that carried a `direct` task's answer.
    pub delivered: HashMap<usize, Delivery>,
    acts: RefCell<HashMap<String, Option<Rc<Act>>>>,
    /// The activations whose process says they run now.
    pub alive: HashSet<String>,
    /// The activation the Principal is on now (not set aside or waiting).
    pub active: Option<String>,
}

pub fn turn_end(turn: &TurnRecord) -> i64 {
    ms_of(&turn.at).unwrap_or(0)
}

pub fn turn_start(turn: &TurnRecord) -> i64 {
    turn_end(turn) - turn.duration_ms as i64
}

impl<'p> Store<'p> {
    /// Everything that links; direct deliveries of logs before D121 matched from `from` on.
    pub fn open(paths: &'p Paths, now: i64, from: i64) -> Store<'p> {
        let turns = crate::chat::turns(paths);
        let turn_index = turns.iter().enumerate().map(|(index, turn)| (turn.turn_id.clone(), index)).collect();
        let mut signalled = HashMap::new();
        for (index, turn) in turns.iter().enumerate() {
            for signal in &turn.signals_fired {
                signalled.entry(signal.activation_id.clone()).or_insert(index);
            }
        }
        let lines = principal::activation_index(paths);
        let joined = lines
            .iter()
            .filter(|line| line.state == "joined" && line.kind == "userSignal" && !line.summary.is_empty())
            .map(|line| (line.id.clone(), line.summary.clone()))
            .collect();
        let saved = principal::saved_status(paths);
        let active = saved.as_ref().and_then(|saved| saved.status.active.as_ref().map(|view| view.id.clone()));
        let alive = saved
            .map(|saved| {
                let status = saved.status;
                status
                    .active
                    .iter()
                    .chain(&status.suspended)
                    .chain(&status.queued)
                    .map(|view| view.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut store = Store {
            paths,
            now,
            turns,
            turn_index,
            signalled,
            joined,
            lines,
            tasks: Ledger::new(paths.ledger()).load(),
            decisions: DecisionJournal::new(paths).snapshot(),
            delivered: HashMap::new(),
            acts: RefCell::default(),
            alive,
            active,
        };
        store.link_deliveries();
        store.match_legacy_deliveries(from);
        store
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
    /// newer stimulus is never taken for an older delivery.
    fn match_legacy_deliveries(&mut self, from: i64) {
        for (line, decision) in self.decisions.iter().enumerate() {
            if decision.disposition != "delivered_direct" || decision.trace_id.is_some() {
                continue;
            }
            let Some(at) = ms_of(&decision.at).filter(|at| *at >= from - LEGACY_DELIVERY_SLACK_MS) else { continue };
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

    pub fn act(&self, id: &str) -> Option<Rc<Act>> {
        if let Some(known) = self.acts.borrow().get(id) {
            return known.clone();
        }
        let act = Act::of(id, principal::read_activation(self.paths, id)).map(Rc::new);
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

    /// When the thing an id names began, for how far back to read.
    pub fn time_of(&self, id: &str) -> Option<i64> {
        if let Some(index) = self.turn_index.get(id) {
            return Some(turn_start(&self.turns[*index]));
        }
        if let Some(task) = self.task(id) {
            return ms_of(&task.created);
        }
        self.lines.iter().find(|line| line.id == id).and_then(|line| ms_of(&line.at))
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

    /// Where a trace began: `user` (a chat turn of the user's), `schedule`, `webhook`, `dmn` (idle
    /// time), or `direct` (anything else: a task from a terminal, a stimulus with nothing above it).
    pub fn origin(&self, root: &Node) -> &'static str {
        match root {
            Node::Turn(index) if self.turns[*index].origin == "userSay" => "user",
            Node::Turn(_) => "direct",
            Node::Act(id) => match self.act(id).map(|act| act.kind.clone()).unwrap_or_default().as_str() {
                "userSignal" => "user",
                "schedulePrompt" => "schedule",
                "inbound" => "webhook",
                "idle" => "dmn",
                _ => "direct",
            },
            Node::Task(id) => {
                let origin = self.task(id).map(|task| task.origin.to_lowercase()).unwrap_or_default();
                if origin.contains("schedul") {
                    "schedule"
                } else if origin.contains("dmn") || origin.contains("idle") {
                    "dmn"
                } else if origin.contains("webhook") || origin.contains("inbound") {
                    "webhook"
                } else {
                    "direct"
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

/// What the workers' records say of each task, by the pulses they hang from.
#[derive(Default)]
pub struct Work {
    pub usage: Usage,
    pub model: String,
    pub error: bool,
    /// Indexes into the scan's tools and harness notes.
    pub tools: Vec<usize>,
    pub harness: Vec<usize>,
}

/// Which task each record of the audit log is of: by its cause, the pulse its run hangs from
/// (and every pulse that pulse led to), or by its session when that is a child task's own.
pub fn assign(audit: &AuditScan, tasks: &BTreeMap<TaskId, TaskRecord>) -> HashMap<String, Work> {
    let mut by_pulse: HashMap<String, String> = HashMap::new();
    for task in tasks.values() {
        if let Some(pulse) = &task.pulse {
            by_pulse.insert(pulse.0.clone(), task.id.0.clone());
        }
    }
    for (id, causation) in &audit.pulses {
        if by_pulse.contains_key(id) {
            continue;
        }
        if let Some(task) = causation.as_ref().and_then(|cause| by_pulse.get(cause)).cloned() {
            by_pulse.insert(id.clone(), task);
        }
    }
    let mut by_session: HashMap<&str, Vec<&TaskRecord>> = HashMap::new();
    for task in tasks.values() {
        by_session.entry(task.session_id.as_str()).or_default().push(task);
    }
    for list in by_session.values_mut() {
        list.sort_by(|a, b| a.created.cmp(&b.created));
    }
    let task_of = |cause: &str, session: &str, at: i64| -> Option<String> {
        let by_cause = by_pulse.get(cause).cloned();
        // A delegated child runs in a session of its own, under its parent's pulses.
        let own = by_cause.as_ref().and_then(|id| tasks.get(&TaskId(id.clone()))).map(|task| task.session_id.as_str());
        if by_cause.is_some() && (own == Some(session) || session.is_empty()) {
            return by_cause;
        }
        let in_session = by_session.get(session).and_then(|list| {
            list.iter().rev().find(|task| ms_of(&task.created).is_some_and(|created| created <= at + 60_000))
        });
        in_session.map(|task| task.id.0.clone()).or(by_cause)
    };
    let mut work: HashMap<String, Work> = HashMap::new();
    for call in &audit.calls {
        if let Some(task) = task_of(&call.cause, &call.session, call.at) {
            let entry = work.entry(task).or_default();
            entry.usage.add(&call.usage);
            entry.error |= call.error;
            if !call.model.is_empty() {
                entry.model = call.model.clone();
            }
        }
    }
    for (index, tool) in audit.tools.iter().enumerate() {
        if let Some(task) = task_of(&tool.cause, &tool.session, tool.at) {
            work.entry(task).or_default().tools.push(index);
        }
    }
    for (index, note) in audit.harness.iter().enumerate().filter(|(_, note)| note.plane == "worker") {
        if let Some(task) = task_of(&note.cause, &note.session, note.at) {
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
    pub fn new(store: &'s Store<'p>, graph: &'s Graph, reads: &ReadCache, since: i64) -> Self {
        let audit = reads.audit_scan(&store.paths.audit(), store.now, since);
        Outline { work: assign(&audit, &store.tasks), store, graph }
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
            self.store.origin(root),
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
                    task.state.label(),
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
            let store = Store::open(paths, now, now - 30 * 86_400_000);
            let node = store.node_of(id).ok_or_else(|| format!("No chat turn, activation, or task {id} is logged."))?;
            let root = store.root_of(&node);
            let from = store.start(&root).min(since);
            let graph = Graph::new(&store, from);
            Ok(Outline::new(&store, &graph, reads, from).trace(&root, true))
        }
        None => {
            let store = Store::open(paths, now, since);
            let graph = Graph::new(&store, since);
            let outline = Outline::new(&store, &graph, reads, since);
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
        let store = Store::open(&home.paths, now, now - 3_600_000);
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
        let reads = ReadCache::new();
        let text = describe(&reads, &home.paths, Some("t-9"), now - 3_600_000, 1).unwrap();
        assert!(text.starts_with("### Trace c-3 (user;"), "{text}");
        assert!(text.contains("[principalStimulus, delivered direct]"), "{text}");
    }
}
