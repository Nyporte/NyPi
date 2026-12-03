//! What an interface or a channel asked of the hub, followed to its end (decision D136). One
//! message leads to a reply, a lookup's second reply, tasks, their reviews, and what the Principal
//! has chat tell, while other messages, schedules, and tasks nobody here asked for send records of
//! the same kinds between them. `ExchangeTracker` says which exchange each record is of and when
//! one is over, so the hub's pump, the Telegram channel, the terminal, and `nypi send` agree.
//!
//! Records are matched by their trace: the response to a command names the trace its work carries
//! (`Record::trace_id`), and so does every record of that work. Where there is none (the worker
//! alone, whose one run at a time is whoever asked last; a hub of before decision D136), what
//! comes is taken in order: a reply is the oldest exchange's that waits for one, and work that
//! begins after an exchange handed something on is that exchange's. A record of a trace is never
//! taken for an exchange without one, nor the other way round.
//!
//! It is pure: records in, what they mean out. It keeps what is working too (`lanes`), since
//! whether an exchange is over depends on it.

use serde_json::Value;

use crate::{ActivationFinished, ChatSettled, Disposition, FromHub, Hello, LaneSummary, Record, Response, Settled};

/// Commands waiting for their response, and exchanges not over, at most: those beyond it, the
/// oldest, are let go, so what a hub never answers does not grow for good.
const MOST: usize = 64;

/// What a record is of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed<K> {
    /// The exchanges it is part of, each with the key it was sent under, oldest first. A response
    /// is of the command it answers, also when that began no exchange.
    pub of: Vec<K>,
    /// Those of them, or others, that are over with it.
    pub ended: Vec<K>,
}

impl<K> Default for Observed<K> {
    fn default() -> Self {
        Observed { of: Vec::new(), ended: Vec::new() }
    }
}

/// How far an exchange is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Chat is to reply.
    Chat,
    /// Chat replied that it looks something up; that lookup's reply follows.
    Lookup,
    /// The next run of the worker alone, or the one under way, is its own.
    Run,
    /// It went on to the Principal and the tasks, or has nothing more to come. `from` is the
    /// first task that may be its own when neither has a trace.
    Handed { from: u64 },
}

/// A command whose response did not come yet.
#[derive(Clone, Debug)]
struct Asked<K> {
    id: String,
    key: K,
    /// Records were missed since, its response perhaps among them: it is still known when it
    /// comes, but not waited for.
    missed: bool,
}

#[derive(Clone, Debug)]
struct Exchange<K> {
    key: K,
    trace: Option<String>,
    stage: Stage,
    /// The Principal has not decided yet.
    deciding: bool,
    /// Chat has still to tell the user something of it.
    words: bool,
}

/// A task at work, under review, or to be reported; `lane` None is the conversation's own run.
#[derive(Clone, Debug)]
struct Task {
    lane: Option<String>,
    text: String,
    trace: Option<String>,
    number: u64,
    /// Runs begun (none yet, for one the Principal just started) and ended, and reviews due: a review's end may come after the next round's
    /// start, or its end.
    started: u32,
    settled: u32,
    reviewed: u32,
    sent_back: u32,
    /// Its settlements are reviewed: the last one waits for its verdict.
    under_review: bool,
    /// Its report follows.
    report: bool,
}

impl Task {
    fn working(&self) -> bool {
        self.started > self.settled || self.started <= self.sent_back
    }

    fn open(&self) -> bool {
        self.working() || self.in_review() || self.report
    }

    fn in_review(&self) -> bool {
        self.under_review && self.settled > self.reviewed
    }
}

/// Follows what was asked, under keys of the caller's own (a chat's id; nothing where one
/// interface follows its own).
#[derive(Clone, Debug)]
pub struct ExchangeTracker<K> {
    /// Chat is in front: a prompt is its to answer rather than a run of its own.
    chat: bool,
    asked: Vec<Asked<K>>,
    open: Vec<Exchange<K>>,
    tasks: Vec<Task>,
    next: u64,
}

impl<K: Clone + PartialEq> ExchangeTracker<K> {
    /// `chat`: the conversation has chat in front (`Hello::chat`).
    pub fn new(chat: bool) -> Self {
        ExchangeTracker { chat, asked: Vec::new(), open: Vec::new(), tasks: Vec::new(), next: 1 }
    }

    /// As the hub greets: whether chat is in front, and what works already.
    pub fn greeted(&mut self, hello: &Hello) {
        self.chat = hello.chat.is_some();
        self.tasks.clear();
        for lane in &hello.lanes {
            self.begin(Some(lane.id.clone()), &lane.task, lane.trace_id.clone());
        }
    }

