//! The Principal's activations as every reader sees them (decisions D121, D135): one story of each
//! (`Act`), read from its own log once for each state of the file, and one summary of each (`Row`),
//! from the activations' index and the decision journal. The board's home screen, its Principal
//! page, traces, schedules, telemetry, and the planes' economics are all made of these.
//!
//! What the Principal spent is its model calls' (`Act::calls`, one for each `AssistantTurn`), so an
//! activation still running, set aside, or cut off counts for what it has spent, at the time it
//! spent it. Where a log says nothing of spending (before D107), or is gone, the decision
//! journal's line of the activation stands in.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::audit::ms_of;
use super::cache::{FileStamp, ReadCache};
use super::usage::Usage;
use crate::config::Paths;
use crate::principal::{self, ActivationEvent, ActivationLine, Decision, DecisionJournal, Trigger};

/// One model call of an activation's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub at: i64,
    /// `provider/model`, or the model alone; empty when the line did not say.
    pub model: String,
    pub usage: Usage,
    pub latency_ms: Option<u64>,
    pub error: bool,
}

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
    /// What its calls spent together.
    pub usage: Usage,
    pub calls: Vec<Call>,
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
            calls: Vec::new(),
            model: String::new(),
            error: false,
            events: Vec::new(),
        };
        // What the end of the story says the whole of it spent.
        let mut whole = Call::default();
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
                    act.kind = trigger.kind().to_string();
                    act.trigger = Some((**trigger).clone());
                    act.trace_id = trace_id.clone();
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
                    ..
                } => {
                    act.error = stop_reason == "error";
                    if !model.is_empty() {
                        act.model = model.clone();
                    }
                    act.calls.push(Call {
                        at: ms_of(at).unwrap_or(act.last),
                        model: model.clone(),
                        usage: Usage {
                            input_tokens: *input_tokens,
                            cache_read_tokens: *cache_read_tokens,
                            cache_write_tokens: *cache_write_tokens,
                            output_tokens: *output_tokens,
                            cost: *cost,
                        },
                        latency_ms: (*duration_ms > 0).then_some(*duration_ms),
                        error: act.error,
                    });
                }
                ActivationEvent::Finished {
                    at,
                    cost,
                    model,
                    duration_ms,
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    ..
                } => {
                    act.finished = ms_of(at);
                    whole = Call {
                        at: act.finished.unwrap_or(act.last),
                        model: model.clone(),
                        usage: Usage {
                            input_tokens: *input_tokens,
                            cache_read_tokens: *cache_read_tokens,
                            cache_write_tokens: *cache_write_tokens,
                            output_tokens: *output_tokens,
                            cost: *cost,
                        },
                        latency_ms: (*duration_ms > 0).then_some(*duration_ms),
                        error: act.error,
                    };
                    if act.model.is_empty() {
                        act.model = model.clone();
                    }
                }
                _ => {}
            }
        }
        act.events = events;
        act.spend_at_least(&whole);
        Some(act)
    }

    /// Where its calls say nothing of what they spent, or only of their tokens, put `whole` (what
    /// the activation spent together, as its end or the journal says) on the last of them, and
    /// make one when there is none: logs before D107 kept the spending only on the end.
    fn spend_at_least(&mut self, whole: &Call) {
        let mut spent = Usage::default();
        self.calls.iter().for_each(|call| spent.add(&call.usage));
        if whole.usage != Usage::default() && (spent.prompt_tokens() + spent.output_tokens == 0 || spent.cost == 0.0) {
            if self.calls.is_empty() {
                self.calls.push(Call { usage: Usage::default(), ..whole.clone() });
            }
            let last = self.calls.last_mut().expect("just made sure of one");
            let cost = if spent.cost == 0.0 { whole.usage.cost } else { 0.0 };
            if spent.prompt_tokens() + spent.output_tokens == 0 {
                last.usage.add(&Usage { cost: 0.0, ..whole.usage });
            }
            last.usage.cost += cost;
            if last.model.is_empty() {
                last.model = whole.model.clone();
            }
            spent = Usage::default();
            self.calls.iter().for_each(|call| spent.add(&call.usage));
        }
        self.usage = spent;
    }

    /// Whether the Principal began on it (one that joined another never did).
    pub fn started(&self) -> bool {
        self.events.iter().any(|event| matches!(event, ActivationEvent::Started { .. }))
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

    /// Whether it sent back the task the ledger calls `task`. `continue_task` names a task by the
    /// pool's key, which its settlement gives.
    pub fn sent_back_task(&self, task: &str) -> bool {
        let settled = self.trigger.as_ref().map(Trigger::settled_tasks).unwrap_or_default();
        let key = settled
            .into_iter()
            .find(|settled| settled.ledger_id() == task)
            .map_or_else(|| task.to_string(), |settled| settled.task.clone());
        self.sent_back().contains(&key)
    }

    pub fn is_review(&self) -> bool {
        matches!(self.trigger, Some(Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. }))
    }

    /// The schedule whose prompt it is.
    pub fn schedule(&self) -> Option<&str> {
        match &self.trigger {
            Some(Trigger::SchedulePrompt { schedule, .. }) => Some(schedule),
            _ => None,
        }
    }
}

