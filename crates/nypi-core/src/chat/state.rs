//! What chat is doing at any moment, shared by the user's side (`ChatHandle`) and chat's turns
//! (decision D129): one state behind one lock, so that a message, an abort, and a turn ending
//! always agree on what is under way. A message joins an answer, stops a lookup or a stimulus
//! being phrased, and is a turn of its own otherwise; an abort stops whichever is running.
//!
//! The abort scope of a turn is begun here, under the same lock that says the turn is under way
//! (decision D134): from that moment a stop reaches it, however much of its preparation is still
//! to come, and no later step begins another scope over a stop that came first.
//!
//! The trace of what the user says is settled here too, as they say it (decision D136), under the
//! lock that says which turn it will be: so whoever sent a message knows at once which replies,
//! tasks, and reports are its own.

use std::sync::Mutex;

use nypi_agent::AgentHandle;
use nypi_ai::Message;
use tokio_util::sync::CancellationToken;

use super::log::new_turn_id;
use crate::attachments::UserAttachment;
use crate::place::Focus;
use crate::pulse::{Delivery, PulseBus, PulsePayload, PulseSource};

/// What chat is doing.
#[derive(Default)]
enum Phase {
    /// No turn of chat's is under way.
    #[default]
    Idle,
    /// Chat answers the user: a message that arrives joins the answer. `conversation` is the
    /// conversation up to now, with what joined; `aborted` says the user stopped the answer, and
    /// `settled` that its reply is out: nothing joins it from either on. `trace` is the turn's.
    Answering { conversation: Vec<Message>, aborted: bool, settled: bool, trace: String },
    /// The lookup the reply promised waits to run, or runs on `agent` (decision D114): chat is
    /// still answering, but a message or an abort stops it.
    LookingUp { agent: Option<AgentHandle>, stopped: Option<Stop> },
    /// Chat phrases what the Principal asked, which the user does not see yet: a message stops
    /// it, to be phrased again after the user is answered; an abort stops it for good.
    Conveying { stopped: Option<Stop> },
}

/// What stopped a turn the user had not seen yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The user aborted.
    Abort,
    /// The conversation is closing (the hub stops, moves, or lets an idle thread go): what chat
    /// was telling waits on disk for the next start (decision D133).
    Closed,
    /// The user said something.
    Message,
    /// The conversation moved to another session (`/new`, a resume): a lookup's answer has no
    /// conversation to join any more, and a stimulus is phrased again in the new one.
    Reset,
}

/// What the user said that is a turn of its own.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Said {
    pub(super) text: String,
    /// Where they were when they said it.
    pub(super) focus: Option<Focus>,
    pub(super) reply_to: Option<String>,
    /// How often they had aborted by then: an abort stops what was said before it, also when chat
    /// had not taken it up yet (decision D134).
    pub(super) aborts: u64,
    /// The trace of the turn it is part of: what is said before chat takes it up is one turn, and
    /// shares one (decision D136).
    pub(super) trace: String,
    /// What they attached to it (decision D141), named; put before the model as the turn begins.
    pub(super) attachments: Vec<UserAttachment>,
    /// What the message steered into an answer reads as (`text_of`), when it joined one: how a
    /// message the answer did not take is known again among those that joined it.
    pub(super) steered: String,
}

/// Inputs admitted into one queued trace share both targets and one attachment allowance.
struct QueuedTurn {
    aborts: u64,
    trace: String,
    focus: Option<Focus>,
    reply_to: Option<String>,
    files: usize,
}

/// Chat's state, and where the user was when they said what it answers.
#[derive(Default)]
struct ChatState {
    phase: Phase,
    reply_to: Option<String>,
    focus: Option<Focus>,
    /// Compatible words steered during the answer. Those that arrive too late keep their
    /// original focus and decision target when they become another turn.
    joined: Vec<Said>,
    /// How often the user aborted.
    aborts: u64,
    /// Moves to another session chat has not made yet: what the user says from then on belongs to
    /// that session, so it joins no answer of this one (decision D134).
    resets: usize,
    /// The turn chat has not taken up yet, which what the user says next is part of: its trace,
    /// and how often they had aborted when it began.
    next: Option<QueuedTurn>,
    /// Messages of the user's whose turn is not over, those that wait among them (decision D136).
    said: usize,
    /// The traces of the stimuli chat has still to tell: those that wait, are put off, or are being
    /// phrased (decision D136).
    telling: Vec<Option<String>>,
    /// The conversation is closing: no stimulus is begun any more.
    closing: bool,
}

