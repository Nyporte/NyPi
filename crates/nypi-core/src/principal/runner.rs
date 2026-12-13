//! The Principal's runner: activations queued by priority, held and merged reviews, the one
//! that runs, suspension and resumption, the four rings of its context (the system prompt, the
//! situational radar, the briefing pack, its transcript), retries of a reply that failed with a
//! transient error, the disposition nudge, and how each ends in the decision journal (a review
//! that failed is held and run once more, then the user is told what the task reported). A
//! `direct` task that settled Done is no activation at all: its answer goes to chat as it comes
//! (decision D105).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nypi_agent::{Agent, AgentEvent};
use nypi_ai::{ContentBlock, Message, StopReason};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::config::Paths;
use crate::pulse::PulseId;
use crate::retry::{Next, RetryNotice, RetryState};
use crate::schedule::ScheduleStore;

use super::acp::End;
use super::fallback::{Engine, drop_unfinished};
use super::*;

/// Something that woke the Principal, not taken up yet.
#[derive(Clone)]
pub(super) struct Wake {
    pub(super) id: String,
    pub(super) trigger: Trigger,
    /// The pulse that led to it (the user's message), so what it starts traces back to it.
    pub(super) cause: Option<PulseId>,
}

impl Wake {
    pub(super) fn direct(&self) -> bool {
        matches!(&self.trigger, Trigger::TaskSettled(s) if s.brief.review_policy == crate::task_pool::ReviewPolicy::Direct && s.done())
    }
}

/// Whether recovery is admitting queued work or reopening a start with no tool dispatch.
pub(super) enum Recovered {
    Queued,
    Started,
}

/// An activation, waiting, running, or suspended.
pub(super) struct Activation {
    pub(super) id: String,
    /// The causal trace it is of (decision D121): its trigger's, else its own id.
    pub(super) trace_id: String,
    pub(super) priority: Priority,
    pub(super) trigger: Trigger,
    pub(super) topic: String,
    pub(super) created: String,
    /// Its transcript: every completed step.
    pub(super) messages: Vec<Message>,
    pub(super) started: bool,
    /// Restored from a durable story, including across consumption of a scheduled occurrence.
    pub(super) recovered: Option<Recovered>,
    pub(super) cause: Option<PulseId>,
    pub(super) steps: Arc<AtomicUsize>,
    /// The journal's last entry when it was suspended.
    pub(super) at_decision_seq: u64,
    pub(super) tokens: u64,
    pub(super) cost: f64,
    /// How its model calls were spent, for the journal (decision D107).
    pub(super) spent: Spent,
    pub(super) work: Arc<Mutex<Touched>>,
    /// Its session in the ACP agent, while it has one: kept through a suspension.
    pub(super) acp: Option<super::acp::AcpSession>,
    /// Snapshot of the current executor and all permitted successors during suspension.
    pub(super) engines: Option<std::collections::VecDeque<Engine>>,
    /// What joined it just before it was suspended, for when it comes back.
    pub(super) joined: Vec<Message>,
    /// How many times its start could not be made durable: the retry's backoff counts on it.
    pub(super) unstarted: u32,
}

/// An activation's model calls in sum: the model last used, the time its runs took, and the
/// tokens as the provider bills them.
#[derive(Clone, Debug, Default)]
pub(super) struct Spent {
    pub(super) model: String,
    pub(super) run_ms: u64,
    pub(super) input: u64,
    pub(super) cache_read: u64,
    pub(super) cache_write: u64,
    pub(super) output: u64,
}

/// What an activation touched, for its journal entry, and what it did about what woke it.
#[derive(Default)]
pub(super) struct Touched {
    pub(super) tasks: Vec<String>,
    pub(super) goals: Vec<String>,
    pub(super) stimulated: bool,
    /// What it had chat tell was a decision put to the Chairman (`ask_chairman`, decision D220).
    pub(super) asked_chairman: bool,
    /// It started, steered, cancelled, or sent back a task.
    pub(super) tasks_acted: bool,
    /// It changed one of the stores (vault, goals, memory, assets, schedules).
    pub(super) stores_changed: bool,
    /// `conclude_activation`: the disposition and why.
    pub(super) concluded: Option<(String, String)>,
    /// The headlines it had chat tell the user, and the tasks it started (`t-… (name)`): its
    /// summary when it ended on a tool's call with nothing more to say (decision D113).
    pub(super) headlines: Vec<String>,
    pub(super) started: Vec<String>,
    /// The ledger tasks (`t-...`) it reviewed or started, which what it has chat tell the user
    /// names (decision D114).
    pub(super) ledger_tasks: Vec<String>,
    pub(super) task_rounds: std::collections::BTreeMap<String, u32>,
}

impl Touched {
    /// Whether it disposed of what woke it.
    pub(super) fn disposed(&self) -> bool {
        self.stimulated || self.tasks_acted || self.stores_changed || self.concluded.is_some()
    }

    /// What it did, in a line, for an activation that ended without a closing reply.
    pub(super) fn summary(&self) -> Option<String> {
        if let Some((disposition, reason)) = &self.concluded {
            return Some(format!("{disposition}: {reason}"));
        }
        let mut parts = Vec::new();
        if !self.headlines.is_empty() {
            parts.push(format!("Told the user: {}", self.headlines.join("; ")));
        }
        if !self.started.is_empty() {
            parts.push(format!("Started {}", self.started.join(", ")));
        }
        (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
    }

    pub(super) fn disposition(&self) -> String {
        if let Some((disposition, reason)) = &self.concluded {
            return format!("{disposition}: {reason}");
        }
        let did: Vec<&str> = [
            (self.stimulated, "stimulated_chat"),
            (self.asked_chairman, "asked_chairman"),
            (self.tasks_acted, "tasks_touched"),
            (self.stores_changed, "stores_changed"),
        ]
        .into_iter()
        .filter_map(|(done, name)| done.then_some(name))
        .collect();
        did.join(", ")
    }
}

/// Why an activation waits before it may be queued.
pub(super) enum HoldReason {
    /// A `batch_unless_failed` settlement waits for the tasks that go with it.
    Siblings,
    /// The previous pool no longer exists. Its ledger still identifies working siblings.
    RecoveredSiblings(Vec<crate::ledger::TaskId>),
    /// A review whose model call failed waits a moment before it runs again (decision D104).
    ReviewRetry,
    /// Its start could not be written (or its schedule's occurrence could not be taken): it runs
    /// once the store takes writes again, rather than being lost with what it was about.
    Unstarted,
}

/// An activation held back from the queue, since when and until when.
pub(super) struct Held {
    pub(super) since: tokio::time::Instant,
    pub(super) until: tokio::time::Instant,
    pub(super) why: HoldReason,
    pub(super) activation: Activation,
}

impl Held {
    /// A sibling's review takes along only settlements held for the same goal or parent.
    pub(super) fn goes_with(&self, lead: &Settled) -> bool {
        matches!(self.why, HoldReason::Siblings | HoldReason::RecoveredSiblings(_))
            && self.activation.trigger.settled_tasks().iter().any(|other| lead.goes_with(other))
    }
}

/// Whether two activations' settlements go with each other, so one review takes both.
fn settlements_go_together(a: &Trigger, b: &Trigger) -> bool {
    let theirs = b.settled_tasks();
    a.settled_tasks().iter().any(|one| theirs.iter().any(|other| one.goes_with(other)))
}

/// A sibling that showed progress this recently is still under way: the batch waits longer.
const SIBLING_ACTIVITY: std::time::Duration = std::time::Duration::from_secs(120);
/// While the batch waits past its hold, how often the siblings are looked at again.
const SIBLING_RECHECK: std::time::Duration = std::time::Duration::from_secs(10);
/// A batch's hold, at most this many times over, while its siblings show progress.
const SIBLING_HOLDS: u32 = 5;
/// A review that failed runs again after at least this long, however short the retry delay.
const REVIEW_RETRY_MIN: std::time::Duration = std::time::Duration::from_millis(100);
/// What the Global Duty Review's clocks say while the Principal has nothing to do (decision D145).
enum ReviewNext {
    /// One is due: this is it.
    Start(Box<Activation>),
    /// None before then; the clocks are asked again at that instant, or when something happens.
    LookAt(tokio::time::Instant),
}

impl Activation {
    pub(super) fn of(wake: Wake) -> Activation {
        // A review is about its task from the start.
        let work: Arc<Mutex<Touched>> = Arc::default();
        for settled in wake.trigger.settled_tasks() {
            let mut work = work.lock().unwrap();
            work.tasks.push(settled.task.clone());
            work.task_rounds.insert(settled.ledger_id().into(), settled.round);
            if !work.ledger_tasks.iter().any(|known| known == settled.ledger_id()) {
                work.ledger_tasks.push(settled.ledger_id().to_string());
            }
        }
        Activation {
            priority: wake.trigger.priority(),
            topic: wake.trigger.topic(),
            trace_id: wake.trigger.trace_id().map_or_else(|| wake.id.clone(), str::to_string),
            id: wake.id,
            trigger: wake.trigger,
            created: now(),
            messages: Vec::new(),
            started: false,
            recovered: None,
            cause: wake.cause,
            steps: Arc::default(),
            at_decision_seq: 0,
            tokens: 0,
            cost: 0.0,
            spent: Spent::default(),
            work,
            acp: None,
            engines: None,
            joined: Vec::new(),
            unstarted: 0,
        }
    }

    /// What the board shows of its run on `model`.
    fn flight(&self, model: String) -> crate::flight::FlightMeta {
        let mut flight = crate::flight::FlightMeta::new(crate::flight::Plane::Principal, self.id.clone());
        flight.origin_kind = crate::flight::FlightOrigin::Activation;
        flight.model = model;
        flight.activation_id = Some(self.id.clone());
        flight.trace_id = Some(self.trace_id.clone());
        flight
    }

