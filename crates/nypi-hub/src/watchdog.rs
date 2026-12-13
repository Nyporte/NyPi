//! Runs the watchdog (nypi-core/src/watchdog.rs) and acts on what it finds: a stalled task is
//! marked and alerted, a task a dead process left is handed to the hub to be taken up again
//! (an order, jobs.rs), one that cannot be resumed is failed with an alert, and a task waiting
//! on a schedule is closed when the Principal accepts its prompt or handed to the user when it is cancelled.
//! The watchdog is a module of the hub; the supervisor runs it while no hub does, and then leaves
//! an interrupted task to the hub that comes back, which alone takes work up (decision D153). A
//! hub may start at any moment beside the supervisor's round (the daemon, or a terminal holding
//! the hub), so an exclusive lock on `~/.nypi/run/watchdog.lock` lets one process act per round
//! and a finding is not reported twice. What it finds goes through the
//! outbox (decision D57), so it is never only printed, and names a task by its title
//! (`TaskRecord::title`), never by the text it was handed. Whoever runs the rounds keeps an
//! `AwakeClock` and looks at it before each, so a laptop that slept is not taken for a task that
//! hung (decision D143).

use std::sync::Arc;
use std::time::Duration;

use nypi_core::awake::AwakeClock;
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel, Inspector};
use nypi_core::ledger::{self, Ledger, LedgerEvent, RESTART_LIMIT, TaskRecord, TaskState};
use nypi_core::schedule::ScheduleStore;
use nypi_core::watchdog::{Finding, WatchdogSettings, check, check_waiting};

use crate::jobs::{Jobs, Order};
use crate::notify::{self, Notice, Notifier};
use crate::scheduler::Round;

/// A round that takes longer than this is abandoned, releasing the lock: one stuck round must
/// not stop every other process from checking.
pub const ROUND_LIMIT: Duration = Duration::from_secs(120);

/// Check the ledger every `interval_seconds` in the background, as the hub's module. Alerts go
/// through the Inspector, so the interfaces show them, and through the outbox to the notifier's
/// channels; interrupted tasks are handed to `jobs`. Each round also sends again what no channel
/// took before.
pub fn spawn(
    paths: Paths,
    settings: WatchdogSettings,
    inspector: Arc<Inspector>,
    notifier: Option<Notifier>,
    jobs: Jobs,
) -> Option<tokio::task::JoinHandle<()>> {
    if !settings.enabled {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(settings.interval_seconds.max(5)));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut awake = AwakeClock::default();
        loop {
            interval.tick().await;
            awake.observe(chrono::Utc::now(), std::time::Instant::now());
            let round = run_once(&paths, &settings, &awake, Resumes::Here);
            let round = tokio::time::timeout(ROUND_LIMIT, round).await.unwrap_or_default();
            for (level, message) in round.reports {
                inspector.alert(Alert::new(level, message.clone()));
                let notice = Notice { source: "watchdog", level, text: &message, task: None, shown_in: None };
                notify::post(&paths, notifier.as_ref(), notice).await;
            }
            for order in round.orders {
                jobs.take(order);
            }
            notify::flush(&paths, notifier.as_ref()).await;
        }
    }))
}

/// Who takes up a task a dead process left (decision D153).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resumes {
    /// The hub doing the round: it is handed over as an order.
    Here,
    /// The hub, once it is back: the supervisor's round leaves it as it is, untold.
    Hub,
}

