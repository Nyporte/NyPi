//! Chat's handoff markers (decision D114): what a reply's last line asks for (`[[LOOKUP]]`,
//! `[[PRINCIPAL]]`, `[[INTERRUPT]]`), and the filter that takes a marker off a reply as it
//! streams, so none ever reaches a bubble, the turn log, the board, or a pulse. Text that cannot
//! be the start of a marker goes out in the piece it came in; only an ending that may still
//! become one waits for the next piece.

use nypi_agent::AgentEvent;
use nypi_ai::{ContentBlock, Message};

/// What a reply's last line asks for (decision D114).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HandoffAction {
    #[default]
    None,
    /// `[[LOOKUP]]`: a read-only lookup follows as a second reply.
    Lookup,
    /// `[[PRINCIPAL]]`, or `[[INTERRUPT]]` to stop what the Principal is doing for the user.
    Principal { interrupt: bool },
}

impl HandoffAction {
    /// The Principal marker kept in Stage 1's own transcript so past handoffs remain positive
    /// examples of the marker format; `None` for direct answers and completed lookups.
    pub(super) fn principal_marker(self) -> Option<&'static str> {
        match self {
            HandoffAction::Principal { interrupt: false } => Some("[[PRINCIPAL]]"),
            HandoffAction::Principal { interrupt: true } => Some("[[INTERRUPT]]"),
            HandoffAction::None | HandoffAction::Lookup => None,
        }
    }
}

/// The markers a reply may end with, upper case.
const MARKERS: [(&str, HandoffAction); 3] = [
    ("[[LOOKUP]]", HandoffAction::Lookup),
    ("[[PRINCIPAL]]", HandoffAction::Principal { interrupt: false }),
    ("[[INTERRUPT]]", HandoffAction::Principal { interrupt: true }),
];

/// How far back from the end of a streamed reply a marker is looked for: the longest marker,
/// with room for the blank lines before it.
const MARKER_LOOKBACK: usize = 64;

/// `text` with the marker on its end taken off, and what it asked for. Only a marker at the
/// very end counts (case aside, spaces and blank lines around it allowed).
pub(super) fn strip_trailing_marker(text: &str) -> (String, HandoffAction) {
    let trimmed = text.trim_end();
    let upper = trimmed.to_ascii_uppercase();
    for (marker, action) in MARKERS {
        if upper.ends_with(marker) {
            return (trimmed[..trimmed.len() - marker.len()].trim_end().to_string(), action);
        }
    }
    (text.to_string(), HandoffAction::None)
}

/// Whether `tail` may still become a marker at the end of a reply: spaces or blank lines, then
/// the beginning of a marker (or the whole of one, and spaces after it). Spaces alone go out;
/// a line break is held, since the marker goes on a line of its own.
fn may_be_marker(tail: &str) -> bool {
    let rest = tail.trim_start();
    if rest.is_empty() {
        return tail.contains('\n');
    }
    let upper = rest.to_ascii_uppercase();
    MARKERS.iter().any(|(marker, _)| {
        marker.starts_with(upper.as_str()) || (upper.starts_with(marker) && upper[marker.len()..].trim().is_empty())
    })
}

/// Takes a reply's marker off as it streams (decision D114). What cannot be the start of a
/// marker goes out in the same piece it came in, so the first words are never held back; only
/// an ending that may still become one (`\n[[PRIN`, a blank line) waits for the next piece.
#[derive(Default)]
pub(super) struct MarkerFilter {
    pending: String,
    index: usize,
}

impl MarkerFilter {
    /// What of the text so far, with `delta` added, may go out now.
    pub(super) fn push(&mut self, delta: &str) -> String {
        self.pending.push_str(delta);
        let floor = self.pending.len().saturating_sub(MARKER_LOOKBACK);
        let hold = self
            .pending
            .char_indices()
            .map(|(at, _)| at)
            .filter(|at| *at >= floor)
            .find(|at| may_be_marker(&self.pending[*at..]))
            .unwrap_or(self.pending.len());
        let rest = self.pending.split_off(hold);
        std::mem::replace(&mut self.pending, rest)
    }