    pub(super) fn view(&self) -> ActivationView {
        ActivationView {
            id: self.id.clone(),
            priority: self.priority,
            kind: self.trigger.kind().into(),
            topic: self.topic.clone(),
            steps: self.steps.load(Ordering::SeqCst),
            created: self.created.clone(),
        }
    }
}

pub(super) struct Runner {
    pub(super) parts: PrincipalParts,
    /// Taken out while an activation runs, so the rest of the executive stays usable.
    pub(super) agent: Option<Agent>,
    pub(super) logs: Logs,
    pub(super) journal: DecisionJournal,
    pub(super) status: Arc<Mutex<PrincipalStatus>>,
    pub(super) current: CurrentSlot,
    /// Waiting, highest priority first, then oldest first.
    pub(super) queued: Vec<Activation>,
    /// The top of the stack last.
    pub(super) suspended: Vec<Activation>,
    /// Activations held back: settlements of `batch_unless_failed` tasks waiting for their
    /// siblings, and reviews that failed waiting to run again.
    pub(super) held: Vec<Held>,
    /// The ACP agent kept running between activations, and how it has been doing.
    pub(super) warm: Option<super::acp::WarmAgent>,
    pub(super) standing: Arc<Mutex<super::fallback::Standing>>,
    pub(super) unmet_said: super::fallback::Said,
    /// The Global Duty Review's clocks (decision D145), which the handle tells of every run that
    /// begins or ends.
    pub(super) review: Arc<super::ReviewWatch>,
    /// Whether reviews were on when the settings were last read: turning them on starts the clocks.
    pub(super) review_on: bool,
    /// Process-local wakeup notified immediately by `Settings::save_global` / board Save.
    pub(super) settings_changed: Arc<tokio::sync::Notify>,
    /// Direct settlements accepted and not yet journaled as delivered.
    pub(super) direct: super::direct::DirectQueue,
}

impl Runner {
    pub(super) async fn run(mut self, mut waking: mpsc::UnboundedReceiver<Wake>) {
        let mut open = true;
        loop {
            while let Ok(wake) = waking.try_recv() {
                self.enqueue(wake);
            }
            self.release_held(!open);
            let Some(activation) = self.next() else {
                if !open && self.held.is_empty() {
                    break;
                }
                self.publish(None);
                // Listened for before the settings and the clocks are read, so a save or a run's
                // end racing right after is not missed.
                let settings_changed = self.settings_changed.clone();
                let settings_notify = settings_changed.notified();
                tokio::pin!(settings_notify);
                settings_notify.as_mut().enable();
                let review = self.review.clone();
                let work_notify = review.changed.notified();
                tokio::pin!(work_notify);
                work_notify.as_mut().enable();

                // Nothing waits: the Global Duty Review's turn, when one is due (decision D145).
                let review_until = if open {
                    match self.review_next() {
                        ReviewNext::Start(activation) => {
                            self.activate(*activation, &mut waking, &mut open).await;
                            continue;
                        }
                        ReviewNext::LookAt(at) => Some(at),
                    }
                } else {
                    None
                };

                let held_until = self.held.iter().map(|held| held.until).min();
                let until = match (held_until, review_until) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                tokio::select! {
                    // What wakes the Principal goes ahead of a review that falls due.
                    biased;
                    wake = waking.recv(), if open => match wake {
                        Some(wake) => self.enqueue(wake),
                        None => open = false,
                    },
                    _ = &mut settings_notify, if open => {}
                    _ = &mut work_notify, if open => {}
                    _ = tokio::time::sleep_until(until.unwrap_or_else(tokio::time::Instant::now)), if until.is_some() => {}
                }
                continue;
            };
            self.activate(activation, &mut waking, &mut open).await;
        }
    }

    /// Ask the Global Duty Review's clocks (decisions D145, D146), under the settings as they are
    /// now: the review to start when one is due, else when to ask again. Called only while
    /// nothing waits and nothing runs, so there is never a second one, and whatever wakes the
    /// Principal goes first. That, and the clocks, are all that pace a review: nothing counts a
    /// day's reviews or what they spent.
    fn review_next(&mut self) -> ReviewNext {
        use crate::global_review::{LOOK_EVERY, Next};
        let settings = self.parts.live_settings.settings();
        let now = tokio::time::Instant::now();
        let on = settings.global_review.enabled;
        let review = self.review.clone();
        let mut clocks = review.clocks.lock().unwrap();
        if on != self.review_on {
            self.review_on = on;
            if on {
                clocks.switched_on(now);
            }
            let event = if on { "on" } else { "off" };
            self.parts.inspector.record(PRINCIPAL_MODULE, json!({ "globalReview": { "event": event } }));
        }
        // Asked as well as told: a task sent back for another round works before its run says so.
        clocks.work(self.parts.pool.running() > 0, now);
        if !on {
            // A save in this process wakes the loop at once; another process's is seen at a look.
            return ReviewNext::LookAt(now + LOOK_EVERY);
        }
        // A hub on its way to another machine starts nothing of its own (decision D95); the hub
        // that takes over reviews by its own clocks.
        if self.parts.handing_over.has_begun() {
            return ReviewNext::LookAt(now + LOOK_EVERY);
        }
        let why = match clocks.next(now) {
            Next::Due(why) => why,
            Next::At(at) => return ReviewNext::LookAt(at),
        };
        drop(clocks);
        // A review of a task that failed, or an activation whose start could not be written,
        // waits to run again and goes first: it is let out of its hold in a while, and the
        // clocks are asked again after it.
        if self.held.iter().any(|held| matches!(held.why, HoldReason::ReviewRetry | HoldReason::Unstarted)) {
            return ReviewNext::LookAt(now + LOOK_EVERY);
        }
        let id = new_activation_id();
        let trigger = Trigger::Idle { why: why.word().into(), digest: String::new() };
        let wake = Wake { id: id.clone(), trigger, cause: None };
        let Some(activation) = self.created(wake) else { return ReviewNext::LookAt(now + LOOK_EVERY) };
        let record = json!({ "globalReview": { "event": "started", "activation": id, "why": why.word() } });
        self.parts.inspector.record(PRINCIPAL_MODULE, record);
        ReviewNext::Start(Box::new(activation))
    }

    /// Whether a Global Duty Review runs or waits: there is one at a time (decision D145).
    fn reviewing(&self) -> bool {
        let waits = |activation: &Activation| matches!(activation.trigger, Trigger::Idle { .. });
        self.status.lock().unwrap().active.as_ref().is_some_and(|active| active.kind == "idle")
            || self.queued.iter().chain(&self.suspended).chain(self.held.iter().map(|held| &held.activation)).any(waits)
    }

    pub(super) fn storage_error(&self, error: &std::io::Error) {
        self.parts.inspector.alert(crate::inspector::Alert::new(
            crate::inspector::AlertLevel::Error,
            format!("Principal journal: {error}"),
        ));
    }

    fn moved(&self, activation: &Activation, transition: Transition) -> bool {
        self.logs.moved(activation, transition).inspect_err(|error| self.storage_error(error)).unwrap_or(false)
    }

    /// The activation of `wake`, in its log and the index from its first moment.
    fn created(&self, wake: Wake) -> Option<Activation> {
        let activation = Activation::of(wake);
        self.moved(&activation, Transition::Created { summary: String::new() }).then_some(activation)
    }

    /// Take a wake into the queue, by priority, as long as there is room.
    pub(super) fn enqueue(&mut self, mut wake: Wake) {
        if let Some((schedule, number)) = wake.trigger.occurrence() {
            // A full queue leaves the occurrence on disk. After a restart the same accepted
            // activation is put back until the runner actually starts it.
            if self.queued.iter().any(|a| a.id == wake.id)
                || (self.queued.len() >= self.parts.max_queued.max(1)
                    && !self.queued.iter().any(|a| a.priority == Priority::P2))
            {
                return;
            }
            let store = ScheduleStore::new(self.parts.paths.schedules());
            let admission = match store.accept(schedule, number) {
                Ok(Some(state)) => state,
                Ok(None) => return,
                Err(error) => return self.handoff_error(schedule, error),
            };
            // Keep the admitted prompt and focus if its story was already written. The
            // scheduler may have rendered a newer template while this activation was queued.
            let saved = match admission {
                crate::schedule::Handoff::Triggered => None,
                crate::schedule::Handoff::Accepted => {
                    let story =
                        match crate::jsonl::records::<ActivationEvent>(&self.parts.paths.activation_log(&wake.id)) {
                            Ok(story) => story,
                            Err(error) => return self.handoff_error(schedule, error),
                        };
                    story.iter().find_map(|event| match event {
                        ActivationEvent::Created { trigger, .. }
                            if trigger.occurrence() == Some((schedule, number)) =>
                        {
                            Some(trigger.as_ref().clone())
                        }
                        _ => None,
                    })
                }
            };
            let activation = if let Some(trigger) = saved {
                wake.trigger = trigger;
                Activation::of(wake)
            } else {
                let Some(activation) = self.created(wake) else { return };
                activation
            };
            self.insert(activation);
            return;
        }
        let review = matches!(wake.trigger, Trigger::Idle { .. });
        // A `direct` task's Done needs no review: chat tells the user now (decision D105).
        if let Trigger::TaskSettled(settled) = &wake.trigger
            && wake.direct()
        {
            return self.deliver_direct(&wake.id, settled);
        }
        // One Global Duty Review at a time (decision D145): one asked for while another runs or
        // waits is let go, and whoever asked is told through its end.
        let second = review && self.reviewing();
        let activation = Activation::of(wake);
        if second {
            return self.finish_unrun(&activation, "dropped: a Global Duty Review is already under way");
        }
        // A task's Done that goes with others still working waits for them (decision D87).
        if let Trigger::TaskSettled(settled) = &activation.trigger
            && settled.brief.review_policy == crate::task_pool::ReviewPolicy::BatchUnlessFailed
            && settled.done()
            && self.parts.pool.siblings_working(&settled.task, &settled.brief)
        {
            let since = tokio::time::Instant::now();
            self.held.push(Held { since, until: since + self.parts.batch_hold, why: HoldReason::Siblings, activation });
            self.publish(None);
            return;
        }
        // A settlement reviewed now (the last of its siblings, or one that ended Blocked or
        // Failed) takes the Done siblings held for it along, as one review, rather than leaving
        // them to their hold (decision D159). They are joined into one activation before it asks
        // for room in the queue, so a batch takes one place however many tasks it holds; and a
        // lead the full queue has no room for goes alone, its siblings staying held for theirs.
        if matches!(activation.trigger, Trigger::TaskSettled(_)) {
            return self.place_settlements(activation, Vec::new());
        }
        self.insert(activation);
    }

    /// Room in the queue for `activation` without dropping it: below the limit, a waiting Global
    /// Duty Review to give way, or the user's request, which always goes in (`insert`).
    fn has_room(&self, activation: &Activation) -> bool {
        self.queued.len() < self.parts.max_queued.max(1)
            || self.queued.iter().any(|waiting| waiting.priority == Priority::P2)
            || activation.priority == Priority::P0
    }

