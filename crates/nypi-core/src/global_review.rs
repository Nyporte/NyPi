//! When a Global Duty Review is due (decision D145): the one switch (`globalReview.enabled`, on
//! unless the user turned it off), the two clocks, and the day's cap. A review is the Principal's
//! `P2` activation in which Lucia looks over her duties to the user: the tasks at work, what she
//! committed to, the goals, the vault. It took the place of three engines that woke the Principal
//! the same way, each with settings and a budget of its own (idle passes, timed goal reviews,
//! Autopilot).
//!
//! The clocks count the time this process was awake (`tokio::time::Instant`) and are given every
//! instant they use, so they are tested without waiting:
//! - quiet: ten minutes after work stopped, after the last review, and after the start, while no
//!   run works. A review that did nothing puts this clock to rest until something happens (a run
//!   begins or ends, something else wakes the Principal, or `goals.md`, the vault's inbox, or
//!   the chat turns change), so the same nothing is not found every ten minutes.
//! - periodic: an hour after the last review, or after the start when there was none, whatever
//!   is working, so a run that goes on for hours is looked at while it does.
//!
//! One Principal of a home runs them. A terminal's own session beside the hub has a Principal
//! too, over the same goals and vault, so the runner that asks the clocks holds the home's round
//! lock `run/review.lock` for its life, and another process's starts no review while it is held.
//!
//! What a review leaves and reads (the pass log, the digest) is `dmn.rs`'s.

use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::Paths;
use crate::dmn::{PassLog, Why};

/// How long work has to have been quiet before a review.
pub const QUIET: Duration = Duration::from_secs(10 * 60);
/// How long after the last review the next one comes whatever is working.
pub const PERIODIC: Duration = Duration::from_secs(60 * 60);
/// The most reviews of one local day, and the most tokens they may spend. Not settings: with ten
/// minutes between two reviews a day holds 144 at most, and one that keeps finding something to
/// do every ten minutes around the clock has gone wrong. An hourly look all day is 24.
pub const MAX_PASSES_PER_DAY: usize = 72;
pub const MAX_TOKENS_PER_DAY: u64 = 3_000_000;
/// How often the disk is looked at for what another process may have written: the settings file
/// while the switch is off, the stores while the quiet clock rests.
pub const LOOK_EVERY: Duration = Duration::from_secs(30);
/// Entries of the vault's inbox looked at for a change.
const INBOX_LOOKED_AT: usize = 2048;

/// `globalReview` in the settings: the user's own, never a project's (`USER_ONLY_SETTINGS`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GlobalReviewSettings {
    /// On unless the user turned it off.
    pub enabled: bool,
    /// The model of a review run by hand where no Principal is (`nypi dmn run` without chat in
    /// front), as `provider/id`; the default model without one. The Principal's reviews run on
    /// what the Principal runs on.
    pub model: Option<String>,
}

impl Default for GlobalReviewSettings {
    fn default() -> Self {
        GlobalReviewSettings { enabled: true, model: None }
    }
}

/// The two clocks in a line, for what reports on them (`inspect_system`, `nypi dmn`).
pub fn cadence() -> &'static str {
    "10 minutes after work goes quiet, and every hour whatever is working"
}

/// Why no review starts by itself for the rest of the day, once the day's cap is reached.
pub fn capped(log: &PassLog, now: DateTime<Utc>) -> Option<String> {
    let (passes, tokens) = log.today(now);
    if passes >= MAX_PASSES_PER_DAY {
        Some(format!("{passes} reviews today, the most a day holds"))
    } else if tokens >= MAX_TOKENS_PER_DAY {
        Some(format!("{tokens} tokens spent on reviews today, the most a day holds"))
    } else {
        None
    }
}

/// A file as it is told from itself changed: when it was written and how long it is.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// What the stores looked like, to tell whether anything changed since a review that did
/// nothing: `goals.md`, the chat turns (what the user said), and the notes in the vault's inbox.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    goals: Stamp,
    turns: Stamp,
    inbox: Vec<(std::ffi::OsString, Stamp)>,
}