/// The story of activation `id`, read from its log once for each state of the file; None when none
/// is logged.
pub fn act(reads: &ReadCache, paths: &Paths, id: &str) -> Option<Arc<Act>> {
    reads.file(&paths.activation_log(id), "", |path| {
        // Its values weigh a few times the text they were read from.
        let weight = FileStamp::of(path).map_or(0, |stamp| stamp.length()) * 3;
        Act::of(id, principal::read_activation(paths, id)).map(|act| (act, weight))
    })
}

/// The activations with anything in them from `since` on, oldest first: those the index names
/// from then on, and those begun before and never ended whose log was written to since.
pub fn since(reads: &ReadCache, paths: &Paths, since: i64) -> Vec<Arc<Act>> {
    let lines = principal::activation_index(paths);
    let mut order: Vec<&str> = Vec::new();
    // Whether the index names it since, and whether it says it ended.
    let mut known: HashMap<&str, (bool, bool)> = HashMap::new();
    for line in lines.iter() {
        let entry = known.entry(&line.id).or_insert_with(|| {
            order.push(&line.id);
            (false, false)
        });
        entry.0 |= ms_of(&line.at).is_some_and(|at| at >= since);
        entry.1 |= ended(&line.state);
    }
    let written = |id: &str| {
        FileStamp::of(&paths.activation_log(id))
            .and_then(|stamp| stamp.modified().duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|at| at.as_millis() as i64 >= since)
    };
    order
        .into_iter()
        .filter(|id| {
            let (named, over) = known[id];
            named || (!over && written(id))
        })
        .filter_map(|id| act(reads, paths, id))
        .collect()
}

fn ended(state: &str) -> bool {
    matches!(state, "finished" | "joined")
}

/// A model call of the Principal's, of the activation `activation`.
#[derive(Clone, Debug, PartialEq)]
pub struct Spent {
    pub activation: String,
    pub call: Call,
}