    /// Queue a review of settlements, `lead`, with `more` that go with it (released from their
    /// holds together). Each joins, in order: a review waiting in the queue that goes with them
    /// (it takes them, and no new place is needed); else `lead` itself, once the queue has room
    /// for it; else, with no room, they are let go and told as one, as a full queue does.
    /// Siblings still held for `lead` join it only once it is sure of its place, so none is
    /// taken out of its hold only to be dropped.
    fn place_settlements(&mut self, mut lead: Activation, more: Vec<Activation>) {
        let host = self
            .queued
            .iter()
            .position(|waiting| !waiting.started && settlements_go_together(&waiting.trigger, &lead.trigger));
        let mut joined = Vec::new();
        let mut target = match host {
            Some(at) => {
                let mut host = self.queued.remove(at);
                for child in std::iter::once(lead).chain(more) {
                    if !self.absorb(&mut host, &child) {
                        joined.push(child);
                    }
                }
                host
            }
            None if !self.has_room(&lead) => {
                // Joined first, so they are let go and told as the one batch they are.
                for child in more {
                    if !self.absorb(&mut lead, &child) {
                        joined.push(child);
                    }
                }
                self.drop_full(&lead);
                for child in joined {
                    self.drop_full(&child);
                }
                return;
            }
            None => {
                for child in more {
                    if !self.absorb(&mut lead, &child) {
                        joined.push(child);
                    }
                }
                lead
            }
        };
        // The Done siblings still held for any of its tasks come along now it has its place.
        let mut at = 0;
        while at < self.held.len() {
            let goes = target.trigger.settled_tasks().iter().any(|settled| self.held[at].goes_with(settled));
            if goes {
                let held = self.held.remove(at);
                if !self.absorb(&mut target, &held.activation) {
                    joined.push(held.activation);
                }
            } else {
                at += 1;
            }
        }
        self.insert(target);
        // One whose join could not be written is reviewed on its own, as before batches joined.
        for child in joined {
            self.insert(child);
        }
    }

    /// Join `child`, a settlement's review not yet started, into `host`: the child's claim is
    /// written first (recovery rebuilds the host's batch from it), then its tasks are the host's.
    /// False when the claim could not be written: the child stays an activation of its own.
    fn absorb(&self, host: &mut Activation, child: &Activation) -> bool {
        if !self.claim_join(child, host) {
            return false;
        }
        let mut tasks: Vec<Settled> = host.trigger.settled_tasks().into_iter().cloned().collect();
        {
            // Its ledger id too: what chat is told of the review names every task it was of, and
            // the board finds their reports by it (decision D114).
            let mut work = host.work.lock().unwrap();
            for other in child.trigger.settled_tasks() {
                work.tasks.push(other.task.clone());
                work.task_rounds.insert(other.ledger_id().into(), other.round);
                if !work.ledger_tasks.iter().any(|known| known == other.ledger_id()) {
                    work.ledger_tasks.push(other.ledger_id().to_string());
                }
                tasks.push(other.clone());
            }
        }
        host.trigger = match <[Settled; 1]>::try_from(tasks) {
            Ok([one]) => Trigger::TaskSettled(Box::new(one)),
            Err(tasks) => Trigger::TaskSettledBatch { tasks },
        };
        host.topic = host.trigger.topic();
        true
    }

    /// A `direct` task that settled Done (decision D105): let go of it, and hand its answer
    /// (its `report.md` when it wrote one, else its final reply), scrubbed, to chat as a result
    /// for the user, without an activation. The decision journal keeps a line of it, so the
    /// next activation's radar and the board show it was told.
    pub(super) fn deliver_direct(&self, id: &str, settled: &Settled) {
        let report = match (self.parts.vault.as_deref(), settled.workspace.as_deref()) {
            (Some(vault), Some(workspace)) => vault
                .read(&format!("{workspace}/{}", crate::evidence::REPORT_FILE))
                .ok()
                .filter(|text| !text.trim().is_empty()),
            _ => None,
        };
        let answer = self.parts.scrubber.scrub(report.as_deref().unwrap_or(&settled.answer).trim());
        let cut = answer.chars().count() > crate::evidence::REPORT_CHARS;
        // The whole report and its evidence open beneath chat's message (decision D114).
        let mut must_convey = vec![if cut {
            format!("{}… [cut]", answer.chars().take(crate::evidence::REPORT_CHARS).collect::<String>())
        } else {
            answer
        }];
        let vault_ref = report
            .as_ref()
            .and(settled.workspace.as_deref())
            .map(|workspace| format!("{workspace}/{}", crate::evidence::REPORT_FILE));
        if must_convey[0].trim().is_empty() {
            must_convey[0] = format!("The task finished: {}", self.parts.scrubber.scrub(&settled.status));
        }
        let headline = settled.brief.name();
        // The trace the task was started in, else the delivery's own (decision D121).
        let trace_id = settled.brief.trace_id.clone().unwrap_or_else(|| id.to_string());
        self.parts.pool.accept_round(&settled.task, settled.round);
        (self.parts.stimulate)(Stimulus {
            activation: settled.brief.spawned_by_activation.clone().unwrap_or_else(|| id.to_string()),
            kind: "result".into(),
            headline,
            must_convey,
            ask_user: None,
            vault_ref,
            task_ids: vec![settled.ledger_id().to_string()],
            task_rounds: [(settled.ledger_id().to_owned(), settled.round)].into(),
            artifacts: Vec::new(),
            trace_id: Some(trace_id),
            direct: Some(id.to_string()),
            choices: Vec::new(),
            category: None,
        });
        (self.parts.reviewed)(settled, true, true, settled.round);
        // The journal's line is the receipt: only once it is written does the delivery stop
        // waiting in `principal/direct.json`. A crash before it delivers again at the next start,
        // and chat keeps one waiting message per delivery id, so the user is told once.
        if let Err(error) = self.direct_receipt(id, settled) {
            self.storage_error(&error);
        }
    }

    /// The journal's line saying the direct delivery `id` was handed to chat, after which it no
    /// longer waits in `principal/direct.json`. Recovery writes it alone for one chat told
    /// before a crash cut off the line.
    pub(super) fn direct_receipt(&self, id: &str, settled: &Settled) -> std::io::Result<()> {
        let headline = settled.brief.name();
        let decision = Decision {
            seq: 0,
            activation_id: id.to_string(),
            at: now(),
            priority: Priority::P1.label().into(),
            trigger_kind: "taskDelivered".into(),
            topic: self.logs.scrubber.scrub(&format!("Deliver task {}: {headline}", settled.task)),
            summary: format!("Delivered the answer of direct task {} to chat without a review.", settled.task),
            tasks_touched: vec![settled.task.clone()],
            goals_touched: settled.brief.goal.iter().cloned().collect(),
            stimulated_chat: true,
            disposition: "delivered_direct".into(),
            trace_id: Some(settled.brief.trace_id.clone().unwrap_or_else(|| id.to_string())),
            ..Default::default()
        };
        self.journal.append(decision)?;
        self.direct.delivered(id)
    }

    /// Held settlements whose siblings have settled, or whose hold ran out, go into the queue.
    /// `all` lets every one go (the executive is shutting down).
    pub(super) fn release_held(&mut self, all: bool) {
        let now = tokio::time::Instant::now();
        let mut ready_now = Vec::new();
        let mut at = 0;
        while at < self.held.len() {
            let held = &self.held[at];
            let (ready, extended) = match &held.why {
                _ if all => (true, None),
                HoldReason::ReviewRetry | HoldReason::Unstarted => (held.until <= now, None),
                HoldReason::RecoveredSiblings(ids) => {
                    let ledger = crate::ledger::Ledger::new(self.parts.paths.ledger());
                    let working =
                        ledger.read(|tasks| ids.iter().any(|id| tasks.get(id).is_some_and(|t| t.awaits_settlement())));
                    (!working || held.until <= now, None)
                }
                HoldReason::Siblings => {
                    let tasks = held.activation.trigger.settled_tasks();
                    let pool = &self.parts.pool;
                    if tasks.iter().all(|settled| !pool.siblings_working(&settled.task, &settled.brief)) {
                        (true, None)
                    } else if held.until > now {
                        (false, None)
                    } else {
                        // The hold ran out while a sibling still works: one that is visibly getting
                        // on (a tool call started, printed, or ended lately) earns it more time, up
                        // to a few holds in all, so the user hears the batch once (decision D104).
                        let cap = held.since + self.parts.batch_hold.saturating_mul(SIBLING_HOLDS);
                        let active = tasks.iter().any(|settled| {
                            pool.siblings_active_recently(&settled.task, &settled.brief, SIBLING_ACTIVITY)
                        });
                        if active && now < cap { (false, Some((now + SIBLING_RECHECK).min(cap))) } else { (true, None) }
                    }
                }
            };
            if let Some(until) = extended {
                self.held[at].until = until;
            }
            if ready {
                ready_now.push(self.held.remove(at));
            } else {
                at += 1;
            }
        }
        // Settlements let go together that go together are one review (decision D87): grouped
        // before any asks for room, so a batch takes one place in the queue, not one each.
        let mut groups: Vec<(Activation, Vec<Activation>)> = Vec::new();
        for held in ready_now {
            match held.why {
                HoldReason::Siblings | HoldReason::RecoveredSiblings(_) => {
                    let activation = held.activation;
                    match groups
                        .iter_mut()
                        .find(|(lead, _)| settlements_go_together(&lead.trigger, &activation.trigger))
                    {
                        Some((_, more)) => more.push(activation),
                        None => groups.push((activation, Vec::new())),
                    }
                }
                HoldReason::ReviewRetry | HoldReason::Unstarted => self.insert(held.activation),
            }
        }
        for (lead, more) in groups {
            self.place_settlements(lead, more);
        }
    }

    pub(super) fn insert(&mut self, activation: Activation) {
        if self.queued.len() >= self.parts.max_queued.max(1) {
            // Full: a review gives way first, then the newest event.
            let drop_at = self
                .queued
                .iter()
                .rposition(|waiting| waiting.priority == Priority::P2)
                .or_else(|| (activation.priority != Priority::P0).then_some(usize::MAX));
            match drop_at {
                Some(usize::MAX) => {
                    self.drop_full(&activation);
                    return;
                }
                Some(at) => {
                    let dropped = self.queued.remove(at);
                    self.drop_full(&dropped);
                }
                None => {}
            }
        }
        let at = self.queued.iter().position(|waiting| waiting.priority > activation.priority);
        self.queued.insert(at.unwrap_or(self.queued.len()), activation);
        self.publish(None);
    }