    /// The command `id` was sent under `key`: its response begins an exchange.
    pub fn sent(&mut self, id: impl Into<String>, key: K) {
        if self.asked.len() >= MOST {
            self.asked.remove(0);
        }
        self.asked.push(Asked { id: id.into(), key, missed: false });
    }

    /// The command `id` did not reach the hub after all.
    pub fn unsent(&mut self, id: &str) {
        self.asked.retain(|asked| asked.id != id);
    }

    /// Whether anything sent is not answered yet, or any exchange is not over.
    pub fn following(&self) -> bool {
        self.waits() || !self.open.is_empty()
    }

    /// Whether a reply of chat's is due: a command not answered, or an exchange chat has not
    /// answered whole.
    pub fn replying(&self) -> bool {
        self.waits() || self.open.iter().any(|one| matches!(one.stage, Stage::Chat | Stage::Lookup))
    }

    fn waits(&self) -> bool {
        self.asked.iter().any(|asked| !asked.missed)
    }

    /// Whether the exchange under `key` is not over.
    pub fn follows(&self, key: &K) -> bool {
        self.open.iter().any(|one| one.key == *key)
    }

    /// The keys of the exchanges not over, oldest first, each once.
    pub fn keys(&self) -> Vec<K> {
        unique(self.open.iter().map(|one| one.key.clone()))
    }

