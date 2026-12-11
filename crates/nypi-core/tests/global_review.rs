//! The Global Duty Review as the Principal runs it (decisions D145, D146), with scripted models
//! and the test clock: no test waits, the clock is moved. A process that just started reviews ten
//! quiet minutes later and never at once; while nothing runs a review is followed by the next ten
//! minutes on, whatever it did; work that never stops is reviewed every hour while it goes on,
//! and ten minutes after it stops; no count of the day's reviews or tokens holds one back; the
//! switch is followed as the settings change, with no restart; there is one review at a time,
//! behind whatever else wakes the Principal; a hub on its way to another machine starts none; one
//! Principal of a home reviews by the clocks; and what a review opens with is put together once,
//! when it starts, each thing in one place (decision D149).

use std::sync::Arc;
use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatOptions};
use nypi_core::config::{Paths, Settings};
use nypi_core::global_review::{LOOK_EVERY, PERIODIC, QUIET};
use nypi_core::principal::{DecisionJournal, Trigger, activation_lines};
use nypi_core::review_log::{Outcome, Pass, PassKind, PassLog, Why};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;
use tokio::sync::Notify;

const SECOND: Duration = Duration::from_secs(1);

/// A home with `settings`, and a runtime in it whose worker answers with `worker`.
fn started(
    settings: serde_json::Value,
    worker: &FauxProvider,
) -> (tempfile::TempDir, tempfile::TempDir, Paths, Runtime) {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), settings.to_string()).unwrap();
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    (home, work, paths, runtime)
}

fn options(chat: &FauxProvider, principal: &FauxProvider) -> ChatOptions {
    ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat.stream_fn()),
        principal_stream_fn: Some(principal.stream_fn()),
        reads: None,
    }
}

fn said(message: &Message) -> Option<String> {
    match message {
        Message::User(user) => Some(text_of(&user.content)),
        _ => None,
    }
}

/// What woke the Principal, without the radar and the pack above it.
fn opened(ctx: &Context) -> String {
    let opening = ctx.messages.iter().find_map(said).unwrap_or_default();
    nypi_core::principal::activation_text(&opening).to_string()
}

/// Everything the activation was opened with, the radar included.
fn opening(ctx: &Context) -> String {
    ctx.messages.iter().find_map(said).unwrap_or_default()
}

fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

/// Move the clock on by `time`.
async fn pass(time: Duration) {
    tokio::time::sleep(time).await;
}

/// Let what is under way get on until `done`, with the clock moved by a few seconds at most.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

/// Move the clock on a second at a time until `done`, and say how long that took: for what is
/// timed from the moment the last thing was seen.
async fn waited(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let from = tokio::time::Instant::now();
    while !done() {
        assert!(from.elapsed() <= limit, "{what} did not happen within {limit:?}");
        tokio::time::sleep(SECOND).await;
    }
    from.elapsed()
}

/// The reviews recorded so far: why each ran and what it came to.
fn reviews(paths: &Paths) -> Vec<(Why, Outcome)> {
    PassLog::new(paths.dmn_passes()).load().iter().map(|pass| (pass.why, pass.outcome)).collect()
}

/// How many Global Duty Reviews the model was asked for.
fn asked(model: &FauxProvider) -> usize {
    model.requests().iter().filter(|ctx| opened(ctx).starts_with("[Global Duty Review")).count()
}