    /// An activation the full queue has no room for (decision D131). A settlement among them is
    /// not left in the pool unreviewed and unsaid: its tasks are let go and the user is told what
    /// they reported, as when a review fails twice (principle B6).
    fn drop_full(&self, activation: &Activation) {
        // Told first, then finished: what was told is in its story before its end, and a crash
        // between the two tells it again at worst, never not at all.
        let tasks: Vec<Settled> = activation.trigger.settled_tasks().into_iter().cloned().collect();
        if !tasks.is_empty() {
            self.let_go_unreviewed(
                activation,
                tasks,
                "A task finished, but the Principal had too much queued to review it",
                "The Principal's queue was full, so it was let go without a review.".into(),
            );
        }
        self.finish_unrun(activation, "dropped: the queue was full");
    }

    /// An activation whose start could not be made durable. It is held and tried again after
    /// the delay a failed review waits (`HoldReason::Unstarted`), so a review keeps its tasks in
    /// the pool and a request is not dropped while the store refuses writes. When the runner is
    /// closing there is no later: a review's tasks are let go and told, anything else ends unrun.
    fn unstarted(&mut self, mut activation: Activation, open: bool) {
        if !open {
            let tasks: Vec<Settled> = activation.trigger.settled_tasks().into_iter().cloned().collect();
            if !tasks.is_empty() {
                self.let_go_unreviewed(
                    &activation,
                    tasks,
                    "A task finished, but the Principal stopped before it could review it",
                    "The Principal could not record the start of its review before it stopped.".into(),
                );
            }
            return self.finish_unrun(&activation, "dropped: its start could not be recorded");
        }
        // Each failure waits longer, by the one retry policy, so a store that keeps refusing
        // writes is not hammered, nor its alerts repeated, in a tight loop.
        activation.unstarted = activation.unstarted.saturating_add(1);
        let wait = self.parts.retry.delay_ms(activation.unstarted);
        let wait = std::time::Duration::from_millis(wait).max(REVIEW_RETRY_MIN);
        let since = tokio::time::Instant::now();
        self.held.push(Held { since, until: since + wait, why: HoldReason::Unstarted, activation });
        self.publish(None);
    }

    pub(super) fn finish_unrun(&self, activation: &Activation, why: &str) {
        self.moved(activation, Transition::Unspent { why: why.to_string() });
        (self.parts.finished)(Decision {
            activation_id: activation.id.clone(),
            at: now(),
            priority: activation.priority.label().into(),
            trigger_kind: activation.trigger.kind().into(),
            topic: activation.topic.clone(),
            summary: why.into(),
            trace_id: Some(activation.trace_id.clone()),
            ..Default::default()
        });
    }

    /// What runs next: a waiting one of higher priority than the top of the suspended stack (or
    /// an urgent interrupt at the same priority, which suspended that top), else that top, else
    /// the first waiting. A settlement taken from the queue takes the waiting settlements that go
    /// with it along, as one review (decision D87).
    pub(super) fn next(&mut self) -> Option<Activation> {
        let take_queued = match (self.queued.first(), self.suspended.last()) {
            (Some(waiting), Some(top)) => {
                waiting.priority < top.priority || (waiting.priority == top.priority && waiting.trigger.urgent())
            }
            (Some(_), None) => true,
            (None, _) => false,
        };
        if take_queued {
            let first = self.queued.remove(0);
            Some(self.coalesce(first))
        } else {
            self.suspended.pop()
        }
    }

    /// Commit the child's claim first. The parent may consume its request once recovery can
    /// reconstruct both sides from that claim, even if either descriptive entry fails.
    fn claim_join(&self, child: &Activation, parent: &Activation) -> bool {
        let claim = ActivationEvent::JoinedTo { at: now(), parent: parent.id.clone() };
        if self.logs.event(&child.id, &claim).inspect_err(|err| self.storage_error(err)).is_err() {
            return false;
        }
        let joined = ActivationEvent::Joined { at: now(), activation: child.id.clone(), topic: child.topic.clone() };
        let _ = self.logs.event(&parent.id, &joined).inspect_err(|err| self.storage_error(err));
        self.moved(child, Transition::JoinedInto { into: parent.id.clone() });
        true
    }

    pub(super) fn coalesce(&mut self, mut first: Activation) -> Activation {
        if first.trigger.settled_tasks().is_empty() {
            return first;
        }
        let mut at = 0;
        while at < self.queued.len() {
            let waiting = &self.queued[at];
            if !waiting.started && settlements_go_together(&first.trigger, &waiting.trigger) {
                let joined = self.queued.remove(at);
                if !self.absorb(&mut first, &joined) {
                    // Its claim could not be written: it waits, as it was, for a review of its own.
                    self.queued.insert(at, joined);
                    at += 1;
                }
            } else {
                at += 1;
            }
        }
        first
    }

    pub(super) fn publish(&self, active: Option<&Activation>) {
        let status = PrincipalStatus {
            active: active.map(Activation::view),
            suspended: self.suspended.iter().map(Activation::view).collect(),
            queued: self
                .queued
                .iter()
                .chain(self.held.iter().map(|held| &held.activation))
                .map(Activation::view)
                .collect(),
            // Read live from the standing as the status is read (`PrincipalHandle::status`).
            runs_on: None,
        };
        self.logs.status(&status);
        *self.status.lock().unwrap() = status;
    }

