//! Chat's own history (decisions D82, D113, D114): kept beside the worker's session so a
//! restart costs the user nothing, read back with tool turns taken out (Stage 1 has no tools),
//! trimmed in cuts so the provider's cache of its head holds, and handed to the Principal or a
//! lookup as the plain exchange of messages it is, markers, notes, and status left out. A note
//! of the harness's is told from the user's words by the line this file writes at its head
//! (decision D150), never by what a prompt says.

use nypi_ai::{ContentBlock, Message, StopReason};
use nypi_vault::secrets::LiveScrubber;

use super::marker::strip_trailing_marker;
use super::render::clip;

/// The recent conversation a signal is handed with: this many messages, the newest last.
const CONVERSATION_MESSAGES: usize = 12;
/// One message of it is cut past this many characters (a long stack trace fits), and all of
/// it past `CONVERSATION_CHARS`, the oldest first.
const CONVERSATION_MESSAGE_CHARS: usize = 4000;
const CONVERSATION_CHARS: usize = 12_000;

/// The line a note of the harness's begins with in chat's history (decision D150): a task's
/// result, something the Principal asks chat to tell. `harness_note` writes it and
/// `conversation_slice` matches it, so the words after it (the `chat-stimulus` prompt, which the
/// user may edit) never decide whose words a message is.
const NOTE_LINE: &str = "[internal note: not the user speaking]\n";

/// What a note began with before it had a line of its own. Read only as a kept history is read
/// back (`load_history`), where a note with no line can only be one an older version wrote. The
/// file does not say which version kept it, so words of the user's own that begin this way are
/// taken for a note from the next start on, as they always were before.
const OLDER_NOTE_OPENINGS: [&str; 3] = ["[task result", "[A task settled", "[The Principal asks you"];

/// How much of the question a reply to a decision quotes: enough to say which question it
/// answers, never so much that the quote pushes the answer out of what is handed on.
const DECISION_EXCERPT_CHARS: usize = 600;

/// What opens a user's message that answers a decision (decision D162), followed by the
/// decision's id, `: `, the quoted question, and `]` with a line break before their own words.
const DECISION_REPLY: &str = "[Reply to decision ";

/// The user's `answer` to decision `id`, as chat's model reads it: the question `asked`, quoted
/// in one line of at most `DECISION_EXCERPT_CHARS`, then the answer whole. Written here and read
/// back (`decision_reply_parts`) here alone.
pub(super) fn decision_reply(id: &str, asked: &str, answer: &str) -> String {
    let asked = crate::principal::one_line(asked, DECISION_EXCERPT_CHARS);
    format!("{DECISION_REPLY}{id}: {asked}]\n{answer}")
}

/// A reply to a decision, as (its quoted header, the user's own words), when `text` is one.
/// The header is the first line: one of an older version may have quoted the whole question
/// over many lines, so the words after the header are the user's, possibly behind the rest of
/// that question, and are cut keeping their end (`conversation_slice`).
fn decision_reply_parts(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with(DECISION_REPLY) {
        return None;
    }
    text.split_once("]\n")
}

/// `text` cut to its last `chars` characters, when longer: what a message ends with is kept.
fn clip_keeping_end(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    if count <= chars {
        return text.to_string();
    }
    format!("[cut] …{}", text.chars().skip(count - chars).collect::<String>())
}

/// A note of the harness's for chat's history, saying `text`.
pub(super) fn harness_note(text: &str) -> Message {
    Message::user_text(format!("{NOTE_LINE}{text}"))
}