    /// The pool's tasks at work: each one's id and what it is told to do.
    pub fn lanes(&self) -> impl Iterator<Item = LaneSummary> + '_ {
        self.tasks.iter().filter(|task| task.working()).filter_map(|task| {
            let (id, trace_id) = (task.lane.clone()?, task.trace.clone());
            Some(LaneSummary { id, task: task.text.clone(), trace_id })
        })
    }

    /// Whether a task of the pool works.
    pub fn lanes_work(&self) -> bool {
        self.lanes().next().is_some()
    }

    /// Whether a task waits for the Principal's verdict, or its report is to come.
    pub fn reviewing(&self) -> bool {
        self.tasks.iter().any(|task| task.lane.is_some() && (task.in_review() || task.report))
    }

    /// Records were missed: what they said of these exchanges, or of what works, is not known any
    /// more, so nothing is waited for that may have come already. The exchanges given up.
    pub fn lagged(&mut self) -> Vec<K> {
        self.tasks.clear();
        self.asked.iter_mut().for_each(|asked| asked.missed = true);
        unique(std::mem::take(&mut self.open).into_iter().map(|one| one.key))
    }

    /// Take in one record, in the order the hub sent them.
    pub fn observe<E>(&mut self, record: &Record<E>) -> Observed<K> {
        let trace = record.trace_id.as_deref();
        let lane = record.lane.as_deref();
        match &record.body {
            FromHub::Response(response) => return self.response(response, trace),
            FromHub::DaemonLagged { .. } => return Observed { of: Vec::new(), ended: self.lagged() },
            FromHub::TaskStarted { task, .. } => {
                let number = self.begin(lane.map(str::to_string), task, trace.map(str::to_string));
                return Observed { of: self.of_task(number), ended: Vec::new() };
            }
            FromHub::AgentSettled(settled) => return self.task_settled(settled, lane),
            FromHub::TaskReviewed(reviewed) => {
                let Some(task) = self.task(&reviewed.key) else { return Observed::default() };
                task.reviewed += 1;
                if reviewed.accepted {
                    task.report = !reviewed.said && reviewed.task.is_some();
                } else {
                    task.sent_back += 1;
                }
                let (number, traced) = (task.number, task.trace.is_some());
                // A hub that names no traces says only that chat says something of its own.
                let words = reviewed.words || (!traced && reviewed.accepted && reviewed.said);
                let at = self.owners(number);
                for &at in &at {
                    self.open[at].words = words;
                }
                return self.over(at, true);
            }
            FromHub::TaskReport(settled) => {
                let key = settled.key.as_deref().or(settled.task.as_deref()).unwrap_or_default();
                let Some(task) = self.task(key) else { return Observed::default() };
                task.report = false;
                let number = task.number;
                let at = self.owners(number);
                return self.over(at, true);
            }
            FromHub::ChatSettled(settled) => return self.chat_settled(settled, trace),
            FromHub::ChatFailed(failed) => {
                self.supersede(trace);
                let at = self.answering(trace);
                for &at in &at {
                    let from = self.next;
                    let one = &mut self.open[at];
                    one.stage = Stage::Handed { from };
                    one.deciding = trace.is_some() && failed.delegated;
                }
                return self.over(at, trace.is_some() || !(failed.working || failed.delegated));
            }
            FromHub::ActivationFinished(finished) => return self.decided(finished, trace),
            _ => {}
        }
        // A run's events, and the rest of the records: whose they are, and nothing more.
        let at = match (trace, lane) {
            (Some(_), _) => self.of_trace(trace),
            (None, Some(lane)) => {
                let number = self.tasks.iter().find(|task| task.lane.as_deref() == Some(lane)).map(|task| task.number);
                number.map(|number| self.owners(number)).unwrap_or_default()
            }
            (None, None) if record.is_chat() => self.answering(None),
            (None, None) => self.own_run(),
        };
        Observed { of: self.keys_at(&at), ended: Vec::new() }
    }

    fn response(&mut self, response: &Response, trace: Option<&str>) -> Observed<K> {
        let id = response.id.as_ref().and_then(Value::as_str);
        let Some(at) = id.and_then(|id| self.asked.iter().position(|asked| asked.id == id)) else {
            return Observed::default();
        };
        let Asked { key, .. } = self.asked.remove(at);
        let stage = match response.disposition().filter(|_| response.success) {
            Some(Disposition::Started) if self.chat || trace.is_some() => Some(Stage::Chat),
            Some(Disposition::Started) => Some(Stage::Run),
            // It joined a task of the pool, or the run under way.
            Some(Disposition::Queued) if trace.is_some() => Some(Stage::Handed { from: 0 }),
            Some(Disposition::Queued) if self.lanes_work() => Some(Stage::Handed { from: 0 }),
            Some(Disposition::Queued) => Some(Stage::Run),
            Some(Disposition::Activation) => Some(Stage::Handed { from: self.next }),
            Some(Disposition::Scheduled | Disposition::Handled) | None => None,
        };
        if let Some(stage) = stage {
            if self.open.len() >= MOST {
                self.open.remove(0);
            }
            let deciding = response.disposition() == Some(Disposition::Activation) && trace.is_some();
            let trace = trace.map(str::to_string);
            self.open.push(Exchange { key: key.clone(), trace, stage, deciding, words: false });
        }
        Observed { of: vec![key], ended: Vec::new() }
    }

    /// A run began: the task's number. A task sent back is the same one again.
    fn begin(&mut self, lane: Option<String>, text: &str, trace: Option<String>) -> u64 {
        if let Some(task) = self.tasks.iter_mut().find(|task| task.lane == lane) {
            if lane.is_some() {
                if task.started == 0 {
                    task.text = text.to_string();
                }
                // Known from the greeting already, when its start comes after it all the same.
                if task.started <= task.settled {
                    task.started += 1;
                }
                return task.number;
            }
            // The conversation's own run is another task each time.
            self.tasks.retain(|task| task.lane.is_some());
        }
        self.add(lane, text, trace, 1)
    }

    fn add(&mut self, lane: Option<String>, text: &str, trace: Option<String>, started: u32) -> u64 {
        let number = self.next;
        self.next += 1;
        let text = text.to_string();
        self.tasks.push(Task {
            lane,
            text,
            trace,
            number,
            started,
            settled: 0,
            reviewed: 0,
            sent_back: 0,
            under_review: false,
            report: false,
        });
        number
    }

    fn task_settled(&mut self, settled: &Settled, lane: Option<&str>) -> Observed<K> {
        let mut at = match lane {
            Some(_) => Vec::new(),
            // The run of the worker alone, or one a message joined.
            None => self.stage_run(),
        };
        // What joined the run is over with it, whatever else its task still waits for.
        let of: Vec<K> = self.keys_at(&at);
        let mut seen = Observed { of: of.clone(), ended: of };
        self.remove(&mut at);
        let Some(task) = self.tasks.iter_mut().find(|task| task.lane.as_deref() == lane) else { return seen };
        task.settled += 1;
        task.under_review = settled.under_review();
        if !task.under_review {
            // Nobody reviews this end: there is nothing more to wait for.
            (task.reviewed, task.sent_back, task.report) = (task.settled, task.started.saturating_sub(1), false);
        }
        let number = task.number;
        let at = self.owners(number);
        let more = self.over(at, true);
        seen.of.extend(more.of);
        seen.ended.extend(more.ended);
        seen
    }

    fn chat_settled(&mut self, settled: &ChatSettled, trace: Option<&str>) -> Observed<K> {
        if settled.stimulus {
            let at = match trace {
                Some(_) => self.of_trace(trace),
                None => self.oldest_handed(),
            };
            for &at in &at {
                self.open[at].words = settled.words;
            }
            return self.over(at, trace.is_some() || !settled.working);
        }
        self.supersede(trace);
        let at = self.answering(trace);
        let from = self.next;
        for &at in &at {
            let one = &mut self.open[at];
            one.words = settled.words;
            one.stage = match settled.lookup {
                true => Stage::Lookup,
                false => Stage::Handed { from },
            };
            one.deciding = trace.is_some() && settled.working && !settled.lookup;
        }
        self.over(at, trace.is_some() || !settled.working)
    }

    /// Chat's reply in `trace` came. It answers one message at a time, so a lookup of another
    /// trace whose reply did not come was stopped for this one, which answers both.
    fn supersede(&mut self, trace: Option<&str>) {
        let Some(trace) = trace else { return };
        for one in self.open.iter_mut().filter(|one| one.stage == Stage::Lookup && one.trace.is_some()) {
            one.trace = Some(trace.to_string());
        }
    }

    /// An activation of the Principal's ended: what it was asked is decided.
    fn decided(&mut self, finished: &ActivationFinished, trace: Option<&str>) -> Observed<K> {
        let at = match trace {
            Some(_) => self.of_trace(trace),
            None => return Observed::default(),
        };
        // A task it just started may tell of its start only after this: it is at work already.
        for lane in &finished.tasks_working {
            if !self.tasks.iter().any(|task| task.lane.as_deref() == Some(&lane.id)) {
                self.add(Some(lane.id.clone()), &lane.task, lane.trace_id.clone(), 0);
            }
        }
        // It joined an activation under way, which carries it from here, or it was passed on to a
        // task at work: that work's end is its own, when it has nothing else to come.
        let on = finished.joined_trace.clone().map(|trace| (trace, true)).or_else(|| {
            let idle = !finished.stimulated_chat && !finished.words && !self.traced_work(trace);
            let to = finished.tasks_working.first().filter(|_| idle)?;
            Some((to.trace_id.clone()?, false))
        });
        for &at in &at {
            let one = &mut self.open[at];
            one.words = finished.words;
            match &on {
                Some((trace, deciding)) => (one.trace, one.deciding) = (Some(trace.clone()), *deciding),
                None => one.deciding = false,
            }
        }
        self.over(at, true)
    }

    fn traced_work(&self, trace: Option<&str>) -> bool {
        self.tasks.iter().any(|task| task.trace.as_deref() == trace && task.open())
    }

    fn task(&mut self, key: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|task| task.lane.as_deref() == Some(key))
    }

    /// Which exchanges are of the trace `trace`.
    fn of_trace(&self, trace: Option<&str>) -> Vec<usize> {
        self.at(|one| one.trace.as_deref() == trace && trace.is_some())
    }

    fn stage_run(&self) -> Vec<usize> {
        self.at(|one| one.stage == Stage::Run)
    }

    fn at(&self, is: impl Fn(&Exchange<K>) -> bool) -> Vec<usize> {
        (0..self.open.len()).filter(|&at| is(&self.open[at])).collect()
    }

    /// Whose reply chat's next one is: the trace's, or, with none, the oldest's that waits for
    /// one, else the oldest's that went on (a lookup's second reply, of a hub that marks none).
    fn answering(&self, trace: Option<&str>) -> Vec<usize> {
        if trace.is_some() {
            return self.of_trace(trace);
        }
        let waits = |one: &Exchange<K>| one.trace.is_none() && matches!(one.stage, Stage::Chat | Stage::Lookup);
        match self.open.iter().position(waits) {
            Some(at) => vec![at],
            None => self.oldest_handed(),
        }
    }

    fn oldest_handed(&self) -> Vec<usize> {
        let handed = |one: &Exchange<K>| one.trace.is_none() && matches!(one.stage, Stage::Handed { .. });
        self.open.iter().position(handed).into_iter().collect()
    }

    /// Whose the conversation's own run is.
    fn own_run(&self) -> Vec<usize> {
        let mut at = self.stage_run();
        if let Some(task) = self.tasks.iter().find(|task| task.lane.is_none() && task.working()) {
            at.extend(self.owners(task.number));
        }
        at
    }

    /// Whose the task `number` is.
    fn owners(&self, number: u64) -> Vec<usize> {
        let Some(task) = self.tasks.iter().find(|task| task.number == number) else { return Vec::new() };
        self.at(|one| owns(one, task))
    }

    fn of_task(&self, number: u64) -> Vec<K> {
        self.keys_at(&self.owners(number))
    }

    fn keys_at(&self, at: &[usize]) -> Vec<K> {
        unique(at.iter().map(|&at| self.open[at].key.clone()))
    }

    /// The exchanges at `at`, with which of them are over, when this record may end one (`ends`).
    /// What is over is kept no longer, nor is a task with nothing more to come.
    fn over(&mut self, at: Vec<usize>, ends: bool) -> Observed<K> {
        let of = self.keys_at(&at);
        self.tasks.retain(Task::open);
        let mut ended: Vec<usize> = at
            .into_iter()
            .filter(|&at| {
                let one = &self.open[at];
                ends && matches!(one.stage, Stage::Handed { .. })
                    && !(one.deciding || one.words || self.tasks.iter().any(|task| owns(one, task)))
            })
            .collect();
        let keys = self.keys_at(&ended);
        self.remove(&mut ended);
        Observed { of, ended: keys }
    }

    fn remove(&mut self, at: &mut Vec<usize>) {
        at.sort_unstable();
        for at in at.drain(..).rev() {
            self.open.remove(at);
        }
    }
}