    /// The system prompt: the charter, the user's portrait, and who Lucia is. The same for
    /// every activation and every turn, so the provider's cache of it holds (decision D87);
    /// what changes goes into the activation's opening message (`situation`).
    pub(super) fn system_prompt(&self) -> String {
        // Read at every activation, so a version saved on the board applies from the next (D106).
        let prompts = crate::prompt_book::PromptBook::new(&self.parts.paths);
        let (rendered, warning) = prompts.render_checked(
            "principal",
            &[("agent_name", self.parts.agent_name.as_str()), ("user_ref", self.parts.user_ref.as_str())],
        );
        if let Some(warning) = warning {
            self.parts.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        let mut prompt = rendered.trim().to_string();
        if let Some(portrait) = self.parts.portrait.as_ref().and_then(crate::portrait::Portrait::prompt_section) {
            let body = prompts.render("portrait-intro", &[("portrait", &portrait)]);
            prompt.push_str(&format!("\n\n<portrait>\n{body}\n</portrait>"));
        }
        // `self.md` as it reads now (decision D131): unchanged, the prompt is the same text.
        prompt.push_str(&crate::chat::self_section(&self.parts.paths.self_prompt(&self.parts.agent_name)));
        prompt
    }

    /// The situational radar (decision D88's second ring): the date; the goals on their two
    /// clocks with the tasks working for each; the execution board (the pool's tasks, its own
    /// stack and queue, the schedules of the next 48 hours, where the user is, the devices);
    /// and its recent decisions. It opens each activation, so the system prompt stays the same.
    pub(super) fn situation(&self, activation: &Activation) -> String {
        let now = chrono::Utc::now();
        let mut parts = vec![format!("Today is {}.", chrono::Local::now().format("%Y-%m-%d %A"))];
        let views = self.parts.pool.views();
        let clocks = crate::campaign::clocks(&self.parts.paths, now);
        if !clocks.is_empty() {
            let lines: Vec<String> = clocks
                .iter()
                .map(|clock| {
                    let mut line = format!("- {} {}", clock.id, clock.text);
                    match clock.due_in_days {
                        Some(days) if days < 0 => line.push_str(&format!(" · {} days overdue", -days)),
                        Some(days) => line.push_str(&format!(" · due in {days}d")),
                        None => {}
                    }
                    if let Some(idle) = clock.idle_days {
                        line.push_str(&format!(" · idle {idle}d"));
                    }
                    let working = views
                        .iter()
                        .filter(|view| view.settled.is_none() && view.goal.as_deref() == Some(clock.id.as_str()))
                        .count();
                    if working > 0 {
                        line.push_str(&format!(" · {working} task(s) working"));
                    }
                    if let Some(project) = &clock.project {
                        line.push_str(&format!(" · {project}/plan.md"));
                    }
                    if let Some(next) = &clock.next_item {
                        line.push_str(&format!("\n  next: {next}"));
                    }
                    if !clock.blocked.is_empty() {
                        line.push_str(&format!("\n  blocked: {}", clock.blocked.join("; ")));
                    }
                    line
                })
                .collect();
            parts.push(format!("## Goals\n{}", lines.join("\n")));
        }
        let mut board = vec![format!("### Tasks\n{}", self.parts.pool.describe(None))];
        let line = |view: ActivationView| {
            format!("- {} [{}] {} ({} steps)", view.id, view.priority.label(), view.topic, view.steps)
        };
        let suspended: Vec<String> = self.suspended.iter().rev().map(|a| line(a.view())).collect();
        let queued: Vec<String> =
            self.queued.iter().chain(self.held.iter().map(|held| &held.activation)).map(|a| line(a.view())).collect();
        if !suspended.is_empty() || !queued.is_empty() {
            let mut lines = Vec::new();
            if !suspended.is_empty() {
                lines.push(format!("Suspended (yours to resume after this):\n{}", suspended.join("\n")));
            }
            if !queued.is_empty() {
                lines.push(format!("Waiting:\n{}", queued.join("\n")));
            }
            board.push(format!("### Your other activations\n{}", lines.join("\n")));
        }
        let soon = upcoming_schedules(&self.parts.paths, now, chrono::Duration::hours(48));
        if !soon.is_empty() {
            board.push(format!("### Schedules in the next 48 hours\n{}", soon.join("\n")));
        }
        if let Some(focus) = activation.trigger.focus() {
            board.push(format!(
                "## Where\nThe user is at {focus}. A task you start works there unless you give start_task a \
                 `folder` (and a `device`, for a folder on another one)."
            ));
        }
        let here = self.parts.place.here_name().unwrap_or_else(|| "this computer".into());
        if let Some(devices) = crate::place::devices_section(&here, &self.parts.place.devices()) {
            board.push(format!("<devices>\n{devices}\n</devices>"));
        }
        parts.push(format!("## Execution board\n{}", board.join("\n\n")));
        let decisions = self.journal.recent(RECENT_DECISIONS);
        if !decisions.is_empty() {
            let lines: Vec<String> = decisions
                .iter()
                .map(|decision| {
                    format!(
                        "- #{} {} [{}] {}: {}",
                        decision.seq,
                        decision.at.get(..16).unwrap_or_default(),
                        decision.priority,
                        decision.topic,
                        one_line(&decision.summary, 300)
                    )
                })
                .collect();
            parts.push(format!("<recent_decisions>\n{}\n</recent_decisions>", lines.join("\n")));
        }
        format!("<situational_radar>\n{}\n</situational_radar>", parts.join("\n\n"))
    }

    /// The vault's upkeep, done as a Global Duty Review starts and for no other activation
    /// (decision D149): settled workspaces are put away now, under the archive age the settings
    /// name now, and what is left to file is listed for the review's pack. One asked for and let
    /// go, or still waiting its turn, never gets here, and one back from suspension does not do
    /// it again.
    fn upkeep(&self, trigger: &Trigger) -> Option<crate::review_log::Consolidation> {
        matches!(trigger, Trigger::Idle { .. }).then(|| {
            let days = self.parts.live_settings.settings().vault.archive_after_days;
            crate::review_log::consolidate(&self.parts.paths, days, chrono::Utc::now())
        })
    }

    /// The briefing pack for an activation (decision D88's third ring), logged for the board.
    /// `upkeep` is a Global Duty Review's (`Runner::upkeep`).
    pub(super) fn briefing(
        &self,
        activation: &Activation,
        dossiers: &[crate::evidence::Dossier],
        upkeep: Option<&crate::review_log::Consolidation>,
    ) -> Option<String> {
        let sources = crate::briefing::Sources {
            paths: &self.parts.paths,
            vault: self.parts.vault.as_deref(),
            valve: self.parts.valve.as_ref(),
        };
        let pack = crate::briefing::pack(&sources, &activation.trigger, dossiers, upkeep, chrono::Utc::now());
        let pack = crate::briefing::BriefingPack {
            items: pack
                .items
                .into_iter()
                .map(|item| crate::briefing::BriefingItem {
                    text: self.logs.scrubber.scrub(&item.text),
                    title: self.logs.scrubber.scrub(&item.title),
                    ..item
                })
                .collect(),
            ..pack
        };
        let _ = self.logs.event(&activation.id, &ActivationEvent::Briefed { at: now(), pack: pack.clone() });
        pack.render_with(&crate::prompt_book::PromptBook::new(&self.parts.paths))
    }

    /// Write `activation`'s start or resumption. Retried after a failure, a story already ending
    /// with that very event lost only its index line: the line is completed, rather than the
    /// story given the event again at every retry.
    fn start(&self, activation: &Activation, step: Transition) -> bool {
        if activation.unstarted > 0 {
            let story = crate::jsonl::records::<ActivationEvent>(&self.parts.paths.activation_log(&activation.id));
            let state = match (story.as_deref().map(|story| story.last()), &step) {
                (Ok(Some(ActivationEvent::Started { .. })), Transition::Started) => Some("started"),
                (Ok(Some(ActivationEvent::Resumed { .. })), Transition::Resumed { .. }) => Some("resumed"),
                (Ok(_), _) => None,
                (Err(error), _) => {
                    self.storage_error(error);
                    return false;
                }
            };
            if let Some(state) = state {
                let line = self.logs.index(activation, now(), state, String::new());
                return line.inspect_err(|error| self.storage_error(error)).is_ok();
            }
        }
        self.moved(activation, step)
    }

    /// A failed durable transition leaves the occurrence available to the next scheduler tick.
    fn handoff_error(&self, schedule: &str, error: std::io::Error) {
        self.parts.inspector.alert(crate::inspector::Alert::new(
            crate::inspector::AlertLevel::Error,
            format!("Could not hand off schedule {schedule}: {error}"),
        ));
    }

    /// Run `activation` until it ends or the user's signal suspends it.
    pub(super) async fn activate(
        &mut self,
        mut activation: Activation,
        waking: &mut mpsc::UnboundedReceiver<Wake>,
        open: &mut bool,
    ) {
        // Its start is written first, then its schedule's occurrence is consumed: a crash between
        // the two leaves a started story and an occurrence still accepted, which recovery runs
        // once under the same id (`Recovered::Started`). The other order could consume the
        // occurrence and lose the start, and with it the prompt. A suspension continues this
        // activation in memory and must not claim the occurrence a second time.
        if !activation.started {
            let step = match activation.recovered {
                Some(Recovered::Started) => {
                    Transition::Resumed { delta: "The hub restarted before tool dispatch.".into() }
                }
                _ => Transition::Started,
            };
            if !self.start(&activation, step) {
                return self.unstarted(activation, *open);
            }
            if let Some((schedule, number)) = activation.trigger.occurrence() {
                match ScheduleStore::new(self.parts.paths.schedules()).start(schedule, number) {
                    Ok(true) => {}
                    // Its accepted story owns the request even when the offer was consumed.
                    Ok(false) if activation.recovered.is_some() => {}
                    // Taken by another start, or the schedule was deleted meanwhile: its start
                    // is closed as unspent, so no restart takes it for a run under way.
                    Ok(false) => {
                        let why = "dropped: its schedule's occurrence was already taken or deleted";
                        return self.finish_unrun(&activation, why);
                    }
                    Err(error) => {
                        self.handoff_error(schedule, error);
                        // Its start is written: a retry resumes it and takes the occurrence then.
                        activation.recovered = Some(Recovered::Started);
                        return self.unstarted(activation, *open);
                    }
                }
            }
        }
        *self.current.lock().unwrap() = Some(Current {
            id: activation.id.clone(),
            trace_id: activation.trace_id.clone(),
            cause: activation.cause.clone(),
            focus: activation.trigger.focus(),
            conversation: activation.trigger.conversation(),
            attachments: activation.trigger.attachments().to_vec(),
            work: activation.work.clone(),
        });
        let mut agent = self.agent.take().expect("the Principal's agent is back between activations");
        if let Some(live) = self.parts.live.as_mut()
            && let Some(warning) = live.follow(&mut agent.config, &self.parts.paths.auth())
        {
            self.parts.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        agent.config.system_prompt = self.system_prompt();
        agent.messages = std::mem::take(&mut activation.messages);
        let prompts_book = crate::prompt_book::PromptBook::new(&self.parts.paths);
        let mut prompts = if activation.started {
            // Back from suspension: what was decided meanwhile.
            let delta: Vec<String> = self
                .journal
                .after(activation.at_decision_seq)
                .iter()
                .map(|decision| {
                    format!("- {} ({}): {}", decision.topic, decision.priority, one_line(&decision.summary, 400))
                })
                .collect();
            let delta = if delta.is_empty() { "- (nothing was decided)".to_string() } else { delta.join("\n") };
            self.moved(&activation, Transition::Resumed { delta: delta.clone() });
            // The fourth ring goes on, with what changed while it waited (decision D88).
            let mut prompts = std::mem::take(&mut activation.joined);
            prompts.push(Message::user_text(prompts_book.render("principal-resume", &[("delta", &delta)])));
            prompts
        } else {
            let dossiers = self.dossiers(&activation.trigger);
            // A previously started review may already have moved vault notes during upkeep.
            let upkeep = if matches!(activation.recovered, Some(Recovered::Started)) {
                None
            } else {
                self.upkeep(&activation.trigger)
            };
            let briefing = self
                .briefing(&activation, &dossiers, upkeep.as_ref())
                .map(|pack| format!("{pack}\n\n"))
                .unwrap_or_default();
            let mut opening = Message::user_text(format!(
                "{}\n\n{briefing}{}",
                self.situation(&activation),
                activation.trigger.message(&prompts_book, self.parts.max_rounds, &dossiers)
            ));
            // What the user attached is seen with the request (decision D141): an image as an
            // image, every file by its vault path.
            self.attach(&mut opening, activation.trigger.attachments(), &prompts_book);
            vec![opening]
        };
        activation.started = true;
        self.publish(Some(&activation));
        let mut suspended_by: Option<String> = None;
        let mut nudged = false;
        let handle = agent.handle();
        // What it runs on, and what a fallback starts over from: the transcript and the step count
        // as they are now, and what it is asked from here on (the nudge is not).
        let mut engines = activation.engines.take().unwrap_or_else(|| self.engines(&activation, &agent));
        let (kept, kept_steps) = (agent.messages.len(), activation.steps.load(Ordering::SeqCst));
        let mut asked = prompts.clone();
        // One reporter for the whole activation, so the board keeps all it wrote (decision D101);
        // another when NyPi's own loop takes it over, so a failed attempt is off the board.
        let mut reporter: Option<crate::board_link::PlaneReporter> = None;
        // A reply that failed with a transient error is asked for again, as chat and the worker
        // do (decision D104), instead of ending the activation.
        let retry = RetryState::default();
        loop {
            let Some(engine) = engines.front() else {
                agent.messages.append(&mut prompts);
                agent
                    .messages
                    .push(Message::Assistant(failed_reply("principal", "No configured executor is available".into())));
                break;
            };
            if let Engine::Acp(acp) = engine
                && activation.acp.is_none()
            {
                let opened = self.open_session(&acp.plan, &activation, waking, open, &mut suspended_by, &handle).await;
                match opened {
                    Some(Ok(session)) => activation.acp = Some(session),
                    // Suspended before it began: what it is asked waits with it.
                    None => {
                        prompts.extend(handle.steering.take_all());
                        agent.messages.append(&mut prompts);
                        break;
                    }
                    Some(Err(error)) => {
                        self.agent_failed(acp, &activation, &error);
                        if !acp.fallback {
                            prompts.extend(handle.steering.take_all());
                            agent.messages.append(&mut prompts);
                            agent.messages.push(Message::Assistant(failed_reply(&acp.plan.agent, error)));
                            break;
                        }
                        self.advance_executor(&mut engines);
                        continue;
                    }
                }
            }
            let plane = match reporter.take() {
                Some(plane) => plane,
                None => {
                    let (shown, reference) = match &activation.acp {
                        Some(session) => (session.reference(), session.reference()),
                        None => (agent.config.model.id.clone(), agent.config.model.reference()),
                    };
                    self.standing.lock().unwrap().on = reference;
                    crate::board_link::PlaneReporter::new(self.parts.board.as_deref(), activation.flight(shown))
                }
            };
            let (tx, events) = mpsc::unbounded_channel::<AgentEvent>();
            let logger = tokio::spawn(log_steps(
                self.logs.clone(),
                activation.id.clone(),
                activation.steps.clone(),
                self.status.clone(),
                events,
                plane,
            ));
            let run_began = std::time::Instant::now();
            let scope = nypi_agent::RunScope { cancel: handle.begin_scope(), focus: None };
            // Its session is out of it while a turn runs, since a wake looks at the activation.
            let mut session = activation.acp.take();
            if session.is_some() {
                // What joined while the session was opened goes with it. NyPi's own loop takes it
                // from the queue itself.
                let joined = handle.steering.take_all();
                asked.extend(joined.iter().cloned());
                prompts.extend(joined);
            }
            let wire = session.as_ref().map(|session| self.wire(session, &agent, &prompts)).unwrap_or_default();
            // Native may drain newly accepted user messages after the supplied batch.
            let supplied = prompts.len();
            let (added, ended) = {
                let prompts = std::mem::take(&mut prompts);
                let run = async {
                    match session.as_mut() {
                        Some(session) => {
                            let ended = session.prompt(&mut agent, prompts, wire, &scope, &tx).await;
                            (ended.added, Some((ended.end, ended.terminated)))
                        }
                        None => (agent.prompt(prompts, &scope, &tx).await, None),
                    }
                };
                tokio::pin!(run);
                loop {
                    tokio::select! {
                        ran = &mut run => break ran,
                        wake = waking.recv(), if *open => match wake {
                            Some(wake) => self.on_wake(&activation, wake, &mut suspended_by, &handle),
                            None => *open = false,
                        },
                    }
                }
            };
            if ended.is_none() {
                // Only the native loop takes steering internally. The supplied batch is already
                // accounted for, and may include a disposition nudge that is local to this turn.
                asked
                    .extend(added.iter().skip(supplied).filter(|message| matches!(message, Message::User(_))).cloned());
            }
            activation.acp = session;
            drop(tx);
            reporter = logger.await.ok();
            activation.spent.run_ms += u64::try_from(run_began.elapsed().as_millis()).unwrap_or(u64::MAX);
            for message in &added {
                if let Message::Assistant(reply) = message {
                    activation.tokens += reply.usage.input + reply.usage.output;
                    activation.cost += reply.usage.cost.total;
                    let spent = &mut activation.spent;
                    spent.input += reply.usage.input;
                    spent.cache_read += reply.usage.cache_read;
                    spent.cache_write += reply.usage.cache_write;
                    spent.output += reply.usage.output;
                    if !reply.model.is_empty() {
                        spent.model = format!("{}/{}", reply.provider, reply.model);
                    }
                }
            }
            if let (Some((end, terminated)), Engine::Acp(acp)) = (ended, engine) {
                // A turn that only fell silent left what woke it undone: the agent did not work.
                let silent = !added.iter().any(|message| match message {
                    Message::Assistant(reply) => !reply.tool_calls().is_empty() || !reply.text().trim().is_empty(),
                    _ => false,
                });
                let disposed = activation.work.lock().unwrap().disposed();
                let failed = match &end {
                    End::Failed(error) | End::Unknown(error) => Some(error.clone()),
                    End::Unavailable(why) => Some(why.to_string()),
                    End::Done if silent && !disposed && activation.trigger.needs_disposition() => {
                        Some(format!("{} ended its turn without a word", acp.plan.agent))
                    }
                    End::Done | End::Stopped => None,
                };
                let joined = !handle.steering.is_empty();
                if let Some(error) = failed {
                    // The harness may have acted before it could report a tool.
                    let sent_prompt = activation.acp.take().is_some_and(|session| !session.fresh);
                    if let End::Unavailable(reason) = end {
                        self.account_state(&acp.plan.agent, Some(reason), engines.get(1));
                    }
                    self.agent_failed(acp, &activation, &error);
                    if terminated && !joined {
                        // Its last call had ended the activation: what failed is only the goodbye.
                        suspended_by = None;
                        drop_unfinished(&mut agent.messages);
                        break;
                    }
                    if !acp.fallback || matches!(end, End::Unknown(_)) {
                        // Failed for good, a user's signal meanwhile or not: there is no session to
                        // come back to, and the user's activation is next either way.
                        suspended_by = None;
                        agent.messages.extend(handle.steering.take_all());
                        agent.messages.push(Message::Assistant(failed_reply(&acp.plan.agent, error)));
                        break;
                    }
                    self.advance_executor(&mut engines);
                    super::acp::readable_by_native(&mut agent.messages);
                    // A new external session has no history of previously dispatched work. Never
                    // rerun it there. Native can continue from the recorded tool results.
                    let had_calls = agent.messages.iter().any(|m| matches!(m, Message::ToolResult(_)));
                    let refused_cleanly = matches!(end, End::Unavailable(_)) && !had_calls && !disposed;
                    if (matches!(end, End::Unavailable(_)) && !refused_cleanly)
                        || ((disposed || had_calls || sent_prompt && !refused_cleanly)
                            && matches!(engines.front(), Some(Engine::Acp(_))))
                    {
                        agent.messages.push(Message::Assistant(failed_reply("principal", error)));
                        suspended_by = None;
                        break;
                    }
                    if suspended_by.is_some() {
                        activation.joined = handle.steering.take_all();
                        break;
                    }
                    if let Some(mut plane) = reporter.take() {
                        plane.cancel();
                    }
                    if disposed || sent_prompt && !refused_cleanly {
                        // What it did stands: NyPi's own loop goes on from there.
                        let why = one_line(&error, 300);
                        let prompts_book = crate::prompt_book::PromptBook::new(&self.parts.paths);
                        prompts = vec![Message::user_text(prompts_book.render("principal-handover", &[("why", &why)]))];
                    } else {
                        // It changed nothing: the activation runs from the start, with all it was asked.
                        agent.messages.truncate(kept);
                        activation.steps.store(kept_steps, Ordering::SeqCst);
                        nudged = false;
                        prompts = asked.clone();
                    }

                    self.publish(Some(&activation));
                    continue;
                }
                if matches!(end, End::Done) {
                    self.agent_worked(&acp.plan.agent);
                    self.account_state(&acp.plan.agent, None, None);
                }
                if terminated && suspended_by.is_some() {
                    // Already disposed of when the user's signal came: it ends, and theirs is next.
                    suspended_by = None;
                }
                drop_unfinished(&mut agent.messages);
            } else if suspended_by.is_none() {
                let id = activation.id.clone();
                let notify = |notice| self.retry_notice(&id, notice);
                if let Next::Retry { delay_ms } = retry.after_run(&self.parts.retry, &added, notify) {
                    let waited = self.wait_out(delay_ms, &activation, waking, open, &mut suspended_by, &handle).await;
                    if waited {
                        crate::retry::drop_failed_reply(&mut agent);
                        // What joined meanwhile goes into the same request.
                        prompts = handle.steering.take_all();
                        asked.extend(prompts.iter().cloned());
                        continue;
                    }
                    if let Some(notice) = retry.cancelled() {
                        self.retry_notice(&activation.id, notice);
                    }
                }
            }
            // A provider error before any tool ran is safe to hand to the next executor. Never
            // replay a native action, or a user cancellation, on a fresh harness.
            if matches!(engine, Engine::Native)
                && engines.len() > 1
                && suspended_by.is_none()
                && matches!(added.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Error)
                && !activation.work.lock().unwrap().disposed()
                // A fresh harness cannot see tool results, including any from before suspension.
                && !agent.messages.iter().any(|message| matches!(message, Message::ToolResult(_)))
            {
                self.advance_executor(&mut engines);
                agent.messages.truncate(kept);
                prompts = asked.clone();
                if let Some(mut plane) = reporter.take() {
                    plane.cancel();
                }
                continue;
            }
            // What joined too late for the run goes on in the same activation.
            let left = handle.steering.take_all();
            if suspended_by.is_some() {
                activation.joined = left;
            } else if !left.is_empty() {
                asked.extend(left.iter().cloned());
                prompts = left;
                continue;
            }
            // Ended having done nothing about what woke it: asked once to (decision D87).
            let stopped =
                matches!(added.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Stop);
            if suspended_by.is_none()
                && !nudged
                && stopped
                && self.parts.enforce_disposition
                && activation.trigger.needs_disposition()
                && !activation.work.lock().unwrap().disposed()
            {
                nudged = true;
                let nudge = crate::prompt_book::PromptBook::new(&self.parts.paths).get("disposition-nudge");
                let _ = self.logs.event(&activation.id, &ActivationEvent::Nudged { at: now(), text: nudge.clone() });
                prompts = vec![Message::user_text(nudge)];
                continue;
            }
            break;
        }
        // Ended on a reply that failed for good (not stopped for the user, not aborted).
        let failed = match agent.messages.last() {
            Some(Message::Assistant(reply)) if suspended_by.is_none() && reply.stop_reason == StopReason::Error => {
                Some(reply.error_message.clone().unwrap_or_else(|| "the model's reply failed".into()))
            }
            _ => None,
        };
        activation.engines = Some(engines);
        activation.messages = std::mem::take(&mut agent.messages);
        self.agent = Some(agent);
        *self.current.lock().unwrap() = None;
        if suspended_by.is_none() {
            // Over: its session in the agent is closed.
            activation.acp = None;
        }
        match (&suspended_by, reporter.as_mut()) {
            // Set aside: what it wrote waits with it, and the user's activation takes the board.
            (Some(_), Some(plane)) => plane.cancel(),
            (None, Some(plane)) => plane.finish(),
            (_, None) => {}
        }
        match suspended_by {
            Some(by) => self.suspend(activation, by),
            None => self.finish(activation, failed),
        }
        self.publish(None);
    }

    /// A wake that came while `activation` runs (or waits to retry): the user's suspends it, or
    /// joins it when it is theirs; anything else waits its turn.
    pub(super) fn on_wake(
        &mut self,
        activation: &Activation,
        wake: Wake,
        suspended_by: &mut Option<String>,
        handle: &nypi_agent::AgentHandle,
    ) {
        let from_user = wake.trigger.priority() == Priority::P0;
        if from_user && suspended_by.is_none() && (activation.priority != Priority::P0 || wake.trigger.urgent()) {
            // The user first: stop the request in flight, keep the rest.
            *suspended_by = Some(wake.id.clone());
            self.queued_front(wake);
            handle.abort();
        } else if suspended_by.is_none() && wake.trigger.can_join(&activation.trigger) {
            // More from the user while theirs runs: it joins.
            self.join(activation, wake, handle);
        } else {
            self.enqueue(wake);
            self.publish(Some(activation));
        }
    }

    /// Wait `delay_ms` before a retry, taking wakes meanwhile. False when the user's signal
    /// suspended the activation instead.
    async fn wait_out(
        &mut self,
        delay_ms: u64,
        activation: &Activation,
        waking: &mut mpsc::UnboundedReceiver<Wake>,
        open: &mut bool,
        suspended_by: &mut Option<String>,
        handle: &nypi_agent::AgentHandle,
    ) -> bool {
        let sleep = tokio::time::sleep(std::time::Duration::from_millis(delay_ms));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => return true,
                wake = waking.recv(), if *open => match wake {
                    Some(wake) => {
                        self.on_wake(activation, wake, suspended_by, handle);
                        if suspended_by.is_some() {
                            return false;
                        }
                    }
                    None => *open = false,
                },
            }
        }
    }

