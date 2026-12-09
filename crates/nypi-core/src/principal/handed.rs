//! What reaches the Principal that is not the user's words (decision D85): a fired schedule's
//! prompt, material handed in through the inbound webhook, a goal review, an idle pass. The hub's
//! protocol shell only hands such a prompt over; which of them is the Principal's to decide, and
//! the trigger it wakes with, are decided here: `P1` for a fired schedule (with the goal it
//! serves and where it was set) and for material, `P2` for a goal review and an idle pass.
//!
//! Goal reviews (`origin == Some("goals")`) and DMN idle passes (`origin == Some("dmn")`) draw
//! from independent daily budgets (`goals.maxReviewsPerDay` / `goals.maxTokensPerDay` vs
//! `dmn.maxPassesPerDay` / `dmn.dailyTokens`, decision D142) so exhausting one pool never starves
//! the other. Both read live hot-reloaded settings on every trigger.

use chrono::{DateTime, Utc};

use super::Trigger;
use crate::config::{GoalSettings, Paths};
use crate::dmn::{DmnSettings, PassKind, PassLog, Why};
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
    /// Why an idle pass is due.
    pub why: Option<Why>,
}

/// Whether a prompt from `origin` is the Principal's to decide rather than a task's.
pub fn decides(origin: Option<&str>) -> bool {
    matches!(origin, Some("timer" | "inbox" | "goals" | "dmn"))
}

/// Which pass budget pool `origin` belongs to when `origin` is an idle-time handoff (`P2`).
pub fn idle_kind(origin: Option<&str>) -> Option<PassKind> {
    match origin {
        Some("goals") => Some(PassKind::GoalReview),
        Some("dmn") => Some(PassKind::Dmn),
        _ => None,
    }
}