/// The Principal's model calls from `since` to before `until`, as its activations' logs say them;
/// the journal's line of one whose log is gone, or says nothing of what it spent, is one call.
pub fn spent(reads: &ReadCache, paths: &Paths, since: i64, until: i64) -> Vec<Spent> {
    let inside = |at: i64| at >= since && at < until;
    let mut out = Vec::new();
    let mut take = |activation: &str, calls: &[Call]| {
        out.extend(
            calls
                .iter()
                .filter(|call| inside(call.at))
                .map(|call| Spent { activation: activation.to_string(), call: call.clone() }),
        );
    };
    let mut counted: HashSet<String> = HashSet::new();
    for act in self::since(reads, paths, since) {
        if act.usage != Usage::default() {
            counted.insert(act.id.clone());
            take(&act.id, &act.calls);
        }
    }
    for decision in DecisionJournal::new(paths).snapshot().iter() {
        let spending = !decision.model.is_empty() || decision.cost > 0.0 || decision.tokens > 0;
        let Some(at) = ms_of(&decision.at).filter(|at| inside(*at) && spending) else { continue };
        if !counted.insert(decision.activation_id.clone()) {
            continue;
        }
        let logged = act(reads, paths, &decision.activation_id);
        if let Some(act) = logged.as_ref().filter(|act| act.usage != Usage::default()) {
            take(&act.id, &act.calls);
            continue;
        }
        let whole = Call {
            at,
            model: decision.model.clone(),
            usage: usage_of(decision),
            latency_ms: (decision.duration_ms > 0).then_some(decision.duration_ms),
            error: decision.disposition == "error",
        };
        // Its calls are counted from its log where there is one, with the journal's spending.
        let mut calls = logged.map(|act| act.calls.clone()).unwrap_or_default();
        match calls.last_mut() {
            Some(last) => *last = Call { error: last.error, latency_ms: last.latency_ms, ..whole },
            None => calls.push(whole),
        }
        take(&decision.activation_id, &calls);
    }
    out
}

fn usage_of(decision: &Decision) -> Usage {
    Usage {
        input_tokens: decision.input_tokens,
        cache_read_tokens: decision.cache_read_tokens,
        cache_write_tokens: decision.cache_write_tokens,
        output_tokens: decision.output_tokens,
        cost: decision.cost,
    }
}

/// An activation in brief: its course from the index, its decision from the journal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: String,
    pub priority: String,
    pub kind: String,
    pub topic: String,
    /// `queued`, `active`, `suspended`, `joined`, `finished`, or `stopped`: one the index leaves
    /// under way whose process no longer holds it went with that process.
    pub state: String,
    pub created: String,
    pub finished: Option<String>,
    pub summary: String,
    pub disposition: String,
    pub tasks: Vec<String>,
    pub goals: Vec<String>,
    pub stimulated_chat: bool,
    pub tokens: u64,
    pub cost: f64,
}

impl Row {
    fn new(id: &str) -> Row {
        Row { id: id.to_string(), ..Row::default() }
    }

    fn line(&mut self, line: &ActivationLine) {
        if self.created.is_empty() {
            self.created = line.at.clone();
        }
        if let Some(priority) = line.priority {
            self.priority = priority.label().into();
        }
        if !line.kind.is_empty() {
            self.kind = line.kind.clone();
        }
        if !line.topic.is_empty() {
            self.topic = line.topic.clone();
        }
        self.state = match line.state.as_str() {
            "created" => "queued",
            "started" | "resumed" => "active",
            other => other,
        }
        .to_string();
        if ended(&line.state) {
            self.finished = Some(line.at.clone());
            self.summary = line.summary.clone();
        }
    }

    fn decision(&mut self, decision: &Decision) {
        self.summary = decision.summary.clone();
        self.tokens = decision.tokens;
        self.cost = decision.cost;
        self.tasks = decision.tasks_touched.clone();
        self.goals = decision.goals_touched.clone();
        self.stimulated_chat = decision.stimulated_chat;
        self.disposition = decision.disposition.clone();
    }

    /// What it spent so far, for one with no decision yet, and whether it still runs.
    fn settle(&mut self, act: impl FnOnce() -> Option<Arc<Act>>, alive: &HashSet<String>) {
        if matches!(self.state.as_str(), "queued" | "active" | "suspended") && !alive.contains(&self.id) {
            self.state = "stopped".into();
        }
        if self.cost == 0.0
            && self.tokens == 0
            && matches!(self.state.as_str(), "active" | "suspended" | "stopped")
            && let Some(act) = act()
        {
            self.cost = act.usage.cost;
            self.tokens = act.usage.input_tokens + act.usage.output_tokens;
        }
    }
}