/// What the user's side and chat's turns share.
pub(super) struct Live {
    state: Mutex<ChatState>,
    /// The first reply's agent: its steering takes the messages that join an answer.
    agent: AgentHandle,
    bus: PulseBus,
    channel: String,
}

impl Live {
    pub(super) fn new(agent: AgentHandle, bus: PulseBus, channel: String) -> Live {
        Live { state: Mutex::default(), agent, bus, channel }
    }

    /// Where the user was when they said what chat answers now.
    pub(super) fn focus(&self) -> Option<Focus> {
        self.state.lock().unwrap().focus.clone()
    }

    pub(super) fn set_input(&self, focus: Option<Focus>, reply_to: Option<String>) {
        let mut state = self.state.lock().unwrap();
        state.focus = focus;
        state.reply_to = reply_to;
    }

    /// The turn a reply addresses, shared with its lookup and persisted handoff.
    pub(super) fn reply_to(&self) -> Option<String> {
        self.state.lock().unwrap().reply_to.clone()
    }

    /// The conversation as it stands while chat answers; empty otherwise.
    pub(super) fn conversation(&self) -> Vec<Message> {
        match &self.state.lock().unwrap().phase {
            Phase::Answering { conversation, .. } => conversation.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether chat is answering the user now (a stimulus being phrased is not counted).
    pub(super) fn is_answering(&self) -> bool {
        matches!(self.state.lock().unwrap().phase, Phase::Answering { .. } | Phase::LookingUp { .. })
    }

    /// Whether chat has anything to do: an answer, a lookup promised or running, a stimulus being
    /// phrased, or anything said or handed to it that still waits (decision D136).
    pub(super) fn is_busy(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.said > 0 || !state.telling.is_empty() || !matches!(state.phase, Phase::Idle)
    }

    /// The turn of `count` messages of the user's is over.
    pub(super) fn answered(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.said = state.said.saturating_sub(count);
    }

    /// A stimulus of the trace `trace` is chat's to tell from now on.
    pub(super) fn to_tell(&self, trace: Option<String>) {
        self.state.lock().unwrap().telling.push(trace);
    }

    /// A stimulus of `trace` is over. `send` says so, with whether chat has more to tell of the
    /// trace.
    pub(super) fn told<R>(&self, trace: Option<&str>, send: impl FnOnce(bool) -> R) -> R {
        let mut state = self.state.lock().unwrap();
        if let Some(at) = state.telling.iter().position(|of| of.as_deref() == trace) {
            state.telling.remove(at);
        }
        send(state.telling.iter().any(|of| of.as_deref() == trace))
    }

    /// `send` something of `trace`, with whether chat has still to tell the user something of it.
    /// Under the one lock, as in `told`, so whoever reads the events in order never takes a trace
    /// for over whose words are still to come, nor waits for words that came already.
    pub(super) fn with_words<R>(&self, trace: Option<&str>, send: impl FnOnce(bool) -> R) -> R {
        let state = self.state.lock().unwrap();
        send(state.telling.iter().any(|of| of.as_deref() == trace))
    }

    /// Chat begins answering what was said when the user had aborted `aborts` times, with
    /// `conversation` as it stands, in the trace `trace`. The answer's scope, cancelled already
    /// when they aborted since.
    pub(super) fn begin_answer(&self, conversation: Vec<Message>, aborts: u64, trace: &str) -> CancellationToken {
        let mut state = self.state.lock().unwrap();
        let aborted = state.aborts > aborts;
        state.phase = Phase::Answering { conversation, aborted, settled: false, trace: trace.to_string() };
        state.joined.clear();
        let scope = self.agent.begin_scope();
        if aborted {
            scope.cancel();
        }
        scope
    }

    /// Whether the user aborted the answer under way.
    pub(super) fn answer_aborted(&self) -> bool {
        matches!(self.state.lock().unwrap().phase, Phase::Answering { aborted: true, .. })
    }

    /// The user said `text` from `focus`, with `attachments` (decision D141): it joins the answer
    /// under way, steering it as `message` makes it (the attachments put on it). When chat is
    /// not answering, or the conversation is moving to another session, it is a turn of its own,
    /// with whatever else chat has not taken up yet, and `send` queues it, under the lock, so that
    /// turn is queued whole when chat takes it up. The trace of the turn it is part of.
    pub(super) fn say(
        &self,
        text: &str,
        attachments: Vec<UserAttachment>,
        focus: Option<Focus>,
        reply_to: Option<String>,
        message: impl FnOnce(&str, &[UserAttachment], Option<&Focus>) -> Message,
        send: impl FnOnce(Said),
    ) -> String {
        let mut state = self.state.lock().unwrap();
        let aborts = state.aborts;
        // A file needs its own recorded handoff. Steering only carries text, and must
        // never jump ahead of a different turn that already waits.
        let compatible = state.focus == focus
            && state.reply_to == reply_to
            && attachments.is_empty()
            && state.next.is_none()
            && state.resets == 0;
        if !compatible || !matches!(state.phase, Phase::Answering { aborted: false, settled: false, .. }) {
            let files = attachments.len();
            let next = match &mut state.next {
                Some(next)
                    if next.aborts == aborts
                        && next.focus == focus
                        && next.reply_to == reply_to
                        && next.files + files <= crate::attachments::MAX_PER_MESSAGE =>
                {
                    next
                }
                slot => slot.insert(QueuedTurn {
                    aborts,
                    trace: new_turn_id(),
                    focus: focus.clone(),
                    reply_to: reply_to.clone(),
                    files: 0,
                }),
            };
            next.files += files;
            let trace = next.trace.clone();
            state.said += 1;
            send(Said {
                text: text.to_string(),
                focus,
                reply_to,
                aborts,
                trace: trace.clone(),
                attachments,
                steered: String::new(),
            });
            return trace;
        }
        let ChatState { phase: Phase::Answering { conversation, trace, .. }, joined, .. } = &mut *state else {
            unreachable!()
        };
        let trace = trace.clone();
        let message = message(text, &attachments, focus.as_ref());
        let steered = match &message {
            Message::User(user) => nypi_ai::text_of(&user.content),
            _ => String::new(),
        };
        let words = crate::attachments::words_or_summary(text, &attachments);
        joined.push(Said {
            text: text.to_string(),
            focus,
            reply_to,
            aborts,
            trace: trace.clone(),
            attachments,
            steered,
        });
        conversation.push(message.clone());
        self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Steer, text: words },
        );
        // Under the lock: a turn that is ending takes what was steered after it lets go.
        self.agent.steer(message);
        trace
    }