/// The trigger `handed` wakes the Principal with, and, for idle time (`dmn` or `goals`), the
/// `(PassKind, Why)` to record in `dmn/passes.jsonl` when the activation finishes.
///
/// Parameters:
/// - `paths`: NyPi home paths for reading `schedules.json`, `dmn/passes.jsonl`, and `goals.md`.
/// - `dmn`: hot-reloaded DMN settings (`LiveSettings::settings().dmn`).
/// - `goals`: hot-reloaded GoalReview settings (`LiveSettings::settings().goals`).
/// - `waiting`: activation id of an in-flight idle pass of the *same* `PassKind`, if any.
/// - `handed`: the incoming non-user prompt handed over by the hub shell.
/// - `now`: wall clock for local-day budget accounting and goal clocks.
pub fn trigger(
    paths: &Paths,
    dmn: &DmnSettings,
    goals: &GoalSettings,
    waiting: Option<&str>,
    handed: Handed,
    now: DateTime<Utc>,
) -> Result<(Trigger, Option<(PassKind, Why)>), String> {
    let Handed { origin, text, source, focus, note, why } = handed;
    match origin.as_deref() {
        Some("timer") => {
            let schedule = match source {
                PulseSource::Timer { schedule } => schedule,
                PulseSource::Condition { condition } => condition,
                _ => String::new(),
            };
            let goal = crate::schedule::ScheduleStore::new(paths.schedules()).get(&schedule).and_then(|s| s.goal);
            Ok((Trigger::SchedulePrompt { schedule, text, goal, focus }, None))
        }
        Some("inbox") => {
            let note = note.unwrap_or_default();
            Ok((Trigger::Inbound { source: "the inbound webhook".into(), note, text }, None))
        }
        Some("goals") => {
            if let Some(waiting) = waiting {
                return Err(format!("goal review activation {waiting} has not finished yet"));
            }
            let (reviews, tokens) = PassLog::new(paths.dmn_passes()).today_of(PassKind::GoalReview, now);
            if reviews >= goals.max_reviews_per_day || tokens >= goals.max_tokens_per_day {
                return Err(
                    "today's budget for goal reviews is spent (goals.maxReviewsPerDay, goals.maxTokensPerDay)".into()
                );
            }
            let digest = format!("{}\n\n{text}", crate::campaign::goal_digest(paths, now));
            Ok((Trigger::Idle { why: "goal review".into(), digest }, Some((PassKind::GoalReview, Why::GoalReview))))
        }
        _ => {
            if let Some(waiting) = waiting {
                return Err(format!("idle activation {waiting} has not finished yet"));
            }
            let (passes, tokens) = PassLog::new(paths.dmn_passes()).today_of(PassKind::Dmn, now);
            if passes >= dmn.max_passes_per_day || tokens >= dmn.daily_tokens {
                return Err("today's budget for idle passes is spent (dmn.maxPassesPerDay, dmn.dailyTokens)".into());
            }
            Ok((
                Trigger::Idle { why: "idle pass".into(), digest: text },
                Some((PassKind::Dmn, why.unwrap_or(Why::Idle))),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handed(origin: &str) -> Handed {
        Handed {
            origin: Some(origin.into()),
            text: "look over what is open".into(),
            source: PulseSource::Dmn,
            focus: None,
            note: Some("00-inbox/note.md".into()),
            why: Some(Why::Interval),
        }
    }

    #[test]
    fn idle_time_keeps_to_the_budget_the_settings_give_now() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let now = Utc::now();
        let open = DmnSettings { max_passes_per_day: 1, ..Default::default() };
        let goals = GoalSettings { max_reviews_per_day: 1, ..Default::default() };
        let (idle, recorded) = trigger(&paths, &open, &goals, None, handed("dmn"), now).unwrap();
        assert!(matches!(idle, Trigger::Idle { why, .. } if why == "idle pass"));
        assert_eq!(recorded, Some((PassKind::Dmn, Why::Interval)));
        assert!(trigger_err(&paths, &open, &goals, Some("a-1"), "dmn").contains("has not finished"));
        let pass = crate::dmn::Pass {
            at: now.to_rfc3339(),
            kind: PassKind::Dmn,
            why: Why::Idle,
            outcome: crate::dmn::Outcome::Nothing,
            tokens: 10,
            cost: 0.0,
            task: None,
            note: None,
        };
        PassLog::new(paths.dmn_passes()).append(&pass).unwrap();
        assert!(trigger_err(&paths, &open, &goals, None, "dmn").contains("budget"), "one DMN pass a day is spent");
        // Exhausting DMN must NOT starve GoalReview (decision D142).
        let (review, review_kind) = trigger(&paths, &open, &goals, None, handed("goals"), now).unwrap();
        assert!(matches!(review, Trigger::Idle { why, .. } if why == "goal review"));
        assert_eq!(review_kind, Some((PassKind::GoalReview, Why::GoalReview)));

        // Raising DMN budget takes effect immediately.
        let raised = DmnSettings { max_passes_per_day: 2, ..open.clone() };
        assert!(trigger(&paths, &raised, &goals, None, handed("dmn"), now).is_ok(), "a raised budget counts at once");

        // Exhausting GoalReview must NOT starve DMN either.
        let review_pass = crate::dmn::Pass {
            at: now.to_rfc3339(),
            kind: PassKind::GoalReview,
            why: Why::GoalReview,
            outcome: crate::dmn::Outcome::Note,
            tokens: goals.max_tokens_per_day,
            cost: 0.0,
            task: None,
            note: None,
        };
        PassLog::new(paths.dmn_passes()).append(&review_pass).unwrap();
        assert!(trigger_err(&paths, &raised, &goals, None, "goals").contains("goals.maxReviewsPerDay"));
        assert!(trigger(&paths, &raised, &goals, None, handed("dmn"), now).is_ok(), "DMN stays independent");
        let raised_goals = GoalSettings { max_reviews_per_day: 3, max_tokens_per_day: 600_000, ..goals };
        assert!(trigger(&paths, &raised, &raised_goals, None, handed("goals"), now).is_ok());

        let (inbound, why) = trigger(&paths, &raised, &raised_goals, Some("a-1"), handed("inbox"), now).unwrap();
        assert!(matches!(inbound, Trigger::Inbound { note, .. } if note == "00-inbox/note.md"));
        assert_eq!(why, None, "material is not idle time");
        assert!(decides(Some("timer")) && !decides(Some("report")) && !decides(None));
    }

    fn trigger_err(
        paths: &Paths,
        dmn: &DmnSettings,
        goals: &GoalSettings,
        waiting: Option<&str>,
        origin: &str,
    ) -> String {
        trigger(paths, dmn, goals, waiting, handed(origin), Utc::now()).unwrap_err()
    }
}
