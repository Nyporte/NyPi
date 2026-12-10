//! The Global Duty Review as the Principal runs it (decisions D145, D146), with scripted models
//! and the test clock: no test waits, the clock is moved. A process that just started reviews ten
//! quiet minutes later and never at once; while nothing runs a review is followed by the next ten
//! minutes on, whatever it did; work that never stops is reviewed every hour while it goes on,
//! and ten minutes after it stops; no count of the day's reviews or tokens holds one back; the
//! switch is followed as the settings change, with no restart; there is one review at a time,
//! behind whatever else wakes the Principal; a hub on its way to another machine starts none; and
//! one Principal of a home reviews by the clocks.

use std::sync::Arc;
use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatOptions};
use nypi_core::config::{Paths, Settings};
use nypi_core::dmn::{Outcome, Pass, PassKind, PassLog, Why};
use nypi_core::global_review::{LOOK_EVERY, PERIODIC, QUIET};
use nypi_core::principal::{DecisionJournal, Trigger, activation_lines};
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
    assert!(opened(first).contains("Open goals:") && opening(first).contains("<briefing_pack>"), "{}", opening(first));
    let pass_kept = PassLog::new(paths.dmn_passes()).load().pop().unwrap();
    assert_eq!(pass_kept.kind, PassKind::GlobalReview);
    // It is the Principal's P2 activation, in its index and its journal like any other, and the
    // pass says which one it was.
    let lines = activation_lines(&paths);
    assert!(lines.iter().any(|line| line.kind == "idle" && line.state == "finished"), "{lines:?}");
    assert!(pass_kept.activation.is_some_and(|id| lines.iter().any(|line| line.id == id)), "{lines:?}");
    let decisions = DecisionJournal::new(&paths).load();
    assert_eq!((decisions.len(), decisions[0].priority.as_str()), (1, "P2 Idle"));
    assert_eq!(decisions[0].topic, "Global review (work went quiet)");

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
    assert!(opened(&principal_model.requests().pop().unwrap()).contains("g-1 Ship the release"));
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
    let by_hand = || Trigger::Idle { why: Why::Manual.word().into(), digest: "Open goals: (none)".into() };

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

    chat.principal().wake(Trigger::Idle { why: Why::Manual.word().into(), digest: "Open goals: (none)".into() });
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