    /// A retry of the activation's model call, in the audit log as chat's are.
    fn retry_notice(&self, activation: &str, notice: RetryNotice) {
        // Scrubbed as a value: as JSON text, a secret holding a newline or a quote is escaped
        // and slips past.
        let mut record = json!({ "retry": &notice, "activation": activation });
        self.logs.scrubber.scrub_value(&mut record);
        self.parts.inspector.record(PRINCIPAL_MODULE, record);
    }

    /// The dossier of every task a review is of: brief, report, and evidence manifest, as they
    /// read now (decision D87).
    pub(super) fn dossiers(&self, trigger: &Trigger) -> Vec<crate::evidence::Dossier> {
        trigger
            .settled_tasks()
            .iter()
            .map(|settled| {
                let dossier = crate::evidence::dossier(
                    &self.parts.reads,
                    &self.parts.paths,
                    self.parts.vault.as_deref(),
                    &crate::ledger::TaskId(settled.ledger_id().to_string()),
                    settled.workspace.as_deref(),
                    &settled.answer,
                    settled.done(),
                );
                // Every part goes into the review note the model reads, and into its log.
                let scrub = |text: Option<String>| text.map(|text| self.logs.scrubber.scrub(&text));
                crate::evidence::Dossier {
                    brief: scrub(dossier.brief),
                    findings: scrub(dossier.findings),
                    report: scrub(dossier.report),
                    manifest: self.logs.scrubber.scrub(&dossier.manifest),
                    unchecked_change: dossier.unchecked_change,
                }
            })
            .collect()
    }