/// The conversation as the Principal is handed it (decisions D82 and D84): the last messages
/// the user and chat exchanged, verbatim, newest last. Notes of the harness's (a task result,
/// a stimulus) and chat's `SKIP` are left out; so are memories recalled for a message.
pub(super) fn conversation_slice(messages: &[Message]) -> Option<String> {
    let said: Vec<String> = messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => {
                // The first block is what was said; the valve adds recalled memories after it.
                let said = user.content.iter().find_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })?;
                let text = said.trim();
                if said.starts_with(NOTE_LINE) || text.is_empty() {
                    return None;
                }
                // A reply to a decision keeps the user's words, however long the question it
                // quotes: the quote is cut to an excerpt, their words only past the usual length.
                Some(match decision_reply_parts(text) {
                    Some((header, answer)) => format!(
                        "User: {}]\n{}",
                        clip(header, DECISION_EXCERPT_CHARS + DECISION_REPLY.len() + 64),
                        clip_keeping_end(answer.trim(), CONVERSATION_MESSAGE_CHARS)
                    ),
                    None => format!("User: {}", clip(text, CONVERSATION_MESSAGE_CHARS)),
                })
            }
            Message::Assistant(reply) => {
                let raw = reply.text();
                let (text, _) = strip_trailing_marker(&raw);
                let text = text.trim();
                let skip = text.trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("SKIP");
                (!text.is_empty() && !skip).then(|| format!("You: {}", clip(text, CONVERSATION_MESSAGE_CHARS)))
            }
            _ => None,
        })
        .collect();
    let mut kept: Vec<String> = Vec::new();
    let mut size = 0;
    for line in said.iter().rev().take(CONVERSATION_MESSAGES) {
        if size + line.len() > CONVERSATION_CHARS && !kept.is_empty() {
            break;
        }
        size += line.len();
        kept.push(line.clone());
    }
    kept.reverse();
    (!kept.is_empty()).then(|| kept.join("\n\n"))
}

/// The file chat's history for `session` is kept in. A session id is NyPi's own, but only
/// letters, digits, and `-` are let through to a file name all the same.
pub(super) fn history_file(dir: &std::path::Path, session: &str) -> std::path::PathBuf {
    let name: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    dir.join(format!("{name}.json"))
}

/// What chat said in `session` before, when it was kept; nothing when there is none or it does
/// not read. Tool calls and results from older versions (or a hallucinated call) are taken out
/// so Stage 1 sees only plain conversation turns (decision D114), and an older version's notes
/// are given the line they are told by now (decision D150).
pub(super) fn load_history(dir: &std::path::Path, session: &str) -> Vec<Message> {
    let mut messages: Vec<Message> = std::fs::read(history_file(dir, session))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    strip_tool_turns(&mut messages);
    mark_older_notes(&mut messages);
    messages
}

/// Put the harness's line on the notes of a history kept before decision D150, which began
/// with words alone. This is the one place those words are still read; a note that has the line
/// is left as it is, so a history is marked once.
fn mark_older_notes(messages: &mut [Message]) {
    for message in messages {
        let Message::User(user) = message else { continue };
        let first = user.content.iter_mut().find_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text),
            _ => None,
        });
        if let Some(text) = first
            && OLDER_NOTE_OPENINGS.iter().any(|opening| text.trim_start().starts_with(opening))
        {
            text.insert_str(0, NOTE_LINE);
        }
    }
}