    /// The end of the reply: what was held, unless it is a marker (then nothing), and what the
    /// marker asked for.
    pub(super) fn finish(&mut self) -> (String, HandoffAction) {
        let held = std::mem::take(&mut self.pending);
        let (left, action) = strip_trailing_marker(&held);
        match action {
            HandoffAction::None => (held, action),
            _ => (left, action),
        }
    }

    /// A run's event with any marker taken off: text pieces through `push`, the reply's end
    /// preceded by what was held (when it was not a marker), and every whole message stripped.
    pub(super) fn filter(&mut self, event: AgentEvent) -> Vec<AgentEvent> {
        use nypi_ai::StreamEvent;
        match event {
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index, delta } } => {
                self.index = index;
                let delta = self.push(&delta);
                if delta.is_empty() {
                    Vec::new()
                } else {
                    vec![AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index, delta } }]
                }
            }
            AgentEvent::MessageUpdate { event: StreamEvent::Done { mut message } } => {
                let (held, _) = self.finish();
                strip_assistant(&mut message);
                let mut out = Vec::new();
                if !held.is_empty() {
                    let delta = StreamEvent::TextDelta { index: self.index, delta: held };
                    out.push(AgentEvent::MessageUpdate { event: delta });
                }
                out.push(AgentEvent::MessageUpdate { event: StreamEvent::Done { message } });
                out
            }
            AgentEvent::MessageEnd { mut message } => {
                if let Message::Assistant(reply) = &mut message {
                    strip_assistant(reply);
                }
                vec![AgentEvent::MessageEnd { message }]
            }
            AgentEvent::TurnEnd { mut message, tool_results } => {
                strip_assistant(&mut message);
                vec![AgentEvent::TurnEnd { message, tool_results }]
            }
            AgentEvent::AgentEnd { mut new_messages } => {
                strip_reply(&mut new_messages);
                vec![AgentEvent::AgentEnd { new_messages }]
            }
            other => vec![other],
        }
    }
}

/// Take the marker off the end of a reply's text, and say what it asked for.
pub(super) fn strip_assistant(reply: &mut nypi_ai::AssistantMessage) -> HandoffAction {
    let Some(ContentBlock::Text { text, .. }) =
        reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. }))
    else {
        return HandoffAction::None;
    };
    let (left, action) = strip_trailing_marker(text);
    if action != HandoffAction::None {
        *text = left;
    }
    action
}

