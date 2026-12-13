//! The never-silent rule (principle B6) in code: read the status line every run must end with,
//! and derive one from the stop reason when the model's reply cannot supply it.

use nypi_ai::{AssistantMessage, StopReason};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusKind {
    Done,
    Blocked,
    Failed,
    Continuing,
}

impl StatusKind {
    const ALL: [StatusKind; 4] = [StatusKind::Done, StatusKind::Blocked, StatusKind::Failed, StatusKind::Continuing];

    /// The kind whose word `text` begins with, as `RunStatus` writes a status (`Done: built`).
    /// Only for what is kept as a status's words alone: an activation story from before the
    /// kind was written beside them (decision D150), and a task's note in the ledger, which is
    /// a status as it is displayed (`note_text` reads the rest of it). None for a text that
    /// begins with no status word.
    pub fn leading(text: &str) -> Option<StatusKind> {
        StatusKind::ALL.into_iter().find(|kind| text.starts_with(kind.label()))
    }

    /// The kind as records name it.
    pub fn as_str(self) -> &'static str {
        match self {
            StatusKind::Done => "done",
            StatusKind::Blocked => "blocked",
            StatusKind::Failed => "failed",
            StatusKind::Continuing => "continuing",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StatusKind::Done => "Done",
            StatusKind::Blocked => "Blocked",
            StatusKind::Failed => "Failed",
            StatusKind::Continuing => "Continuing",
        }
    }
}

/// How a run ended, as reported by the agent or derived by the harness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunStatus {
    pub kind: StatusKind,
    pub text: String,
    /// True when the harness derived the status because the reply had none.
    pub synthesized: bool,
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.text.is_empty() {
            f.write_str(self.kind.label())
        } else {
            write!(f, "{}: {}", self.kind.label(), self.text)
        }
    }
}

/// What a task's note says past the status word it begins with: `Blocked: which branch?` is
/// `which branch?`. A note is a run's status as `RunStatus` writes it, or words of the harness's
/// that begin the same way; whoever shows how the task stands beside the note shows this, so the
/// state is said once (decision D148). A note that begins with no status word is all of it.
pub fn note_text(note: &str) -> &str {
    let note = note.trim();
    for kind in StatusKind::ALL {
        match note.strip_prefix(kind.label()) {
            Some("") => return "",
            Some(rest) if rest.starts_with(':') => return rest[1..].trim_start(),
            _ => {}
        }
    }
    note
}

/// Sent when a run ends `Continuing` with no schedule set to bring the agent back (decision
/// D59): the turn is over, so "continuing" is a promise nothing will keep. The agent either does
/// the work now, sets its own way back, or says how things really stand. `continue-nudge` and
/// `continue-nudge-schedule` are read through `prompts`, so the user's versions apply from the
/// next run.
pub fn continue_nudge(prompts: &crate::prompt_book::PromptBook, can_schedule: bool) -> String {
    let schedule_hint = prompts.get("continue-nudge-schedule");
    let way_back = if can_schedule && !schedule_hint.trim().is_empty() {
        format!("{} ", schedule_hint.trim())
    } else {
        String::new()
    };
    prompts.render("continue-nudge", &[("way_back", &way_back)])
}

/// The status of a run that kept saying `Continuing` without continuing or setting a way back.
pub fn unkept_promise(last: &RunStatus, nudges: u32) -> RunStatus {
    RunStatus {
        kind: StatusKind::Blocked,
        text: format!(
            "said it would continue ({}) but, asked {nudges} time(s), neither went on nor scheduled a way back; \
             tell it how to proceed",
            last.text
        ),
        synthesized: true,
    }
}

/// Only the tail is searched: the rule puts the status line last, followed at most by the next step.
const TAIL_LINES: usize = 12;

/// Find the status line near the end of a reply.
pub fn parse(text: &str) -> Option<RunStatus> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    for (index, line) in lines.iter().enumerate().skip(start).rev() {
        if let Some((kind, rest)) = classify(line) {
            let text = if rest.is_empty() { lines.get(index + 1).map(|l| clean(l)).unwrap_or_default() } else { rest };
            return Some(RunStatus { kind, text, synthesized: false });
        }
    }
    None
}

/// The status of a run stopped before it finished: aborted, or its task cancelled while it ran
/// (decision D221).
pub fn stopped() -> RunStatus {
    RunStatus { kind: StatusKind::Blocked, text: "stopped by the user before it finished".into(), synthesized: true }
}

/// The status of a finished run when the reply did not state one.
pub fn synthesize(last: Option<&AssistantMessage>) -> RunStatus {
    let (kind, text) = match last {
        None => (StatusKind::Failed, "the run produced no reply".to_string()),
        Some(message) => match message.stop_reason {
            StopReason::Error => {
                (StatusKind::Failed, message.error_message.clone().unwrap_or_else(|| "the model request failed".into()))
            }
            StopReason::Aborted => return stopped(),
            StopReason::Length => (StatusKind::Failed, "the reply was cut off at the output token limit".into()),
            // A turn that ended saying nothing and calling nothing did not finish anything: it
            // is never taken for a plain reply that is done (`RunOutcome::clean_done`).
            StopReason::Stop if message.text().trim().is_empty() && message.tool_calls().is_empty() => {
                (StatusKind::Failed, "the run ended without a reply".into())
            }
            StopReason::Stop | StopReason::ToolUse => {
                let first = message.text().lines().find(|l| !l.trim().is_empty()).map(clean).unwrap_or_default();
                let first: String = first.chars().take(200).collect();
                (StatusKind::Done, format!("no status line given; reply began: {first}"))
            }
        },
    };
    RunStatus { kind, text, synthesized: true }
}

