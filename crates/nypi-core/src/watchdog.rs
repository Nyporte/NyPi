//! The watchdog's rules (docs/architecture.md §4.5, principle B6): given the ledger and the time,
//! which tasks have gone silent, which a dead process left to resume, and which to give up on.
//! The decisions are pure so they can be tested; front ends run them periodically and act
//! (nypi-hub/src/watchdog.rs). A running task's silence is counted in the machine's awake time
//! (decision D143, `awake.rs`): a laptop that slept is not a task that hung.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::awake::AwakeClock;
use crate::ledger::{RESTART_LIMIT, TaskRecord, TaskState};
use crate::schedule::Schedule;
use crate::status::StatusKind;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WatchdogSettings {
    pub enabled: bool,
    pub interval_seconds: u64,
    /// A running task whose process is alive but has written nothing for this long is stalled.
    pub stall_seconds: u64,
    /// Take up the tasks of dead processes again in the background (the hub does, as a job).
    pub resume: bool,
    /// Leave an interrupted task this long first, so a user restarting NyPi resumes it in place.
    pub resume_after_seconds: u64,
    /// Interrupted tasks older than this are given up instead of resumed.
    pub give_up_after_hours: u64,
}

impl Default for WatchdogSettings {
    fn default() -> Self {
        WatchdogSettings {
            enabled: true,
            interval_seconds: 60,
            stall_seconds: 300,
            resume: true,
            resume_after_seconds: 120,
            give_up_after_hours: 24,
        }
    }
}

/// A dispatched resume that has not taken over within this long may be dispatched again.
const DISPATCH_TIMEOUT_SECONDS: i64 = 600;
/// Background resumes that never took the task over before it is given up: the resume itself
/// cannot start (a broken binary, a missing model, a session that no longer opens).
pub const DISPATCH_LIMIT: u32 = 3;
/// After the machine wakes (or its clock is set), a running task has this much awake time to
/// write its next heartbeat before it can be found stalled: three of its heartbeats (decision
/// D143). Its own timer stood still through the sleep, as the watchdog's did, and either may
/// come first.
pub const WAKE_GRACE: std::time::Duration =
    std::time::Duration::from_secs(3 * crate::runtime::HEARTBEAT_INTERVAL.as_secs());

#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    /// Alive but silent; `promised` when the run ended saying it would continue.
    Stalled { silent_seconds: i64, promised: bool },
    /// Its process died; resume it in the background.
    Resume,
    /// Its process died and it cannot or should not be resumed.
    GiveUp { reason: String },
    /// A waiting task's schedule fired: the work went on as that schedule's own task.
    Continued { schedule: String },
    /// A waiting task's schedules are all gone without having fired: nothing will bring it back.
    Abandoned,
}

/// What to do about a task that waits, given the schedules as they stand (decisions D59, D150).
/// One rule: a schedule it named that fired brought the agent back, as that schedule's own
/// task; while one it named is still to fire, nothing, since the scheduler owns the next step;
/// with none left to fire, nothing will bring it back. An id that names no schedule is not one
/// left to fire: a ledger written before decision D150 may name a specialist that worked in the
/// background, another task, or an approval there, and no process brings any of those back.
pub fn check_waiting(task: &TaskRecord, schedules: &[Schedule]) -> Option<Finding> {
    if task.state != TaskState::Waiting {
        return None;
    }
    let named = |id: &String| schedules.iter().find(|schedule| schedule.id == *id);
    if let Some(fired) = task.wake.iter().find(|id| named(id).is_some_and(|schedule| schedule.fired > 0)) {
        return Some(Finding::Continued { schedule: fired.clone() });
    }
    let pending = task.wake.iter().any(|id| named(id).is_some_and(|schedule| !schedule.finished));
    (!pending).then_some(Finding::Abandoned)
}

fn age_seconds(at: &str, now: DateTime<Utc>) -> i64 {
    DateTime::parse_from_rfc3339(at).map(|t| (now - t.with_timezone(&Utc)).num_seconds()).unwrap_or(0)
}

/// How long the machine was awake since `at`, as `awake` saw it (decision D143).
fn awake_seconds(at: &str, now: DateTime<Utc>, awake: &AwakeClock) -> i64 {
    DateTime::parse_from_rfc3339(at).map(|t| awake.awake_between(t.with_timezone(&Utc), now).num_seconds()).unwrap_or(0)
}

