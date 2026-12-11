//! What reaches the Principal that is not the user's words (decision D85): a fired schedule's
//! prompt, material handed in through the inbound webhook, and a Global Duty Review asked for by
//! hand (`nypi review run`, `nypi goals review`). The hub's protocol shell only hands such a
//! prompt over; which of them is the Principal's to decide, and the trigger it wakes with, are
//! decided here: `P1` for a fired schedule (with the goal it serves and where it was set) and for
//! material, `P2` for a review. A review asked for by hand is the same activation the clocks
//! start (decision D145): it is kept in the same log, counts against the same day, and there is
//! one at a time, which the Principal's runner sees to.

use super::Trigger;
use crate::config::Paths;
use crate::place::Focus;
use crate::pulse::PulseSource;
use crate::review_log::Why;

/// A prompt that is not the user's words, as the shell hands it over.
#[derive(Clone, Debug)]
pub struct Handed {
    /// Where it came from: `timer`, `inbox`, `goals`, `dmn` (the word `nypi review run` is
    /// handed in under, as every ledger and trace since D37 holds it).
    pub origin: Option<String>,
    pub text: String,
    pub source: PulseSource,
    pub focus: Option<Focus>,
    /// The vault note material was saved as.
    pub note: Option<String>,
}

/// Whether a prompt from `origin` is the Principal's to decide rather than a task's.
pub fn decides(origin: Option<&str>) -> bool {
    matches!(origin, Some("timer" | "inbox" | "goals" | "dmn"))
}

/// Whether a prompt from `origin` asks for a Global Duty Review.
pub fn asks_review(origin: Option<&str>) -> bool {
    matches!(origin, Some("goals" | "dmn"))
}

/// The trigger `handed` wakes the Principal with. A review carries only the words handed in with
/// it (those of `nypi goals review`; none from `nypi review run`): what it opens with is put
/// together when it starts, by its briefing pack (decision D149), so asking for one that is then
/// let go reads and changes nothing.
pub fn trigger(paths: &Paths, handed: Handed) -> Trigger {
    let Handed { origin, text, source, focus, note } = handed;
    match origin.as_deref() {
        Some("timer") => {
            let schedule = match source {
                PulseSource::Timer { schedule } => schedule,
                PulseSource::Condition { condition } => condition,
                _ => String::new(),
            };
            let goal = crate::schedule::ScheduleStore::new(paths.schedules()).get(&schedule).and_then(|s| s.goal);
            Trigger::SchedulePrompt { schedule, text, goal, focus }
        }
        Some("inbox") => {
            let note = note.unwrap_or_default();
            Trigger::Inbound { source: "the inbound webhook".into(), note, text }
        }
        _ => Trigger::Idle { why: Why::Manual.word().into(), digest: text.trim().to_string() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handed(origin: &str, text: &str) -> Handed {
        Handed {
            origin: Some(origin.into()),
            text: text.into(),
            source: PulseSource::Dmn,
            focus: None,
            note: Some("00-inbox/note.md".into()),
        }
    }

    /// A review asked for by hand, from either command, is the one Global Duty Review (decision
    /// D145): `P2`, named `manual`, carrying the words handed in with it and nothing else
    /// (decision D149). Asking reads no state and makes no vault: a home that held nothing still
    /// holds nothing. There is no budget of its own to refuse it.
    #[test]
    fn a_review_asked_for_by_hand_is_the_one_review() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        for (origin, text) in [("goals", " Review the goals.\n"), ("dmn", "")] {
            assert!(decides(Some(origin)) && asks_review(Some(origin)));
            let Trigger::Idle { why, digest } = trigger(&paths, handed(origin, text)) else {
                panic!("{origin} asks for a review")
            };
            assert_eq!(Why::of_word(&why), Why::Manual);
            assert_eq!(digest, text.trim());
        }
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0, "asking for a review wrote nothing");
        assert!(!asks_review(Some("timer")) && !asks_review(None));
        assert!(decides(Some("timer")) && decides(Some("inbox")) && !decides(Some("watchdog")) && !decides(None));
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
                 your own look at your duties.]\n\nLook over your duties"
            ),
            "{said}"
        );
        let goals_first = prompts.get("goal-review");
        let paths = Paths { home: home.path().to_path_buf() };
        let by_hand = trigger(&paths, handed("goals", &goals_first));
        let said = opening(&by_hand);
        let head = "[Global Duty Review (asked for by hand). There is no message to answer: this is your own look at \
                    your duties.]\nThe user asked for this review now and wants the goals taken first.";
        assert!(said.starts_with(head), "{said}");
        assert!(said.contains("Then go on with the rest of your duties.\n\nLook over your duties"), "{said}");

        assert_eq!(serde_json::to_value(&by_clock).unwrap(), serde_json::json!({ "kind": "idle", "why": "quiet" }));
        let read = |story: serde_json::Value| serde_json::from_value::<Trigger>(story).unwrap();
        assert_eq!(read(serde_json::json!({ "kind": "idle", "why": "quiet" })), by_clock);
        let older = read(serde_json::json!({ "kind": "idle", "why": "goal review", "digest": "Open goals:\n(none)" }));
        assert_eq!(older, Trigger::Idle { why: "goal review".into(), digest: "Open goals:\n(none)".into() });
        assert_eq!(older.topic(), "Global Duty Review (asked for)");
    }

    #[test]
    fn a_schedule_and_material_are_events() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let fired =
            Handed { source: PulseSource::Timer { schedule: "s-1".into() }, ..handed("timer", "Check the build") };
        assert!(matches!(
            trigger(&paths, fired),
            Trigger::SchedulePrompt { schedule, text, .. } if schedule == "s-1" && text == "Check the build"
        ));
        assert!(matches!(
            trigger(&paths, handed("inbox", "An article")),
            Trigger::Inbound { note, .. } if note == "00-inbox/note.md"
        ));
    }
}