impl Seen {
    pub fn of(paths: &Paths) -> Seen {
        let mut inbox: Vec<_> = std::fs::read_dir(paths.vault().join(nypi_vault::vault::INBOX))
            .map(|entries| {
                entries.flatten().take(INBOX_LOOKED_AT).map(|entry| (entry.file_name(), stamp(&entry.path()))).collect()
            })
            .unwrap_or_default();
        inbox.sort();
        Seen { goals: stamp(&paths.goals()), turns: stamp(&paths.chat_turns()), inbox }
    }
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
/// settings by whoever starts one.
#[derive(Clone, Debug)]
pub struct Clocks {
    /// When the process started, or the switch was last turned on.
    since: Instant,
    /// When the last review ended.
    last_pass: Option<Instant>,
    /// Whether a run works now, and when work last stopped.
    executing: bool,
    stopped: Option<Instant>,
    /// What the stores looked like when the last review did nothing. While it is kept the quiet
    /// clock rests.
    resting: Option<Seen>,
    /// When something first happened after that review.
    stirred: Option<Instant>,
}

impl Clocks {
    pub fn new(now: Instant) -> Clocks {
        Clocks { since: now, last_pass: None, executing: false, stopped: None, resting: None, stirred: None }
    }

    /// The switch was turned on: the clocks run from now, as for a process that just started, so
    /// no review comes the moment it is flipped.
    pub fn switched_on(&mut self, now: Instant) {
        self.since = now;
        self.resting = None;
        self.stirred = None;
    }

    /// Whether a run works, as of `now`: told when one begins or ends, and asked again whenever
    /// the clocks are read. Either way of it changing ends the quiet clock's rest.
    pub fn work(&mut self, executing: bool, now: Instant) {
        if executing == self.executing {
            return;
        }
        self.executing = executing;
        self.resting = None;
        if !executing {
            self.stopped = Some(now);
        }
    }

    /// Something happened that is not a run: the Principal was woken by anything but a review, or
    /// the stores changed. After a review that did nothing, the quiet clock runs again from here.
    pub fn stir(&mut self, now: Instant) {
        if self.resting.take().is_some() {
            self.stirred = Some(now);
        }
    }

    /// Whether the quiet clock rests, so the stores are worth a look.
    pub fn resting(&self) -> bool {
        self.resting.is_some()
    }

    /// Look at the stores, when the quiet clock rests: a change since the review that did nothing
    /// stirs it. `seen` is not asked otherwise.
    pub fn look(&mut self, seen: impl FnOnce() -> Seen, now: Instant) {
        if self.resting.as_ref().is_some_and(|then| *then != seen()) {
            self.stir(now);
        }
    }

    /// A review ended at `now`. One that `acted` (started or steered a task, changed a store, had
    /// chat tell the user) leaves the quiet clock running; one that did nothing, or failed, puts
    /// it to rest with the stores as they are `seen` now.
    pub fn passed(&mut self, acted: bool, seen: impl FnOnce() -> Seen, now: Instant) {
        self.last_pass = Some(now);
        self.stirred = None;
        self.resting = (!acted).then(seen);
    }

    pub fn next(&self, now: Instant) -> Next {
        let periodic = self.last_pass.map_or(self.since, |pass| pass.max(self.since)) + PERIODIC;
        let quiet = (!self.executing && self.resting.is_none()).then(|| {
            [self.last_pass, self.stopped, self.stirred].into_iter().flatten().fold(self.since, Instant::max) + QUIET
        });
        match quiet {
            Some(quiet) if quiet <= now => Next::Due(Why::Quiet),
            _ if periodic <= now => Next::Due(Why::Periodic),
            Some(quiet) => Next::At(quiet.min(periodic)),
            None => Next::At(periodic),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmn::{Outcome, Pass};

    const MINUTE: Duration = Duration::from_secs(60);
    const SECOND: Duration = Duration::from_secs(1);

    fn minutes(count: u64) -> Duration {
        MINUTE * u32::try_from(count).unwrap()
    }

    /// The stores, told apart by a number.
    fn stores(revision: u64) -> Seen {
        Seen { goals: Some((SystemTime::UNIX_EPOCH, revision)), ..Seen::default() }
    }

    #[test]
    fn the_review_is_on_unless_turned_off() {
        assert!(GlobalReviewSettings::default().enabled);
        let unset: GlobalReviewSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(unset, GlobalReviewSettings { enabled: true, model: None });
        let off: GlobalReviewSettings = serde_json::from_value(serde_json::json!({ "enabled": false })).unwrap();
        assert!(!off.enabled);
        // Two states and nothing else: what it writes is the switch (and the model of a review by hand).
        assert_eq!(
            serde_json::to_value(GlobalReviewSettings::default()).unwrap(),
            serde_json::json!({ "enabled": true, "model": null })
        );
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
        clocks.passed(true, || stores(1), reviewed);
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
        // It acted (wrote a note), and no task runs: the quiet clock goes on, from the review.
        clocks.passed(true, || stores(1), reviewed);
        assert_eq!(clocks.next(reviewed + SECOND * 30), Next::At(reviewed + QUIET));
        assert_eq!(clocks.next(reviewed + QUIET - SECOND), Next::At(reviewed + QUIET));
        assert_eq!(clocks.next(reviewed + QUIET), Next::Due(Why::Quiet));
        // A task that stopped just before the review ended does not bring one sooner either.
        let mut clocks = Clocks::new(start);
        clocks.work(true, start);
        clocks.work(false, reviewed - MINUTE);
        clocks.passed(true, || stores(1), reviewed);
        assert_eq!(clocks.next(reviewed + minutes(9)), Next::At(reviewed + QUIET));
    }

    #[test]
    fn work_that_never_stops_is_reviewed_every_hour() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.work(true, start + MINUTE);
        assert_eq!(clocks.next(start + PERIODIC - SECOND), Next::At(start + PERIODIC));
        assert_eq!(clocks.next(start + PERIODIC), Next::Due(Why::Periodic), "an hour from the start");
        // It found the task doing fine and did nothing: an hour later it looks again.
        let reviewed = start + PERIODIC + minutes(2);
        clocks.passed(false, || stores(1), reviewed);
        assert_eq!(clocks.next(reviewed + minutes(30)), Next::At(reviewed + PERIODIC));
        assert_eq!(clocks.next(reviewed + PERIODIC), Next::Due(Why::Periodic));
        // And when the task ends at last, ten minutes after that, though the review did nothing.
        let stopped = reviewed + minutes(40);
        clocks.work(false, stopped);
        assert_eq!(clocks.next(stopped + QUIET - SECOND), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Quiet));
    }

