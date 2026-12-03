//! What chat is doing at any moment, shared by the user's side (`ChatHandle`) and chat's turns
//! (decision D129): one state behind one lock, so that a message, an abort, and a turn ending
//! always agree on what is under way. A message joins an answer, stops a lookup or a stimulus
//! being phrased, and is a turn of its own otherwise; an abort stops whichever is running.
//!
//! The abort scope of a turn is begun here, under the same lock that says the turn is under way
//! (decision D134): from that moment a stop reaches it, however much of its preparation is still
//! to come, and no later step begins another scope over a stop that came first.

use std::sync::Mutex;

use nypi_agent::AgentHandle;
use nypi_ai::Message;
use tokio_util::sync::CancellationToken;

use crate::place::Focus;
use crate::pulse::{Delivery, PulseBus, PulsePayload, PulseSource};

/// What chat is doing.
#[derive(Default)]
enum Phase {
    /// No turn of chat's is under way.
    #[default]
    Idle,
    /// Chat answers the user: a message that arrives joins the answer. `conversation` is the
    /// conversation up to now, with what joined; `aborted` says the user stopped the answer.
    Answering { conversation: Vec<Message>, aborted: bool },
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
    /// How often they had aborted by then: an abort stops what was said before it, also when chat
    /// had not taken it up yet (decision D134).
    pub(super) aborts: u64,
}

/// Chat's state, and where the user was when they said what it answers.
#[derive(Default)]
struct ChatState {
    phase: Phase,
    focus: Option<Focus>,
    /// What joined the answer under way, each with where the user was when they said it (their
    /// own focus, else the answer's): a message that joined too late for the answer is the
    /// next turn, from where it was said (decision D131).
    joined: Vec<Said>,
    /// How often the user aborted.
    aborts: u64,
    /// Moves to another session chat has not made yet: what the user says from then on belongs to
    /// that session, so it joins no answer of this one (decision D134).
    resets: usize,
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

    pub(super) fn set_focus(&self, focus: Option<Focus>) {
        self.state.lock().unwrap().focus = focus;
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

    /// Chat begins answering what was said when the user had aborted `aborts` times, with
    /// `conversation` as it stands. The answer's scope, cancelled already when they aborted since.
    pub(super) fn begin_answer(&self, conversation: Vec<Message>, aborts: u64) -> CancellationToken {
        let mut state = self.state.lock().unwrap();
        let aborted = state.aborts > aborts;
        state.phase = Phase::Answering { conversation, aborted };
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

    /// The user said `text` from `focus`: it joins the answer under way, steering it. When chat is
    /// not answering, or the conversation is moving to another session, it is a turn of its own,
    /// handed back.
    pub(super) fn join(&self, text: &str, focus: Option<Focus>) -> Result<(), Said> {
        let mut state = self.state.lock().unwrap();
        let aborts = state.aborts;
        let ChatState { phase: Phase::Answering { conversation, .. }, focus: held, joined, resets: 0, .. } =
            &mut *state
        else {
            return Err(Said { text: text.to_string(), focus, aborts });
        };
        if focus.is_some() {
            *held = focus;
        }
        joined.push(Said { text: text.to_string(), focus: held.clone(), aborts });
        let message = Message::user_text(text);
        conversation.push(message.clone());
        self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Steer, text: text.to_string() },
        );
        // Under the lock: a turn that is ending takes what was steered after it lets go.
        self.agent.steer(message);
        Ok(())
    }

    /// The conversation moves to another session. `send` queues the move under the lock, so what
    /// the user says after it can only be queued behind it.
    pub(super) fn reset(&self, send: impl FnOnce()) {
        let mut state = self.state.lock().unwrap();
        state.resets += 1;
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

    /// The answer is over; a lookup it promised stays promised.
    pub(super) fn end_answer(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(state.phase, Phase::Answering { .. }) {
            state.phase = Phase::Idle;
        }
    }

    /// What was steered into the answer but came too late for it (`left`, the steering's
    /// leftovers), each with where it was said: they are the next turn.
    pub(super) fn left_over(&self, left: Vec<Message>) -> Vec<Said> {
        let mut state = self.state.lock().unwrap();
        let (fallback, aborts) = (state.focus.clone(), state.aborts);
        let mut joined: Vec<Option<Said>> = std::mem::take(&mut state.joined).into_iter().map(Some).collect();
        left.iter()
            .filter_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            })
            .map(|text| {
                joined
                    .iter_mut()
                    .find(|entry| entry.as_ref().is_some_and(|said| said.text == text))
                    .and_then(Option::take)
                    .unwrap_or_else(|| Said { text, focus: fallback.clone(), aborts })
            })
            .collect()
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