fn owns<K>(one: &Exchange<K>, task: &Task) -> bool {
    match (&one.trace, &task.trace) {
        (Some(one), Some(task)) => one == task,
        (None, None) => matches!(one.stage, Stage::Handed { from } if task.number >= from),
        _ => false,
    }
}

fn unique<K: PartialEq>(keys: impl Iterator<Item = K>) -> Vec<K> {
    let mut once = Vec::new();
    for key in keys {
        if !once.contains(&key) {
            once.push(key);
        }
    }
    once
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// What came of the records, each as the line the hub sends: `of` and `ended` of the last.
    fn feed(tracker: &mut ExchangeTracker<u8>, records: impl IntoIterator<Item = Value>) -> (Vec<u8>, Vec<u8>) {
        let mut last = Observed::default();
        for record in records {
            let typed: Record = serde_json::from_value(record.clone()).unwrap();
            assert!(!matches!(typed.body, FromHub::Unknown(_)), "{record}");
            last = tracker.observe(&typed);
        }
        (last.of, last.ended)
    }

    fn started(id: &str, trace: Option<&str>) -> Value {
        let mut line = json!({ "type": "response", "id": id, "command": "prompt", "success": true,
                               "data": { "disposition": "started" } });
        if let Some(trace) = trace {
            line["trace_id"] = json!(trace);
        }
        line
    }

    fn replied(trace: &str, working: bool) -> Value {
        json!({ "type": "chat_settled", "reply": "x", "working": working, "stimulus": false, "trace_id": trace })
    }

    fn told(trace: &str, words: bool) -> Value {
        json!({ "type": "chat_settled", "reply": "x", "working": false, "stimulus": true, "words": words, "trace_id": trace })
    }

    fn task(lane: &str, trace: &str) -> Value {
        json!({ "type": "task_started", "task": "work", "lane": lane, "trace_id": trace })
    }

    fn settled(lane: &str, trace: &str, review: bool) -> Value {
        let mut line =
            json!({ "type": "agent_settled", "aborted": false, "lane": lane, "task": lane, "trace_id": trace });
        if review {
            (line["review"], line["key"]) = (json!("pending"), json!(lane));
        }
        line
    }

    fn decided(trace: &str, more: Value) -> Value {
        let mut line = json!({ "type": "activation_finished", "activationId": "a", "trace_id": trace });
        line.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        line
    }

    fn reviewed(lane: &str, trace: &str, accepted: bool, said: bool, words: bool) -> Value {
        json!({ "type": "task_reviewed", "key": lane, "task": lane, "accepted": accepted, "said": said,
                "words": words, "trace_id": trace })
    }

    fn asking(chat: bool, asked: &[(&str, u8)]) -> ExchangeTracker<u8> {
        let mut tracker = ExchangeTracker::new(chat);
        for (id, key) in asked {
            tracker.sent(*id, *key);
        }
        tracker
    }

    const NONE: (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());

    /// A reply ends its own exchange whatever else runs, and the records of a task nobody here
    /// asked for, reviewed or not, are of none and end none.
    #[test]
    fn a_task_of_another_trace_ends_nothing() {
        let mut tracker = asking(true, &[("m", 1)]);
        assert_eq!(feed(&mut tracker, [started("m", Some("c-1"))]), (vec![1], vec![]));
        let other = [
            task("t-9", "a-9"),
            settled("t-9", "a-9", true),
            reviewed("t-9", "a-9", true, false, false),
            json!({ "type": "task_report", "aborted": false, "task": "t-9", "key": "t-9", "trace_id": "a-9" }),
            told("a-9", false),
            task("t-8", "a-8"),
            settled("t-8", "a-8", false),
        ];
        for record in other {
            assert_eq!(feed(&mut tracker, [record.clone()]), NONE, "{record}");
        }
        assert!(tracker.replying());
        assert_eq!(feed(&mut tracker, [task("t-7", "a-7"), replied("c-1", false)]), (vec![1], vec![1]));
        assert!(!tracker.following() && tracker.lanes_work());
    }

    /// What was handed on is over once the Principal decided, its tasks are through, and chat has
    /// told what it was asked to, in whichever order those come.
    #[test]
    fn work_handed_on_ends_with_the_last_of_it() {
        let mut tracker = asking(true, &[("m", 1)]);
        feed(&mut tracker, [started("m", Some("c-1")), replied("c-1", true)]);
        assert!(tracker.following() && !tracker.replying());
        assert_eq!(feed(&mut tracker, [task("t-1", "c-1")]), (vec![1], vec![]));
        assert_eq!(feed(&mut tracker, [decided("c-1", json!({}))]), (vec![1], vec![]));
        // Sent back once: its next round begins, and even ends, before the verdict is told.
        feed(&mut tracker, [settled("t-1", "c-1", true)]);
        assert!(tracker.reviewing() && !tracker.lanes_work());
        feed(&mut tracker, [task("t-1", "c-1"), settled("t-1", "c-1", true)]);
        assert_eq!(feed(&mut tracker, [reviewed("t-1", "c-1", false, false, false)]), (vec![1], vec![]));
        assert!(tracker.reviewing());
        // Accepted with words of chat's: those end it.
        feed(&mut tracker, [decided("c-1", json!({ "stimulatedChat": true, "words": true }))]);
        assert_eq!(feed(&mut tracker, [reviewed("t-1", "c-1", true, true, true)]), (vec![1], vec![]));
        assert_eq!(feed(&mut tracker, [told("c-1", true)]), (vec![1], vec![]), "more words wait");
        assert_eq!(feed(&mut tracker, [told("c-1", false)]), (vec![1], vec![1]));

        // Told before the review is said to be over; and a report nobody has words for.
        let mut tracker = asking(true, &[("m", 1)]);
        feed(&mut tracker, [started("m", Some("c-1")), replied("c-1", true), task("t-1", "c-1"), task("t-2", "c-1")]);
        feed(&mut tracker, [decided("c-1", json!({})), settled("t-1", "c-1", true), settled("t-2", "c-1", true)]);
        feed(&mut tracker, [told("c-1", false), decided("c-1", json!({ "stimulatedChat": true }))]);
        assert_eq!(feed(&mut tracker, [reviewed("t-1", "c-1", true, true, false)]), (vec![1], vec![]));
        assert_eq!(feed(&mut tracker, [reviewed("t-2", "c-1", true, false, false)]), (vec![1], vec![]));
        let report = json!({ "type": "task_report", "aborted": false, "task": "t-2", "key": "t-2", "trace_id": "c-1" });
        assert_eq!(feed(&mut tracker, [report]), (vec![1], vec![1]));
    }

    /// The Principal may do nothing that ends in words, and reviews may be off: the exchange is
    /// over with the decision, and with the task.
    #[test]
    fn a_decision_or_an_unreviewed_task_ends_it_too() {
        let mut tracker = asking(true, &[("m", 1), ("n", 2)]);
        feed(&mut tracker, [started("m", Some("c-1")), replied("c-1", true)]);
        assert_eq!(
            feed(&mut tracker, [decided("c-1", json!({ "disposition": "no_action: done" }))]),
            (vec![1], vec![1])
        );
        let failed =
            json!({ "type": "chat_failed", "error": "429", "delegated": true, "working": true, "trace_id": "c-2" });
        assert_eq!(feed(&mut tracker, [started("n", Some("c-2")), failed]), (vec![2], vec![]));
        feed(&mut tracker, [task("t-1", "c-2"), decided("c-2", json!({}))]);
        assert_eq!(feed(&mut tracker, [settled("t-1", "c-2", false)]), (vec![2], vec![2]));
    }

    /// A lookup's reply ends its turn; one stopped for another message is answered by that one's.
    /// Messages that are one turn share its reply.
    #[test]
    fn a_lookup_and_messages_answered_together() {
        let looking =
            json!({ "type": "chat_settled", "reply": "", "working": true, "lookup": true, "trace_id": "c-1" });
        let mut tracker = asking(true, &[("m", 1), ("n", 2)]);
        assert_eq!(feed(&mut tracker, [started("m", Some("c-1")), looking.clone()]), (vec![1], vec![]));
        assert!(tracker.replying());
        assert_eq!(feed(&mut tracker, [replied("c-1", false)]), (vec![1], vec![1]));

        let mut tracker = asking(true, &[("m", 1), ("n", 2)]);
        feed(&mut tracker, [started("m", Some("c-1")), looking, started("n", Some("c-2"))]);
        assert_eq!(feed(&mut tracker, [told("c-9", false)]), NONE, "a stimulus supersedes nothing");
        assert_eq!(feed(&mut tracker, [replied("c-2", false)]), (vec![1, 2], vec![1, 2]));

        let mut tracker = asking(true, &[("m", 1), ("n", 2)]);
        let event = json!({ "type": "message_update", "module": "chat", "trace_id": "c-1" });
        feed(&mut tracker, [started("m", Some("c-1")), started("n", Some("c-1"))]);
        assert_eq!(feed(&mut tracker, [event]), (vec![1, 2], vec![]));
        assert_eq!(feed(&mut tracker, [replied("c-1", false)]), (vec![1, 2], vec![1, 2]));
    }

    /// A task's start may be told after the decision that started it: the exchange waits for it.
    #[test]
    fn a_task_started_by_a_decision_is_at_work_before_it_says_so() {
        let mut tracker = asking(true, &[("m", 1)]);
        feed(&mut tracker, [started("m", Some("c-1")), replied("c-1", true)]);
        let begun = json!({ "tasksWorking": [{ "id": "t-1", "task": "count", "trace_id": "c-1" }] });
        assert_eq!(feed(&mut tracker, [decided("c-1", begun)]), (vec![1], vec![]));
        assert_eq!(tracker.lanes().map(|lane| lane.task).collect::<Vec<_>>(), ["count"]);
        assert_eq!(feed(&mut tracker, [task("t-1", "c-1")]), (vec![1], vec![]));
        assert_eq!(feed(&mut tracker, [settled("t-1", "c-1", false)]), (vec![1], vec![1]));
    }

    /// A request that joined an activation under way, or was passed on to a task at work, is over
    /// with that work; a steer is, too, with its task.
    #[test]
    fn what_joined_other_work_follows_it() {
        let mut tracker = asking(true, &[("m", 1), ("n", 2), ("o", 3), ("s", 4)]);
        feed(&mut tracker, [started("m", Some("c-1")), replied("c-1", true)]);
        feed(&mut tracker, [started("n", Some("c-2")), replied("c-2", true)]);
        assert_eq!(feed(&mut tracker, [decided("c-2", json!({ "joinedTrace": "c-1" }))]), (vec![2], vec![]));
        assert_eq!(feed(&mut tracker, [task("t-1", "c-1")]), (vec![1, 2], vec![]));
        feed(&mut tracker, [decided("c-1", json!({}))]);
        feed(&mut tracker, [started("o", Some("c-3")), replied("c-3", true)]);
        assert_eq!(
            feed(&mut tracker, [decided("c-3", json!({ "tasksWorking": [{ "id": "t-1", "trace_id": "c-1" }] }))]),
            (vec![3], vec![])
        );
        let steered = json!({ "type": "response", "id": "s", "command": "steer", "success": true,
                              "data": { "disposition": "queued" }, "trace_id": "c-1" });
        feed(&mut tracker, [steered]);
        assert_eq!(feed(&mut tracker, [settled("t-1", "c-1", false)]), (vec![1, 2, 3, 4], vec![1, 2, 3, 4]));
    }

    /// Without traces, what comes is taken in order: the worker alone's next run is whoever's
    /// asked last, and an older hub's replies are the oldest exchange's.
    #[test]
    fn without_traces_what_comes_is_taken_in_order() {
        let mut alone = asking(false, &[("m", 1), ("s", 2)]);
        feed(&mut alone, [started("m", None)]);
        assert_eq!(feed(&mut alone, [json!({ "type": "agent_start" })]), (vec![1], vec![]));
        let queued = json!({ "type": "response", "id": "s", "command": "steer", "success": true,
                             "data": { "disposition": "queued" } });
        feed(&mut alone, [queued]);
        let ended = json!({ "type": "agent_settled", "aborted": false });
        assert_eq!(feed(&mut alone, [ended.clone()]), (vec![1, 2], vec![1, 2]));
        assert_eq!(feed(&mut alone, [ended]), NONE, "a run nobody here asked for");

        let mut old = asking(true, &[("m", 1), ("n", 2)]);
        let chat = |working: bool| json!({ "type": "chat_settled", "reply": "x", "working": working });
        feed(&mut old, [started("m", None), started("n", None)]);
        assert_eq!(feed(&mut old, [json!({ "type": "agent_settled", "aborted": false })]), NONE);
        assert_eq!(feed(&mut old, [chat(true)]), (vec![1], vec![]));
        assert_eq!(feed(&mut old, [chat(false)]), (vec![2], vec![2]));
        feed(&mut old, [json!({ "type": "task_started", "task": "work", "lane": "t-1" })]);
        let end =
            json!({ "type": "agent_settled", "aborted": false, "lane": "t-1", "review": "pending", "key": "t-1" });
        assert_eq!(feed(&mut old, [end]), (vec![1], vec![]));
        let verdict = json!({ "type": "task_reviewed", "key": "t-1", "accepted": true, "said": true });
        assert_eq!(feed(&mut old, [verdict]), (vec![1], vec![]), "chat says it in words of its own");
        let words = json!({ "type": "chat_settled", "reply": "x", "working": false, "stimulus": true });
        assert_eq!(feed(&mut old, [words]), (vec![1], vec![1]));
    }

    /// What was refused, handled at once, or put off is no exchange; records missed give up what
    /// cannot be followed any more, rather than wait for good; and what is never answered does
    /// not grow.
    #[test]
    fn what_begins_nothing_and_what_is_given_up() {
        let mut tracker = asking(true, &[("m", 1), ("n", 2), ("o", 3), ("p", 4)]);
        let refused = json!({ "type": "response", "id": "m", "command": "prompt", "success": false, "error": "no" });
        assert_eq!(feed(&mut tracker, [refused]), (vec![1], vec![]), "still whose response it is");
        for (id, how) in [("n", "handled"), ("o", "scheduled")] {
            let data = json!({ "disposition": how });
            feed(
                &mut tracker,
                [json!({ "type": "response", "id": id, "command": "prompt", "success": true, "data": data })],
            );
        }
        assert!(tracker.keys().is_empty() && tracker.following());
        tracker.unsent("p");
        assert!(!tracker.following());
        tracker.sent("q", 5);
        feed(&mut tracker, [started("q", Some("c-1")), task("t-1", "c-1"), replied("c-1", true)]);
        assert_eq!(feed(&mut tracker, [json!({ "type": "daemon_lagged", "missed": 9 })]), (vec![], vec![5]));
        assert!(!tracker.following() && !tracker.lanes_work());
        (0..200).for_each(|n| tracker.sent(format!("x-{n}"), 6));
        assert_eq!(tracker.asked.len(), MOST);
    }

    /// An interface that attaches while a task works knows it from the greeting.
    #[test]
    fn the_greeting_says_what_works() {
        let mut tracker = ExchangeTracker::<u8>::new(false);
        let lanes = vec![LaneSummary { id: "t-1".into(), task: "count".into(), trace_id: Some("c-1".into()) }];
        tracker.greeted(&Hello { lanes: lanes.clone(), chat: Some("x/y".into()), ..Default::default() });
        assert_eq!(tracker.lanes().collect::<Vec<_>>(), lanes);
        // Its start came to the greeting and, right behind it, as a record too: one run all the same.
        feed(&mut tracker, [task("t-1", "c-1"), settled("t-1", "c-1", false)]);
        assert!(!tracker.lanes_work() && !tracker.reviewing());
    }

    /// A response may be among the records missed: it is not waited for, yet known when it comes.
    #[test]
    fn a_response_that_may_have_been_missed_is_not_waited_for() {
        let mut tracker = asking(true, &[("a", 1)]);
        assert!(tracker.following() && tracker.replying());
        feed(&mut tracker, [json!({ "type": "daemon_lagged", "missed": 9 })]);
        assert!(!tracker.following() && !tracker.replying());
        assert_eq!(feed(&mut tracker, [started("a", Some("t"))]), (vec![1], vec![]));
        assert!(tracker.follows(&1));
    }
}