/// What to do about one task now, if anything. `awake` is the caller's clock, looked at just
/// before `now` was read (`AwakeClock::observe`); a clock that has seen no sleep (a one-off
/// round's) leaves the wall clock as it is.
pub fn check(
    task: &TaskRecord,
    now: DateTime<Utc>,
    settings: &WatchdogSettings,
    awake: &AwakeClock,
) -> Option<Finding> {
    // Finished tasks need nothing; a blocked one waits for the user, who was told; a waiting
    // one is judged by its schedules (`check_waiting`).
    if task.state.is_terminal() || matches!(task.state, TaskState::BlockedOnUser | TaskState::Waiting) {
        return None;
    }
    let silent = age_seconds(&task.heartbeat_at, now);
    // A run that ended saying "Continuing" without a way back (status enforcement off, or a
    // ledger from before D59). While its process lives, only that process can go on, so the
    // user is told; once the process is gone it is resumed like any interrupted task, and the
    // resume holds the agent to its word (the runtime's continuation rule).
    let promised = StatusKind::leading(&task.note) == Some(StatusKind::Continuing);
    if !task.is_interrupted() {
        // Its process lives: only time it was awake and wrote nothing counts, and none until it
        // has had its grace since the machine woke.
        let quiet = awake_seconds(&task.heartbeat_at, now, awake);
        let woke = awake.since_jump().is_some_and(|since| since < WAKE_GRACE);
        return (task.state == TaskState::Running && !woke && quiet >= settings.stall_seconds as i64)
            .then_some(Finding::Stalled { silent_seconds: quiet, promised });
    }
    if task.dispatched_at.as_deref().is_some_and(|at| age_seconds(at, now) < DISPATCH_TIMEOUT_SECONDS) {
        return None;
    }
    if silent < settings.resume_after_seconds as i64 {
        return None;
    }
    let give_up = |reason: String| Some(Finding::GiveUp { reason });
    if task.attempt() >= RESTART_LIMIT {
        return give_up(format!("interrupted {} times (restart limit)", task.attempt()));
    }
    if task.dispatches >= DISPATCH_LIMIT {
        return give_up(format!(
            "interrupted, and {} background resumes did not start (the hub's log, logs/hub.log, says why)",
            task.dispatches
        ));
    }
    if silent >= settings.give_up_after_hours as i64 * 3600 {
        return give_up(format!("interrupted and not resumed within {} h", settings.give_up_after_hours));
    }
    match &task.session_path {
        None => give_up("interrupted, and its session was not saved, so it cannot be resumed".into()),
        Some(path) if !Path::new(path).exists() => {
            give_up(format!("interrupted, and its session {} is gone", path.display()))
        }
        Some(_) if !settings.resume => Some(Finding::Stalled { silent_seconds: silent, promised: false }),
        Some(_) => Some(Finding::Resume),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(pid: u32, state: TaskState, heartbeat_ago: i64, note: &str, session: Option<&Path>) -> TaskRecord {
        let at = (Utc::now() - chrono::Duration::seconds(heartbeat_ago)).to_rfc3339();
        TaskRecord {
            session_path: session.map(Path::to_path_buf),
            created: at.clone(),
            heartbeat_at: at,
            state,
            note: note.into(),
            pid,
            ..crate::ledger::testing::record("t-1")
        }
    }

    #[test]
    fn rules() {
        let settings = WatchdogSettings::default();
        let now = Utc::now();
        let me = std::process::id();
        let dead = i32::MAX as u32 - 9;
        let file = tempfile::NamedTempFile::new().unwrap();
        let session = Some(file.path());

        assert_eq!(
            check(&task(me, TaskState::Running, 30, "", session), now, &settings, &AwakeClock::default()),
            None,
            "heartbeat is fresh"
        );
        assert!(matches!(
            check(&task(me, TaskState::Running, 400, "", session), now, &settings, &AwakeClock::default()),
            Some(Finding::Stalled { promised: false, .. })
        ));
        assert_eq!(
            check(&task(me, TaskState::Stalled, 4000, "", session), now, &settings, &AwakeClock::default()),
            None,
            "flagged once"
        );
        assert_eq!(
            check(&task(dead, TaskState::Done, 4000, "", session), now, &settings, &AwakeClock::default()),
            None
        );
        assert_eq!(
            check(&task(dead, TaskState::BlockedOnUser, 4000, "", session), now, &settings, &AwakeClock::default()),
            None
        );

        assert_eq!(
            check(&task(dead, TaskState::Running, 60, "", session), now, &settings, &AwakeClock::default()),
            None,
            "grace period"
        );
        assert_eq!(
            check(&task(dead, TaskState::Running, 200, "", session), now, &settings, &AwakeClock::default()),
            Some(Finding::Resume)
        );
        let mut dispatched = task(dead, TaskState::Running, 200, "", session);
        dispatched.dispatched_at = Some(Utc::now().to_rfc3339());
        assert_eq!(check(&dispatched, now, &settings, &AwakeClock::default()), None, "a resume is already on its way");
        let mut looping = task(dead, TaskState::Running, 200, "", session);
        looping.attempts = RESTART_LIMIT;
        assert!(
            matches!(check(&looping, now, &settings, &AwakeClock::default()), Some(Finding::GiveUp { reason }) if reason.contains("restart limit"))
        );
        assert!(matches!(
            check(&task(dead, TaskState::Running, 200, "", None), now, &settings, &AwakeClock::default()),
            Some(Finding::GiveUp { .. })
        ));
        assert!(matches!(
            check(&task(dead, TaskState::Running, 90_000, "", session), now, &settings, &AwakeClock::default()),
            Some(Finding::GiveUp { .. })
        ));

        // Sent back, a task is judged by what interrupted this round alone (decision D135).
        let mut sent_back = task(dead, TaskState::Running, 200, "", session);
        (sent_back.round, sent_back.attempts) = (1, RESTART_LIMIT - 2);
        assert_eq!(check(&sent_back, now, &settings, &AwakeClock::default()), Some(Finding::Resume));
        sent_back.attempts += 1;
        assert!(
            matches!(check(&sent_back, now, &settings, &AwakeClock::default()), Some(Finding::GiveUp { reason }) if reason.contains("interrupted 5 times")),
            "as many processes as a task never sent back"
        );

        let mut unstartable = task(dead, TaskState::Running, 900, "", session);
        unstartable.dispatches = DISPATCH_LIMIT;
        assert!(
            matches!(check(&unstartable, now, &settings, &AwakeClock::default()), Some(Finding::GiveUp { reason }) if reason.contains("did not start")),
            "a resume that cannot start is not dispatched forever"
        );

        // A promise without a way back: the user hears while its process lives, and it is
        // resumed (and held to its word) once the process is gone.
        let promised = task(me, TaskState::Running, 400, "Continuing: waiting on CI", session);
        assert!(matches!(
            check(&promised, now, &settings, &AwakeClock::default()),
            Some(Finding::Stalled { promised: true, .. })
        ));
        let orphaned = task(dead, TaskState::Running, 400, "Continuing: waiting on CI", session);
        assert_eq!(check(&orphaned, now, &settings, &AwakeClock::default()), Some(Finding::Resume));
        let manual = WatchdogSettings { resume: false, ..settings };
        assert!(matches!(
            check(&task(dead, TaskState::Running, 200, "", session), now, &manual, &AwakeClock::default()),
            Some(Finding::Stalled { .. })
        ));
    }

    /// Decision D143: a laptop that slept is not a task that hung. The clocks are made up, so the
    /// test waits for nothing: the watchdog looked a minute before the machine slept for an hour,
    /// and the task had beaten 20 s before it did.
    #[test]
    fn a_machine_that_slept_is_not_a_task_that_hung() {
        use std::time::{Duration, Instant};
        let settings = WatchdogSettings::default();
        let me = std::process::id();
        let dead = i32::MAX as u32 - 9;
        let file = tempfile::NamedTempFile::new().unwrap();
        let session = Some(file.path());
        let secs = chrono::Duration::seconds;
        let (wall, mono) = (Utc::now() - secs(7200), Instant::now());
        let beaten = |pid: u32| {
            let mut running = task(pid, TaskState::Running, 0, "", session);
            running.heartbeat_at = (wall + secs(40)).to_rfc3339();
            running
        };
        let mut awake = AwakeClock::default();
        awake.observe(wall, mono);
        // It woke, and the watchdog's own timer, which stood still with the task's, came first,
        // 5 s after the wake.
        let mut now = wall + secs(3665);
        awake.observe(now, mono + Duration::from_secs(65));
        assert_eq!(check(&beaten(me), now, &settings, &awake), None, "just woke: the task has its grace");
        assert!(
            matches!(
                check(&beaten(me), now, &settings, &AwakeClock::default()),
                Some(Finding::Stalled { silent_seconds: 3625, .. })
            ),
            "what the wall clock alone made of it"
        );
        // Past the grace, the hour asleep is still not silence.
        now += secs(100);
        awake.observe(now, mono + Duration::from_secs(165));
        assert!(awake.since_jump().unwrap() > WAKE_GRACE);
        assert_eq!(check(&beaten(me), now, &settings, &awake), None, "awake for 125 s of it");
        // A task silent for five minutes of the machine's awake time has stalled.
        now += secs(200);
        awake.observe(now, mono + Duration::from_secs(365));
        assert!(matches!(
            check(&beaten(me), now, &settings, &awake),
            Some(Finding::Stalled { silent_seconds: 325, promised: false })
        ));
        // A task whose process died is taken up again, slept or not.
        assert_eq!(check(&beaten(dead), now, &settings, &awake), Some(Finding::Resume));

        // A night of Power Naps, ten seconds awake every quarter of an hour, the watchdog
        // looking at each: the task is never found stalled.
        let mut naps = AwakeClock::default();
        naps.observe(wall, mono);
        let (mut w, mut m) = (wall + secs(60), mono + Duration::from_secs(60));
        for _ in 0..20 {
            w += secs(900 + 10);
            m += Duration::from_secs(10);
            naps.observe(w, m);
            assert_eq!(check(&beaten(me), w, &settings, &naps), None);
        }
    }

    fn schedule(id: &str, fired: usize, finished: bool) -> Schedule {
        Schedule {
            id: id.into(),
            trigger: crate::schedule::Trigger::At { at: "2099-01-01 09:00".into() },
            action: crate::schedule::Action::Prompt { text: "look again".into() },
            by: "Lucia".into(),
            cwd: "/".into(),
            remote: None,
            repeat: false,
            created: String::new(),
            last_fired: None,
            fired,
            observed: None,
            finished,
            goal: None,
            spawned_by_activation: None,
        }
    }

    /// Decision D150: one rule for a task that waits. A schedule it named that fired continued
    /// it, one still to fire keeps it waiting, and with none left to fire it is abandoned; an id
    /// that names no schedule (what an older ledger waited on) is none left to fire.
    #[test]
    fn a_waiting_task_is_judged_by_its_schedules() {
        let settings = WatchdogSettings::default();
        let dead = i32::MAX as u32 - 9;
        let mut waiting = task(dead, TaskState::Waiting, 90_000, "Continuing: back at 18:00", None);
        waiting.wake = vec!["s-1".into(), "s-2".into()];
        assert_eq!(
            check(&waiting, Utc::now(), &settings, &AwakeClock::default()),
            None,
            "no process and old: still not interrupted"
        );
        let (pending, cancelled) = (|id| schedule(id, 0, false), |id| schedule(id, 0, true));
        let fired = |id| schedule(id, 1, true);
        assert_eq!(check_waiting(&waiting, &[pending("s-1"), cancelled("s-2")]), None, "one way back is enough");
        assert_eq!(
            check_waiting(&waiting, &[cancelled("s-1"), fired("s-2")]),
            Some(Finding::Continued { schedule: "s-2".into() })
        );
        assert_eq!(
            check_waiting(&waiting, &[pending("s-1"), fired("s-2")]),
            Some(Finding::Continued { schedule: "s-2".into() }),
            "the first that fires brings the agent back"
        );
        // A schedule that repeats has fired and is not over: the work went on all the same.
        assert_eq!(
            check_waiting(&waiting, &[schedule("s-1", 3, false)]),
            Some(Finding::Continued { schedule: "s-1".into() })
        );
        assert_eq!(check_waiting(&waiting, &[cancelled("s-1"), cancelled("s-2")]), Some(Finding::Abandoned));
        assert_eq!(check_waiting(&waiting, &[]), Some(Finding::Abandoned), "no schedule by either id");
        assert_eq!(
            check_waiting(&waiting, &[pending("s-9"), fired("s-8")]),
            Some(Finding::Abandoned),
            "others' schedules"
        );
        let running = task(dead, TaskState::Running, 10, "", None);
        assert_eq!(check_waiting(&running, &[fired("s-1")]), None, "only waiting tasks");

        // What an older ledger waited on beside schedules (a specialist in the background, another
        // task, an approval) names no schedule: a schedule set beside it still brings the agent
        // back, and alone it is abandoned.
        waiting.wake = vec!["d-1".into(), "s-9".into()];
        assert_eq!(check_waiting(&waiting, &[pending("s-9")]), None);
        assert_eq!(check_waiting(&waiting, &[fired("s-9")]), Some(Finding::Continued { schedule: "s-9".into() }));
        waiting.wake = vec!["d-1".into(), "t-a".into(), "a1".into()];
        assert_eq!(check_waiting(&waiting, &[pending("s-9")]), Some(Finding::Abandoned));
        waiting.wake = Vec::new();
        assert_eq!(check_waiting(&waiting, &[pending("s-9")]), Some(Finding::Abandoned), "it named nothing");
    }
}