    /// A message joins an answer, and stops a lookup or a stimulus once; an abort stops a lookup
    /// promised before it runs; and a finished turn leaves chat idle.
    #[test]
    fn one_state_says_what_a_message_and_an_abort_do() {
        let live = live();
        assert!(live.join("hello", None).is_err() && !live.is_answering());

        live.begin_answer(vec![Message::user_text("first")], 0);
        let there = Focus { device: None, folder: "/code/site".into() };
        assert!(live.join("and this", Some(there.clone())).is_ok());
        assert_eq!((live.conversation().len(), live.focus()), (2, Some(there)));
        assert_eq!(live.agent.steering.len(), 1, "it steers the answer");

        live.promise_lookup();
        live.end_answer();
        assert!(live.is_answering(), "a promised lookup is still chat answering");
        assert!(live.join("more", None).is_err(), "a message stops a lookup rather than join it");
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

    /// A message that joined an answer too late for it is the next turn from where it was said
    /// (decision D131): its own focus, else the answer's; never no focus at all.
    #[test]
    fn a_message_that_joined_too_late_keeps_where_it_was_said() {
        let live = live();
        let site = Focus { device: None, folder: "/code/site".into() };
        let laptop = Focus { device: Some("laptop".into()), folder: "/notes".into() };
        live.set_focus(Some(site.clone()));
        live.begin_answer(vec![Message::user_text("first")], 0);
        assert!(live.join("from the laptop", Some(laptop.clone())).is_ok());
        assert!(live.join("and this", None).is_ok());
        live.end_answer();
        let left = live.left_over(live.agent.steering.take_all());
        let left: Vec<_> = left.into_iter().map(|said| (said.text, said.focus)).collect();
        assert_eq!(
            left,
            [("from the laptop".to_string(), Some(laptop.clone())), ("and this".to_string(), Some(laptop.clone()))]
        );
        assert_eq!(live.focus(), Some(laptop), "the focus is kept, not wiped");
        assert!(live.left_over(Vec::new()).is_empty());
    }

    /// An abort is recorded whatever chat is doing (decision D131): the answer under way, or
    /// a stimulus being phrased, which a message then no longer stops for a second time.
    #[test]
    fn an_abort_stops_an_answer_and_a_stimulus_being_phrased() {
        let live = live();
        live.begin_answer(vec![Message::user_text("first")], 0);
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
        let scope = live.begin_answer(Vec::new(), 0);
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
        let before = live.join("do it", None).unwrap_err();
        live.abort();
        let after = live.join("do something else", None).unwrap_err();
        assert!(live.begin_answer(Vec::new(), before.aborts).is_cancelled() && live.answer_aborted());
        live.end_answer();
        assert!(!live.begin_answer(Vec::new(), after.aborts).is_cancelled() && !live.answer_aborted());
        live.join("and this", None).unwrap();
        live.abort();
        live.join("no, this", None).unwrap();
        live.end_answer();
        let left = live.left_over(live.agent.steering.take_all());
        assert_eq!(left.iter().map(|said| said.aborts).collect::<Vec<_>>(), [1, 2]);
    }

    /// From a move to another session on, nothing joins an answer of this one, also an answer
    /// that begins before the move is made.
    #[test]
    fn nothing_joins_an_answer_of_a_session_being_left() {
        let live = live();
        live.begin_answer(Vec::new(), 0);
        let mut sent = false;
        live.reset(|| sent = true);
        assert!(sent && live.join("in the new one", None).is_err());
        live.end_answer();
        live.begin_answer(Vec::new(), 0);
        assert!(live.join("in the new one", None).is_err());
        live.end_answer();
        live.reset_done();
        live.begin_answer(Vec::new(), 0);
        assert!(live.join("and this", None).is_ok());
    }
}