    /// Chat takes up the turn of `trace`: what the user says from now on is another one. What was
    /// said before is queued by now.
    pub(super) fn take_up(&self, trace: &str) {
        self.state.lock().unwrap().next.take_if(|next| next.trace == trace);
    }

    /// The conversation moves to another session. `send` queues the move under the lock, so what
    /// the user says after it can only be queued behind it.
    pub(super) fn reset(&self, send: impl FnOnce()) {
        let mut state = self.state.lock().unwrap();
        state.resets += 1;
        state.next = None;
        send();
    }

    /// Something joins chat's history without a turn. `send` queues it under the lock: what the
    /// user says after it is answered with it in view, so it is another turn than what they said
    /// before.
    pub(super) fn context(&self, send: impl FnOnce()) {
        let mut state = self.state.lock().unwrap();
        state.next = None;
        send();
    }

    /// A move to another session was made.
    pub(super) fn reset_done(&self) {
        self.state.lock().unwrap().resets -= 1;
    }

    /// The reply promised a lookup: messages stop it from now on, rather than join.
    pub(super) fn promise_lookup(&self) {
        self.state.lock().unwrap().phase = Phase::LookingUp { agent: None, stopped: None };
    }

    /// The answer's reply goes out: what the user says from now on answers it, rather than joins.
    pub(super) fn settle_answer(&self) {
        if let Phase::Answering { settled, .. } = &mut self.state.lock().unwrap().phase {
            *settled = true;
        }
    }