/// One round: act on every finding. Empty when another process holds the lock this round.
/// `awake` is the caller's clock, looked at just before.
pub async fn run_once(paths: &Paths, settings: &WatchdogSettings, awake: &AwakeClock, resumes: Resumes) -> Round {
    let lock_path = paths.home.join("run").join("watchdog.lock");
    let Some(lock) = nypi_vault::round_lock::RoundLock::try_take(&lock_path) else {
        return Round::default();
    };
    let ledger = Ledger::new(paths.ledger());
    let now = chrono::Utc::now();
    let mut reports = Vec::new();
    let mut orders = Vec::new();
    // A cached task may already have ended. Only a readable ledger authorizes recovery.
    let tasks = match ledger.try_snapshot() {
        Ok(tasks) => tasks,
        Err(error) => {
            reports.push((AlertLevel::Error, format!("Watchdog could not read the task ledger: {error}")));
            return Round { reports, orders };
        }
    };
    // Read once when the first task waits. Other findings can proceed during a schedule outage.
    let schedules = std::cell::OnceCell::new();
    for task in tasks.values() {
        let finding = if task.state == TaskState::Waiting {
            let Ok(all) = schedules.get_or_init(|| ScheduleStore::new(paths.schedules()).try_load_all()) else {
                continue;
            };
            check_waiting(task, all)
        } else {
            check(task, now, settings, awake)
        };
        let Some(finding) = finding else { continue };
        let resume = matches!(finding, Finding::Resume);
        if resume && resumes == Resumes::Hub {
            continue;
        }
        match act(&ledger, task, finding) {
            Ok(Some(report)) => {
                // The worker may start as soon as the order is handed off. Persist its dispatch first.
                if resume {
                    orders.push(Order::Resume(Box::new(task.clone())));
                }
                reports.push(report);
            }
            Ok(None) => {}
            Err(error) => {
                reports.push((AlertLevel::Error, format!("Watchdog could not handle task {}: {error:#}", task.id)))
            }
        }
    }
    if let Some(Err(error)) = schedules.into_inner() {
        reports.push((AlertLevel::Error, format!("Watchdog could not read the schedules for waiting tasks: {error}")));
    }
    drop(lock);
    Round { reports, orders }
}

/// How an alert names a task: its title (decision D116), the Principal's or the one made of its
/// text past any preamble the harness put before it, on one line and at most `TITLE_CHARS`
/// characters (cut at a character, never inside one).
fn alert_title(task: &TaskRecord) -> String {
    const TITLE_CHARS: usize = 160;
    let title = task.title().split_whitespace().collect::<Vec<_>>().join(" ");
    match title.char_indices().nth(TITLE_CHARS) {
        Some((at, _)) => format!("{}…", &title[..at]),
        None => title,
    }
}