    /// Put a wake ahead of everything waiting.
    pub(super) fn queued_front(&mut self, wake: Wake) {
        let id = wake.id.clone();
        self.enqueue(wake);
        if let Some(at) = self.queued.iter().position(|waiting| waiting.id == id) {
            let first = self.queued.remove(at);
            self.queued.insert(0, first);
        }
    }

    /// Put what the user attached on `message` (decision D141). The Principal reads files only
    /// through the vault, so it is told vault paths alone.
    fn attach(
        &self,
        message: &mut Message,
        attachments: &[crate::attachments::UserAttachment],
        prompts: &crate::prompt_book::PromptBook,
    ) {
        if attachments.is_empty() {
            return;
        }
        let vault_root = self.parts.paths.vault();
        let how = crate::attachments::Materialize {
            vault_root: &vault_root,
            local: false,
            scrubber: &self.parts.scrubber,
            prompts,
        };
        crate::attachments::materialize(attachments, &how).onto(message);
    }

    pub(super) fn join(&mut self, activation: &Activation, wake: Wake, handle: &nypi_agent::AgentHandle) {
        let joined = Activation::of(wake.clone());
        let trace_id = joined.trace_id.clone();
        if !self.claim_join(&joined, activation) {
            self.insert(joined);
            return;
        }
        let topic = wake.trigger.topic();
        let prompts = crate::prompt_book::PromptBook::new(&self.parts.paths);
        let text = match &wake.trigger {
            Trigger::UserSignal { conversation, .. } => {
                prompts.render("principal-user-join", &[("conversation", conversation.trim())])
            }
            other => other.message(&prompts, self.parts.max_rounds, &[]),
        };
        handle.steer(Message::user_text(text));
        // Whoever waits for what comes of it follows the activation that takes it up from here
        // (decision D136): nothing more carries its own trace.
        (self.parts.finished)(Decision {
            activation_id: wake.id.clone(),
            at: now(),
            priority: Priority::P0.label().into(),
            trigger_kind: "userSignal".into(),
            topic: topic.clone(),
            summary: format!("joined activation {}", activation.id),
            trace_id: Some(trace_id.clone()),
            joined_trace: Some(activation.trace_id.clone()),
            ..Default::default()
        });
    }

    pub(super) fn suspend(&mut self, mut activation: Activation, by: String) {
        // The request that was stopped is not a step: what came before it is kept whole.
        while matches!(activation.messages.last(), Some(Message::Assistant(reply)) if matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error))
        {
            activation.messages.pop();
        }
        activation.at_decision_seq = self.journal.last_seq();
        self.moved(&activation, Transition::Suspended { by });
        self.suspended.push(activation);
    }

    /// How an activation ended: in the journal and its log, and for a review, each task through,
    /// sent back, or (when the review's model call `failed`) reviewed again or told as it stands.
    pub(super) fn finish(&mut self, activation: Activation, failed: Option<String>) {
        let failed = failed.map(|error| one_line(&self.logs.scrubber.scrub(&error), SUMMARY_CHARS));
        // An activation a tool's call ended (decision D113) is summed up by that call's reply, or
        // by what it did; an earlier reply ("let me look first") is not its summary.
        let ended_on_call = matches!(activation.messages.last(), Some(Message::ToolResult(_)));
        let summary = activation
            .messages
            .iter()
            .rev()
            .filter_map(|message| match message {
                Message::Assistant(reply) => Some(reply.text()),
                _ => None,
            })
            .take(if ended_on_call { 1 } else { usize::MAX })
            .find(|text| !text.trim().is_empty())
            .map(|text| one_line(&text, SUMMARY_CHARS))
            .or_else(|| failed.as_ref().map(|error| format!("(the model's reply failed: {error})")))
            .or_else(|| activation.work.lock().unwrap().summary().map(|text| one_line(&text, SUMMARY_CHARS)))
            .unwrap_or_else(|| "(no summary)".into());
        let (tasks, goals, stimulated, concluded, made_progress, disposition) = {
            let work = activation.work.lock().unwrap();
            let disposition = if failed.is_some() { "error".to_string() } else { work.disposition() };
            let made_progress = failed.is_none() && (work.tasks_acted || work.stores_changed || work.stimulated);
            (
                work.tasks.clone(),
                work.goals.clone(),
                work.stimulated,
                work.concluded.is_some(),
                made_progress,
                disposition,
            )
        };
        let decision = Decision {
            seq: 0,
            activation_id: activation.id.clone(),
            at: now(),
            priority: activation.priority.label().into(),
            trigger_kind: activation.trigger.kind().into(),
            topic: activation.topic.clone(),
            summary: self.logs.scrubber.scrub(&summary),
            tasks_touched: tasks,
            goals_touched: goals,
            stimulated_chat: stimulated,
            disposition: self.logs.scrubber.scrub(&disposition),
            tokens: activation.tokens,
            cost: activation.cost,
            model: activation.spent.model.clone(),
            duration_ms: activation.spent.run_ms,
            input_tokens: activation.spent.input,
            cache_read_tokens: activation.spent.cache_read,
            cache_write_tokens: activation.spent.cache_write,
            output_tokens: activation.spent.output,
            trace_id: Some(activation.trace_id.clone()),
            joined_trace: None,
        };
        let settled: Vec<Settled> = activation.trigger.settled_tasks().into_iter().cloned().collect();
        // A review whose model call failed keeps what it did: a task it sent back is the next
        // round's. Every task it had not handled yet is reviewed again or told as it stands, never
        // taken as accepted (decision D131).
        let (sent_back, unhandled): (Vec<Settled>, Vec<Settled>) =
            settled.into_iter().partition(|settled| self.parts.pool.continued_after(&settled.task, settled.round));
        let said = stimulated || concluded;
        // What comes after a failed review (its retry's `Created`, or the user told what the
        // tasks reported) is made durable before this activation is journaled and finished: a
        // crash in between leaves this one open beside its successor, which recovery sees
        // (a retry's higher `review_attempts`, or `StimulatedChat` in this story) and closes
        // without running it again. The other order could finish it and lose the retry.
        let retried = match failed.as_deref() {
            Some(error) if !unhandled.is_empty() && !stimulated => {
                self.review_failed(&activation, unhandled.clone(), error);
                true
            }
            _ => false,
        };
        // A journal that refuses the line costs the line, not the end: the tasks below are still
        // let go or sent on, and its finish still written, so nothing is left in the pool.
        let seq = self.journal.append(decision.clone()).inspect_err(|error| self.storage_error(error)).unwrap_or(0);
        if let Trigger::Idle { why, .. } = &activation.trigger {
            self.review_passed(&activation, why, &decision, made_progress, failed.is_some());
        }
        (self.parts.finished)(Decision { seq, ..decision });
        self.moved(&activation, Transition::Finished { summary: summary.clone() });
        if retried {
            for settled in &sent_back {
                (self.parts.reviewed)(settled, false, said, settled.round + 1);
            }
            return;
        }
        let settled = sent_back.into_iter().chain(unhandled);
        // A review ends with each of its tasks through or sent back. One the Principal concluded
        // explicitly (holding its result to tell together with others, say) is not passed on to
        // the user as the worker's raw report either.
        for settled in settled {
            let sent_back = self.parts.pool.continued_after(&settled.task, settled.round);
            if !sent_back && failed.is_none() {
                self.parts.pool.accept_round(&settled.task, settled.round);
            } else if !sent_back {
                self.parts.pool.release(&settled.task, settled.round);
            }
            let round = if sent_back { settled.round + 1 } else { settled.round };
            (self.parts.reviewed)(&settled, !sent_back, said, round);
        }
    }

