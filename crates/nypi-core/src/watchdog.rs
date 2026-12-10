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

/// What became of something a waiting task counts on (decisions D59 and D79).
pub use crate::ledger::Wake;

impl Wake {
    pub fn of(schedule: Option<&crate::schedule::Schedule>) -> Self {
        match schedule {
            Some(schedule) if schedule.fired > 0 => Wake::Fired,
            Some(schedule) if !schedule.finished => Wake::Pending,
            _ => Wake::Gone,
        }
    }
}

/// What to do about a task that waits, given what became of each wake (in the order of
/// `task.wake`). A schedule that fired brings the agent back at once. A join (decision D75) is
/// through waiting when every one of its tokens has come through, not at the first. While one is
/// pending, nothing: the scheduler owns the next step. Specialists that worked in the background
/// (ledgers written before decision D129) are read as a join of their own.
pub fn check_waiting(task: &TaskRecord, wakes: &[Wake]) -> Option<Finding> {
    if task.state != TaskState::Waiting {
        return None;
    }
    // A line that says exactly what it waits on is judged by that (decision D79).
    if let Some(predicate) = &task.waits {
        let state = |token: &crate::ledger::WaitToken| {
            let at = task.wake.iter().position(|id| id == token.id());
            at.and_then(|at| wakes.get(at)).copied().unwrap_or(Wake::Gone)
        };
        let ids = |tokens: &[crate::ledger::WaitToken]| {
            tokens.iter().map(|token| token.id().to_string()).collect::<Vec<_>>().join(", ")
        };
        return match predicate.judge(state) {
            crate::ledger::Waited::Pending => None,
            crate::ledger::Waited::Abandoned => Some(Finding::Abandoned),
            crate::ledger::Waited::Met { by } => Some(Finding::Continued { schedule: ids(&by) }),
        };
    }
    let mut delegations = Vec::new();
    for (id, wake) in task.wake.iter().zip(wakes) {
        match crate::ledger::Awaited::of(id) {
            crate::ledger::Awaited::Schedule(_) if *wake == Wake::Fired => {
                return Some(Finding::Continued { schedule: id.clone() });
            }
            crate::ledger::Awaited::Schedule(_) => {}
            crate::ledger::Awaited::Delegation(_) => delegations.push((id, *wake)),
        }
    }
    if !delegations.is_empty() && delegations.iter().all(|(_, wake)| *wake == Wake::Fired) {
        let reported: Vec<&str> = delegations.iter().map(|(id, _)| id.as_str()).collect();
        return Some(Finding::Continued { schedule: reported.join(", ") });
    }
    (!wakes.contains(&Wake::Pending)).then_some(Finding::Abandoned)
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
    let promised = task.note.starts_with("Continuing");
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
        assert_eq!(check_waiting(&waiting, &[Wake::Pending, Wake::Gone]), None, "one way back is enough");
        assert_eq!(
            check_waiting(&waiting, &[Wake::Gone, Wake::Fired]),
            Some(Finding::Continued { schedule: "s-2".into() })
        );
        assert_eq!(check_waiting(&waiting, &[Wake::Gone, Wake::Gone]), Some(Finding::Abandoned));
        let running = task(dead, TaskState::Running, 10, "", None);
        assert_eq!(check_waiting(&running, &[]), None, "only waiting tasks");

        // Several specialists at work: through waiting when all have reported, not at the first.
        waiting.wake = vec!["d-1".into(), "d-2".into()];
        assert_eq!(check_waiting(&waiting, &[Wake::Fired, Wake::Pending]), None, "one still works");
        assert_eq!(
            check_waiting(&waiting, &[Wake::Fired, Wake::Fired]),
            Some(Finding::Continued { schedule: "d-1, d-2".into() })
        );
        assert_eq!(check_waiting(&waiting, &[Wake::Fired, Wake::Gone]), Some(Finding::Abandoned), "one never will");
        // A schedule set beside them still brings the agent back on its own.
        waiting.wake = vec!["d-1".into(), "s-9".into()];
        assert_eq!(
            check_waiting(&waiting, &[Wake::Pending, Wake::Fired]),
            Some(Finding::Continued { schedule: "s-9".into() })
        );
    }

    #[test]
    fn a_task_that_says_what_it_waits_on_is_judged_by_that() {
        use crate::ledger::{TaskId, WaitPredicate, WaitToken, Waited};
        let dead = i32::MAX as u32 - 9;
        let mut waiting = task(dead, TaskState::Waiting, 60, "Continuing: three probes are out", None);
        let probes = [WaitToken::Task(TaskId("t-a".into())), WaitToken::Task(TaskId("t-b".into()))];
        waiting.wake = vec!["t-a".into(), "t-b".into()];

        // A join: every one, and one that never will ends the wait.
        waiting.waits = Some(WaitPredicate::AllOf { tokens: probes.to_vec() });
        assert_eq!(check_waiting(&waiting, &[Wake::Fired, Wake::Pending]), None);
        assert_eq!(
            check_waiting(&waiting, &[Wake::Fired, Wake::Fired]),
            Some(Finding::Continued { schedule: "t-a, t-b".into() })
        );
        assert_eq!(check_waiting(&waiting, &[Wake::Fired, Wake::Gone]), Some(Finding::Abandoned));

        // Plain wake ids become a predicate where one says the same: a schedule, a join of
        // specialists. A mixed list keeps the older rule.
        assert_eq!(WaitPredicate::of_wakes(&["s-1".into()]), Some(WaitPredicate::Schedule { id: "s-1".into() }));
        assert_eq!(
            WaitPredicate::of_wakes(&["d-1".into(), "d-2".into()]),
            Some(WaitPredicate::AllOf {
                tokens: vec![WaitToken::Delegation("d-1".into()), WaitToken::Delegation("d-2".into())]
            })
        );
        assert_eq!(WaitPredicate::of_wakes(&["d-1".into(), "s-9".into()]), None);
        assert_eq!(WaitPredicate::of_wakes(&[]), None);
        let approval = WaitPredicate::Approval { id: "a1".into() };
        assert_eq!(approval.judge(|_| Wake::Pending), Waited::Pending);
        // A race of background delegations from before decision D129 reads as a join: none of
        // them can come through now, and the wait ends with nothing.
        let line = r#"{"type":"anyOf","tokens":[{"kind":"delegation","id":"d-1"},{"kind":"delegation","id":"d-2"}]}"#;
        let legacy: WaitPredicate = serde_json::from_str(line).unwrap();
        assert!(matches!(&legacy, WaitPredicate::AllOf { tokens } if tokens.len() == 2));
        assert_eq!(legacy.judge(|_| Wake::Gone), Waited::Abandoned);
    }
}
