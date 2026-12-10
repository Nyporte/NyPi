//! Runs the watchdog (nypi-core/src/watchdog.rs) and acts on what it finds: a stalled task is
//! marked and alerted, a task a dead process left is handed to the hub to be taken up again
//! (an order, jobs.rs), one that cannot be resumed is failed with an alert, and a task waiting
//! on a schedule is closed when the schedule fires or handed to the user when it is cancelled.
//! The watchdog is a module of the hub; the supervisor runs it while no daemon does. An
//! exclusive lock on `~/.nypi/run/watchdog.lock` lets one process act per round, so findings
//! are not reported twice when more than one hub is running. What it finds goes through the
//! outbox (decision D57), so it is never only printed, and names a task by its title
//! (`TaskRecord::title`), never by the text it was handed. Whoever runs the rounds keeps an
//! `AwakeClock` and looks at it before each, so a laptop that slept is not taken for a task that
//! hung (decision D143).

use std::sync::Arc;
use std::time::Duration;

use nypi_core::awake::AwakeClock;
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel, Inspector};
use nypi_core::ledger::{self, Ledger, LedgerEvent, RESTART_LIMIT, TaskRecord, TaskState, process_alive};
use nypi_core::schedule::ScheduleStore;
use nypi_core::watchdog::{Finding, Wake, WatchdogSettings, check, check_waiting};

use crate::jobs::{Jobs, Order};
use crate::notify::{self, Notice, Notifier};
use crate::scheduler::Round;

/// A round that takes longer than this is abandoned, releasing the lock: one stuck round must
/// not stop every other process from checking.
pub const ROUND_LIMIT: Duration = Duration::from_secs(120);

/// Check the ledger every `interval_seconds` in the background. Alerts go through the
/// Inspector, so the front end named by `shown_in` shows them (the Telegram bridge pushes them
/// to its chats), and through the outbox to the notifier's channels. Each round also sends
/// again what no channel took before.
pub fn spawn(
    paths: Paths,
    settings: WatchdogSettings,
    inspector: Arc<Inspector>,
    notifier: Option<Notifier>,
    shown_in: Option<&'static str>,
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
            let round =
                tokio::time::timeout(ROUND_LIMIT, run_once(&paths, &settings, &awake)).await.unwrap_or_default();
            for (level, message) in round.reports {
                inspector.alert(Alert::new(level, message.clone()));
                let notice = Notice { source: "watchdog", level, text: &message, task: None, shown_in };
                notify::post(&paths, notifier.as_ref(), notice).await;
            }
            for order in round.orders {
                jobs.take(order);
            }
            notify::flush(&paths, notifier.as_ref()).await;
        }
    }))
}