    /// A Global Duty Review ended (decision D145), by a clock or asked for by hand: it is kept in
    /// `dmn/passes.jsonl` with what it spent and what came of it (`acted`: it started or steered
    /// a task, changed a store, or had chat tell the user), and the clocks run on from here. The
    /// clocks are not told what came of it (decision D146): the next one is due as after any
    /// other, ten minutes on while nothing runs.
    fn review_passed(&self, activation: &Activation, why: &str, decision: &Decision, acted: bool, failed: bool) {
        use crate::review_log::{Outcome, Pass, PassLog, Why};
        let outcome = match (failed, acted) {
            (true, _) => Outcome::Failed,
            (false, true) => Outcome::Note,
            (false, false) => Outcome::Nothing,
        };
        // What it had chat tell the user, so the next review does not say it again.
        let told = activation.work.lock().unwrap().headlines.join("; ");
        let note = decision
            .stimulated_chat
            .then(|| if told.trim().is_empty() { decision.summary.clone() } else { self.logs.scrubber.scrub(&told) });
        let pass = Pass {
            tokens: activation.tokens,
            cost: activation.cost,
            task: decision.tasks_touched.first().cloned(),
            note,
            activation: Some(activation.id.clone()),
            ..Pass::now(Why::of_word(why), outcome)
        };
        if let Err(error) = PassLog::new(self.parts.paths.dmn_passes()).append(&pass) {
            let message = format!("A Global Duty Review could not be recorded: {error}");
            self.parts.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, message));
        }
        self.review.clocks.lock().unwrap().passed(tokio::time::Instant::now());
        let record = json!({
            "globalReview": { "event": "finished", "activation": activation.id, "why": why, "outcome": outcome }
        });
        self.parts.inspector.record(PRINCIPAL_MODULE, record);
    }

    /// A review whose model call failed (decision D104): a task reviewed for the first time stays
    /// in the pool and is reviewed again after a short hold; one whose second review failed too
    /// is let go, and chat tells the user what it reported and that it went unreviewed, so the
    /// chain never ends in silence (principle B6).
    fn review_failed(&mut self, activation: &Activation, tasks: Vec<Settled>, error: &str) {
        let (again, mut through): (Vec<Settled>, Vec<Settled>) =
            tasks.into_iter().partition(|settled| settled.review_attempts == 0);
        if !again.is_empty() {
            let tasks: Vec<Settled> = again
                .iter()
                .cloned()
                .map(|settled| Settled { review_attempts: settled.review_attempts + 1, ..settled })
                .collect();
            let trigger = match <[Settled; 1]>::try_from(tasks) {
                Ok([one]) => Trigger::TaskSettled(Box::new(one)),
                Err(tasks) => Trigger::TaskSettledBatch { tasks },
            };
            let wake = Wake { id: new_activation_id(), trigger, cause: activation.cause.clone() };
            let retry = Activation::of(wake);
            let summary = format!("again after activation {} failed", activation.id);
            if self.moved(&retry, Transition::Created { summary }) {
                let wait = std::time::Duration::from_millis(self.parts.retry.delay_ms(1)).max(REVIEW_RETRY_MIN);
                let since = tokio::time::Instant::now();
                self.held.push(Held { since, until: since + wait, why: HoldReason::ReviewRetry, activation: retry });
            } else {
                // No retry could be accepted: the user is told what they reported instead, rather
                // than the tasks waiting in the pool for a review nobody holds.
                through.extend(again);
            }
        }
        if through.is_empty() {
            return;
        }
        self.let_go_unreviewed(
            activation,
            through,
            "A task finished, but reviewing it failed with a model or network error",
            format!("The Principal could not review it, twice: {error}"),
        );
    }

    /// Let `tasks` go without a review, and have chat tell the user what each reported and
    /// `why` it went unreviewed, so the chain never ends in silence (principle B6).
    pub(super) fn let_go_unreviewed(&self, activation: &Activation, tasks: Vec<Settled>, headline: &str, why: String) {
        let mut must_convey = Vec::new();
        for settled in &tasks {
            must_convey.push(format!("Task {} ({}) finished: {}", settled.task, settled.brief.name(), settled.status));
            let answer = one_line(&self.logs.scrubber.scrub(&settled.answer), 600);
            if !answer.is_empty() {
                must_convey.push(format!("What the worker reported: {answer}"));
            }
        }
        must_convey.push(why);
        // Their reports and evidence open beneath chat's message (decision D114).
        let task_ids = tasks.iter().map(|settled| settled.ledger_id().to_string()).collect();
        let stimulus = Stimulus {
            activation: activation.id.clone(),
            kind: "update".into(),
            headline: headline.into(),
            must_convey,
            ask_user: None,
            vault_ref: None,
            task_ids,
            task_rounds: tasks.iter().map(|s| (s.ledger_id().to_owned(), s.round)).collect(),
            artifacts: Vec::new(),
            trace_id: Some(activation.trace_id.clone()),
            direct: None,
            choices: Vec::new(),
            category: None,
        };
        (self.parts.stimulate)(stimulus.clone());
        // Kept in its story once chat holds it (chat keeps it on disk as it is handed over): a
        // hub that stops before this activation is finished sees it told, and closes it rather
        // than running the review again. Told first, recorded second: told twice at worst.
        let told = ActivationEvent::StimulatedChat { at: now(), stimulus };
        let _ = self.logs.event(&activation.id, &told).inspect_err(|error| self.storage_error(error));
        for settled in tasks {
            self.parts.pool.release(&settled.task, settled.round);
            (self.parts.reviewed)(&settled, true, true, settled.round);
        }
    }
}

/// The reply of an agent that could not be reached at all, as the failed reply of a model is kept.
fn failed_reply(agent: &str, error: String) -> nypi_ai::AssistantMessage {
    let mut reply = nypi_ai::AssistantMessage::empty("acp", agent, agent);
    reply.stop_reason = StopReason::Error;
    reply.error_message = Some(error);
    reply
}

/// The schedules that fire within `within` of `now`, soonest first, in a line each.
pub(super) fn upcoming_schedules(
    paths: &Paths,
    now: chrono::DateTime<chrono::Utc>,
    within: chrono::Duration,
) -> Vec<String> {
    let mut soon: Vec<(chrono::DateTime<chrono::Utc>, String)> = ScheduleStore::new(paths.schedules())
        .active()
        .into_iter()
        .filter_map(|schedule| {
            // When it fires is read one way, as the scheduler and the board read it (D127).
            let next = schedule.next_fire(now)?;
            (next <= now + within).then(|| {
                let goal = schedule.goal.as_deref().map(|goal| format!(" (goal {goal})")).unwrap_or_default();
                (
                    next,
                    format!(
                        "- {} {}{goal}: {}",
                        next.with_timezone(&chrono::Local).format("%a %H:%M"),
                        schedule.id,
                        one_line(schedule.action.text(), 120)
                    ),
                )
            })
        })
        .collect();
    soon.sort_by_key(|(next, _)| *next);
    soon.into_iter().map(|(_, line)| line).collect()
}

/// Write an activation's steps to its log as they happen, counting them where the status shows.
pub(super) async fn log_steps(
    logs: Logs,
    id: String,
    steps: Arc<AtomicUsize>,
    status: Arc<Mutex<PrincipalStatus>>,
    mut events: mpsc::UnboundedReceiver<AgentEvent>,
    mut plane: crate::board_link::PlaneReporter,
) -> crate::board_link::PlaneReporter {
    let counted = |count: usize| {
        // Counted under the lock, written after it: `status()` is read by chat's every turn and
        // must not wait on the disk.
        let shown = {
            let mut status = status.lock().unwrap();
            let Some(active) = status.active.as_mut().filter(|active| active.id == id) else { return };
            active.steps = count;
            status.clone()
        };
        logs.status(&shown);
    };
    let mut arguments: HashMap<String, Value> = HashMap::new();
    while let Some(event) = events.recv().await {
        plane.observe(&event);
        match event {
            AgentEvent::ToolExecutionStart { call_id, arguments: given, .. } => {
                arguments.insert(call_id, given);
            }
            AgentEvent::ToolExecutionEnd { call_id, tool_name, output, duration_ms } => {
                // What `stimulate_chat` or `ask_chairman` had chat tell, as the tool named it.
                if let Some(stimulus) = super::tools::told(&tool_name, &output) {
                    let _ = logs.event(&id, &ActivationEvent::StimulatedChat { at: now(), stimulus });
                }
                let text: String = nypi_ai::text_of(&output.content).chars().take(LOGGED_OUTPUT_CHARS).collect();
                // The task a `start_task` began is kept as the tool named it (decision D150).
                let task = (tool_name == "start_task" && !output.is_error)
                    .then(|| super::tools::started_task(&output).map(str::to_string))
                    .flatten();
                let _ = logs.event(
                    &id,
                    &ActivationEvent::ToolResult {
                        at: now(),
                        tool: tool_name,
                        arguments: arguments.remove(&call_id).unwrap_or(Value::Null),
                        call_id,
                        output: text,
                        duration_ms: duration_ms.unwrap_or(0),
                        is_error: output.is_error,
                        task,
                    },
                );
                counted(steps.fetch_add(1, Ordering::SeqCst) + 1);
            }
            AgentEvent::MessageEnd { message: Message::Assistant(reply) } => {
                let thinking: Vec<String> = reply
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Thinking { thinking, .. } => Some(thinking.clone()),
                        _ => None,
                    })
                    .collect();
                let calls: Vec<Value> = reply
                    .tool_calls()
                    .iter()
                    .map(|call| json!({ "id": call.id, "name": call.name, "arguments": call.arguments }))
                    .collect();
                let aborted = matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error);
                let _ = logs.event(
                    &id,
                    &ActivationEvent::AssistantTurn {
                        external: reply.api == "acp",
                        at: now(),
                        thinking: thinking.join("\n\n"),
                        text: reply.text(),
                        tool_calls: calls,
                        stop_reason: format!("{:?}", reply.stop_reason).to_lowercase(),
                        model: if reply.model.is_empty() {
                            String::new()
                        } else {
                            format!("{}/{}", reply.provider, reply.model)
                        },
                        duration_ms: u64::try_from(nypi_ai::now_ms() - reply.timestamp).unwrap_or(0),
                        input_tokens: reply.usage.input,
                        cache_read_tokens: reply.usage.cache_read,
                        cache_write_tokens: reply.usage.cache_write,
                        output_tokens: reply.usage.output,
                        cost: reply.usage.cost.total,
                    },
                );
                if !aborted {
                    counted(steps.fetch_add(1, Ordering::SeqCst) + 1);
                }
            }
            _ => {}
        }
    }
    plane
}