/// A process that just started never reviews at once: ten quiet minutes later. A review that
/// did nothing is followed ten minutes on like any other (decision D146): the quiet clock never
/// rests and never falls back to the hour, and each review reads the goals as they are then.
#[tokio::test(start_paused = true)]
async fn a_fresh_start_waits_ten_minutes_and_a_review_that_did_nothing_is_followed_ten_minutes_on() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    assert!(Settings::load(&paths, &paths.home).unwrap().global_review.enabled, "on unless turned off");
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();

    pass(QUIET - SECOND).await;
    assert!(reviews(&paths).is_empty() && principal_model.requests().is_empty(), "nothing before ten minutes");
    pass(SECOND * 2).await;
    until("the first review", || reviews(&paths).len() == 1).await;
    assert_eq!(reviews(&paths), [(Why::Quiet, Outcome::Nothing)]);
    let first = &principal_model.requests()[0];
    assert!(
        opened(first).starts_with("[Global Duty Review (work has been quiet for ten minutes). There is no message"),
        "{}",
        opened(first)
    );
    // What it opens with is the radar and its pack; the message itself carries no state.
    assert!(opened(first).contains("your duties.]\n\nLook over your duties"), "{}", opened(first));
    assert!(opening(first).contains("### reviews · the reviews before this one"), "{}", opening(first));
    let pass_kept = PassLog::new(paths.dmn_passes()).load().pop().unwrap();
    assert_eq!(pass_kept.kind, PassKind::GlobalReview);
    // It is the Principal's P2 activation, in its index and its journal like any other, and the
    // pass says which one it was.
    let lines = activation_lines(&paths);
    assert!(lines.iter().any(|line| line.kind == "idle" && line.state == "finished"), "{lines:?}");
    assert!(pass_kept.activation.is_some_and(|id| lines.iter().any(|line| line.id == id)), "{lines:?}");
    let decisions = DecisionJournal::new(&paths).load();
    assert_eq!((decisions.len(), decisions[0].priority.as_str()), (1, "P2 Idle"));
    assert_eq!(decisions[0].topic, "Global Duty Review (work went quiet)");

    // It did nothing, and nothing changes: the next one comes ten minutes after it all the same.
    pass(QUIET - SECOND * 10).await;
    assert_eq!(asked(&principal_model), 1, "ten minutes after the last one, not sooner");
    waited("the second review", SECOND * 30, || reviews(&paths).len() == 2).await;
    assert_eq!(reviews(&paths)[1], (Why::Quiet, Outcome::Nothing));
    let second = principal_model.requests().pop().unwrap();
    assert!(opened(&second).starts_with("[Global Duty Review (work has been quiet for ten minutes)."));
    // The pack says what the one before came to.
    assert!(
        opening(&second).contains("1 so far today.") || opening(&second).contains("The last one ("),
        "{}",
        opening(&second)
    );

    // And so on while nothing runs: ten minutes after each, never put off to the hour.
    let slack = SECOND * 3;
    for count in 3..=7 {
        let took = waited("the next review", QUIET + slack, || reviews(&paths).len() == count).await;
        assert!(took >= QUIET - slack, "review {count} came {took:?} after the one before it");
    }
    assert!(reviews(&paths).iter().all(|review| *review == (Why::Quiet, Outcome::Nothing)), "{:?}", reviews(&paths));
    assert_eq!(asked(&principal_model), 7);

    // The user edits goals.md in their editor: the next review reads it as it is.
    std::fs::write(paths.goals(), "# Goals\n\n## Short term\n- [ ] g-1 Ship the release\n").unwrap();
    waited("the review after the change", QUIET + slack, || reviews(&paths).len() == 8).await;
    assert_eq!(reviews(&paths)[7], (Why::Quiet, Outcome::Nothing));
    let after = opening(&principal_model.requests().pop().unwrap());
    assert_eq!(after.matches("g-1 Ship the release").count(), 1, "on the radar, and nowhere else: {after}");
}

/// The switch is followed with no restart (decision D145): off, nothing ever runs; turned on
/// through the settings (as the board's toggle does), the clocks start from that moment; turned
/// off again, nothing more; and a change another program made to the file is seen at a look.
#[tokio::test(start_paused = true)]
async fn the_switch_is_followed_without_a_restart() {
    let nobody = FauxProvider::new(vec![]);
    let off = json!({ "sandbox": "off", "globalReview": { "enabled": false } });
    let (_home, _work, paths, runtime) = started(off, &nobody);
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();
    let switch = |enabled: bool| {
        Settings::update_global_section(&paths, "globalReview", |section| {
            section.insert("enabled".into(), json!(enabled));
        })
        .unwrap()
    };

    pass(PERIODIC * 3).await;
    assert!(principal_model.requests().is_empty() && reviews(&paths).is_empty(), "off is off");

    // On: not at once, though the process has run for hours, and ten minutes from the switch.
    switch(true);
    pass(QUIET - SECOND).await;
    assert!(principal_model.requests().is_empty(), "turning it on starts the clocks; it does not fire them");
    pass(SECOND * 2).await;
    until("the review after it was turned on", || reviews(&paths).len() == 1).await;
    assert_eq!(reviews(&paths), [(Why::Quiet, Outcome::Nothing)]);

    // Off again, before the next one: it never comes.
    pass(QUIET / 2).await;
    switch(false);
    pass(PERIODIC * 2).await;
    assert_eq!(asked(&principal_model), 1);

    // Another program writes the file (an editor): seen at the next look, with no signal.
    std::fs::write(paths.settings(), json!({ "sandbox": "off", "globalReview": { "enabled": true } }).to_string())
        .unwrap();
    pass(QUIET - SECOND).await;
    assert_eq!(asked(&principal_model), 1);
    pass(LOOK_EVERY + SECOND * 2).await;
    until("the review after the file was edited", || reviews(&paths).len() == 2).await;
}