/// Record a finding in the ledger, and return what to tell the user, if anything.
fn act(ledger: &Ledger, task: &TaskRecord, finding: Finding) -> anyhow::Result<Option<(AlertLevel, String)>> {
    let goal = alert_title(task);
    let state = |state, note: String| LedgerEvent::State { task: task.id.clone(), at: ledger::now(), state, note };
    let (event, report) = match finding {
        Finding::Continued { schedule } => {
            // Chat reports what the Principal does with the follow-up.
            let note = format!("continued by schedule {schedule}, whose prompt the Principal accepted");
            (state(TaskState::Done, note), None)
        }
        Finding::Abandoned => {
            let waited_on = task.wake.join(", ");
            let note = format!("its way back (schedule {waited_on}) cannot hand off a follow-up prompt");
            let report = (
                AlertLevel::Warning,
                format!(
                    "Blocked: task {} said it would continue ({}) and waited on schedule {waited_on}, which can no longer hand off a \
                     follow-up prompt. Goal: {goal}. Ask Lucia to pick it up, or \
                     close it with nypi tasks cancel {}.",
                    task.id,
                    task.note.trim_start_matches("Continuing:").trim(),
                    task.id
                ),
            );
            (state(TaskState::BlockedOnUser, note), Some(report))
        }
        Finding::Stalled { silent_seconds, promised } => {
            let minutes = (silent_seconds / 60).max(1);
            let (note, message) = if promised {
                (
                    format!("said it would continue, then nothing ran for {minutes} min"),
                    format!(
                        "Blocked: task {} said it would continue ({}), but nothing has run for {minutes} min. Goal: {goal}. \
                         Ask Lucia to pick it up, or close it with nypi tasks cancel {}.",
                        task.id,
                        task.note.trim_start_matches("Continuing:").trim(),
                        task.id
                    ),
                )
            } else {
                (
                    format!("no heartbeat for {minutes} min"),
                    format!(
                        "Task {} has stalled: its process (pid {}) has written nothing for {minutes} min and may be hung. \
                         Goal: {goal}. It recovers on its own if it was only slow; otherwise abort it and it resumes.",
                        task.id, task.pid
                    ),
                )
            };
            (state(TaskState::Stalled, note), Some((AlertLevel::Warning, message)))
        }
        Finding::Resume => {
            // Record each dispatch before the order leaves the watchdog.
            let event = LedgerEvent::Dispatched { task: task.id.clone(), at: ledger::now() };
            let report = (
                AlertLevel::Warning,
                format!(
                    "Continuing: task {} was interrupted (its process died), so it is being taken up again in the \
                     background (attempt {}/{RESTART_LIMIT}). Goal: {goal}.",
                    task.id,
                    task.attempt() + 1
                ),
            );
            (event, Some(report))
        }
        Finding::GiveUp { reason } => {
            let message =
                format!("Failed: task {} was {reason}. Goal: {goal}. Start it again if it still matters.", task.id);
            (state(TaskState::Failed, reason), Some((AlertLevel::Error, message)))
        }
    };
    // A cancellation, fresh heartbeat or send-back can win while this round inspects other tasks.
    if ledger.append_when(event, |current| current == task)? { Ok(report) } else { Ok(None) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_core::ledger::{TaskId, new_task_id};

    fn add(ledger: &Ledger, pid: u32, minutes_ago: i64, session: Option<std::path::PathBuf>) -> TaskId {
        added(ledger, pid, minutes_ago, session, "build the report")
    }

    fn add_with_goal(ledger: &Ledger, pid: u32, minutes_ago: i64, goal: &str) -> TaskId {
        added(ledger, pid, minutes_ago, None, goal)
    }

    fn added(ledger: &Ledger, pid: u32, minutes_ago: i64, session: Option<std::path::PathBuf>, goal: &str) -> TaskId {
        let at = (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago)).to_rfc3339();
        let task = new_task_id();
        ledger
            .append(&LedgerEvent::Created {
                task: task.clone(),
                at: at.clone(),
                goal: goal.into(),
                prompt: goal.into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "s".into(),
                session_path: session,
                cwd: "/".into(),
                remote: None,
                pid,
                pulse: None,
            })
            .unwrap();
        ledger
            .append(&LedgerEvent::State { task: task.clone(), at, state: TaskState::Running, note: String::new() })
            .unwrap();
        task
    }

    /// A cancellation that arrives after the scan wins over every stale finding, including
    /// a resume that would otherwise send another worker order.
    #[test]
    fn a_watchdog_finding_cannot_reopen_or_redispatch_cancelled_work() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let dead = i32::MAX as u32 - 6;
        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        // An alive, silent worker stalls; a dead worker can resume only if its session exists.
        for (pid, session) in [(std::process::id(), None), (dead, None), (dead, Some(session))] {
            let task = add(&ledger, pid, 10, session);
            let before = ledger.get(&task).unwrap();
            let finding = check(&before, chrono::Utc::now(), &WatchdogSettings::default(), &AwakeClock::default())
                .expect("the unchanged task would trigger a watchdog action");
            ledger
                .append(&LedgerEvent::State {
                    task: task.clone(),
                    at: ledger::now(),
                    state: TaskState::Cancelled,
                    note: "cancelled by the user".into(),
                })
                .unwrap();
            assert!(act(&ledger, &before, finding).unwrap().is_none());
            let after = ledger.get(&task).unwrap();
            assert_eq!(after.state, TaskState::Cancelled);
            assert_eq!(after.dispatches, 0);
        }
    }

    /// The watchdog's write is a compare-and-set on the whole record it judged: a concurrent
    /// settlement (`Done`), a process taking the task over (`Resumed`, a new pid), or a fresh
    /// `Heartbeat` changes the record, so a stale `Stalled`, `Resume` (`Dispatched`), or
    /// `GiveUp` (`Failed`) finding writes nothing and asks for no order.
    #[test]
    fn concurrent_progress_defeats_every_stale_watchdog_write() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let dead = i32::MAX as u32 - 8;
        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        let settings = WatchdogSettings::default();
        type Expected = fn(&Finding) -> bool;
        let kinds: [(u32, Option<std::path::PathBuf>, Expected); 3] = [
            (std::process::id(), None, |f| matches!(f, Finding::Stalled { .. })),
            (dead, Some(session.clone()), |f| matches!(f, Finding::Resume)),
            (dead, None, |f| matches!(f, Finding::GiveUp { .. })),
        ];
        type Race = fn(&TaskId) -> LedgerEvent;
        let races: [(&str, Race, TaskState); 3] = [
            (
                "done",
                |task| LedgerEvent::State {
                    task: task.clone(),
                    at: ledger::now(),
                    state: TaskState::Done,
                    note: "finished".into(),
                },
                TaskState::Done,
            ),
            (
                "resumed",
                |task| LedgerEvent::Resumed {
                    task: task.clone(),
                    at: ledger::now(),
                    pid: std::process::id(),
                    pulse: None,
                },
                TaskState::Running,
            ),
            ("heartbeat", |task| LedgerEvent::Heartbeat { task: task.clone(), at: ledger::now() }, TaskState::Running),
        ];
        for (pid, session, expected) in &kinds {
            for (name, race, state) in &races {
                let task = add(&ledger, *pid, 10, session.clone());
                let before = ledger.get(&task).unwrap();
                let finding = check(&before, chrono::Utc::now(), &settings, &AwakeClock::default())
                    .expect("the unchanged task would trigger a watchdog action");
                assert!(expected(&finding), "{finding:?}");
                ledger.append(&race(&task)).unwrap();
                let raced = ledger.get(&task).unwrap();
                assert_ne!(raced, before, "{name}: the race changed the record");
                assert!(act(&ledger, &before, finding).unwrap().is_none(), "{name} lost to a stale finding");
                let after = ledger.get(&task).unwrap();
                assert_eq!(after, raced, "{name}: the stale write left no trace");
                assert_eq!(after.state, *state, "{name}");
                assert_eq!(after.dispatches, 0, "{name}: no dispatch was counted");
            }
        }
    }

    /// Persist before order: when the `Dispatched` write fails after the snapshot was read, the
    /// round reports the failure and hands over no `Order::Resume`, so `DISPATCH_LIMIT` cannot be
    /// bypassed by a worker started from an unrecorded dispatch.
    #[tokio::test]
    async fn a_failed_dispatch_write_hands_over_no_resume_order() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        let task = add(&ledger, i32::MAX as u32 - 9, 10, Some(session));
        // Readable, so the snapshot succeeds; not writable, so the dispatch cannot be recorded.
        std::fs::set_permissions(paths.ledger(), std::fs::Permissions::from_mode(0o400)).unwrap();
        let before = ledger.try_snapshot().unwrap()[&task].clone();
        assert!(act(&ledger, &before, Finding::Resume).is_err(), "the write failed loudly");
        let settings = WatchdogSettings::default();
        let round = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await;
        assert!(round.orders.is_empty(), "an unrecorded dispatch started a worker: {:?}", round.orders);
        assert!(round.reports.iter().any(|(level, m)| *level == AlertLevel::Error && m.contains(&task.0)));
        std::fs::set_permissions(paths.ledger(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(ledger.get(&task).unwrap().dispatches, 0);
        let round = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await;
        assert_eq!(round.orders.len(), 1, "once writable, the dispatch is recorded and ordered");
        assert_eq!(ledger.get(&task).unwrap().dispatches, 1);
    }

    /// A storage outage cannot turn a waiting task into a request for the user. Other tasks
    /// can still be inspected, and the first readable round decides the wait from its receipt.
    #[tokio::test]
    async fn unreadable_schedules_leave_waiting_tasks_for_the_next_round() {
        use nypi_core::schedule::{Action, Firing, Trigger};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let saved = home.path().join("saved-schedules");
        let store = ScheduleStore::new(saved.clone());
        let schedule = store
            .add(
                Trigger::Every { minutes: 15 },
                Action::Prompt { text: "check progress".into() },
                "user",
                home.path(),
                true,
            )
            .unwrap();
        let occurrence = store
            .record_fired(&Firing { schedule: store.get(&schedule).unwrap(), at: chrono::Utc::now(), observed: None })
            .unwrap()
            .unwrap();
        store.accept(&schedule, occurrence).unwrap();
        let waiting = add(&ledger, std::process::id(), 1, None);
        ledger
            .append(&LedgerEvent::Waiting {
                task: waiting.clone(),
                at: ledger::now(),
                schedules: vec![schedule],
                note: "follow up".into(),
            })
            .unwrap();
        let other = add(&ledger, std::process::id(), 10, None);
        std::fs::create_dir_all(paths.schedules()).unwrap();
        let settings = WatchdogSettings::default();
        let clock = AwakeClock::default();
        let failed = run_once(&paths, &settings, &clock, Resumes::Here).await;
        assert_eq!(ledger.get(&waiting).unwrap().state, TaskState::Waiting);
        assert_eq!(ledger.get(&other).unwrap().state, TaskState::Stalled);
        assert!(failed.reports.iter().any(|(level, _)| *level == AlertLevel::Error));
        std::fs::remove_dir(paths.schedules()).unwrap();
        std::fs::rename(saved, paths.schedules()).unwrap();
        run_once(&paths, &settings, &clock, Resumes::Here).await;
        assert_eq!(ledger.get(&waiting).unwrap().state, TaskState::Done);
    }

    /// A previously cached interrupted task cannot authorize a resume while the ledger is
    /// unreadable. Repairing the file lets exactly one dispatch through on subsequent rounds.
    #[tokio::test]
    async fn unreadable_ledger_cannot_dispatch_from_a_cached_record() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        let task = add(&ledger, i32::MAX as u32 - 5, 10, Some(session));
        assert!(ledger.try_snapshot().unwrap().contains_key(&task));
        let saved = home.path().join("saved-ledger");
        std::fs::rename(paths.ledger(), &saved).unwrap();
        std::fs::create_dir(paths.ledger()).unwrap();
        let settings = WatchdogSettings::default();
        let clock = AwakeClock::default();
        let failed = run_once(&paths, &settings, &clock, Resumes::Here).await;
        assert!(failed.orders.is_empty(), "a failed journal read dispatched a worker");
        assert!(failed.reports.iter().any(|(level, _)| *level == AlertLevel::Error));
        std::fs::remove_dir(paths.ledger()).unwrap();
        std::fs::rename(saved, paths.ledger()).unwrap();
        let recovered = run_once(&paths, &settings, &clock, Resumes::Here).await;
        assert_eq!(recovered.orders.len(), 1);
        assert_eq!(ledger.get(&task).unwrap().dispatches, 1);
        assert!(run_once(&paths, &settings, &clock, Resumes::Here).await.orders.is_empty());
    }

    /// Decision D150: a `Waiting` line of an older ledger that names more than schedules (a join
    /// of tasks, a race of specialists in the background, each with its predicate in `on`) still
    /// reads, and is judged by the one rule: none of what it names is a schedule left to fire, so
    /// it goes to the user, once.
    #[tokio::test]
    async fn an_older_ledgers_wait_on_more_than_schedules_reads_and_goes_to_the_user() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let me = std::process::id();
        let dead = i32::MAX as u32 - 7;
        let (first, second) = (add(&ledger, me, 0, None), add(&ledger, me, 0, None));
        let joined = add(&ledger, dead, 1, None);
        let raced = add(&ledger, dead, 1, None);
        let older = [
            format!(
                r#"{{"event":"waiting","task":"{}","at":"{}","schedules":["{}","{}"],"note":"Continuing: two parts are being done","on":{{"type":"allOf","tokens":[{{"kind":"task","id":"{}"}},{{"kind":"task","id":"{}"}}]}}}}"#,
                joined.0,
                ledger::now(),
                first.0,
                second.0,
                first.0,
                second.0
            ),
            format!(
                r#"{{"event":"waiting","task":"{}","at":"{}","schedules":["d-1","d-2"],"note":"Continuing: racing","on":{{"type":"anyOf","tokens":[{{"kind":"delegation","id":"d-1"}},{{"kind":"delegation","id":"d-2"}}]}}}}"#,
                raced.0,
                ledger::now()
            ),
        ];
        let mut file = std::fs::OpenOptions::new().append(true).open(paths.ledger()).unwrap();
        for line in older {
            std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
        }
        drop(file);
        for task in [&joined, &raced] {
            assert_eq!(ledger.get(task).unwrap().state, TaskState::Waiting, "the old line reads");
        }
        assert_eq!(ledger.get(&joined).unwrap().wake, [first.0.clone(), second.0.clone()]);

        let settings = WatchdogSettings::default();
        let reports = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports;
        assert_eq!(reports.len(), 2, "{reports:?}");
        for task in [&joined, &raced] {
            assert!(reports.iter().any(|(_, m)| m.contains(&task.0) && m.starts_with("Blocked:")), "{reports:?}");
            assert_eq!(ledger.get(task).unwrap().state, TaskState::BlockedOnUser);
        }
        assert!(
            run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "said once"
        );
    }

    #[tokio::test]
    async fn stalls_fails_and_takes_turns() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let hung = add(&ledger, std::process::id(), 10, None);
        let lost = add(&ledger, i32::MAX as u32 - 3, 10, None);
        let settings = WatchdogSettings::default();

        let reports = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports;
        assert_eq!(reports.len(), 2, "{reports:?}");
        assert!(reports.iter().any(|(_, m)| m.contains(&hung.0) && m.contains("stalled")));
        assert!(
            reports
                .iter()
                .any(|(level, m)| *level == AlertLevel::Error && m.contains(&lost.0) && m.contains("not saved"))
        );
        assert_eq!(ledger.get(&hung).unwrap().state, TaskState::Stalled);
        assert_eq!(ledger.get(&lost).unwrap().state, TaskState::Failed);
        assert!(
            run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "each finding is reported once"
        );

        // Life after a stall puts the task back to running.
        ledger.append(&LedgerEvent::Heartbeat { task: hung.clone(), at: ledger::now() }).unwrap();
        assert_eq!(ledger.get(&hung).unwrap().state, TaskState::Running);

        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        let waiting = add(&ledger, i32::MAX as u32 - 4, 10, Some(session));
        let manual = WatchdogSettings { resume: false, ..settings.clone() };
        let held = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/watchdog.lock")).unwrap();
        assert!(
            run_once(&paths, &manual, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "another round holds the lock"
        );
        drop(held);
        let reports = run_once(&paths, &manual, &AwakeClock::default(), Resumes::Here).await.reports;
        assert!(reports.iter().any(|(_, m)| m.contains(&waiting.0)), "{reports:?}");
    }

    /// Decision D153: an interrupted task is the hub's to take up. The supervisor's round, while
    /// no hub runs, leaves it as it is and says nothing; the hub's round hands it over.
    #[tokio::test]
    async fn only_the_hub_takes_up_an_interrupted_task() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let session = home.path().join("session.jsonl");
        std::fs::write(&session, "").unwrap();
        let left = add(&ledger, i32::MAX as u32 - 5, 10, Some(session));
        let settings = WatchdogSettings::default();
        let round = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Hub).await;
        assert!(round.reports.is_empty() && round.orders.is_empty(), "{:?}", round.reports);
        assert_eq!(ledger.get(&left).unwrap().dispatches, 0, "not counted as a resume");
        let round = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await;
        assert!(matches!(round.orders.as_slice(), [Order::Resume(task)] if task.id == left), "{:?}", round.orders);
    }

    /// Decision D143: an alert names a task by its title, never by the coding agent's preamble
    /// its text begins with; the Principal's title wins when there is one, and a long one is cut
    /// at a character.
    #[tokio::test]
    async fn alerts_name_a_task_by_its_title_not_its_preamble() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let framed = "You are carrying out a task for the user on behalf of NyPi, the user's own agent. NyPi \
                      handed this task to you, watches what you do, and reviews your report.\n\nTopic: Fix the \
                      login redirect\n\nThe page loops after sign-in.";
        let hung = add_with_goal(&ledger, std::process::id(), 10, framed);
        let lost = add_with_goal(&ledger, i32::MAX as u32 - 3, 10, framed);
        let titled = add_with_goal(&ledger, i32::MAX as u32 - 4, 10, framed);
        ledger
            .append(&LedgerEvent::Titled { task: titled.clone(), at: ledger::now(), title: "Login loop fix".into() })
            .unwrap();
        let wide = add_with_goal(&ledger, i32::MAX as u32 - 5, 10, "x");
        let long: String = "长".repeat(200);
        ledger.append(&LedgerEvent::Titled { task: wide.clone(), at: ledger::now(), title: long }).unwrap();

        let reports =
            run_once(&paths, &WatchdogSettings::default(), &AwakeClock::default(), Resumes::Here).await.reports;
        assert_eq!(reports.len(), 4, "{reports:?}");
        let said = |task: &TaskId| reports.iter().find(|(_, m)| m.contains(&task.0)).unwrap().1.clone();
        for task in [&hung, &lost] {
            let message = said(task);
            assert!(message.contains("Goal: Fix the login redirect."), "{message}");
            assert!(!message.contains("You are carrying out"), "{message}");
        }
        assert!(said(&titled).contains("Goal: Login loop fix."), "{}", said(&titled));
        let cut = said(&wide);
        let named = cut.split("Goal: ").nth(1).unwrap().split('.').next().unwrap();
        assert!(named.chars().count() <= 161 && named.ends_with('…'), "{named}");
    }

    /// Decision D143: a running task is not found stalled because the laptop slept. The hub's
    /// clock just saw a ten-minute sleep: nothing is said. Once the task has been silent for the
    /// stall time awake, it is. A dead process's task is taken up whatever the clock saw.
    #[tokio::test]
    async fn a_wake_is_not_a_stall() {
        use std::time::Instant;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let live = add(&ledger, std::process::id(), 10, None);
        let settings = WatchdogSettings::default();
        let (wall, mono) = (chrono::Utc::now(), Instant::now());
        let mut awake = AwakeClock::default();
        awake.observe(wall - chrono::Duration::seconds(605), mono);
        awake.observe(wall, mono + Duration::from_secs(5));
        assert!(
            run_once(&paths, &settings, &awake, Resumes::Here).await.reports.is_empty(),
            "it woke: the task has its grace"
        );
        assert_eq!(ledger.get(&live).unwrap().state, TaskState::Running);

        let lost = add(&ledger, i32::MAX as u32 - 3, 10, None);
        let reports = run_once(&paths, &settings, &awake, Resumes::Here).await.reports;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].1.contains(&lost.0) && reports[0].1.contains("not saved"), "{reports:?}");

        // Awake all along: ten minutes of silence is a stall.
        let reports = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports;
        assert!(reports.iter().any(|(_, m)| m.contains(&live.0) && m.contains("has stalled")), "{reports:?}");
    }

    #[tokio::test]
    async fn a_waiting_task_ends_on_prompt_acceptance_or_alerts_when_cancelled() {
        use nypi_core::schedule::{Action, Firing, ScheduleEvent, Trigger};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let store = ScheduleStore::new(paths.schedules());
        let dead = i32::MAX as u32 - 5;
        let wait = |note: &str| {
            let action = Action::Prompt { text: "check the build".into() };
            let schedule =
                store.add(Trigger::At { at: "2099-01-01 09:00".into() }, action, "Lucia", home.path(), false).unwrap();
            let task = add(&ledger, dead, 600, None);
            let waiting = LedgerEvent::Waiting {
                task: task.clone(),
                at: ledger::now(),
                schedules: vec![schedule.clone()],
                note: note.into(),
            };
            ledger.append(&waiting).unwrap();
            (task, schedule)
        };
        let (pending, _) = wait("Continuing: back when the build ends");
        let (fired, fired_schedule) = wait("Continuing: back at nine");
        let (cancelled, cancelled_schedule) = wait("Continuing: back after the review");
        let settings = WatchdogSettings::default();
        assert!(
            run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "every schedule is pending: the scheduler owns it"
        );

        // A stale finding from before a send-back cannot settle the next round.
        let (reopened, _) = wait("Continuing: first round");
        let stale = ledger.get(&reopened).unwrap();
        ledger
            .append(&LedgerEvent::Reopened {
                task: reopened.clone(),
                at: ledger::now(),
                round: 1,
                prompt: "second round".into(),
                pid: std::process::id(),
                pulse: None,
            })
            .unwrap();
        ledger
            .append(&LedgerEvent::Waiting {
                task: reopened.clone(),
                at: ledger::now(),
                schedules: stale.wake.clone(),
                note: "second round".into(),
            })
            .unwrap();
        assert!(act(&ledger, &stale, Finding::Abandoned).unwrap().is_none());
        assert!(act(&ledger, &stale, Finding::Continued { schedule: stale.wake[0].clone() }).unwrap().is_none());
        assert_eq!(ledger.get(&reopened).unwrap().state, TaskState::Waiting);

        let schedule = store.get(&fired_schedule).unwrap();
        let occurrence =
            store.record_fired(&Firing { schedule, observed: None, at: chrono::Utc::now() }).unwrap().unwrap();
        run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await;
        assert_eq!(ledger.get(&fired).unwrap().state, TaskState::Waiting, "trigger persisted, still owed");
        store.accept(&fired_schedule, occurrence).unwrap();
        let gone = ScheduleEvent::Cancelled { id: cancelled_schedule.clone(), at: ledger::now(), by: "user".into() };
        store.append(&gone).unwrap();
        let reports = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports;
        assert_eq!(
            reports.len(),
            1,
            "a fired schedule reports for itself; a cancelled one needs the user: {reports:?}"
        );
        assert!(reports[0].1.starts_with("Blocked:") && reports[0].1.contains(&cancelled.0), "{reports:?}");
        assert!(reports[0].1.contains("back after the review") && reports[0].1.contains(&cancelled_schedule));
        assert_eq!(ledger.get(&pending).unwrap().state, TaskState::Waiting);
        let done = ledger.get(&fired).unwrap();
        assert_eq!(done.state, TaskState::Done);
        assert!(done.note.contains(&fired_schedule), "{}", done.note);
        assert_eq!(ledger.get(&cancelled).unwrap().state, TaskState::BlockedOnUser);
        assert!(
            run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "each finding is reported once"
        );
    }

    /// A task of a ledger from before decision D129 that waits on a specialist working in the
    /// background goes to the user: its id names no schedule, so nothing is left to fire.
    #[tokio::test]
    async fn a_task_waiting_on_a_background_specialist_goes_to_the_user() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let task = add(&ledger, std::process::id(), 1, None);
        let waiting = LedgerEvent::Waiting {
            task: task.clone(),
            at: ledger::now(),
            schedules: vec!["d-builder".into()],
            note: "Continuing: the builder is building the site".into(),
        };
        ledger.append(&waiting).unwrap();
        let settings = WatchdogSettings::default();
        let reports = run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].1.starts_with("Blocked:") && reports[0].1.contains(&task.0), "{reports:?}");
        assert_eq!(ledger.get(&task).unwrap().state, TaskState::BlockedOnUser);
        assert!(
            run_once(&paths, &settings, &AwakeClock::default(), Resumes::Here).await.reports.is_empty(),
            "said once"
        );
    }
}