fn classify(line: &str) -> Option<(StatusKind, String)> {
    let mut rest = strip_decoration(line);
    if let Some(after) = strip_word(rest, "status") {
        rest = strip_decoration(after);
    }
    for (word, kind) in [
        ("done", StatusKind::Done),
        ("blocked", StatusKind::Blocked),
        ("failed", StatusKind::Failed),
        ("continuing", StatusKind::Continuing),
    ] {
        if let Some(after) = strip_word(rest, word) {
            return Some((kind, clean(after)));
        }
    }
    None
}

/// Markdown bullets, emphasis, headings, and emoji before the keyword.
fn strip_decoration(text: &str) -> &str {
    text.trim_start_matches(|c: char| !c.is_alphanumeric())
}

/// `word` at the start, followed by a separator or the end of the line. "Failed tests: 3" is
/// not a status line, "**Failed:** tests" is.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let after = &text[word.len()..];
    let tail = after.trim_start_matches(['*', '_', ' ']);
    match tail.chars().next() {
        None => Some(""),
        // Not `|`: a table row such as `| Done | 3 |` is data, not the status line.
        Some(':' | '：' | '-' | '—' | '–' | '.') => Some(tail),
        _ => None,
    }
}

fn clean(text: &str) -> String {
    text.trim_start_matches([':', '：', '-', '—', '–', '.', '|', '*', '_', ' ']).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A note is shown without the status word a run's status begins with; other words stay whole.
    #[test]
    fn a_notes_text_is_what_follows_its_status_word() {
        let status = |kind, text: &str| RunStatus { kind, text: text.into(), synthesized: false }.to_string();
        for kind in [StatusKind::Done, StatusKind::Blocked, StatusKind::Failed, StatusKind::Continuing] {
            assert_eq!(note_text(&status(kind, "which branch?")), "which branch?");
            assert_eq!(note_text(&status(kind, "")), "", "a status with nothing after it says nothing more");
        }
        assert_eq!(note_text("Blocked:   two  spaces"), "two  spaces");
        assert_eq!(note_text("Doneness: high"), "Doneness: high", "a word that only begins like one");
        assert_eq!(note_text("Failed tests: 3"), "Failed tests: 3");
        assert_eq!(note_text("the hub restarted"), "the hub restarted");
        assert_eq!(note_text(""), "");
    }

    #[test]
    fn finds_status_lines_in_common_shapes() {
        let cases = [
            ("All good.\n\nDone: tests pass. Next: ship it.", StatusKind::Done, "tests pass. Next: ship it."),
            ("x\n**Blocked:** I need the API token.", StatusKind::Blocked, "I need the API token."),
            (
                "x\n- Failed — the build broke; retrying with a clean target",
                StatusKind::Failed,
                "the build broke; retrying with a clean target",
            ),
            ("x\n✅ Done: shipped", StatusKind::Done, "shipped"),
            ("x\nStatus: Continuing - the job is still running", StatusKind::Continuing, "the job is still running"),
            ("x\n## Done\nNext step: review the diff", StatusKind::Done, "Next step: review the diff"),
            ("Done: first\nmore\nBlocked: last wins", StatusKind::Blocked, "last wins"),
        ];
        for (text, kind, expected) in cases {
            let status = parse(text).unwrap_or_else(|| panic!("no status in {text:?}"));
            assert_eq!((status.kind, status.text.as_str()), (kind, expected), "{text:?}");
        }
    }

    #[test]
    fn ignores_prose_that_merely_starts_with_a_keyword() {
        let table = "Results:\n| Step | Tests |\n| Done | 3 |\n| Failed | 1 |";
        for text in ["Failed tests: 3 of 10", "Done with the refactor, see above", "Blockedness is rare", "", table] {
            assert!(parse(text).is_none(), "{text:?}");
        }
    }

    /// A turn that ended with nothing said and nothing called failed; any words, or a call, are
    /// a reply as before.
    #[test]
    fn a_silent_stop_is_a_failure_and_a_reply_is_done() {
        use nypi_ai::{AssistantMessage, ContentBlock};
        let reply = |stop: StopReason, content: Vec<ContentBlock>| {
            let mut message = AssistantMessage::empty("acp", "codex", "m");
            message.stop_reason = stop;
            message.content = content;
            synthesize(Some(&message))
        };
        let text = |text: &str| ContentBlock::Text { text: text.into(), text_signature: None };
        let thought = ContentBlock::Thinking { thinking: "hmm".into(), signature: None, redacted: false };
        let call = ContentBlock::ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: serde_json::json!({}),
            arguments_error: None,
            thought_signature: None,
        };
        for silent in [vec![], vec![text("")], vec![text(" \n\t ")], vec![thought.clone()]] {
            let status = reply(StopReason::Stop, silent);
            assert_eq!((status.kind, status.text.as_str()), (StatusKind::Failed, "the run ended without a reply"));
            assert!(status.synthesized);
        }
        let said = reply(StopReason::Stop, vec![thought, text("\nShipped it.")]);
        assert_eq!(
            (said.kind, said.text.as_str()),
            (StatusKind::Done, "no status line given; reply began: Shipped it.")
        );
        assert_eq!(reply(StopReason::Stop, vec![call.clone()]).kind, StatusKind::Done, "a call is not silence");
        assert_eq!(reply(StopReason::ToolUse, vec![call]).kind, StatusKind::Done);
        assert_eq!(reply(StopReason::ToolUse, vec![]).kind, StatusKind::Done);
    }

    #[test]
    fn only_the_tail_counts() {
        let mut text = "Done: early\n".to_string();
        text.push_str(&"line\n".repeat(TAIL_LINES + 1));
        assert!(parse(&text).is_none());
    }
}