/// The blind spot the older engines had (decision D145): a task that works for hours is looked
/// at every hour while it works, with the task on the review's radar; nothing comes by the quiet
/// clock meanwhile; and when it stops at last, the next review comes ten minutes after that.
#[tokio::test(start_paused = true)]
async fn work_that_never_stops_is_reviewed_hourly_and_ten_minutes_after_it_stops() {
    let hold = Arc::new(Notify::new());
    let worker = FauxProvider::answering({
        let hold = hold.clone();
        move |_| {
            Some(FauxResponse {
                steps: vec![FauxStep::Hold(hold.clone()), FauxStep::Text("Counted them.\n\nDone: three files.".into())],
                stop_reason: StopReason::Stop,
                error: None,
            })
        }
    });
    // A run that only waits is not stopped for its silence here: the test's task is at work.
    let settings = json!({ "sandbox": "off", "stuckMinutes": 0, "chat": { "review": "always" } });
    let (_home, _work, paths, runtime) = started(settings, &worker);
    let principal_model = FauxProvider::answering(|ctx| {
        let woke = opened(ctx);
        Some(if woke.starts_with("[Global Duty Review") {
            FauxResponse::text("NOTHING")
        } else if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if woke.starts_with("[A task settled") {
            FauxResponse::tool_call(
                "p2",
                "conclude_activation",
                json!({ "disposition": "noted_only", "reason": "the count is kept for later" }),
            )
        } else {
            FauxResponse::tool_call("p1", "start_task", json!({ "topic": "Count the files" }))
        })
    });
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("Hi.")));
    let (chat, _events) = chat::start(runtime, options(&chat_model, &principal_model)).unwrap();
    let principal = chat.principal().clone();
    principal.wake(Trigger::user_signal(
        "Count the files",
        "normal",
        "User: Count the files".into(),
        String::new(),
        None,
    ));
    until("the task works", || chat.pool().running() == 1).await;

    // Forty minutes of work: the quiet clock has nothing to say while a task runs.
    pass(QUIET * 4).await;
    assert_eq!(asked(&principal_model), 0, "no review by the quiet clock while work goes on");
    // An hour from the start: the review comes anyway, and sees the task at work.
    pass(PERIODIC - QUIET * 4 + SECOND * 5).await;
    until("the hourly review", || reviews(&paths).len() == 1).await;
    assert_eq!(reviews(&paths), [(Why::Periodic, Outcome::Nothing)]);
    assert_eq!(chat.pool().running(), 1, "the task went on working beside the review");
    let hourly = principal_model.requests().pop().unwrap();
    assert!(opened(&hourly).starts_with("[Global Duty Review (an hour has passed since the last review)."));
    assert!(
        opening(&hourly).contains("### Tasks") && opening(&hourly).contains("Count the files"),
        "{}",
        opening(&hourly)
    );
    // And an hour after that one, with the task still at it.
    pass(PERIODIC - SECOND * 10).await;
    assert_eq!(asked(&principal_model), 1);
    pass(SECOND * 20).await;
    until("the second hourly review", || reviews(&paths).len() == 2).await;
    assert_eq!(reviews(&paths)[1], (Why::Periodic, Outcome::Nothing));

    // The task ends. Its own review is the Principal's P1, and is no Global Duty Review.
    hold.notify_one();
    until("the task settled and was reviewed", || {
        chat.pool().running() == 0
            && DecisionJournal::new(&paths).load().iter().any(|d| d.trigger_kind == "taskSettled")
    })
    .await;
    pass(QUIET - SECOND * 10).await;
    assert_eq!(asked(&principal_model), 2, "ten minutes after work stops, not sooner");
    pass(SECOND * 20).await;
    until("the review after work went quiet", || reviews(&paths).len() == 3).await;
    assert_eq!(reviews(&paths)[2], (Why::Quiet, Outcome::Nothing));
}