/// One round: act on every finding. Empty when another process holds the lock this round.
/// `awake` is the caller's clock, looked at just before (a one-off round's has seen no sleep).
pub async fn run_once(paths: &Paths, settings: &WatchdogSettings, awake: &AwakeClock) -> Round {
    let lock_path = paths.home.join("run").join("watchdog.lock");
    let Some(lock) = nypi_vault::round_lock::RoundLock::try_take(&lock_path) else {
        return Round::default();
    };
    let ledger = Ledger::new(paths.ledger());
    let now = chrono::Utc::now();
    let mut reports = Vec::new();
    let mut orders = Vec::new();
    // Read once, and only when a task waits on a schedule.
    let mut schedules = None;
    let tasks = ledger.load();
    for task in tasks.values() {
        let finding = if task.state == TaskState::Waiting {
            let all = schedules.get_or_insert_with(|| ScheduleStore::new(paths.schedules()).load_all());
            // What a line names exactly is read as named (decision D79); a plain id is a
            // schedule's, or a background specialist's of a ledger written before decision D129.
            let named = task.waits.as_ref().map(|predicate| predicate.tokens()).unwrap_or_default();
            let wake = |id: &String| {
                let token = named.iter().find(|token| token.id() == id).cloned();
                match token.unwrap_or_else(|| nypi_core::ledger::WaitToken::of(id)) {
                    // No process runs background delegations any more (decision D129).
                    nypi_core::ledger::WaitToken::Delegation(_) => Wake::Gone,
                    nypi_core::ledger::WaitToken::Schedule(id) => Wake::of(all.iter().find(|s| s.id == id)),
                    nypi_core::ledger::WaitToken::Task(id) => match tasks.get(&id).map(|other| other.state) {
                        Some(TaskState::Done) => Wake::Fired,
                        Some(state) if !state.is_terminal() => Wake::Pending,
                        // Failed, cancelled, or never recorded: it will not come through.
                        _ => Wake::Gone,
                    },
                    // An approval is asked by a live process; with that process gone, nobody
                    // can answer it any more.
                    nypi_core::ledger::WaitToken::Approval(_) => {
                        if process_alive(task.pid) {
                            Wake::Pending
                        } else {
                            Wake::Gone
                        }
                    }
                }
            };
            let wakes: Vec<Wake> = task.wake.iter().map(wake).collect();
            check_waiting(task, &wakes)
        } else {
            check(task, now, settings, awake)
        };
        let Some(finding) = finding else { continue };
        if matches!(finding, Finding::Resume) {
            orders.push(Order::Resume(Box::new(task.clone())));
        }
        match act(&ledger, task, finding) {
            Ok(Some(report)) => reports.push(report),
            Ok(None) => {}
            Err(error) => {
                reports.push((AlertLevel::Error, format!("Watchdog could not handle task {}: {error:#}", task.id)))
            }
        }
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
    Ok(Some(match finding {
        Finding::Continued { schedule } => {
            // The work went on as a task of its own (the schedule's, or the review of the
            // specialist's report), which reports for itself.
            let note = match nypi_core::ledger::Awaited::of(&schedule) {
                nypi_core::ledger::Awaited::Delegation(_) => {
                    format!("continued when its specialists reported ({schedule})")
                }
                nypi_core::ledger::Awaited::Schedule(_) => format!("continued by schedule {schedule}, which fired"),
            };
            ledger.append(&state(TaskState::Done, note))?;
            return Ok(None);
        }
        Finding::Abandoned
            if task
                .wake
                .iter()
                .all(|id| matches!(nypi_core::ledger::Awaited::of(id), nypi_core::ledger::Awaited::Delegation(_))) =>
        {
            ledger.append(&state(
                TaskState::BlockedOnUser,
                "NyPi stopped before its specialist's report was reviewed".to_string(),
            ))?;
            (
                AlertLevel::Warning,
                format!(
                    "Blocked: task {} handed work to a specialist in the background ({}) and waited for the report, \
                     but NyPi stopped before Lucia reviewed it, so nothing will bring it back. Goal: {goal}. The \
                     specialist's own task is in nypi tasks --all; ask Lucia to look at its result, or close this \
                     with nypi tasks cancel {}.",
                    task.id,
                    task.note.trim_start_matches("Continuing:").trim(),
                    task.id
                ),
            )
        }
        Finding::Abandoned => {
            let waited_on = task.wake.join(", ");
            ledger.append(&state(
                TaskState::BlockedOnUser,
                format!("its way back (schedule {waited_on}) was cancelled before it fired"),
            ))?;
            (
                AlertLevel::Warning,
                format!(
                    "Blocked: task {} said it would continue ({}) and waited on schedule {waited_on}, which was \
                     cancelled before it fired, so nothing will bring it back. Goal: {goal}. Ask Lucia to pick it up, \
                     or close it with nypi tasks cancel {}.",
                    task.id,
                    task.note.trim_start_matches("Continuing:").trim(),
                    task.id
                ),
            )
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
            ledger.append(&state(TaskState::Stalled, note))?;
            (AlertLevel::Warning, message)
        }
        Finding::Resume => {
            // Recorded before it is handed over: a resume that never starts is counted, and
            // after three the task fails instead of being dispatched for ever.
            ledger.append(&LedgerEvent::Dispatched { task: task.id.clone(), at: ledger::now() })?;
            (
                AlertLevel::Warning,
                format!(
                    "Continuing: task {} was interrupted (its process died), so it is being taken up again in the \
                     background (attempt {}/{RESTART_LIMIT}). Goal: {goal}.",
                    task.id,
                    task.attempt() + 1
                ),
            )
        }
        Finding::GiveUp { reason } => {
            ledger.append(&state(TaskState::Failed, reason.clone()))?;
            (
                AlertLevel::Error,
                format!("Failed: task {} was {reason}. Goal: {goal}. Start it again if it still matters.", task.id),
            )
        }
    }))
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

    /// A task that waits on a join of tasks goes on once every one of them came through, and
    /// a race left by a ledger from before decision D129 is read as one.
    #[tokio::test]
    async fn a_join_of_tasks_is_waited_through_and_an_old_race_reads_as_one() {
        use nypi_core::ledger::{WaitPredicate, WaitToken};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let me = std::process::id();
        let dead = i32::MAX as u32 - 7;
        let (first, second) = (add(&ledger, me, 0, None), add(&ledger, me, 0, None));
        let parent = add(&ledger, dead, 1, None);
        let tokens: Vec<WaitToken> = [&first, &second].map(|task| WaitToken::Task(task.clone())).to_vec();
        ledger
            .append(&LedgerEvent::Waiting {
                task: parent.clone(),
                at: ledger::now(),
                schedules: tokens.iter().map(|token| token.id().to_string()).collect(),
                note: "Continuing: two parts are being done".into(),
                on: Some(WaitPredicate::AllOf { tokens }),
            })
            .unwrap();
        let end = |task: &TaskId, state| {
            ledger.append(&LedgerEvent::State { task: task.clone(), at: ledger::now(), state, note: String::new() })
        };
        let settings = WatchdogSettings::default();
        end(&first, TaskState::Done).unwrap();
        run_once(&paths, &settings, &AwakeClock::default()).await;
        assert_eq!(ledger.get(&parent).unwrap().state, TaskState::Waiting, "one of two is not through");
        end(&second, TaskState::Done).unwrap();
        run_once(&paths, &settings, &AwakeClock::default()).await;
        assert_eq!(ledger.get(&parent).unwrap().state, TaskState::Done);

        // An old line's race of background delegations: nobody runs them now.
        let old = add(&ledger, dead, 1, None);
        let line = format!(
            r#"{{"event":"waiting","task":"{}","at":"{}","schedules":["d-1","d-2"],"note":"Continuing: racing","on":{{"type":"anyOf","tokens":[{{"kind":"delegation","id":"d-1"}},{{"kind":"delegation","id":"d-2"}}]}}}}"#,
            old.0,
            ledger::now()
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(paths.ledger()).unwrap();
        std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
        drop(file);
        assert_eq!(ledger.get(&old).unwrap().state, TaskState::Waiting, "the old line reads");
        let reports = run_once(&paths, &settings, &AwakeClock::default()).await.reports;
        assert!(reports.iter().any(|(_, m)| m.contains(&old.0) && m.starts_with("Blocked:")), "{reports:?}");
        assert_eq!(ledger.get(&old).unwrap().state, TaskState::BlockedOnUser);
    }

    #[tokio::test]
    async fn stalls_fails_and_takes_turns() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let hung = add(&ledger, std::process::id(), 10, None);
        let lost = add(&ledger, i32::MAX as u32 - 3, 10, None);
        let settings = WatchdogSettings::default();

        let reports = run_once(&paths, &settings, &AwakeClock::default()).await.reports;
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
            run_once(&paths, &settings, &AwakeClock::default()).await.reports.is_empty(),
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
            run_once(&paths, &manual, &AwakeClock::default()).await.reports.is_empty(),
            "another round holds the lock"
        );
        drop(held);
        let reports = run_once(&paths, &manual, &AwakeClock::default()).await.reports;
        assert!(reports.iter().any(|(_, m)| m.contains(&waiting.0)), "{reports:?}");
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

        let reports = run_once(&paths, &WatchdogSettings::default(), &AwakeClock::default()).await.reports;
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
        assert!(run_once(&paths, &settings, &awake).await.reports.is_empty(), "it woke: the task has its grace");
        assert_eq!(ledger.get(&live).unwrap().state, TaskState::Running);

        let lost = add(&ledger, i32::MAX as u32 - 3, 10, None);
        let reports = run_once(&paths, &settings, &awake).await.reports;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].1.contains(&lost.0) && reports[0].1.contains("not saved"), "{reports:?}");

        // Awake all along: ten minutes of silence is a stall.
        let reports = run_once(&paths, &settings, &AwakeClock::default()).await.reports;
        assert!(reports.iter().any(|(_, m)| m.contains(&live.0) && m.contains("has stalled")), "{reports:?}");
    }

    #[tokio::test]
    async fn a_waiting_task_ends_when_its_schedule_fires_and_goes_to_the_user_when_it_is_cancelled() {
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
                on: None,
            };
            ledger.append(&waiting).unwrap();
            (task, schedule)
        };
        let (pending, _) = wait("Continuing: back when the build ends");
        let (fired, fired_schedule) = wait("Continuing: back at nine");
        let (cancelled, cancelled_schedule) = wait("Continuing: back after the review");
        let settings = WatchdogSettings::default();
        assert!(
            run_once(&paths, &settings, &AwakeClock::default()).await.reports.is_empty(),
            "every schedule is pending: the scheduler owns it"
        );

        let schedule = store.get(&fired_schedule).unwrap();
        store.record_fired(&Firing { schedule, observed: None, at: chrono::Utc::now() }).unwrap();
        let gone = ScheduleEvent::Cancelled { id: cancelled_schedule.clone(), at: ledger::now(), by: "user".into() };
        store.append(&gone).unwrap();
        let reports = run_once(&paths, &settings, &AwakeClock::default()).await.reports;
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
            run_once(&paths, &settings, &AwakeClock::default()).await.reports.is_empty(),
            "each finding is reported once"
        );
    }

    /// A task of a ledger from before decision D129 that waits on a specialist working in the
    /// background goes to the user: no process runs one any more.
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
            on: None,
        };
        ledger.append(&waiting).unwrap();
        let settings = WatchdogSettings::default();
        let reports = run_once(&paths, &settings, &AwakeClock::default()).await.reports;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].1.starts_with("Blocked:") && reports[0].1.contains(&task.0), "{reports:?}");
        assert_eq!(ledger.get(&task).unwrap().state, TaskState::BlockedOnUser);
        assert!(run_once(&paths, &settings, &AwakeClock::default()).await.reports.is_empty(), "said once");
    }
}