    /// The answer is over; a lookup it promised stays promised.
    pub(super) fn end_answer(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(state.phase, Phase::Answering { .. }) {
            state.phase = Phase::Idle;
        }
    }

    /// What was steered into the answer but came too late for it (`left`, the steering's
    /// leftovers), each with where it was said: they are the next turn, in a trace of its own,
    /// since the one they joined is settled.
    pub(super) fn left_over(&self, left: Vec<Message>) -> Vec<Said> {
        let mut state = self.state.lock().unwrap();
        let trace = new_turn_id();
        let (fallback, aborts) = (state.focus.clone(), state.aborts);
        let mut joined: Vec<Option<Said>> = std::mem::take(&mut state.joined).into_iter().map(Some).collect();
        let left: Vec<Said> = left
            .iter()
            .filter_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            })
            .map(|text| {
                joined
                    .iter_mut()
                    .find(|entry| entry.as_ref().is_some_and(|said| said.steered == text))
                    .and_then(Option::take)
                    .unwrap_or_else(|| Said {
                        text,
                        focus: fallback.clone(),
                        reply_to: state.reply_to.clone(),
                        aborts,
                        trace: String::new(),
                        attachments: Vec::new(),
                        steered: String::new(),
                    })
            })
            .map(|said| Said { trace: trace.clone(), ..said })
            .collect();
        state.said += left.len();
        left
    }

    /// The lookup runs on `agent`. Its scope, cancelled already when it was stopped while it was
    /// only promised.
    pub(super) fn lookup_runs(&self, agent: AgentHandle) -> CancellationToken {
        let mut state = self.state.lock().unwrap();
        let scope = agent.begin_scope();
        if let Phase::LookingUp { agent: running, stopped } = &mut state.phase {
            *running = Some(agent);
            if stopped.is_some() {
                scope.cancel();
            }
        }
        scope
    }

    /// Chat begins phrasing a stimulus: its scope. None when the conversation is closing: it is
    /// left for the next start.
    pub(super) fn begin_convey(&self) -> Option<CancellationToken> {
        let mut state = self.state.lock().unwrap();
        if state.closing {
            return None;
        }
        state.phase = Phase::Conveying { stopped: None };
        Some(self.agent.begin_scope())
    }

    /// Whether the conversation is closing.
    pub(super) fn closing(&self) -> bool {
        self.state.lock().unwrap().closing
    }

    /// The user said something (or moved to another session: `why`) while a turn they do not see
    /// yet runs, a lookup or a stimulus being phrased: it is stopped, and true the first time.
    pub(super) fn stop_unseen(&self, why: Stop) -> bool {
        let mut state = self.state.lock().unwrap();
        match &mut state.phase {
            Phase::LookingUp { stopped: stopped @ None, agent } => {
                *stopped = Some(why);
                if let Some(agent) = agent {
                    agent.abort();
                }
                true
            }
            Phase::Conveying { stopped: stopped @ None } => {
                *stopped = Some(why);
                self.agent.abort();
                true
            }
            _ => false,
        }
    }

    /// What stopped the unseen turn under way, if anything.
    pub(super) fn stopped(&self) -> Option<Stop> {
        match &self.state.lock().unwrap().phase {
            Phase::LookingUp { stopped, .. } | Phase::Conveying { stopped } => *stopped,
            _ => None,
        }
    }

    /// Whether a message of the user's, or a move to another session, stopped the unseen turn
    /// under way.
    pub(super) fn superseded(&self) -> bool {
        matches!(self.stopped(), Some(Stop::Message | Stop::Reset))
    }

    /// The turn is over: what stopped it, if anything, and chat is idle.
    pub(super) fn finish(&self) -> Option<Stop> {
        match std::mem::replace(&mut self.state.lock().unwrap().phase, Phase::Idle) {
            Phase::LookingUp { stopped, .. } | Phase::Conveying { stopped } => stopped,
            _ => None,
        }
    }

    /// The user aborts: chat's turn (an answer, or a stimulus being phrased), and a lookup
    /// promised or running. What stopped it is recorded, so the turn ends as stopped rather than
    /// as a reply that came to its end (decision D131).
    pub(super) fn abort(&self) {
        self.stop(Stop::Abort);
    }

    /// The conversation is closing: what is under way stops as an abort stops it, except that a
    /// stimulus being phrased is not taken for one the user did not want (decision D133).
    pub(super) fn close(&self) {
        self.stop(Stop::Closed);
    }

    fn stop(&self, why: Stop) {
        let mut state = self.state.lock().unwrap();
        state.closing |= why == Stop::Closed;
        state.aborts += u64::from(why == Stop::Abort);
        match &mut state.phase {
            Phase::Answering { aborted, .. } => *aborted = true,
            Phase::LookingUp { agent, stopped } => {
                stopped.get_or_insert(why);
                if let Some(agent) = agent {
                    agent.abort();
                }
            }
            Phase::Conveying { stopped } => {
                stopped.get_or_insert(why);
            }
            Phase::Idle => {}
        }
        self.agent.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Live {
        Live::new(AgentHandle::default(), PulseBus::new().scoped("chat"), "cli".into())
    }

    /// The user says `text`: the trace of its turn, and what was queued as a turn of its own.
    fn say(live: &Live, text: &str, focus: Option<Focus>) -> (String, Option<Said>) {
        let mut own = None;
        let plain = |text: &str, _: &[UserAttachment], _: Option<&Focus>| Message::user_text(text);
        let trace = live.say(text, Vec::new(), focus, None, plain, |said| own = Some(said));
        (trace, own)
    }

    fn joins(live: &Live, text: &str) -> bool {
        say(live, text, None).1.is_none()
    }

    /// A message joins an answer, and stops a lookup or a stimulus once; an abort stops a lookup
    /// promised before it runs; and a finished turn leaves chat idle.
    #[test]
    fn one_state_says_what_a_message_and_an_abort_do() {
        let live = live();
        let (first, queued) = say(&live, "hello", None);
        assert!(queued.is_some() && !live.is_answering());
        live.take_up(&first);

        let there = Focus { device: None, folder: "/code/site".into() };
        live.set_input(Some(there.clone()), None);
        live.begin_answer(vec![Message::user_text("first")], 0, "c-1");
        let (trace, own) = say(&live, "and this", Some(there.clone()));
        assert_eq!((trace.as_str(), own), ("c-1", None));
        assert_eq!((live.conversation().len(), live.focus()), (2, Some(there)));
        assert_eq!(live.agent.steering.len(), 1, "it steers the answer");

        live.promise_lookup();
        live.end_answer();
        assert!(live.is_answering(), "a promised lookup is still chat answering");
        assert!(!joins(&live, "more"), "a message stops a lookup rather than join it");
        live.abort();
        assert_eq!(live.stopped(), Some(Stop::Abort));
        let lookup = AgentHandle::default();
        assert!(live.lookup_runs(lookup).is_cancelled(), "aborted while promised: stopped as it starts");
        assert!(!live.stop_unseen(Stop::Message), "already stopped");
        assert_eq!(live.finish(), Some(Stop::Abort));
        assert!(!live.is_answering());

        live.begin_convey();
        assert!(!live.is_answering(), "phrasing a stimulus is not answering the user");
        assert!(live.stop_unseen(Stop::Message) && !live.stop_unseen(Stop::Message), "stopped once");
        assert!(live.superseded());
        assert_eq!(live.finish(), Some(Stop::Message));
        assert_eq!(live.stopped(), None);
    }

    /// A late steering message keeps its own focus even when a different place is queued.
    #[test]
    fn a_message_that_joined_too_late_keeps_where_it_was_said() {
        let live = live();
        let site = Focus { device: None, folder: "/code/site".into() };
        let laptop = Focus { device: Some("laptop".into()), folder: "/notes".into() };
        live.set_input(Some(site.clone()), None);
        live.begin_answer(vec![Message::user_text("first")], 0, "c-1");
        assert!(say(&live, "same place", Some(site.clone())).1.is_none());
        let queued = say(&live, "from the laptop", Some(laptop.clone())).1.unwrap();
        assert_eq!(queued.focus, Some(laptop));
        assert_ne!(queued.trace, "c-1");
        live.end_answer();
        let left = live.left_over(live.agent.steering.take_all());
        assert_ne!(left[0].trace, "c-1");
        let left: Vec<_> = left.into_iter().map(|said| (said.text, said.focus)).collect();
        assert_eq!(left, [("same place".to_string(), Some(site.clone()))]);
        assert_eq!(live.focus(), Some(site), "queued input leaves the active focus alone");
        assert!(live.left_over(Vec::new()).is_empty());
    }

    /// Queued and in-flight inputs address the question by id, even for identical words.
    #[test]
    fn different_decision_targets_never_share_a_trace() {
        let live = live();
        let reply = |id: &str| {
            let mut queued = None;
            let trace = live.say(
                "yes",
                Vec::new(),
                None,
                Some(id.into()),
                |text, _, _| Message::user_text(text),
                |said| queued = Some(said),
            );
            (trace, queued)
        };
        let (a, _) = reply("a");
        let (b, _) = reply("b");
        assert_ne!(a, b);
        assert_eq!(reply("b").0, b);
        live.take_up(&b);
        live.set_input(None, Some("b".into()));
        live.begin_answer(Vec::new(), 0, &b);
        assert!(reply("b").1.is_none());
        let (next, queued) = reply("a");
        assert_ne!(next, b);
        assert_eq!(queued.unwrap().reply_to.as_deref(), Some("a"));
    }

    /// An abort is recorded whatever chat is doing (decision D131): the answer under way, or
    /// a stimulus being phrased, which a message then no longer stops for a second time.
    #[test]
    fn an_abort_stops_an_answer_and_a_stimulus_being_phrased() {
        let live = live();
        live.begin_answer(vec![Message::user_text("first")], 0, "c-1");
        assert!(!live.answer_aborted());
        live.abort();
        assert!(live.answer_aborted());
        live.end_answer();
        assert!(!live.answer_aborted());

        live.begin_convey();
        live.abort();
        assert_eq!(live.stopped(), Some(Stop::Abort));
        assert!(!live.stop_unseen(Stop::Message) && !live.superseded(), "an abort is not a message");
        assert_eq!(live.finish(), Some(Stop::Abort));
    }

    /// A turn's abort scope is begun with the turn, so a stop that comes while it is prepared, or
    /// before its first poll, is the turn's (decision D134); the next turn starts clean.
    #[test]
    fn a_stop_reaches_a_turn_from_the_moment_it_is_under_way() {
        let live = live();
        let scope = live.begin_answer(Vec::new(), 0, "c-1");
        assert!(!scope.is_cancelled());
        live.abort();
        assert!(scope.is_cancelled() && live.answer_aborted(), "while the answer is prepared");
        live.end_answer();

        let scope = live.begin_convey().unwrap();
        assert!(!scope.is_cancelled(), "an earlier abort is not this turn's");
        assert!(live.stop_unseen(Stop::Message) && scope.is_cancelled(), "before the phrasing is polled");
        live.finish();

        for why in [Stop::Message, Stop::Reset] {
            live.promise_lookup();
            let scope = live.lookup_runs(AgentHandle::default());
            assert!(live.stop_unseen(why) && scope.is_cancelled(), "before the lookup is polled");
            assert_eq!(live.finish(), Some(why));
        }
        live.close();
        assert!(live.begin_convey().is_none());
    }

    /// An abort stops what was said before it and not taken up yet, and nothing said after it.
    #[test]
    fn an_abort_stops_what_was_said_before_it() {
        let live = live();
        let before = say(&live, "do it", None).1.unwrap();
        live.abort();
        let after = say(&live, "do something else", None).1.unwrap();
        assert_ne!(before.trace, after.trace, "what was aborted is another turn");
        assert!(live.begin_answer(Vec::new(), before.aborts, &before.trace).is_cancelled() && live.answer_aborted());
        live.end_answer();
        live.take_up(&after.trace);
        assert!(!live.begin_answer(Vec::new(), after.aborts, &after.trace).is_cancelled() && !live.answer_aborted());
        assert!(joins(&live, "and this"));
        live.abort();
        assert_eq!(
            say(&live, "no, this", None).1.map(|said| said.aborts),
            Some(2),
            "a stopped answer takes nothing in"
        );
        live.end_answer();
        let left = live.left_over(live.agent.steering.take_all());
        assert_eq!(left.iter().map(|said| said.aborts).collect::<Vec<_>>(), [1]);
    }

    /// What is said before chat takes it up is one turn, of one trace (decision D136): an abort, a
    /// move to another session, and something joining the history each begin another, and so does
    /// chat taking it up, or its reply going out.
    #[test]
    fn what_is_said_together_is_one_trace() {
        let live = live();
        let own = |text: &str| say(&live, text, None).1.expect("a turn of its own").trace;
        let first = own("one");
        assert_eq!(own("two"), first);
        live.context(|| {});
        let second = own("after the shell command");
        live.abort();
        let third = own("after the abort");
        live.reset(|| {});
        let fourth = own("in the new session");
        live.reset_done();
        assert_eq!(std::collections::HashSet::from([&first, &second, &third, &fourth]).len(), 4);

        live.take_up(&first);
        assert_eq!(own("more"), fourth, "another turn's going does not end this one's");
        live.take_up(&fourth);
        live.begin_answer(Vec::new(), 1, &fourth);
        assert_eq!(say(&live, "this joins", None), (fourth.clone(), None));
        live.settle_answer();
        let next = own("this answers the reply");
        assert_ne!(next, fourth);
    }

    /// Chat is busy from the moment something is handed to it until it is over, also while that
    /// waits behind something else (decision D136).
    #[test]
    fn chat_is_busy_until_nothing_is_owed() {
        let live = live();
        assert!(!live.is_busy());
        say(&live, "hello", None);
        live.to_tell(Some("a-1".into()));
        assert!(live.is_busy() && !live.is_answering(), "both wait");
        live.begin_answer(Vec::new(), 0, "c-1");
        live.end_answer();
        live.answered(1);
        assert!(live.is_busy(), "a stimulus waits");
        live.begin_convey();
        live.told(Some("a-1"), |more| assert!(!more));
        assert!(live.is_busy(), "it is being phrased");
        live.finish();
        assert!(!live.is_busy());
    }

    /// Whether more words of a trace are to come is that trace's alone.
    #[test]
    fn what_chat_has_still_to_tell_is_known_by_trace() {
        let live = live();
        for trace in [Some("c-1"), Some("c-1"), None] {
            live.to_tell(trace.map(str::to_string));
        }
        assert!(live.with_words(Some("c-1"), |words| words) && !live.with_words(Some("c-2"), |words| words));
        assert!(live.told(Some("c-1"), |more| more), "its second one waits");
        assert!(!live.told(Some("c-1"), |more| more));
        assert!(live.with_words(None, |words| words) && live.is_busy());
    }

    /// From a move to another session on, nothing joins an answer of this one, also an answer
    /// that begins before the move is made.
    #[test]
    fn nothing_joins_an_answer_of_a_session_being_left() {
        let live = live();
        live.begin_answer(Vec::new(), 0, "c-1");
        let mut sent = false;
        live.reset(|| sent = true);
        assert!(sent && !joins(&live, "in the new one"));
        live.end_answer();
        live.begin_answer(Vec::new(), 0, "c-1");
        let (new, queued) = say(&live, "in the new one", None);
        assert!(queued.is_some());
        live.end_answer();
        live.reset_done();
        live.take_up(&new);
        live.begin_answer(Vec::new(), 0, "c-1");
        assert!(joins(&live, "and this"));
    }
}