/// Every activation, newest first.
pub fn rows(reads: &ReadCache, paths: &Paths) -> Vec<Row> {
    let lines = principal::activation_index(paths);
    let alive = alive(paths);
    let mut rows: Vec<Row> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for line in lines.iter() {
        let index = *at.entry(&line.id).or_insert_with(|| {
            rows.push(Row::new(&line.id));
            rows.len() - 1
        });
        rows[index].line(line);
    }
    for decision in DecisionJournal::new(paths).snapshot().iter() {
        if let Some(index) = at.get(decision.activation_id.as_str()) {
            rows[*index].decision(decision);
        }
    }
    rows.reverse();
    rows.iter_mut().for_each(|row| {
        let id = row.id.clone();
        row.settle(|| act(reads, paths, &id), &alive);
    });
    rows
}

/// The one activation `act`, from what a reader already holds: a trace's detail asks this of
/// every activation in it without reading the logs again.
pub fn row_of(act: &Arc<Act>, lines: &[ActivationLine], decisions: &[Decision], alive: &HashSet<String>) -> Row {
    let mut row = Row::new(&act.id);
    lines.iter().filter(|line| line.id == act.id).for_each(|line| row.line(line));
    decisions.iter().filter(|decision| decision.activation_id == act.id).for_each(|decision| row.decision(decision));
    row.settle(|| Some(act.clone()), alive);
    row
}

/// The activations the Principal's process says it holds now (running, set aside, or queued).
pub fn alive(paths: &Paths) -> HashSet<String> {
    principal::saved_status(paths).map(|saved| held(&saved.status)).unwrap_or_default()
}

/// The activations a status holds.
pub fn held(status: &principal::PrincipalStatus) -> HashSet<String> {
    status.active.iter().chain(&status.suspended).chain(&status.queued).map(|view| view.id.clone()).collect()
}

