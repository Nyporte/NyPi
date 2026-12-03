//! What chat is doing at any moment, shared by the user's side (`ChatHandle`) and chat's turns
//! (decision D129): one state behind one lock, so that a message, an abort, and a turn ending
//! always agree on what is under way. A message joins an answer, stops a lookup or a stimulus
//! being phrased, and is a turn of its own otherwise; an abort stops whichever is running.

use std::sync::Mutex;

use nypi_agent::AgentHandle;
use nypi_ai::Message;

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
}

/// Chat's state, and where the user was when they said what it answers.
#[derive(Default)]
struct ChatState {
    phase: Phase,
    focus: Option<Focus>,
    /// What joined the answer under way, each with where the user was when they said it (their
    /// own focus, else the answer's): a message that joined too late for the answer is the
    /// next turn, from where it was said (decision D131).
    joined: Vec<(String, Option<Focus>)>,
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

    /// Chat begins answering, with `conversation` as it stands.
    pub(super) fn begin_answer(&self, conversation: Vec<Message>) {
        let mut state = self.state.lock().unwrap();
        state.phase = Phase::Answering { conversation, aborted: false };
        state.joined.clear();
    }

    /// Whether the user aborted the answer under way.
    pub(super) fn answer_aborted(&self) -> bool {
        matches!(self.state.lock().unwrap().phase, Phase::Answering { aborted: true, .. })
    }

    /// The user said `text` from `focus`: it joins the answer under way, steering it, and true;
    /// false when chat is not answering, and the message is a turn of its own.
    pub(super) fn join(&self, text: &str, focus: Option<Focus>) -> bool {
        let mut state = self.state.lock().unwrap();
        let ChatState { phase: Phase::Answering { conversation, .. }, focus: held, joined, .. } = &mut *state else {
            return false;
        };
        if focus.is_some() {
            *held = focus;
        }
        joined.push((text.to_string(), held.clone()));
        let message = Message::user_text(text);
        conversation.push(message.clone());
        self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Steer, text: text.to_string() },
        );
        // Under the lock: a turn that is ending takes what was steered after it lets go.
        self.agent.steer(message);
        true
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
    pub(super) fn left_over(&self, left: Vec<Message>) -> Vec<(String, Option<Focus>)> {
        let mut state = self.state.lock().unwrap();
        let fallback = state.focus.clone();
        let joined = std::mem::take(&mut state.joined);
        let mut joined: Vec<Option<(String, Option<Focus>)>> = joined.into_iter().map(Some).collect();
        left.iter()
            .filter_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            })
            .map(|text| {
                let focus = joined
                    .iter_mut()
                    .find(|entry| entry.as_ref().is_some_and(|(said, _)| *said == text))
                    .and_then(Option::take)
                    .map_or_else(|| fallback.clone(), |(_, focus)| focus);
                (text, focus)
            })
            .collect()
    }

    /// The lookup runs on `agent`. True when the user aborted while it was promised: the
    /// caller stops it at once.
    pub(super) fn lookup_runs(&self, agent: AgentHandle) -> bool {
        let mut state = self.state.lock().unwrap();
        match &mut state.phase {
            Phase::LookingUp { agent: running, stopped } => {
                *running = Some(agent);
                matches!(stopped, Some(Stop::Abort | Stop::Closed))
            }
            _ => false,
        }
    }

    /// Chat begins phrasing a stimulus. False when the conversation is closing: it is left for
    /// the next start.
    pub(super) fn begin_convey(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if !state.closing {
            state.phase = Phase::Conveying { stopped: None };
        }
        !state.closing
    }

    /// Whether the conversation is closing.
    pub(super) fn closing(&self) -> bool {
        self.state.lock().unwrap().closing
    }

    /// The user said something while a turn they do not see yet runs (a lookup, a stimulus
    /// being phrased): true the first time, and the caller stops that turn.
    pub(super) fn stop_unseen(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        match &mut state.phase {
            Phase::LookingUp { stopped: stopped @ None, .. } => {
                *stopped = Some(Stop::Message);
                true
            }
            Phase::Conveying { stopped: stopped @ None } => {
                *stopped = Some(Stop::Message);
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

    /// Whether a message of the user's stopped the unseen turn under way.
    pub(super) fn stopped_by_message(&self) -> bool {
        self.stopped() == Some(Stop::Message)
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
        assert!(!live.join("hello", None) && !live.is_answering());

        live.begin_answer(vec![Message::user_text("first")]);
        let there = Focus { device: None, folder: "/code/site".into() };
        assert!(live.join("and this", Some(there.clone())));
        assert_eq!((live.conversation().len(), live.focus()), (2, Some(there)));
        assert_eq!(live.agent.steering.len(), 1, "it steers the answer");

        live.promise_lookup();
        live.end_answer();
        assert!(live.is_answering(), "a promised lookup is still chat answering");
        assert!(!live.join("more", None), "a message stops a lookup rather than join it");
        live.abort();
        assert_eq!(live.stopped(), Some(Stop::Abort));
        let lookup = AgentHandle::default();
        let scope = lookup.begin_scope();
        assert!(live.lookup_runs(lookup), "aborted while promised: stopped as it starts");
        assert!(!live.stop_unseen(), "already stopped");
        assert_eq!(live.finish(), Some(Stop::Abort));
        assert!(!live.is_answering() && !scope.is_cancelled());

        live.begin_convey();
        assert!(!live.is_answering(), "phrasing a stimulus is not answering the user");
        assert!(live.stop_unseen() && !live.stop_unseen(), "stopped once");
        assert!(live.stopped_by_message());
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
        live.begin_answer(vec![Message::user_text("first")]);
        assert!(live.join("from the laptop", Some(laptop.clone())));
        assert!(live.join("and this", None));
        live.end_answer();
        let left = live.left_over(live.agent.steering.take_all());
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
        live.begin_answer(vec![Message::user_text("first")]);
        assert!(!live.answer_aborted());
        live.abort();
        assert!(live.answer_aborted());
        live.end_answer();
        assert!(!live.answer_aborted());

        live.begin_convey();
        live.abort();
        assert_eq!(live.stopped(), Some(Stop::Abort));
        assert!(!live.stop_unseen() && !live.stopped_by_message(), "an abort is not a message");
        assert_eq!(live.finish(), Some(Stop::Abort));
    }
}
