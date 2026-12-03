//! What a node says kept to what a link carries (decision D133): one message is one JSON line of
//! at most `link::MAX_LINE` bytes, and the other end drops the link on a longer one. A result that
//! would not fit is therefore replaced, before it is journaled, by an error that does: journaled
//! as it was, it would drop every link it was handed over on, for good. The size that counts is
//! the line's, as serialized: a text of control characters grows sixfold in JSON.

use nypi_node_proto::{CallResult, ContextText, FromNode, PlaceContext};
use serde::Serialize;

use crate::link::MAX_LINE;

/// How much of a long reason or message is kept when its whole does not fit.
const KEPT_TEXT: usize = 4_000;

/// Counts what is written to it, and fails once it is more than `left`.
struct Counter {
    left: usize,
}

impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.left = self.left.checked_sub(bytes.len()).ok_or_else(|| std::io::Error::other("longer than a line"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Whether `message` and its newline are one line a link carries; measured without building it.
pub(crate) fn fits(message: &impl Serialize) -> bool {
    serde_json::to_writer(Counter { left: MAX_LINE - 1 }, message).is_ok()
}

/// `message` as it is when a link carries it, else what stands for it.
pub(crate) fn fitted(message: FromNode) -> FromNode {
    if fits(&message) { message } else { shortened(message) }
}

/// The line `message` is sent as, its newline included. None for one that cannot be said at all.
pub(crate) fn line(message: FromNode) -> Option<Vec<u8>> {
    let mut line = serde_json::to_vec(&message).ok()?;
    if line.len() >= MAX_LINE {
        line = serde_json::to_vec(&shortened(message)).ok().filter(|line| line.len() < MAX_LINE)?;
    }
    line.push(b'\n');
    Some(line)
}

/// What stands for a message too long for a link, saying so.
fn shortened(message: FromNode) -> FromNode {
    let limit = MAX_LINE >> 20;
    let cut = |text: String| match text.char_indices().nth(KEPT_TEXT) {
        Some((end, _)) => format!("{}... [cut: longer than the {limit} MB a link carries]", &text[..end]),
        None => text,
    };
    match message {
        FromNode::Finished { id, result } => {
            let reason = format!(
                "the call was carried out, but its result is larger than the {limit} MB a link to a device carries, so \
                 it was left out. Ask for less at a time (part of the file, a smaller image, a narrower command)."
            );
            let terminate = result.terminate;
            FromNode::Finished { id, result: CallResult { terminate, ..CallResult::error(reason) } }
        }
        FromNode::Output { id, .. } => FromNode::Output {
            id,
            partial: CallResult::text(format!("(output so far is larger than the {limit} MB a link carries)")),
        },
        FromNode::Refused { id, reason } => FromNode::Refused { id, reason: cut(reason) },
        FromNode::Updated { id, ok, message } => FromNode::Updated { id, ok, message: cut(message) },
        FromNode::PlaceContext { id, .. } => {
            let content =
                format!("This folder's instructions are larger than the {limit} MB a link carries: left out.");
            let note = ContextText { path: "(left out)".into(), content };
            FromNode::PlaceContext { id, context: PlaceContext { context_files: vec![note], ..Default::default() } }
        }
        FromNode::AcpOpenFailed { id, reason } => FromNode::AcpOpenFailed { id, reason: cut(reason) },
        FromNode::AcpClosed { id, reason, stderr_tail } => {
            FromNode::AcpClosed { id, reason: reason.map(cut), stderr_tail: stderr_tail.map(cut) }
        }
        // The rest are bounded where they are made: a harness's line by `carry_acp`, a Fabric
        // request by the endpoint's own limit on a body.
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_measured_as_the_line_it_is_sent_as() {
        let finished = |text: String| FromNode::Finished { id: "c-1".into(), result: CallResult::text(text) };
        let small = finished("built".into());
        assert_eq!(fitted(small.clone()), small);
        // Exactly the longest line a link takes, and one byte more.
        let frame = serde_json::to_vec(&finished(String::new())).unwrap().len();
        let longest = finished("x".repeat(MAX_LINE - 1 - frame));
        assert_eq!(line(longest.clone()).unwrap().len(), MAX_LINE);
        assert!(fits(&longest));
        assert!(!fits(&finished("x".repeat(MAX_LINE - frame))));
        // Under the limit as text, over it as JSON.
        let escaped = finished("\u{1}".repeat(MAX_LINE / 5));
        let FromNode::Finished { result, .. } = fitted(escaped.clone()) else { panic!("still the last word") };
        assert!(result.is_error);
        assert!(line(escaped).unwrap().len() < 1_000);
    }

    #[test]
    fn other_long_messages_are_cut_and_still_said() {
        let long = "y".repeat(MAX_LINE + 1);
        let said = [
            FromNode::Refused { id: "c-1".into(), reason: long.clone() },
            FromNode::Updated { id: "u-1".into(), ok: false, message: long.clone() },
            FromNode::AcpClosed { id: "a-1".into(), reason: None, stderr_tail: Some(long.clone()) },
            FromNode::Output { id: "c-1".into(), partial: CallResult::text(long.clone()) },
            FromNode::PlaceContext {
                id: "p-1".into(),
                context: PlaceContext {
                    context_files: vec![ContextText { path: "AGENTS.md".into(), content: long.clone() }],
                    ..Default::default()
                },
            },
        ];
        for message in said {
            let line = line(message).expect("said");
            assert!(line.len() < 10_000 && line.ends_with(b"\n"));
        }
        assert!(line(FromNode::AcpRecv { id: "a-1".into(), line: long }).is_none());
    }
}
