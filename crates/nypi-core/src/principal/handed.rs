//! What reaches the Principal that is not the user's words (decision D85): a fired schedule's
//! prompt, material handed in through the inbound webhook, a goal review, an idle pass. The hub's
//! protocol shell only hands such a prompt over; which of them is the Principal's to decide, and
//! the trigger it wakes with, are decided here: `P1` for a fired schedule (with the goal it
//! serves and where it was set) and for material, `P2` for a goal review and an idle pass, which
//! keep to the idle passes' daily budget as the settings say it now, one waiting at a time.

use chrono::{DateTime, Utc};

use super::Trigger;
use crate::config::Paths;
use crate::dmn::{DmnSettings, PassLog, Why};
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

/// The trigger `handed` wakes the Principal with, and, for idle time, why its pass is due (the
/// pass is recorded when the activation finishes). `waiting` names this conversation's idle
/// activation that has not finished yet; `dmn` is the idle passes' settings as they are now.
pub fn trigger(
    paths: &Paths,
    dmn: &DmnSettings,
    waiting: Option<&str>,
    handed: Handed,
    now: DateTime<Utc>,
) -> Result<(Trigger, Option<Why>), String> {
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
        _ => {
            if let Some(waiting) = waiting {
                return Err(format!("idle activation {waiting} has not finished yet"));
            }
            let (passes, tokens) = PassLog::new(paths.dmn_passes()).today(now);
            if passes >= dmn.max_passes_per_day || tokens >= dmn.daily_tokens {
                return Err("today's budget for idle passes is spent (dmn.maxPassesPerDay, dmn.dailyTokens)".into());
            }
            let goals = origin.as_deref() == Some("goals");
            let digest = match goals {
                true => format!("{}\n\n{text}", crate::campaign::goal_digest(paths, now)),
                false => text,
            };
            let label = if goals { "goal review" } else { "idle pass" };
            Ok((Trigger::Idle { why: label.into(), digest }, Some(why.unwrap_or(Why::Idle))))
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
        let (idle, why) = trigger(&paths, &open, None, handed("dmn"), now).unwrap();
        assert!(matches!(idle, Trigger::Idle { why, .. } if why == "idle pass"));
        assert_eq!(why, Some(Why::Interval));
        assert!(trigger_err(&paths, &open, Some("a-1")).contains("has not finished"));
        let pass = crate::dmn::Pass {
            at: now.to_rfc3339(),
            why: Why::Idle,
            outcome: crate::dmn::Outcome::Nothing,
            tokens: 10,
            cost: 0.0,
            task: None,
            note: None,
        };
        PassLog::new(paths.dmn_passes()).append(&pass).unwrap();
        assert!(trigger_err(&paths, &open, None).contains("budget"), "one pass a day is spent");
        let raised = DmnSettings { max_passes_per_day: 2, ..open };
        assert!(trigger(&paths, &raised, None, handed("goals"), now).is_ok(), "a raised budget counts at once");

        let (inbound, why) = trigger(&paths, &raised, Some("a-1"), handed("inbox"), now).unwrap();
        assert!(matches!(inbound, Trigger::Inbound { note, .. } if note == "00-inbox/note.md"));
        assert_eq!(why, None, "material is not idle time");
        assert!(decides(Some("timer")) && !decides(Some("report")) && !decides(None));
    }

    fn trigger_err(paths: &Paths, dmn: &DmnSettings, waiting: Option<&str>) -> String {
        trigger(paths, dmn, waiting, handed("dmn"), Utc::now()).unwrap_err()
    }
}