/// One review at a time (decision D145), and it gives way: one asked for by hand while another
/// runs is let go and not run twice; the user's request suspends a review under way and goes
/// first; and the next review comes ten quiet minutes after it ended, as after any other.
#[tokio::test(start_paused = true)]
async fn one_review_at_a_time_and_the_user_goes_first() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    let hold = Arc::new(Notify::new());
    let principal_model = FauxProvider::answering({
        let hold = hold.clone();
        move |ctx| {
            let woke = opened(ctx);
            let reviewing = woke.starts_with("[Global Duty Review");
            Some(if after_a_tool(ctx) {
                FauxResponse::text("Told the user.")
            } else if reviewing && woke.contains("asked for by hand") {
                // The first one, asked for by hand: held until the test lets it go, then it acts.
                FauxResponse {
                    steps: vec![
                        FauxStep::Hold(hold.clone()),
                        FauxStep::ToolCall {
                            id: "p1".into(),
                            name: "stimulate_chat".into(),
                            arguments: json!({ "kind": "result", "headline": "The draft is ready",
                                               "must_convey": ["The release notes are drafted."] }),
                        },
                    ],
                    stop_reason: StopReason::ToolUse,
                    error: None,
                }
            } else if reviewing {
                FauxResponse::text("NOTHING")
            } else {
                FauxResponse::text("Answered the user.")
            })
        }
    });
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("The draft is ready.")));
    let (chat, _events) = chat::start(runtime, options(&chat_model, &principal_model)).unwrap();
    let principal = chat.principal().clone();
    let by_hand = || Trigger::Idle { why: Why::Manual.word().into(), digest: String::new() };

    let first = principal.wake(by_hand());
    until("the review runs", || principal.status().active.is_some_and(|active| active.id == first)).await;
    assert!(principal.reviewing());
    // A second one asked for meanwhile is let go, and says so.
    let second = principal.wake(by_hand());
    until("the second is let go", || {
        activation_lines(&paths).iter().any(|line| line.id == second && line.state == "finished")
    })
    .await;
    let dropped = activation_lines(&paths).into_iter().find(|line| line.id == second && line.state == "finished");
    assert_eq!(dropped.unwrap().summary, "dropped: a Global Duty Review is already under way");
    assert!(principal.status().queued.is_empty());

    // The user's request suspends it, and is decided first.
    let users =
        principal.wake(Trigger::user_signal("What is the time?", "normal", "User: time?".into(), String::new(), None));
    until("the user's is decided", || DecisionJournal::new(&paths).load().iter().any(|d| d.activation_id == users))
        .await;
    assert!(reviews(&paths).is_empty(), "the review has not ended yet");
    // While it waits suspended, the clocks start no other, however long that takes.
    pass(PERIODIC * 2).await;
    assert_eq!(asked(&principal_model), 2, "the one review, asked for again when it resumed");

    hold.notify_one();
    until("the review ended", || reviews(&paths).len() == 1).await;
    assert_eq!(reviews(&paths), [(Why::Manual, Outcome::Note)], "it acted: the user was told");
    let kept = PassLog::new(paths.dmn_passes()).load().pop().unwrap();
    assert_eq!(kept.note.as_deref(), Some("The draft is ready"), "what the user heard, so it is not said twice");
    let order: Vec<String> = DecisionJournal::new(&paths).load().into_iter().map(|d| d.activation_id).collect();
    assert_eq!(order, [users, first], "the user's first");

    // The next one comes ten minutes after it ended, however long it had been held.
    pass(QUIET - SECOND * 10).await;
    assert_eq!(reviews(&paths).len(), 1);
    pass(SECOND * 20).await;
    until("the review ten minutes on", || reviews(&paths).len() == 2).await;
    assert_eq!(reviews(&paths)[1], (Why::Quiet, Outcome::Nothing));
}

/// No count of the day holds a review back (decision D146): with far more reviews and tokens
/// already in today's log than any day's limit once allowed, the clocks start the next one ten
/// quiet minutes on, and the one after it.
#[tokio::test(start_paused = true)]
async fn no_count_of_the_days_reviews_or_tokens_holds_one_back() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    let log = PassLog::new(paths.dmn_passes());
    let spent = 200;
    for _ in 0..spent {
        log.append(&Pass { tokens: 50_000, ..Pass::now(Why::Quiet, Outcome::Note) }).unwrap();
    }
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();

    pass(QUIET + SECOND).await;
    until("the review after a full day's worth", || log.load().len() == spent + 1).await;
    assert_eq!(log.load().pop().map(|pass| (pass.why, pass.outcome)), Some((Why::Quiet, Outcome::Nothing)));
    pass(QUIET + SECOND * 10).await;
    until("and the one after it", || log.load().len() == spent + 2).await;
    assert_eq!(asked(&principal_model), 2);
}