/// The same for the last reply in `messages`.
pub(super) fn strip_reply(messages: &mut [Message]) -> HandoffAction {
    match messages.iter_mut().rev().find(|message| matches!(message, Message::Assistant(_))) {
        Some(Message::Assistant(reply)) => strip_assistant(reply),
        _ => HandoffAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pieces of a reply through the filter: what went out, and what the end said.
    fn streamed(pieces: &[&str]) -> (Vec<String>, String, HandoffAction) {
        let mut filter = MarkerFilter::default();
        let out: Vec<String> = pieces.iter().map(|piece| filter.push(piece)).collect();
        let (rest, action) = filter.finish();
        (out, rest, action)
    }

    /// Ordinary prose goes out in the piece it came in (decision D114): nothing is held back.
    #[test]
    fn prose_goes_out_at_once() {
        let (out, rest, action) = streamed(&["Hello", " there, ", "the build passed."]);
        assert_eq!(out, ["Hello", " there, ", "the build passed."]);
        assert_eq!((rest.as_str(), action), ("", HandoffAction::None));
        let (out, rest, _) = streamed(&["See [section 2]", " and array[[0]]", " too"]);
        assert_eq!(out.concat() + &rest, "See [section 2] and array[[0]] too");
        // A reply that ends in brackets that are no marker keeps them.
        let (out, rest, action) = streamed(&["the value is array[[0]]"]);
        assert_eq!((out.concat() + &rest, action), ("the value is array[[0]]".to_string(), HandoffAction::None));
    }

    /// A marker split across pieces, in any case, is taken off whole with the blank line before
    /// it; only the text before it went out.
    #[test]
    fn a_marker_split_across_pieces_never_shows() {
        let (out, rest, action) = streamed(&["On it.\n[", "[PRIN", "CIPAL]]"]);
        assert_eq!(out.concat(), "On it.");
        assert_eq!((rest.as_str(), action), ("", HandoffAction::Principal { interrupt: false }));
        for (marker, expected) in [
            ("[[lookup]]", HandoffAction::Lookup),
            ("[[Principal]]", HandoffAction::Principal { interrupt: false }),
            ("[[interrupt]]", HandoffAction::Principal { interrupt: true }),
        ] {
            let (out, rest, action) = streamed(&["Let me check.\n\n", marker, "\n"]);
            assert_eq!((out.concat(), rest.as_str(), action), ("Let me check.".to_string(), "", expected), "{marker}");
        }
        // A marker in the middle is no marker: it stays where it was written.
        let (out, rest, action) = streamed(&["Write [[LOOKUP]] to", " look"]);
        assert_eq!((out.concat() + &rest, action), ("Write [[LOOKUP]] to look".to_string(), HandoffAction::None));
    }

    #[test]
    fn a_whole_reply_loses_its_marker() {
        assert_eq!(
            strip_trailing_marker("On it.\n\n[[PRINCIPAL]]  \n"),
            ("On it.".into(), HandoffAction::Principal { interrupt: false })
        );
        assert_eq!(strip_trailing_marker("[[LOOKUP]]"), (String::new(), HandoffAction::Lookup));
        assert_eq!(strip_trailing_marker("plain\n"), ("plain\n".into(), HandoffAction::None));
    }

    /// The events a run sends on carry no marker: not the pieces, not the reply when it ends,
    /// not the messages the run added; what was held and is no marker goes out before the end.
    #[test]
    fn no_event_carries_a_marker() {
        use nypi_ai::StreamEvent;
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Checking now.\n[[LOOKUP]]")];
        let mut filter = MarkerFilter::default();
        let mut events = Vec::new();
        for delta in ["Checking now.\n", "[[LOOK", "UP]]"] {
            let delta = StreamEvent::TextDelta { index: 0, delta: delta.into() };
            events.extend(filter.filter(AgentEvent::MessageUpdate { event: delta }));
        }
        events.extend(filter.filter(AgentEvent::MessageUpdate { event: StreamEvent::Done { message: reply.clone() } }));
        events.extend(filter.filter(AgentEvent::MessageEnd { message: Message::Assistant(reply.clone()) }));
        events.extend(filter.filter(AgentEvent::AgentEnd { new_messages: vec![Message::Assistant(reply)] }));
        let seen = format!("{events:?}");
        assert!(!seen.contains("[[") && !seen.contains("LOOK"), "{seen}");
        assert!(seen.contains("Checking now."), "{seen}");

        let mut filter = MarkerFilter::default();
        let piece = StreamEvent::TextDelta { index: 0, delta: "Done [".into() };
        let out = filter.filter(AgentEvent::MessageUpdate { event: piece });
        assert!(
            matches!(&out[0], AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } if delta == "Done"),
            "{out:?}"
        );
        let mut end = nypi_ai::AssistantMessage::empty("api", "p", "m");
        end.content = vec![ContentBlock::text("Done [")];
        let out = filter.filter(AgentEvent::MessageUpdate { event: StreamEvent::Done { message: end } });
        assert!(
            matches!(&out[0], AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } if delta == " ["),
            "{out:?}"
        );
    }
}
