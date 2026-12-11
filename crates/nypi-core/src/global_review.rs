//! When a Global Duty Review is due (decisions D145, D146): the one switch
//! (`globalReview.enabled`, on unless the user turned it off) and the two clocks. A review is the
//! Principal's `P2` activation in which Lucia looks over her duties to the user: the tasks at
//! work, what she committed to, the goals, the vault. It took the place of three engines that
//! woke the Principal the same way, each with settings and a budget of its own (idle passes,
//! timed goal reviews, Autopilot).
//!
//! The clocks count the time this process was awake (`tokio::time::Instant`) and are given every
//! instant they use, so they are tested without waiting. Each runs in its own state of the pool:
//! - quiet, while no run works: ten minutes after work stopped, after the last review ended, and
//!   after the start (or the switch being turned on), whichever is latest. So while nothing runs
//!   a review comes every ten minutes, whatever the one before it did or found.
//! - periodic, while a run works: an hour after the last review ended, or after the start when
//!   there was none, so work that goes on for hours is looked at while it does.
//!
//! Nothing else holds a review back (decision D146): no count of a day's reviews or tokens, and
//! no rest after a review that did nothing. What paces them is the clocks, one review at a time,
//! and whatever wakes the Principal going first.
//!
//! One Principal of a home runs them. A terminal's own session beside the hub has a Principal
//! too, over the same goals and vault, so the runner that asks the clocks holds the home's round
//! lock `run/review.lock` for its life, and another process's starts no review while it is held.
//!
//! A review is the Principal's alone (decision D149): there is no other way to run one, so there
//! is no model of its own to set. What a review leaves (the pass log) and the vault's upkeep done
//! as one starts are `review_log.rs`'s; what it opens with is its briefing pack's.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::review_log::Why;

/// How long after work stopped, and after the last review, the next one comes while nothing runs.
pub const QUIET: Duration = Duration::from_secs(10 * 60);
/// How long after the last review the next one comes while work goes on.
pub const PERIODIC: Duration = Duration::from_secs(60 * 60);
/// How often the Principal looks again at what only another process or a later moment changes:
/// the settings file while the switch is off, the home's review lock while another process holds
/// it, a hub being moved.
pub const LOOK_EVERY: Duration = Duration::from_secs(30);

/// `globalReview` in the settings: the user's own, never a project's (`USER_ONLY_SETTINGS`). A
/// review runs on what the Principal runs on, so the switch is all there is: a file that still
/// names `globalReview.model` (the model of a review run by hand where no Principal was, until
/// decision D149) reads as before, and the key is not looked at.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GlobalReviewSettings {
    /// On unless the user turned it off.
    pub enabled: bool,
}

impl Default for GlobalReviewSettings {
    fn default() -> Self {
        GlobalReviewSettings { enabled: true }
    }
}

/// The two clocks in a line, for what reports on them (`inspect_system`, `nypi review`).
pub fn cadence() -> &'static str {
    "every 10 minutes while no task runs, and every hour while tasks run"
}

/// What the clocks say at an instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// A review is due now, and by which clock.
    Due(Why),
    /// None is due before this instant.
    At(Instant),
}

/// The two clocks of one Principal. They hold no setting: whether reviews are on is asked of the
/// settings by whoever starts one. They know nothing of what a review did either, so none is
/// followed later than another.
#[derive(Clone, Debug)]
pub struct Clocks {
    /// When the process started, or the switch was last turned on.
    since: Instant,
    /// When the last review ended.
    last_pass: Option<Instant>,
    /// Whether a run works now, and when work last stopped.
    executing: bool,
    stopped: Option<Instant>,
}

impl Clocks {
    pub fn new(now: Instant) -> Clocks {
        Clocks { since: now, last_pass: None, executing: false, stopped: None }
    }

    /// The switch was turned on: the clocks run from now, as for a process that just started, so
    /// no review comes the moment it is flipped.
    pub fn switched_on(&mut self, now: Instant) {
        self.since = now;
    }

    /// Whether a run works, as of `now`: told when one begins or ends, and asked again whenever
    /// the clocks are read.
    pub fn work(&mut self, executing: bool, now: Instant) {
        if executing == self.executing {
            return;
        }
        self.executing = executing;
        if !executing {
            self.stopped = Some(now);
        }
    }