/// One Principal of a home reviews by the clocks (decision D145). A terminal's own session beside
/// the hub has a Principal too: while another process holds the home's reviews it starts none,
/// however long it is quiet, though one asked for by hand still runs there; and once that process
/// is gone it takes them over as a start, ten quiet minutes from when it saw so.
#[tokio::test(start_paused = true)]
async fn one_principal_of_a_home_reviews_by_the_clocks() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    // The hub's process, as this one sees it: the round lock of the home's reviews is taken.
    let hubs = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run").join("review.lock")).unwrap();
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();

    pass(PERIODIC * 3).await;
    assert!(principal_model.requests().is_empty() && reviews(&paths).is_empty(), "the reviews are the hub's");

    chat.principal().wake(Trigger::Idle { why: Why::Manual.word().into(), digest: String::new() });
    until("the review asked for", || reviews(&paths).len() == 1).await;
    assert_eq!(reviews(&paths), [(Why::Manual, Outcome::Nothing)]);
    pass(PERIODIC * 2).await;
    assert_eq!(asked(&principal_model), 1, "and the clocks stay the hub's after it");

    // The hub's process ends: seen at the next look, and it is a start, not a review at once.
    drop(hubs);
    pass(QUIET - SECOND).await;
    assert_eq!(asked(&principal_model), 1, "taking the reviews over is a start");
    pass(LOOK_EVERY + SECOND * 2).await;
    until("the review after taking them over", || reviews(&paths).len() == 2).await;
    assert_eq!(reviews(&paths)[1], (Why::Quiet, Outcome::Nothing));
    // They are this Principal's from now on.
    assert!(nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run").join("review.lock")).is_none());
}

/// A hub on its way to another machine (decision D95) starts no review of its own from the moment
/// the move begins: what runs is given time to end, and the hub that takes over reviews by its
/// own clocks.
#[tokio::test(start_paused = true)]
async fn a_hub_being_moved_starts_no_review() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, mut runtime) = started(json!({ "sandbox": "off" }), &nobody);
    let moving = nypi_core::runtime::HandingOver::default();
    runtime.share_handover(moving.clone());
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();
    pass(QUIET + SECOND).await;
    until("the first review", || reviews(&paths).len() == 1).await;

    moving.begin();
    assert!(moving.has_begun() && !moving.is_on(), "begun, and its work not stopped yet");
    pass(PERIODIC * 3).await;
    assert_eq!(asked(&principal_model), 1, "nothing new is started once the move began");
    assert_eq!(reviews(&paths).len(), 1);
}

/// What a home that has been lived in holds for a review to open on: three goals (one due soon
/// with a blocked item in its plan, one with a plan, one with neither), a schedule that fires
/// within two days and one far off, three notes in the vault's inbox, a memory of each kind a
/// review reads and one it does not, tasks that settled, a lesson from a reflection, and the
/// reviews before this one.
struct Lived {
    goals: Vec<String>,
    near: String,
    far: String,
}

const INBOX_NOTES: [&str; 3] = ["261201-0900-shared-article.md", "261202-1200-meeting-notes.md", "261203-0800-idea.md"];
const SETTLED: [&str; 3] = ["t-draft01", "t-docs02", "t-sign03"];