    /// A review that found nothing to do is not repeated every ten minutes: the hourly clock has
    /// it until something happens, and then the quiet clock runs from what happened.
    #[test]
    fn a_review_that_did_nothing_rests_the_quiet_clock_until_something_happens() {
        let start = Instant::now();
        let reviewed = start + QUIET + MINUTE;
        let rested = || {
            let mut clocks = Clocks::new(start);
            assert_eq!(clocks.next(start + QUIET), Next::Due(Why::Quiet));
            clocks.passed(false, || stores(1), reviewed);
            clocks
        };

        // Nothing changes: only the hour brings the next one.
        let mut clocks = rested();
        assert!(clocks.resting());
        for later in [QUIET, QUIET * 2, minutes(59)] {
            clocks.look(|| stores(1), reviewed + later);
            clocks.work(false, reviewed + later);
            assert_eq!(clocks.next(reviewed + later), Next::At(reviewed + PERIODIC), "{later:?} after it");
        }
        assert_eq!(clocks.next(reviewed + PERIODIC), Next::Due(Why::Periodic));
        // That one did nothing either: another hour.
        let second = reviewed + PERIODIC + MINUTE;
        clocks.passed(false, || stores(1), second);
        assert_eq!(clocks.next(second + QUIET), Next::At(second + PERIODIC));

        // The stores change (the user edited goals.md, a note came into the inbox, a chat turn):
        // ten minutes after that was seen.
        let mut clocks = rested();
        let changed = reviewed + minutes(25);
        clocks.look(|| stores(2), changed);
        assert!(!clocks.resting());
        assert_eq!(clocks.next(changed), Next::At(changed + QUIET));
        assert_eq!(clocks.next(changed + QUIET), Next::Due(Why::Quiet));
        // Once it runs again, a later change does not push it back.
        clocks.look(|| stores(3), changed + minutes(9));
        clocks.stir(changed + minutes(9));
        assert_eq!(clocks.next(changed + QUIET), Next::Due(Why::Quiet));

        // Something else wakes the Principal (the user, a schedule, material).
        let mut clocks = rested();
        let woken = reviewed + minutes(5);
        clocks.stir(woken);
        assert_eq!(clocks.next(woken + QUIET - SECOND), Next::At(woken + QUIET));
        assert_eq!(clocks.next(woken + QUIET), Next::Due(Why::Quiet));

        // A task runs: ten minutes after it stops, however short it was.
        let mut clocks = rested();
        clocks.work(true, reviewed + minutes(3));
        assert_eq!(clocks.next(reviewed + minutes(4)), Next::At(reviewed + PERIODIC));
        let stopped = reviewed + minutes(3) + SECOND;
        clocks.work(false, stopped);
        assert_eq!(clocks.next(stopped + QUIET - SECOND), Next::At(stopped + QUIET));
        assert_eq!(clocks.next(stopped + QUIET), Next::Due(Why::Quiet));

        // A review that failed is one that did nothing: it is not tried again ten minutes on.
        let mut clocks = Clocks::new(start);
        clocks.passed(false, Seen::default, reviewed);
        assert_eq!(clocks.next(reviewed + QUIET), Next::At(reviewed + PERIODIC));
    }