/// Take tool calls and tool results out of chat's Stage 1 history (decision D114). Stage 1
/// has no tools; keeping legacy pre-D114 `signal_principal` calls or a hallucinated call in
/// the transcript teaches models to keep calling removed tools. A legacy `signal_principal`
/// call becomes the canonical trailing marker on that turn's reply so old sessions keep
/// positive examples of the marker format.
pub(super) fn strip_tool_turns(messages: &mut Vec<Message>) {
    let mut clean: Vec<Message> = Vec::with_capacity(messages.len());
    let mut legacy_marker: Option<&'static str> = None;
    for message in messages.drain(..) {
        match message {
            Message::ToolResult(result) => {
                if result.is_error && result.tool_name == "signal_principal" {
                    legacy_marker = None;
                }
            }
            Message::Assistant(mut reply) => {
                let mut had_tool_call = false;
                for block in &reply.content {
                    if let ContentBlock::ToolCall { name, arguments, .. } = block {
                        had_tool_call = true;
                        if name == "signal_principal" {
                            legacy_marker = Some(if arguments["urgency"].as_str() == Some("interrupt") {
                                "[[INTERRUPT]]"
                            } else {
                                "[[PRINCIPAL]]"
                            });
                        }
                    }
                }
                if had_tool_call {
                    reply.content.retain(|b| matches!(b, ContentBlock::Text { text, .. } if !text.trim().is_empty()));
                    if reply.content.is_empty() {
                        continue;
                    }
                    reply.stop_reason = StopReason::Stop;
                }
                if let Some(Message::Assistant(prev)) = clean.last_mut() {
                    let extra = reply.text();
                    if !extra.trim().is_empty() {
                        match prev.content.iter_mut().rev().find(|b| matches!(b, ContentBlock::Text { .. })) {
                            Some(ContentBlock::Text { text, .. }) => {
                                text.push_str("\n\n");
                                text.push_str(extra.trim());
                            }
                            _ => prev.content.push(ContentBlock::text(extra.trim())),
                        }
                    }
                } else {
                    clean.push(Message::Assistant(reply));
                }
                if !had_tool_call && let Some(marker) = legacy_marker.take() {
                    append_marker(&mut clean, marker);
                }
            }
            other => {
                if let Some(marker) = legacy_marker.take() {
                    append_marker(&mut clean, marker);
                }
                clean.push(other);
            }
        }
    }
    if let Some(marker) = legacy_marker.take() {
        append_marker(&mut clean, marker);
    }
    *messages = clean;
}

/// Put `text` as the last reply's text, when it has none.
pub(super) fn set_last_reply(messages: &mut [Message], text: &str) {
    if let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) {
        reply.content.retain(|block| !matches!(block, ContentBlock::Text { text, .. } if text.trim().is_empty()));
        reply.content.push(ContentBlock::text(text));
    }
}

/// Add a lookup's answer to the reply it follows (decision D114), so chat's history keeps one
/// reply for each message and none of the lookup's own steps.
pub(super) fn append_to_last_reply(messages: &mut [Message], text: &str) {
    let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) else {
        return;
    };
    match reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. })) {
        Some(ContentBlock::Text { text: before, .. }) => {
            before.push_str("\n\n");
            before.push_str(text);
        }
        _ => reply.content.push(ContentBlock::text(text)),
    }
}

/// Put a Principal handoff marker back on the last reply in Stage 1's own transcript.
pub(super) fn append_marker(messages: &mut [Message], marker: &str) {
    let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) else {
        return;
    };
    match reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. })) {
        Some(ContentBlock::Text { text, .. }) => {
            let trimmed = text.trim_end();
            if !trimmed.to_ascii_uppercase().ends_with(marker) {
                *text = if trimmed.is_empty() { marker.to_string() } else { format!("{trimmed}\n{marker}") };
            }
        }
        _ => reply.content.push(ContentBlock::text(marker)),
    }
}

/// Take off the last reply when it was stopped or failed: what the user aborted is not kept
/// (decision D131). Says whether there was one.
pub(super) fn drop_unfinished_turn(messages: &mut Vec<Message>) -> bool {
    let unfinished = matches!(
        messages.last(),
        Some(Message::Assistant(reply)) if matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error)
    );
    if unfinished {
        messages.pop();
    }
    unfinished
}

/// Take a reply that failed (`StopReason::Error`) off the end of the transcript. True when
/// there was one.
pub(super) fn drop_failed_turn(messages: &mut Vec<Message>) -> bool {
    let failed = matches!(messages.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Error);
    if failed {
        messages.pop();
    }
    failed
}