fn lived_in(paths: &Paths) -> Lived {
    use nypi_core::goals::{Change, GoalsFile, Term};
    use nypi_core::ledger::{Ledger, LedgerEvent, TaskId, TaskState};
    use nypi_core::memory::{MemoryKind, MemoryStore, NewMemory};
    use nypi_core::schedule::{Action, ScheduleStore, Trigger as When};
    use nypi_vault::vault::{Vault, WriteMode};

    let now = chrono::Utc::now();
    let goals = GoalsFile::new(paths.goals());
    let due = (chrono::Local::now().date_naive() + chrono::Days::new(5)).format("%Y-%m-%d").to_string();
    let release = goals
        .add(
            Term::Short,
            "Ship the 2.0 release",
            &Change { due: Some(due), vault: Some("10-projects/release".into()), ..Default::default() },
            "test",
        )
        .unwrap();
    let talk = goals
        .add(
            Term::Medium,
            "Prepare the conference talk",
            &Change { vault: Some("10-projects/talk".into()), ..Default::default() },
            "test",
        )
        .unwrap();
    let japanese = goals.add(Term::Long, "Learn Japanese", &Change::default(), "test").unwrap();

    let vault = Vault::open(&paths.vault()).unwrap();
    let write = |path: &str, text: &str| vault.write(path, text, WriteMode::Replace).unwrap();
    write(
        "10-projects/release/plan.md",
        "## Workstreams & Milestones\n- [x] freeze the API\n- [~] write the release notes\n\
         - [!] sign the binaries (needs the user's key)\n- [ ] publish\n",
    );
    write("10-projects/talk/plan.md", "## Workstreams & Milestones\n- [x] pick the topic\n- [ ] outline the demo\n");
    for note in INBOX_NOTES {
        write(&format!("00-inbox/{note}"), "A note nobody filed yet.");
    }

    let schedules = ScheduleStore::new(paths.schedules());
    let cwd = std::path::Path::new("/");
    let check = Action::Prompt { text: "Check the nightly build and say what broke".into() };
    let near = schedules.add(When::Every { minutes: 720 }, check, "user", cwd, true).unwrap();
    let renew = Action::Notify { text: "Renew the domain".into() };
    let in_ten_days = (now + chrono::Duration::days(10)).to_rfc3339();
    let far = schedules.add(When::At { at: in_ten_days }, renew, "user", cwd, false).unwrap();

    let memories = MemoryStore::new(paths.memory());
    for (kind, text) in [
        (MemoryKind::Commitment, "Promised the user a draft of the release notes before the release."),
        (MemoryKind::Event, "The user presents at the conference in the spring."),
        (MemoryKind::Decision, "The 2.0 release ships without the plugin API."),
        (MemoryKind::Fact, "The user's editor is set to four spaces."),
    ] {
        memories.add(NewMemory { text: text.into(), kind, importance: 0.6, ..Default::default() }).unwrap();
    }

    let ledger = Ledger::new(paths.ledger());
    let task = |id: &str, hours_ago: i64, goal: &str, state: TaskState, note: &str, serves: Option<&str>| {
        let at = (now - chrono::Duration::hours(hours_ago)).to_rfc3339();
        let id = TaskId(id.into());
        let created = LedgerEvent::Created {
            task: id.clone(),
            at: at.clone(),
            goal: goal.into(),
            prompt: goal.into(),
            owner: "lucia".into(),
            origin: "principal".into(),
            parent: None,
            session_id: "s".into(),
            session_path: None,
            cwd: "/".into(),
            remote: None,
            pid: 1,
            pulse: None,
        };
        ledger.append(&created).unwrap();
        if let Some(goal) = serves {
            let campaign = LedgerEvent::Campaign {
                task: id.clone(),
                at: at.clone(),
                goal: Some(goal.into()),
                activation: None,
                trace_id: None,
                review_policy: Default::default(),
            };
            ledger.append(&campaign).unwrap();
        }
        ledger.append(&LedgerEvent::State { task: id, at, state, note: note.into() }).unwrap();
    };
    task(
        SETTLED[0],
        50,
        "Draft the release notes",
        TaskState::Done,
        "Done: the draft is in its report.",
        Some(&release),
    );
    task(SETTLED[1], 26, "Rebuild the docs site", TaskState::Failed, "Failed: the build needs a newer Node.", None);
    task(SETTLED[2], 3, "Sign the binaries", TaskState::BlockedOnUser, "Blocked: needs the user's signing key.", None);

    let reflections = nypi_core::reflection::reflections_dir(paths);
    std::fs::create_dir_all(&reflections).unwrap();
    let reflection = "# Reflection\n\n## Lessons (added)\n- Run the reproduction before the fix.\n";
    std::fs::write(reflections.join("2026-12-01-t-draft01.md"), reflection).unwrap();

    let log = PassLog::new(paths.dmn_passes());
    let told = Pass {
        at: (now - chrono::Duration::hours(20)).to_rfc3339(),
        tokens: 4200,
        note: Some("The release notes are drafted: apply them or drop them.".into()),
        ..Pass::now(Why::Quiet, Outcome::Note)
    };
    log.append(&told).unwrap();
    log.append(&Pass {
        at: (now - chrono::Duration::hours(19)).to_rfc3339(),
        ..Pass::now(Why::Quiet, Outcome::Nothing)
    })
    .unwrap();
    Lived { goals: vec![release, talk, japanese], near, far }
}