    /// A stir while the quiet clock runs is nothing: the user talking does not put a review off.
    #[test]
    fn only_a_resting_clock_is_stirred() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.stir(start + minutes(9));
        clocks.look(|| unreachable!("the stores are looked at only while the clock rests"), start + minutes(9));
        assert_eq!(clocks.next(start + QUIET), Next::Due(Why::Quiet));
    }

    /// Turning the switch on is a start: no review the moment it is flipped, however long the
    /// process has run, and the hour is counted from there too.
    #[test]
    fn turning_it_on_starts_the_clocks_from_then() {
        let start = Instant::now();
        let mut clocks = Clocks::new(start);
        clocks.passed(false, || stores(1), start + minutes(30));
        let on = start + minutes(300);
        assert_eq!(clocks.next(on), Next::Due(Why::Periodic), "as the clocks stood while it was off");
        clocks.switched_on(on);
        assert_eq!(clocks.next(on), Next::At(on + QUIET));
        assert_eq!(clocks.next(on + QUIET), Next::Due(Why::Quiet));
        let mut busy = Clocks::new(start);
        busy.work(true, start);
        busy.switched_on(on);
        assert_eq!(busy.next(on + minutes(59)), Next::At(on + PERIODIC));
    }

    #[test]
    fn the_stores_are_told_from_themselves_changed() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let empty = Seen::of(&paths);
        assert_eq!(empty, Seen::default(), "nothing there yet");
        assert_eq!(Seen::of(&paths), empty);

        std::fs::write(paths.goals(), "# Goals\n").unwrap();
        let with_goals = Seen::of(&paths);
        assert_ne!(with_goals, empty);
        std::fs::write(paths.goals(), "# Goals\n- [ ] g-1 Ship it\n").unwrap();
        let goals_changed = Seen::of(&paths);
        assert_ne!(goals_changed, with_goals);

        let inbox = paths.vault().join(nypi_vault::vault::INBOX);
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("261210-0900-note.md"), "one").unwrap();
        let with_note = Seen::of(&paths);
        assert_ne!(with_note, goals_changed);
        std::fs::write(inbox.join("261210-0900-note.md"), "one, longer").unwrap();
        let note_changed = Seen::of(&paths);
        assert_ne!(note_changed, with_note);
        std::fs::remove_file(inbox.join("261210-0900-note.md")).unwrap();
        assert_ne!(Seen::of(&paths), note_changed);

        let before = Seen::of(&paths);
        std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
        std::fs::write(paths.chat_turns(), "{}\n").unwrap();
        assert_ne!(Seen::of(&paths), before, "the user said something");
        assert_eq!(Seen::of(&paths), Seen::of(&paths), "and nothing since");
    }

    #[test]
    fn the_day_has_one_cap_for_every_review() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let log = PassLog::new(paths.dmn_passes());
        let now = chrono::Local::now()
            .date_naive()
            .and_hms_opt(15, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(capped(&log, now), None);
        let pass = |tokens: u64, hours_ago: i64| Pass {
            at: (now - chrono::Duration::hours(hours_ago)).to_rfc3339(),
            tokens,
            ..Pass::now(Why::Quiet, Outcome::Nothing)
        };
        // Yesterday's do not count.
        for _ in 0..MAX_PASSES_PER_DAY {
            log.append(&pass(10, 30)).unwrap();
        }
        assert_eq!(capped(&log, now), None);
        for _ in 0..MAX_PASSES_PER_DAY - 1 {
            log.append(&pass(10, 1)).unwrap();
        }
        assert_eq!(capped(&log, now), None, "one short of the cap");
        log.append(&pass(10, 1)).unwrap();
        assert!(capped(&log, now).unwrap().contains("72 reviews today"));

        let spent = PassLog::new(home.path().join("spent.jsonl"));
        spent.append(&pass(MAX_TOKENS_PER_DAY - 1, 1)).unwrap();
        assert_eq!(capped(&spent, now), None);
        spent.append(&pass(1, 1)).unwrap();
        assert!(capped(&spent, now).unwrap().contains("tokens spent on reviews today"));
    }
}
