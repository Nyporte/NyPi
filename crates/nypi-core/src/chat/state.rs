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
    /// conversation up to now, with what joined.
    Answering { conversation: Vec<Message> },
    /// The lookup the reply promised waits to run, or runs on `agent` (decision D114): chat is
    /// still answering, but a message or an abort stops it.
    LookingUp { agent: Option<AgentHandle>, stopped: Option<Stop> },
    /// Chat phrases what the Principal asked, which the user does not see yet: a message stops
    /// it, to be phrased again after the user is answered.
    Conveying { stopped: bool },
}

/// What stopped a turn the user had not seen yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The user aborted.
    Abort,
    /// The user said something.
    Message,
}

/// Chat's state, and where the user was when they said what it answers.
#[derive(Default)]
struct ChatState {
    phase: Phase,
    focus: Option<Focus>,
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
            Phase::Answering { conversation } => conversation.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether chat is answering the user now (a stimulus being phrased is not counted).
    pub(super) fn is_answering(&self) -> bool {
        matches!(self.state.lock().unwrap().phase, Phase::Answering { .. } | Phase::LookingUp { .. })
    }

    /// Chat begins answering, with `conversation` as it stands.
    pub(super) fn begin_answer(&self, conversation: Vec<Message>) {
        self.state.lock().unwrap().phase = Phase::Answering { conversation };
    }

    /// The user said `text` from `focus`: it joins the answer under way, steering it, and true;
    /// false when chat is not answering, and the message is a turn of its own.
    pub(super) fn join(&self, text: &str, focus: Option<Focus>) -> bool {
        let mut state = self.state.lock().unwrap();
        let ChatState { phase: Phase::Answering { conversation }, focus: held } = &mut *state else { return false };
        if focus.is_some() {
            *held = focus;
        }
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

    /// The lookup runs on `agent`. True when the user aborted while it was promised: the
    /// caller stops it at once.
    pub(super) fn lookup_runs(&self, agent: AgentHandle) -> bool {
        let mut state = self.state.lock().unwrap();
        match &mut state.phase {
            Phase::LookingUp { agent: running, stopped } => {
                *running = Some(agent);
                *stopped == Some(Stop::Abort)
            }
            _ => false,
        }
    }

    /// Chat begins phrasing a stimulus.
    pub(super) fn begin_convey(&self) {
        self.state.lock().unwrap().phase = Phase::Conveying { stopped: false };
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
            Phase::Conveying { stopped: stopped @ false } => {
                *stopped = true;
                true
            }
            _ => false,
        }
    }

    /// What stopped the unseen turn under way, if anything.
    pub(super) fn stopped(&self) -> Option<Stop> {
        match &self.state.lock().unwrap().phase {
            Phase::LookingUp { stopped, .. } => *stopped,
            Phase::Conveying { stopped: true } => Some(Stop::Message),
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
            Phase::LookingUp { stopped, .. } => stopped,
            Phase::Conveying { stopped: true } => Some(Stop::Message),
            _ => None,
        }
    }

    /// The user aborts: chat's turn, and a lookup promised or running.
    pub(super) fn abort(&self) {
        self.agent.abort();
        let mut state = self.state.lock().unwrap();
        if let Phase::LookingUp { agent, stopped } = &mut state.phase {
            stopped.get_or_insert(Stop::Abort);
            if let Some(agent) = agent {
                agent.abort();
            }
        }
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
}