/// The bytes of a review's opening that are instructions and not state: its opening prompt with
/// nothing handed in, and the notes on keeping the vault.
fn prompts_of_a_review(paths: &Paths) -> usize {
    let book = nypi_core::prompt_book::PromptBook::new(paths);
    let why = Why::Quiet.told();
    book.render("principal-idle", &[("why", why), ("digest", "")]).len() + book.get("idle-notes").trim().len()
}

/// What a review opens with (decision D149), on a home that has been lived in: every goal once
/// (on the radar), the schedule that fires soon once (on the radar), every note of the inbox once
/// (in the pack), and every settled task, commitment, and lesson once (in the pack). The message
/// below them carries why it runs and its duties, and no state. Before D149 the same home opened
/// a review with 8,307 bytes (each goal three or four times, the near schedule twice, each inbox
/// note twice), 3,150 of them state and the rest its instructions (`principal-idle`,
/// `idle-notes`); it is 7,120 now, 1,964 of them state. The saving is held here, so that a
/// section coming back shows as a number.
#[tokio::test(start_paused = true)]
async fn a_review_opens_with_each_thing_once() {
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    let lived = lived_in(&paths);
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();
    pass(QUIET + SECOND).await;
    until("the review", || reviews(&paths).len() == 3).await;
    let opening = opening(&principal_model.requests()[0]);
    let times = |what: &str| opening.matches(what).count();

    let (radar, rest) = opening.split_once("</situational_radar>").expect("the radar comes first");
    let (pack, message) = rest.split_once("</briefing_pack>").expect("then the pack");
    for goal in &lived.goals {
        assert_eq!((times(goal), radar.matches(goal.as_str()).count()), (1, 1), "goal {goal}: {opening}");
    }
    assert_eq!((times("## Goals"), times("Ship the 2.0 release")), (1, 1), "{opening}");
    assert_eq!((times(&lived.near), radar.matches(lived.near.as_str()).count()), (1, 1), "{opening}");
    assert_eq!(times("Check the nightly build"), 1, "{opening}");
    assert_eq!(times(&lived.far), 0, "one ten days off is the schedule tool's to list: {opening}");
    for note in INBOX_NOTES {
        assert_eq!((times(note), pack.matches(note).count()), (1, 1), "inbox note {note}: {opening}");
    }
    assert_eq!(times("### inbox · "), 1, "{opening}");
    for task in SETTLED {
        assert_eq!((times(task), pack.matches(task).count()), (1, 1), "task {task}: {opening}");
    }
    for once in [
        "Promised the user a draft of the release notes",
        "The 2.0 release ships without the plugin API.",
        "Run the reproduction before the fix.",
        "The release notes are drafted: apply them or drop them.",
        "Your vault is yours to keep in order",
    ] {
        assert_eq!((times(once), pack.matches(once).count()), (1, 1), "{once}: {opening}");
    }
    assert_eq!(times("The user's editor is set to four spaces."), 0, "a plain fact is recall's to bring");
    // The sections the digest held are gone, and the message holds no state of its own.
    for gone in ["Open goals:", "Recent tasks:", "Schedules:", "(the urgent clock)", "(the clock of neglect)", "Now: "]
    {
        assert_eq!(times(gone), 0, "{gone}: {opening}");
    }
    let message = message.trim_start();
    assert!(
        message.starts_with(
            "[Global Duty Review (work has been quiet for ten minutes). There is no message to answer: this is your \
             own look at your duties.]\n\nLook over your duties"
        ),
        "{message}"
    );
    for state in lived.goals.iter().map(String::as_str).chain(SETTLED).chain(INBOX_NOTES) {
        assert!(!message.contains(state), "{state} is in the message: {message}");
    }

    // The saving, as a number. Ids and times are as long in every run; only the weekday's name
    // moves the size, by a few bytes.
    const BEFORE_D149: usize = 8307;
    let instructions = prompts_of_a_review(&paths);
    println!(
        "a review's opening: {} bytes (radar {}, pack {}, message {}), {} of them state; {BEFORE_D149} before D149",
        opening.len(),
        radar.len() + "</situational_radar>".len(),
        pack.len() + "</briefing_pack>".len(),
        message.len(),
        opening.len() - instructions
    );
    assert!(opening.len() + 1100 <= BEFORE_D149, "the opening grew back to {} bytes: {opening}", opening.len());
}