/// The Principal's reviews of the task the ledger calls `task`, oldest first: the decision of
/// each, and whether it sent the task back (a review of a batch sends back some of its tasks and
/// accepts the rest).
pub fn reviews(reads: &ReadCache, paths: &Paths, task: &str) -> Vec<(Decision, bool)> {
    DecisionJournal::new(paths)
        .snapshot()
        .iter()
        .filter(|decision| matches!(decision.trigger_kind.as_str(), "taskSettled" | "taskSettledBatch"))
        .filter(|decision| decision.tasks_touched.iter().any(|touched| touched == task))
        .map(|decision| {
            let sent_back = act(reads, paths, &decision.activation_id).is_some_and(|act| act.sent_back_task(task));
            (decision.clone(), sent_back)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    struct Home {
        _dir: tempfile::TempDir,
        paths: Paths,
        now: chrono::DateTime<chrono::Utc>,
        reads: ReadCache,
    }

    impl Home {
        fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths { home: dir.path().to_path_buf() };
            Home { _dir: dir, paths, now: chrono::Utc::now(), reads: ReadCache::new() }
        }

        fn ago(&self, secs: i64) -> String {
            (self.now - chrono::Duration::seconds(secs)).to_rfc3339()
        }

        /// An activation begun `ago` seconds ago: its created event and its line of the index.
        fn created(&self, id: &str, ago: i64) {
            let trigger =
                json!({ "kind": "userSignal", "topic": "T", "urgency": "normal", "conversation": "", "gathered": "" });
            self.event(
                id,
                json!({ "event": "created", "at": self.ago(ago), "priority": "P0", "topic": "T", "trigger": trigger }),
            );
            self.line(id, ago, "created");
            self.line(id, ago, "started");
        }

        fn event(&self, id: &str, event: Value) {
            crate::jsonl::append(&self.paths.activation_log(id), &event).unwrap();
        }

        fn line(&self, id: &str, ago: i64, state: &str) {
            let line = json!({ "id": id, "at": self.ago(ago), "state": state, "kind": "userSignal", "topic": "T" });
            crate::jsonl::append(&self.paths.activations_index(), &line).unwrap();
        }

        fn said(&self, id: &str, ago: i64, input: u64, cost: f64) {
            self.event(
                id,
                json!({ "event": "assistantTurn", "at": self.ago(ago), "thinking": "", "text": "", "toolCalls": [],
                    "stopReason": "stop", "model": "faux/m", "durationMs": 100, "inputTokens": input, "outputTokens": 1, "cost": cost }),
            );
        }

        fn decided(&self, id: &str, ago: i64, input: u64, cost: f64) {
            let decision = json!({ "seq": 1, "activationId": id, "at": self.ago(ago), "model": "faux/m", "tokens": input,
                "inputTokens": input, "cost": cost, "triggerKind": "userSignal" });
            crate::jsonl::append(&self.paths.decisions(), &decision).unwrap();
        }

        fn spent(&self, since: i64, until: i64) -> (usize, u64, f64) {
            let now = self.now.timestamp_millis();
            let spent = spent(&self.reads, &self.paths, now - since * 1000, now - until * 1000);
            let mut usage = Usage::default();
            spent.iter().for_each(|spent| usage.add(&spent.call.usage));
            (spent.len(), usage.input_tokens, usage.cost)
        }
    }

    /// The Principal's spending is its model calls', each when it was made: an activation still
    /// running or cut off counts, one that went over midnight counts on both sides of it, and a
    /// journal line adds nothing to what its log already says (decision D135).
    #[test]
    fn spending_is_counted_by_the_calls_made() {
        let home = Home::new();
        home.created("a-1", 1000);
        home.said("a-1", 900, 10, 0.5);
        home.said("a-1", 100, 20, 0.25);
        assert_eq!(home.spent(2000, -1), (2, 30, 0.75), "running, with no decision yet");
        home.line("a-1", 50, "finished");
        home.event(
            "a-1",
            json!({ "event": "finished", "at": home.ago(50), "summary": "", "tokens": 32, "cost": 0.75,
            "inputTokens": 30, "outputTokens": 2 }),
        );
        home.decided("a-1", 50, 30, 0.75);
        assert_eq!(home.spent(2000, -1), (2, 30, 0.75), "counted once");
        assert_eq!((home.spent(2000, 500), home.spent(500, -1)), ((1, 10, 0.5), (1, 20, 0.25)), "on its own side");
        // Begun before the window and never ended: its log was written to since.
        home.created("a-2", 5000);
        home.said("a-2", 10, 5, 1.0);
        assert_eq!(home.spent(40, -1), (1, 5, 1.0));
        let rows = rows(&home.reads, &home.paths);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["a-2", "a-1"]);
        assert_eq!(
            (rows[0].state.as_str(), rows[0].cost, rows[0].tokens),
            ("stopped", 1.0, 6),
            "spent, with no decision"
        );
        assert_eq!((rows[1].state.as_str(), rows[1].cost), ("finished", 0.75));
    }

    /// Before D107 only the end said what was spent, and a log may be gone: the journal's line
    /// stands in, and the calls the log does name are counted.
    #[test]
    fn older_logs_fall_back_on_the_journal() {
        let home = Home::new();
        home.created("a-1", 100);
        for ago in [90, 80] {
            home.event(
                "a-1",
                json!({ "event": "assistantTurn", "at": home.ago(ago), "thinking": "", "text": "",
                "toolCalls": [], "stopReason": "stop" }),
            );
        }
        home.decided("a-1", 70, 40, 0.125);
        home.decided("a-gone", 60, 7, 0.5);
        assert_eq!(home.spent(1000, -1), (3, 47, 0.625));
        // A log whose end says it, with no journal line.
        home.created("a-2", 50);
        home.said("a-2", 45, 0, 0.0);
        home.event(
            "a-2",
            json!({ "event": "finished", "at": home.ago(40), "summary": "", "tokens": 9, "cost": 0.0625,
            "model": "faux/m" }),
        );
        home.line("a-2", 40, "finished");
        assert_eq!(act(&home.reads, &home.paths, "a-2").unwrap().usage.cost, 0.0625);
        assert_eq!(home.spent(46, -1).2, 0.0625);
    }
}