/// Keep the history within `limit` messages, starting at a user message so tool calls keep their
/// results. Past `limit`, it is cut down to two thirds of it at once (decision D113): what is
/// left stays the same from its first message for the next `limit / 3` messages, so the
/// provider's cache of it holds, instead of the start moving on every turn.
pub(super) fn trim_history(messages: &mut Vec<Message>, limit: usize) {
    if messages.len() <= limit {
        return;
    }
    let target = (limit * 2 / 3).max(1);
    let mut start = messages.len() - target;
    while start < messages.len() && !matches!(messages[start], Message::User(_)) {
        start += 1;
    }
    messages.drain(..start);
}

/// Write chat's history for `session` into `dir`. It is bounded by `historyMessages`, so the
/// whole file is written each time, through a draft, never half; scrubbed as a value, and
/// readable by the user alone (decision D133). An image the user attached is kept as the line
/// that names it, never as its bytes (decision D141).
pub(super) fn write_history(
    dir: &std::path::Path,
    session: &str,
    messages: &[Message],
    scrubber: &LiveScrubber,
) -> std::io::Result<()> {
    let has_image = |message: &Message| matches!(message, Message::User(user) if user.content.iter().any(|block| matches!(block, ContentBlock::Image { .. })));
    let stripped;
    let messages = match messages.iter().any(has_image) {
        true => {
            let mut copy = messages.to_vec();
            crate::attachments::strip_images(&mut copy);
            stripped = copy;
            &stripped[..]
        }
        false => messages,
    };
    let mut clean = serde_json::to_value(messages).map_err(std::io::Error::other)?;
    scrubber.scrub_value(&mut clean);
    nypi_vault::atomic::write_private(&history_file(dir, session), &serde_json::to_vec(&clean)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The Principal is handed what was said: neither the memories recalled for a message nor
    /// the status it carried (decision D113).
    #[test]
    fn the_conversation_handed_up_leaves_out_the_status() {
        let mut message = Message::user_text("Is the backup done?");
        if let Message::User(user) = &mut message {
            user.content
                .push(ContentBlock::text("<recalled-memories>\n- m-1: backups run at 03:00\n</recalled-memories>"));
        }
        super::super::render::attach_status(
            &mut message,
            "<runtime_status>\nToday is 2026-11-23 Monday.\n</runtime_status>".into(),
        );
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Yes, at 03:00.")];
        let slice = conversation_slice(&[message, Message::Assistant(reply)]).unwrap();
        assert_eq!(slice, "User: Is the backup done?\n\nYou: Yes, at 03:00.");
    }

    fn reply(text: &str) -> Message {
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text(text)];
        Message::Assistant(reply)
    }

    /// A note is told by the line the harness wrote, whatever its prompt says (decision D150):
    /// a `chat-stimulus` of the user's with another first line is still left out of what the
    /// Principal is handed, and words of the user's that begin as the built-in prompt does are
    /// still theirs.
    #[test]
    fn a_note_is_told_by_the_harnesss_line_not_by_its_prompts_first_line() {
        use crate::principal::Stimulus;
        let home = tempfile::tempdir().unwrap();
        let book = crate::prompt_book::PromptBook::new(&crate::config::Paths { home: home.path().to_path_buf() });
        let stimulus = Stimulus {
            kind: "result".into(),
            activation: "a-7".into(),
            headline: "The importer fix is ready".into(),
            must_convey: vec!["Tests pass on nypi/fix-importer.".into()],
            ..Default::default()
        };
        let told = |book: &crate::prompt_book::PromptBook| {
            let mut note = super::super::render::stimulus_message(book, "Lucia", &stimulus);
            super::super::render::attach_status(&mut note, "<runtime_status>\nToday.\n</runtime_status>".into());
            note
        };
        let exchange = |note: Message| {
            vec![
                Message::user_text("Fix the importer."),
                reply("On it."),
                note,
                reply("The importer fix is ready: the tests pass."),
                Message::user_text("[The Principal asks you to tell the user something, the log said. What is that?"),
                reply("An internal note."),
            ]
        };
        let expected = "User: Fix the importer.\n\nYou: On it.\n\nYou: The importer fix is ready: the tests pass.\n\n\
                        User: [The Principal asks you to tell the user something, the log said. What is that?\n\n\
                        You: An internal note.";
        assert_eq!(conversation_slice(&exchange(told(&book))).unwrap(), expected);

        // The same prompt as the user rewrote it: every placeholder kept, the first line their own.
        let builtin = book.get("chat-stimulus");
        let (first, rest) = builtin.split_once('\n').unwrap();
        assert!(first.starts_with("[The Principal asks you"), "{first}");
        let edited = format!("Please pass this on ({{{{kind}}}}, {{{{activation}}}}).\n{rest}");
        book.save("chat-stimulus", &edited).unwrap();
        let note = told(&book);
        let Message::User(user) = &note else { panic!("{note:?}") };
        let words = nypi_ai::text_of(&user.content);
        assert!(words.starts_with(&format!("{NOTE_LINE}Please pass this on (result, a-7).\n")), "{words}");
        assert!(!words.contains("The Principal asks you"), "{words}");
        assert_eq!(conversation_slice(&exchange(note)).unwrap(), expected);

        // A task's result is a note by the same line.
        let status = crate::status::RunStatus {
            kind: crate::status::StatusKind::Done,
            text: "built".into(),
            synthesized: false,
        };
        let result = super::super::render::settled_note(&status, "It is built.");
        assert_eq!(conversation_slice(&[Message::user_text("Build it."), result]).unwrap(), "User: Build it.");
    }

    /// A history an older version kept holds notes with no line of the harness's. They are given
    /// it as the file is read, so they are still left out; what is written from then on carries it.
    #[test]
    fn an_older_historys_notes_are_still_told_from_the_users_words() {
        let dir = tempfile::tempdir().unwrap();
        let scrubber = LiveScrubber::fixed(nypi_vault::secrets::SecretScrubber::new([]));
        let mut asked = Message::user_text(
            "[The Principal asks you to tell the user something (result, activation a-1). This is not the user \
             speaking.]\nThe build is green",
        );
        super::super::render::attach_status(&mut asked, "<runtime_status>\nToday.\n</runtime_status>".into());
        let older = [
            Message::user_text("Build it."),
            reply("Started."),
            Message::user_text("[task result, already shown to the user · Done: built]\nIt is built."),
            Message::user_text("[A task settled and is yours to review.]\nreport"),
            asked,
            reply("The build is green."),
        ];
        std::fs::write(history_file(dir.path(), "s-1"), serde_json::to_vec(&older).unwrap()).unwrap();
        // Read as an older version wrote it, the words alone say nothing.
        assert!(conversation_slice(&older).unwrap().contains("User: [task result"));
        let back = load_history(dir.path(), "s-1");
        assert_eq!(back.len(), older.len());
        assert_eq!(conversation_slice(&back).unwrap(), "User: Build it.\n\nYou: Started.\n\nYou: The build is green.");
        // Kept again and read again, each note has the line once.
        write_history(dir.path(), "s-1", &back, &scrubber).unwrap();
        let again = load_history(dir.path(), "s-1");
        assert_eq!(again, back);
        assert_eq!(format!("{again:?}").matches("[internal note: not the user speaking]").count(), 3);
    }

    /// Chat's history on disk holds no secret's value, even one JSON text escapes, still reads
    /// back, and is the user's alone to read (decision D133).
    #[test]
    fn history_is_kept_scrubbed_and_private() {
        use nypi_vault::secrets::{Handle, Secret, SecretScrubber};
        let dir = tempfile::tempdir().unwrap();
        let secret = "Qx7\"Zr8\\Wv5\nKp3";
        let scrubber =
            LiveScrubber::fixed(SecretScrubber::new([(Handle::parse("cred://x/y").unwrap(), Secret::new(secret))]));
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text(format!("noted {secret}"))];
        let messages = [Message::user_text(format!("it is {secret}")), Message::Assistant(reply)];
        write_history(dir.path(), "s-1", &messages, &scrubber).unwrap();
        let file = history_file(dir.path(), "s-1");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("Qx7") && !text.contains("Kp3"), "{text}");
        let back = load_history(dir.path(), "s-1");
        assert_eq!(
            conversation_slice(&back).unwrap(),
            "User: it is [REDACTED:cred://x/y]\n\nYou: noted [REDACTED:cred://x/y]"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// What chat keeps of a message with an image holds the line naming it, never its bytes
    /// (decision D141).
    #[test]
    fn an_image_is_kept_as_the_line_that_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let scrubber = LiveScrubber::fixed(nypi_vault::secrets::SecretScrubber::new([]));
        let mut message = Message::user_text("what is this?");
        if let Message::User(user) = &mut message {
            user.content.push(ContentBlock::text("\n\n[Attached image: shot.png (attachments/shot.png)]"));
            user.content.push(ContentBlock::Image { data: "iVBORw0KGgoAAAA".into(), mime_type: "image/png".into() });
        }
        write_history(dir.path(), "s-1", std::slice::from_ref(&message), &scrubber).unwrap();
        let text = std::fs::read_to_string(history_file(dir.path(), "s-1")).unwrap();
        assert!(!text.contains("iVBORw0KGgo") && !text.contains("\"image\""), "{text}");
        assert!(text.contains("[Attached image: shot.png (attachments/shot.png)]"), "{text}");
        let back = load_history(dir.path(), "s-1");
        assert_eq!(conversation_slice(&back).unwrap(), "User: what is this?");
    }

    /// Past the limit the history is cut to two thirds of it at once, so its first message stays
    /// the same for the turns that follow (decision D113).
    #[test]
    fn trimming_leaves_the_start_alone_between_cuts() {
        let reply = || {
            let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
            reply.content = vec![ContentBlock::text("ok")];
            Message::Assistant(reply)
        };
        let first = |messages: &[Message]| match &messages[0] {
            Message::User(user) => nypi_ai::text_of(&user.content),
            other => panic!("{other:?}"),
        };
        let mut messages = Vec::new();
        let mut starts = Vec::new();
        for turn in 0..30 {
            messages.push(Message::user_text(format!("u{turn}")));
            messages.push(reply());
            trim_history(&mut messages, 12);
            assert!(messages.len() <= 12, "{}", messages.len());
            starts.push(first(&messages));
        }
        // A cut brings it to 8; the start then holds for two turns (four messages) before the next.
        let cuts = starts.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert!(cuts <= 30 / 2 - 2, "the start moved {cuts} times: {starts:?}");
        let after_first_cut = starts.iter().position(|start| start != "u0").unwrap();
        assert_eq!(starts[after_first_cut], starts[after_first_cut + 1], "{starts:?}");
        assert_eq!(starts[after_first_cut + 1], starts[after_first_cut + 2], "{starts:?}");
    }

    /// A lookup's answer joins the reply it follows, so the history stays one reply per message.
    #[test]
    fn a_lookup_answer_joins_the_reply_it_follows() {
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Let me check.")];
        let mut messages = vec![Message::user_text("Is it done?"), Message::Assistant(reply)];
        append_to_last_reply(&mut messages, "Yes: it finished at 03:00.");
        assert_eq!(messages.len(), 2);
        let Message::Assistant(reply) = &messages[1] else { panic!() };
        assert_eq!(reply.text(), "Let me check.\n\nYes: it finished at 03:00.");
    }

    #[test]
    fn trimming_keeps_tool_calls_with_their_results() {
        let mut messages = vec![
            Message::user_text("a"),
            Message::user_text("b"),
            Message::Assistant(nypi_ai::AssistantMessage::empty("api", "p", "m")),
            Message::user_text("c"),
        ];
        trim_history(&mut messages, 2);
        assert_eq!(messages.len(), 1);
        assert!(matches!(&messages[0], Message::User(u) if nypi_ai::text_of(&u.content) == "c"));
    }

    /// Legacy pre-D114 `signal_principal` calls and hallucinated tool turns are stripped from
    /// chat's Stage 1 history without losing any user or assistant prose.
    #[test]
    fn strip_tool_turns_removes_legacy_calls_and_merges_replies() {
        let mut call_only = nypi_ai::AssistantMessage::empty("api", "p", "m");
        call_only.stop_reason = StopReason::ToolUse;
        call_only.content = vec![ContentBlock::ToolCall {
            id: "c1".into(),
            name: "signal_principal".into(),
            arguments: json!({ "topic": "old" }),
            thought_signature: None,
            arguments_error: None,
        }];
        let result = Message::ToolResult(nypi_ai::ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "signal_principal".into(),
            content: vec![ContentBlock::text("Handed to the Principal.")],
            details: None,
            is_error: false,
            duration_ms: None,
            timestamp: 2,
        });
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("On it.")];
        let mut mixed = nypi_ai::AssistantMessage::empty("api", "p", "m");
        mixed.stop_reason = StopReason::ToolUse;
        mixed.content = vec![
            ContentBlock::text("Checking."),
            ContentBlock::ToolCall {
                id: "c2".into(),
                name: "tasks_inspect".into(),
                arguments: json!({}),
                thought_signature: None,
                arguments_error: None,
            },
        ];
        let mut follow = nypi_ai::AssistantMessage::empty("api", "p", "m");
        follow.content = vec![ContentBlock::text("All clear.")];

        let mut messages = vec![
            Message::user_text("first"),
            Message::Assistant(call_only),
            result.clone(),
            Message::Assistant(reply),
            Message::user_text("second"),
            Message::Assistant(mixed),
            result,
            Message::Assistant(follow),
        ];
        strip_tool_turns(&mut messages);
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert!(matches!(&messages[0], Message::User(_)));
        let Message::Assistant(a1) = &messages[1] else { panic!("{messages:?}") };
        assert_eq!(a1.text(), "On it.\n[[PRINCIPAL]]");
        assert!(matches!(&messages[2], Message::User(_)));
        let Message::Assistant(a2) = &messages[3] else { panic!("{messages:?}") };
        assert_eq!(a2.text(), "Checking.\n\nAll clear.");
        assert!(!format!("{messages:?}").contains("signal_principal"));
        // The conversation handed to the Principal or a lookup strips the marker back off.
        let slice = conversation_slice(&messages).unwrap();
        assert!(slice.contains("You: On it.") && !slice.contains("[[PRINCIPAL]]"), "{slice}");
    }

    /// A reply to a decision keeps the user's words and the decision's id in what is handed on,
    /// whether its header is this version's one-line excerpt or an older one that quoted a long
    /// question over many lines.
    #[test]
    fn a_reply_to_a_long_decision_keeps_the_users_words() {
        let asked = format!("Which folder?\n{}", "- a folder detail ]\n".repeat(400));
        let answer = "The second one.";
        let ours = decision_reply("c-1", &asked, answer);
        assert!(ours.lines().next().unwrap().chars().count() < 700, "the quote is an excerpt");
        let older = format!("[Reply to decision c-1: {asked}]\n{answer}");
        for text in [ours, older] {
            let slice = conversation_slice(&[Message::user_text(text)]).unwrap();
            assert!(slice.starts_with("User: [Reply to decision c-1: Which folder?"), "{slice}");
            assert!(slice.ends_with(answer), "{slice}");
            assert!(slice.chars().count() < 4800, "{}", slice.chars().count());
        }
    }
}