/// The vault's upkeep is done when a review starts, and only then (decision D149). A review asked
/// for by hand while another runs is let go, and asking for it reads and moves nothing: the
/// settled workspace old enough to be put away stays where it is. The next review that starts
/// puts it away and is told so in its pack.
#[tokio::test(start_paused = true)]
async fn the_vaults_upkeep_is_done_when_a_review_starts_and_never_for_one_let_go() {
    use nypi_core::ledger::{Ledger, LedgerEvent, TaskId, TaskState};
    use nypi_core::principal::handed::{self, Handed};
    let nobody = FauxProvider::new(vec![]);
    let (_home, _work, paths, runtime) = started(json!({ "sandbox": "off" }), &nobody);
    let hold = Arc::new(Notify::new());
    let principal_model = FauxProvider::answering({
        let hold = hold.clone();
        move |ctx| {
            Some(if opened(ctx).contains("asked for by hand") {
                FauxResponse {
                    steps: vec![FauxStep::Hold(hold.clone()), FauxStep::Text("NOTHING".into())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else {
                FauxResponse::text("NOTHING")
            })
        }
    });
    let (chat, _events) = chat::start(runtime, options(&nobody, &principal_model)).unwrap();
    let principal = chat.principal().clone();
    let by_hand = |paths: &Paths| {
        let asked = Handed {
            origin: Some("dmn".into()),
            text: String::new(),
            source: nypi_core::pulse::PulseSource::Dmn,
            focus: None,
            note: None,
        };
        handed::trigger(paths, asked)
    };

    // The first review starts, with nothing in the vault to put away, and is held at its model.
    let first = principal.wake(by_hand(&paths));
    until("the review runs", || principal_model.requests().len() == 1).await;
    assert!(principal.reviewing());

    // Meanwhile a task's workspace comes of age: its task settled nine days ago.
    let vault = nypi_vault::vault::Vault::open(&paths.vault()).unwrap();
    vault.write("10-workspaces/old-done/findings.md", "x", nypi_vault::vault::WriteMode::Replace).unwrap();
    let ledger = Ledger::new(paths.ledger());
    let (id, at) = (TaskId("t-old".into()), (chrono::Utc::now() - chrono::Duration::days(9)).to_rfc3339());
    let created = LedgerEvent::Created {
        task: id.clone(),
        at: at.clone(),
        goal: "Count the files".into(),
        prompt: "p".into(),
        owner: "lucia".into(),
        origin: "principal".into(),
        parent: None,
        session_id: "s".into(),
        session_path: None,
        cwd: "/".into(),
        remote: None,
        pid: 0,
        pulse: None,
    };
    let linked =
        LedgerEvent::Workspace { task: id.clone(), at: at.clone(), workspace: "10-workspaces/old-done".into() };
    let done = LedgerEvent::State { task: id, at, state: TaskState::Done, note: "Done: three files.".into() };
    ledger.append_all(&[created, linked, done]).unwrap();
    let still_there = || paths.vault().join("10-workspaces/old-done/findings.md").is_file();

    // A second one asked for by hand is let go: neither asking nor letting go touched the vault.
    let asked = by_hand(&paths);
    assert!(still_there(), "asking for a review moves nothing");
    let second = principal.wake(asked);
    until("the second is let go", || {
        activation_lines(&paths).iter().any(|line| line.id == second && line.state == "finished")
    })
    .await;
    assert!(still_there(), "a review that was let go did no upkeep");
    assert_eq!(principal_model.requests().len(), 1, "and asked no model");

    // The first ends; the next one starts ten quiet minutes on, and its start does the upkeep.
    hold.notify_one();
    until("the first review ended", || reviews(&paths).len() == 1).await;
    assert!(activation_lines(&paths).iter().any(|line| line.id == first && line.state == "finished"));
    assert!(still_there(), "it had started before there was anything to put away");
    pass(QUIET + SECOND).await;
    until("the next review", || reviews(&paths).len() == 2).await;
    assert!(!still_there(), "the review that started put the settled workspace away");
    let month = (chrono::Utc::now() - chrono::Duration::days(9)).format("%Y-%m").to_string();
    assert!(paths.vault().join(format!("90-archive/{month}/old-done/findings.md")).is_file());
    let opening = opening(&principal_model.requests().pop().unwrap());
    assert!(
        opening.contains(&format!("Put away just now, since their tasks settled a while ago (nothing for you to do):\n- 10-workspaces/old-done -> 90-archive/{month}/old-done")),
        "{opening}"
    );
}
