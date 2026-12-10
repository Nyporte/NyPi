//! What reaches the Principal that is not the user's words (decision D85): a fired schedule's
//! prompt, material handed in through the inbound webhook, and a Global Duty Review asked for by
//! hand (`nypi goals review`, `nypi dmn run`). The hub's protocol shell only hands such a prompt
//! over; which of them is the Principal's to decide, and the trigger it wakes with, are decided
//! here: `P1` for a fired schedule (with the goal it serves and where it was set) and for
//! material, `P2` for a review. A review asked for by hand is the same activation the clocks
//! start (decision D145): it is kept in the same log, counts against the same day, and there is
//! one at a time, which the Principal's runner sees to.

use chrono::{DateTime, Utc};

use super::Trigger;
use crate::config::Paths;
use crate::dmn::Why;
use crate::place::Focus;
use crate::pulse::PulseSource;

/// A prompt that is not the user's words, as the shell hands it over.
#[derive(Clone, Debug)]
pub struct Handed {
    /// Where it came from: `timer`, `inbox`, `goals`, `dmn`.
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

/// The trigger `handed` wakes the Principal with. A review opens with the digest made here
/// (`dmn::review_digest`: the vault's upkeep, the goals on their two clocks, the state), and
/// what was handed in with it (the words of `nypi goals review`) follows.
pub fn trigger(paths: &Paths, archive_after_days: u64, handed: Handed, now: DateTime<Utc>) -> Trigger {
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
        _ => {
            let mut digest = crate::dmn::review_digest(paths, archive_after_days, now);
            if !text.trim().is_empty() {
                digest.push_str(&format!("\n\n{}", text.trim()));
            }
            Trigger::Idle { why: Why::Manual.word().into(), digest }
        }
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
    /// D145): `P2`, named `manual`, opening with the goals and the state as they are now. There
    /// is no budget of its own to refuse it.
    #[test]
    fn a_review_asked_for_by_hand_is_the_one_review() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let now = Utc::now();
        for (origin, text) in [("goals", "Review the goals."), ("dmn", "")] {
            assert!(decides(Some(origin)) && asks_review(Some(origin)));
            let Trigger::Idle { why, digest } = trigger(&paths, 7, handed(origin, text), now) else {
                panic!("{origin} asks for a review")
            };
            assert_eq!(Why::of_word(&why), Why::Manual);
            assert!(digest.contains("Open goals:") && digest.contains("Recent tasks:"), "{digest}");
            assert_eq!(digest.ends_with("Review the goals."), origin == "goals", "{digest}");
        }
        assert!(!asks_review(Some("timer")) && !asks_review(None));
        assert!(decides(Some("timer")) && decides(Some("inbox")) && !decides(Some("watchdog")) && !decides(None));
    }

    #[test]
    fn a_schedule_and_material_are_events() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let now = Utc::now();
        let fired =
            Handed { source: PulseSource::Timer { schedule: "s-1".into() }, ..handed("timer", "Check the build") };
        assert!(matches!(
            trigger(&paths, 7, fired, now),
            Trigger::SchedulePrompt { schedule, text, .. } if schedule == "s-1" && text == "Check the build"
        ));
        assert!(matches!(
            trigger(&paths, 7, handed("inbox", "An article"), now),
            Trigger::Inbound { note, .. } if note == "00-inbox/note.md"
        ));
    }
}
