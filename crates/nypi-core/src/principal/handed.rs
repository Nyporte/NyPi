//! What reaches the Principal that is not the user's words (decision D85): a fired schedule's
//! prompt, material handed in through the inbound webhook, and a Global Duty Review asked for by
//! hand (`nypi review run`, `nypi goals review`). The hub's protocol shell only hands such a
//! prompt over, typed by what it is (`Kind`, read from the command's origin where it arrives,
//! decision D155); the trigger it wakes with is decided here: `P1` for a fired schedule (with the
//! goal it serves and where it was set) and for material, `P2` for a review. A review asked for by hand is the same activation the clocks
//! start (decision D145): it is kept in the same log, counts against the same day, and there is
//! one at a time, which the Principal's runner sees to.

use super::Trigger;
use crate::config::Paths;
use crate::place::Focus;
use crate::pulse::PulseSource;
use crate::review_log::Why;

/// What a prompt handed to the Principal is. Each is the Principal's to decide, never a task's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A schedule fired.
    Schedule { occurrence: Option<u64> },
    /// Material came in through the inbound webhook.
    Material,
    /// A Global Duty Review asked for by hand, by either command.
    Review,
}

/// A prompt that is not the user's words, as the shell hands it over.
#[derive(Clone, Debug)]
pub struct Handed {
    pub kind: Kind,
    pub text: String,
    pub source: PulseSource,
    pub focus: Option<Focus>,
    /// The vault note material was saved as.
    pub note: Option<String>,
}

/// The trigger `handed` wakes the Principal with. A review carries only the words handed in with
/// it (those of `nypi goals review`; none from `nypi review run`): what it opens with is put
/// together when it starts, by its briefing pack (decision D149), so asking for one that is then
/// let go reads and changes nothing.
pub fn trigger(paths: &Paths, handed: Handed) -> Trigger {
    let Handed { kind, text, source, focus, note } = handed;
    match kind {
        Kind::Schedule { occurrence } => {
            let schedule = match source {
                PulseSource::Timer { schedule } => schedule,
                PulseSource::Condition { condition } => condition,
                _ => String::new(),
            };
            let goal = crate::schedule::ScheduleStore::new(paths.schedules()).get(&schedule).and_then(|s| s.goal);
            Trigger::SchedulePrompt { schedule, occurrence, text, goal, focus }
        }
        Kind::Material => {
            let note = note.unwrap_or_default();
            Trigger::Inbound { source: "the inbound webhook".into(), note, text }
        }
        Kind::Review => Trigger::Idle { why: Why::Manual.word().into(), digest: text.trim().to_string() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handed(kind: Kind, text: &str) -> Handed {
        Handed { kind, text: text.into(), source: PulseSource::Dmn, focus: None, note: Some("00-inbox/note.md".into()) }
    }

    /// A review asked for by hand, from either command, is the one Global Duty Review (decision
    /// D145): `P2`, named `manual`, carrying the words handed in with it and nothing else
    /// (decision D149). Asking reads no state and makes no vault: a home that held nothing still
    /// holds nothing. There is no budget of its own to refuse it.
    #[test]
    fn a_review_asked_for_by_hand_is_the_one_review() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        for text in [" Review the goals.\n", ""] {
            let Trigger::Idle { why, digest } = trigger(&paths, handed(Kind::Review, text)) else {
                panic!("a review is asked for")
            };
            assert_eq!(Why::of_word(&why), Why::Manual);
            assert_eq!(digest, text.trim());
        }
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0, "asking for a review wrote nothing");
    }

    /// What a review's opening says of why it runs (decision D149): the clock or the hand, then
    /// the words handed in when there are some, and nothing of the state, which is its briefing
    /// pack's. A story kept before then holds the state under `digest` and still reads; one
    /// written now for a review the clocks started holds no `digest` at all.
    #[test]
    fn a_review_opens_with_why_it_runs_and_the_words_handed_in() {
        let home = tempfile::tempdir().unwrap();
        let prompts = crate::prompt_book::PromptBook::at(home.path());
        let opening = |trigger: &Trigger| trigger.message(&prompts, 3, &[]);
        let by_clock = Trigger::Idle { why: Why::Quiet.word().into(), digest: String::new() };
        let said = opening(&by_clock);
        assert!(
            said.starts_with(
                "[Global Duty Review (work has been quiet for ten minutes). There is no message to answer: this is \
                 your own executive reflection on your duties.]\n\nStep back as the General Manager"
            ),
            "{said}"
        );
        let goals_first = prompts.get("goal-review");
        let paths = Paths { home: home.path().to_path_buf() };
        let by_hand = trigger(&paths, handed(Kind::Review, &goals_first));
        let said = opening(&by_hand);
        let head = "[Global Duty Review (asked for by hand). There is no message to answer: this is your own executive \
                    reflection on your duties.]\nThe user asked for this review now and wants the goals taken first.";
        assert!(said.starts_with(head), "{said}");
        assert!(
            said.contains("Then go on with the rest of your duties.\n\nStep back as the General Manager"),
            "{said}"
        );

        assert_eq!(serde_json::to_value(&by_clock).unwrap(), serde_json::json!({ "kind": "idle", "why": "quiet" }));
        let read = |story: serde_json::Value| serde_json::from_value::<Trigger>(story).unwrap();
        assert_eq!(read(serde_json::json!({ "kind": "idle", "why": "quiet" })), by_clock);
        let older = read(serde_json::json!({ "kind": "idle", "why": "goal review", "digest": "Open goals:\n(none)" }));
        assert_eq!(older, Trigger::Idle { why: "goal review".into(), digest: "Open goals:\n(none)".into() });
        assert_eq!(older.topic(), "Global Duty Review (asked for)");
    }

    /// An answer to a decision with nothing of the conversation above it opens the conversation
    /// block with the answer itself, not with blank lines.
    #[test]
    fn an_answer_with_no_conversation_above_opens_the_block() {
        let home = tempfile::tempdir().unwrap();
        let prompts = crate::prompt_book::PromptBook::at(home.path());
        let answer = |conversation: &str| {
            let mut trigger = Trigger::user_signal("Yes, go.", "normal", conversation.into(), String::new(), None);
            if let Trigger::UserSignal { reply_to, .. } = &mut trigger {
                *reply_to = Some("c-1".into());
            }
            trigger.message(&prompts, 3, &[])
        };
        let said = answer("  ");
        assert!(
            said.contains(
                "<conversation>\nThe user's answer to decision c-1, in their own words:\nYes, go.\n</conversation>"
            ),
            "{said}"
        );
        let said = answer("Chat: Shall I go?");
        assert!(said.contains("<conversation>\nChat: Shall I go?\n\nThe user's answer to decision c-1"), "{said}");
    }

    #[test]
    fn a_schedule_and_material_are_events() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let fired = Handed {
            source: PulseSource::Timer { schedule: "s-1".into() },
            ..handed(Kind::Schedule { occurrence: None }, "Check the build")
        };
        assert!(matches!(
            trigger(&paths, fired),
            Trigger::SchedulePrompt { schedule, text, .. } if schedule == "s-1" && text == "Check the build"
        ));
        assert!(matches!(
            trigger(&paths, handed(Kind::Material, "An article")),
            Trigger::Inbound { note, .. } if note == "00-inbox/note.md"
        ));
    }
}