    /// A review ended at `now`, whatever came of it.
    pub fn passed(&mut self, now: Instant) {
        self.last_pass = Some(now);
    }

    pub fn next(&self, now: Instant) -> Next {
        // Neither clock runs from before the start, the switch, or the last review's end.
        let from = self.last_pass.map_or(self.since, |pass| pass.max(self.since));
        let (due, why) = if self.executing {
            (from + PERIODIC, Why::Periodic)
        } else {
            (self.stopped.map_or(from, |stopped| stopped.max(from)) + QUIET, Why::Quiet)
        };
        if due <= now { Next::Due(why) } else { Next::At(due) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);
    const SECOND: Duration = Duration::from_secs(1);

    fn minutes(count: u64) -> Duration {
        MINUTE * u32::try_from(count).unwrap()
    }

    #[test]
    fn the_review_is_on_unless_turned_off() {
        assert!(GlobalReviewSettings::default().enabled);
        let unset: GlobalReviewSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(unset, GlobalReviewSettings { enabled: true });
        let off: GlobalReviewSettings = serde_json::from_value(serde_json::json!({ "enabled": false })).unwrap();
        assert!(!off.enabled);
        // Two states and nothing else: what it writes is the switch.
        assert_eq!(
            serde_json::to_value(GlobalReviewSettings::default()).unwrap(),
            serde_json::json!({ "enabled": true })
        );
        // A file from before decision D149 names the model of a review by hand: read, not kept.
        let older: GlobalReviewSettings =
            serde_json::from_value(serde_json::json!({ "enabled": false, "model": "provider/model-a" })).unwrap();
        assert_eq!(older, GlobalReviewSettings { enabled: false });
    }

    /// A process that just started waits: ten minutes when nothing works, an hour when a task
    /// has worked since the start. Never at the start itself.
    #[test]
    fn a_fresh_start_waits_ten_quiet_minutes_or_an_hour_of_work() {
        let start = Instant::now();
        let clocks = Clocks::new(start);
        assert_eq!(clocks.next(start), Next::At(start + QUIET), "nothing at the start");
        assert_eq!(clocks.next(start + QUIET - SECOND), Next::At(start + QUIET));
        assert_eq!(clocks.next(start + QUIET), Next::Due(Why::Quiet));

        let mut busy = Clocks::new(start);
        busy.work(true, start);
        assert_eq!(busy.next(start), Next::At(start + PERIODIC));
        assert_eq!(busy.next(start + minutes(59)), Next::At(start + PERIODIC), "work goes on: no quiet review");
        assert_eq!(busy.next(start + PERIODIC), Next::Due(Why::Periodic));
    }

    #[test]
    fn a_review_comes_ten_minutes_after_the_last_task_stops() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.work(true, start + minutes(2));
        // A second task beside it changes nothing: work goes on until the last one ends.
        clocks.work(true, start + minutes(5));
        assert_eq!(clocks.next(start + minutes(20)), Next::At(start + PERIODIC));
        let stopped = start + minutes(25);
        clocks.work(false, stopped);
        assert_eq!(clocks.next(stopped), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET - SECOND), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Quiet));

        // The review started a task: the next one comes ten minutes after that task stops, not
        // ten minutes after the review.
        let reviewed = stopped + QUIET + MINUTE;
        clocks.work(true, reviewed - SECOND);
        clocks.passed(reviewed);
        assert_eq!(clocks.next(reviewed + QUIET), Next::At(reviewed + PERIODIC), "its task still works");
        let again = reviewed + minutes(20);
        clocks.work(false, again);
        assert_eq!(clocks.next(again + QUIET - SECOND), Next::At(again + QUIET));
        assert_eq!(clocks.next(again + QUIET), Next::Due(Why::Quiet));
    }

    #[test]
    fn no_review_comes_within_ten_minutes_of_the_last_one() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        let reviewed = start + minutes(11);
        clocks.passed(reviewed);
        assert_eq!(clocks.next(reviewed + SECOND * 30), Next::At(reviewed + QUIET));
        assert_eq!(clocks.next(reviewed + QUIET - SECOND), Next::At(reviewed + QUIET));
        assert_eq!(clocks.next(reviewed + QUIET), Next::Due(Why::Quiet));
        // A task that stopped just before the review ended does not bring one sooner either.
        let mut clocks = Clocks::new(start);
        clocks.work(true, start);
        clocks.work(false, reviewed - MINUTE);
        clocks.passed(reviewed);
        assert_eq!(clocks.next(reviewed + minutes(9)), Next::At(reviewed + QUIET));
        assert_eq!(clocks.next(reviewed + QUIET), Next::Due(Why::Quiet));
    }

    #[test]
    fn work_that_never_stops_is_reviewed_every_hour() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.work(true, start + MINUTE);
        assert_eq!(clocks.next(start + PERIODIC - SECOND), Next::At(start + PERIODIC));
        assert_eq!(clocks.next(start + PERIODIC), Next::Due(Why::Periodic), "an hour from the start");
        // An hour after that review ended it looks again, and so on while the task works.
        let mut reviewed = start + PERIODIC + minutes(2);
        for _ in 0..5 {
            clocks.passed(reviewed);
            assert_eq!(clocks.next(reviewed + minutes(30)), Next::At(reviewed + PERIODIC));
            assert_eq!(clocks.next(reviewed + PERIODIC - SECOND), Next::At(reviewed + PERIODIC));
            assert_eq!(clocks.next(reviewed + PERIODIC), Next::Due(Why::Periodic));
            reviewed += PERIODIC + minutes(2);
        }
        // And when the task ends at last, ten minutes after that.
        clocks.passed(reviewed);
        let stopped = reviewed + minutes(40);
        clocks.work(false, stopped);
        assert_eq!(clocks.next(stopped + QUIET - SECOND), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Quiet));
    }

    /// Decision D146: the quiet clock never rests. While nothing runs a review is followed by the
    /// next ten minutes after it ended, whatever it did (the clocks are not told), around the
    /// clock, with no count of the day's reviews to stop at.
    #[test]
    fn while_nothing_runs_a_review_comes_every_ten_minutes_with_no_rest_and_no_last_one() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        let took = SECOND * 45;
        let mut due = start + QUIET;
        // Two days of them: far more than any day's count would once have let through.
        let rounds = 2 * 24 * 6;
        for round in 0..rounds {
            assert_eq!(clocks.next(due - SECOND), Next::At(due), "round {round}");
            assert_eq!(clocks.next(due), Next::Due(Why::Quiet), "round {round}");
            let ended = due + took;
            clocks.passed(ended);
            assert_eq!(clocks.next(ended), Next::At(ended + QUIET), "never the hour, round {round}");
            due = ended + QUIET;
        }
        assert!(due - start > Duration::from_secs(48 * 60 * 60));
    }

    /// Each clock runs in its own state: the hour never brings a review while nothing runs, and
    /// ten quiet minutes never bring one while something does.
    #[test]
    fn each_clock_counts_only_in_its_own_state() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.work(true, start);
        let reviewed = start + PERIODIC;
        clocks.passed(reviewed);
        // Work stops five minutes before the next hour: ten minutes after it stopped, not at the hour.
        let stopped = reviewed + minutes(55);
        clocks.work(false, stopped);
        assert_eq!(clocks.next(reviewed + PERIODIC), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Quiet));
        // Work begins a second before the quiet clock falls due: the hour from the last review.
        clocks.work(true, stopped + QUIET - SECOND);
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Periodic), "an hour since the last review, at work");
        clocks.passed(stopped + QUIET);
        assert_eq!(clocks.next(stopped + QUIET + minutes(30)), Next::At(stopped + QUIET + PERIODIC));
    }

    /// Turning the switch on is a start: no review the moment it is flipped, however long the
    /// process has run, and the hour is counted from there too.
    #[test]
    fn turning_it_on_starts_the_clocks_from_then() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.passed(start + minutes(30));
        let on = start + minutes(300);
        assert_eq!(clocks.next(on), Next::Due(Why::Quiet), "as the clocks stood while it was off");
        clocks.switched_on(on);
        assert_eq!(clocks.next(on), Next::At(on + QUIET));
        assert_eq!(clocks.next(on + QUIET), Next::Due(Why::Quiet));
        let mut busy = Clocks::new(start);
        busy.work(true, start);
        busy.switched_on(on);
        assert_eq!(busy.next(on + minutes(59)), Next::At(on + PERIODIC));
        assert_eq!(busy.next(on + PERIODIC), Next::Due(Why::Periodic));
    }
}
