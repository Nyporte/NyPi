//! The Principal's scheduling of its activations (decision D84), with scripted models: the
//! owner's signal suspends an event's activation with the steps it has done, runs first, and the
//! suspended one resumes told what was decided meanwhile; waiting activations run by priority,
//! the owner's first and a review last. And what keeps the chain whole (decision D104): a reply
//! that failed for a moment is retried, a review that failed is held and run again and never
//! ends in silence, each task the Principal starts begins with a clean transcript, and a steer
//! can stop the command a worker is stuck on.

#[path = "fixtures/native.rs"]
mod native;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::place::Focus;
use nypi_core::principal::{ActivationEvent, DecisionJournal, Priority, Trigger, activation_lines, read_activation};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;
use tokio::sync::Notify;

fn runtime(home: &std::path::Path, work: &std::path::Path) -> Runtime {
    std::fs::write(home.join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    runtime_as_set(home, work)
}

/// A runtime under the settings already in `home`.
fn runtime_as_set(home: &std::path::Path, work: &std::path::Path) -> Runtime {
    native::enable(home, &["principal", "tasks"]);
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

/// A runtime under the settings already in `home`, whose worker answers with `worker`.
fn runtime_working(home: &std::path::Path, work: &std::path::Path, worker: &FauxProvider) -> Runtime {
    native::enable(home, &["principal", "tasks"]);
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<ModuleEvent>) -> ModuleEvent {
    tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event in time").expect("open")
}

fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

fn signal(topic: &str, focus: Option<Focus>) -> Trigger {
    Trigger::user_signal(topic, "normal", format!("User: {topic}"), String::new(), focus)
}

fn said(message: &Message) -> Option<String> {
    match message {
        Message::User(user) => Some(text_of(&user.content)),
        _ => None,
    }
}

fn first_said(ctx: &Context) -> String {
    let opening = ctx.messages.iter().find_map(said).unwrap_or_default();
    nypi_core::principal::activation_text(&opening).to_string()
}

fn last_said(ctx: &Context) -> String {
    ctx.messages.iter().rev().find_map(said).unwrap_or_default()
}

fn tool_results(ctx: &Context) -> usize {
    ctx.messages.iter().filter(|m| matches!(m, Message::ToolResult(_))).count()
}

fn held(notify: &Arc<Notify>, then: &str) -> FauxResponse {
    FauxResponse {
        steps: vec![FauxStep::Hold(notify.clone()), FauxStep::Text(then.into())],
        stop_reason: StopReason::Stop,
        error: None,
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn options(chat: &FauxProvider, principal: &FauxProvider) -> ChatOptions {
    ChatOptions { stream_fn: Some(chat.stream_fn()), principal_stream_fn: Some(principal.stream_fn()), reads: None }
}

#[tokio::test]
async fn the_owners_signal_suspends_an_event_which_resumes_told_what_was_decided() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hold = Arc::new(Notify::new());
    let principal_model = FauxProvider::answering({
        let hold = hold.clone();
        move |ctx| {
            let opened = first_said(ctx);
            Some(if opened.starts_with("[Schedule") {
                if last_said(ctx).starts_with("<resumption_delta>\n[Resumed") {
                    FauxResponse::text("Reviewed the goals after the owner's request.")
                } else if tool_results(ctx) == 0 {
                    FauxResponse::tool_call("g1", "goals", json!({ "action": "list" }))
                } else {
                    // Its second step is under way when the owner speaks.
                    held(&hold, "never finished")
                }
            } else {
                FauxResponse::text("Decided: the flight waits until the owner names a date.")
            })
        }
    });
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("I'll look into it.\n[[PRINCIPAL]]")));
    let (chat, mut events) = chat::start(runtime(home.path(), work.path()), options(&chat_model, &principal_model));
    let principal = chat.principal().clone();
    let event = principal
        .wake(Trigger::SchedulePrompt {
            occurrence: None,
            schedule: "s-1".into(),
            text: "Review the goals.".into(),
            goal: None,
            focus: None,
        })
        .unwrap();
    until("the event's second step", || principal_model.requests().len() == 2).await;
    let active = principal.status().active.unwrap();
    assert_eq!((active.id.as_str(), active.priority, active.steps), (event.as_str(), Priority::P1, 2));

    chat.say("Plan me a flight");
    loop {
        if let ModuleEvent::Replied { .. } =
            tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap()
        {
            break;
        }
    }
    // The owner's activation ran and was decided; the event came back and finished.
    until("both decisions", || DecisionJournal::new(&paths).load().len() == 2).await;
    let decisions = DecisionJournal::new(&paths).load();
    assert_eq!(decisions[0].priority, "P0 User");
    assert!(decisions[0].summary.contains("the flight waits"));
    assert_eq!((decisions[1].activation_id.as_str(), decisions[1].priority.as_str()), (event.as_str(), "P1 Event"));
    assert!(decisions[1].summary.contains("Reviewed the goals"));

    // Suspended with its steps, and resumed told what the owner's activation decided.
    let story = read_activation(&paths, &event).unwrap();
    let suspended = story.iter().find_map(|event| match event {
        ActivationEvent::Suspended { by_activation, step_count, .. } => Some((by_activation.clone(), *step_count)),
        _ => None,
    });
    let (by, steps) = suspended.expect("suspended");
    assert_eq!(by, decisions[0].activation_id);
    assert_eq!(steps, 2, "the tool call and its result, not the request that was stopped");
    let delta = story.iter().find_map(|event| match event {
        ActivationEvent::Resumed { delta_summary, .. } => Some(delta_summary.clone()),
        _ => None,
    });
    assert!(delta.unwrap().contains("the flight waits"));
    // What it had done was kept: the resumed request carries the goals call and its result,
    // and nothing of the request that was stopped.
    let resumed = principal_model
        .requests()
        .into_iter()
        .find(|ctx| last_said(ctx).starts_with("<resumption_delta>\n[Resumed"))
        .unwrap();
    assert_eq!(tool_results(&resumed), 1);
    assert!(!format!("{:?}", resumed.messages).contains("never finished"));
    assert!(last_said(&resumed).contains("Plan me a flight (P0 User)"), "{}", last_said(&resumed));
    let states: Vec<String> =
        activation_lines(&paths).into_iter().filter(|line| line.id == event).map(|line| line.state).collect();
    assert_eq!(states, ["created", "started", "suspended", "resumed", "finished"]);
    assert!(principal.status().suspended.is_empty() && principal.status().active.is_none());
}

#[tokio::test]
async fn waiting_activations_run_by_priority() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hold = Arc::new(Notify::new());
    let principal_model = FauxProvider::answering({
        let hold = hold.clone();
        move |ctx| {
            let opened = first_said(ctx);
            Some(if opened.contains("User: first") {
                held(&hold, "Handled the first.")
            } else if opened.starts_with("[Global Duty Review") {
                FauxResponse::text("NOTHING")
            } else {
                FauxResponse::text("Handled the event.")
            })
        }
    });
    let (chat, _events) =
        chat::start(runtime(home.path(), work.path()), options(&FauxProvider::new(vec![]), &principal_model));
    let principal = chat.principal().clone();
    let signal = |topic: &str| Trigger::user_signal(topic, "normal", format!("User: {topic}"), String::new(), None);
    let first = principal.wake(signal("first")).unwrap();
    until("the first activation", || principal.status().active.is_some()).await;
    // A review, then an event, while the user's runs: neither preempts it.
    let idle = principal.wake(Trigger::Idle { why: "quiet".into(), digest: "Nothing open.".into() }).unwrap();
    let fired = principal
        .wake(Trigger::SchedulePrompt {
            occurrence: None,
            schedule: "s-2".into(),
            text: "Check the backup.".into(),
            goal: None,
            focus: None,
        })
        .unwrap();
    until("both waiting", || principal.status().queued.len() == 2).await;
    let queued: Vec<Priority> = principal.status().queued.iter().map(|view| view.priority).collect();
    assert_eq!(queued, [Priority::P1, Priority::P2]);
    assert!(principal.status().describe().contains("Queued: "));
    hold.notify_one();
    until("all three decided", || DecisionJournal::new(&paths).load().len() == 3).await;
    let order: Vec<String> = DecisionJournal::new(&paths).load().into_iter().map(|d| d.activation_id).collect();
    assert_eq!(order, [first, fired, idle]);
    // What it ran on is in the status chat and `inspect_task` read (decision D144).
    let described = principal.status().describe();
    assert!(described.contains("Last ran on: faux/"), "{described}");
}

/// What the Principal sets for a goal says so (decision D85): a schedule records its goal and
/// the activation that set it, and the decision counts the goal as touched.
#[tokio::test]
async fn a_schedule_the_principal_sets_for_a_goal_records_both() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let goal = nypi_core::goals::GoalsFile::new(paths.goals())
        .add(nypi_core::goals::Term::Short, "Renew the passport", &Default::default(), "test")
        .unwrap();
    let principal_model = FauxProvider::new(vec![
        FauxResponse::tool_call(
            "p1",
            "schedule",
            json!({
                "action": "add", "trigger": { "kind": "at", "at": "2099-01-01 09:00" }, "then": "notify",
                "text": "Book the passport appointment", "goal": goal,
            }),
        ),
        FauxResponse::text("Set a reminder for the passport."),
    ]);
    let (chat, _events) =
        chat::start(runtime(home.path(), work.path()), options(&FauxProvider::new(vec![]), &principal_model));
    let activation = chat
        .principal()
        .wake(Trigger::user_signal(
            "Remind me about the passport",
            "normal",
            "User: remind me about the passport".into(),
            String::new(),
            None,
        ))
        .unwrap();
    until("the decision", || !DecisionJournal::new(&paths).load().is_empty()).await;
    let schedule = nypi_core::schedule::ScheduleStore::new(paths.schedules()).active().pop().unwrap();
    assert_eq!(schedule.goal.as_deref(), Some(goal.as_str()));
    assert_eq!(schedule.spawned_by_activation.as_deref(), Some(activation.as_str()));
    let requests = principal_model.requests();
    let schedule_tool = requests[0].tools.iter().find(|tool| tool.name == "schedule").unwrap();
    assert!(schedule_tool.parameters["properties"]["goal"].is_object());
    assert_eq!(DecisionJournal::new(&paths).load()[0].goals_touched, [goal]);
}

/// The four-ring context's first two (decision D87): the system prompt is the charter, the
/// owner's portrait, and who Lucia is, the same for every activation and turn, while what
/// changes (the date, the goals, the tasks) opens each activation. And nothing wakes the
/// Principal for nothing: an owner's request it ended doing nothing about is nudged once, and
/// `conclude_activation` disposes of it with a reason; a review is not nudged.
#[tokio::test]
async fn the_system_prompt_stays_the_same_and_an_activation_that_did_nothing_is_nudged_once() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "principal": { "enforceDisposition": "always" }, "portrait": { "mode": "always" } })
            .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(paths.portrait().parent().unwrap()).unwrap();
    let evidence =
        json!([{ "quote": "keep it short please", "pulse": "p-1", "session": "s", "at": "2026-11-19T08:00:00Z" }]);
    std::fs::write(
        paths.portrait(),
        format!(
            "{}\n",
            json!({ "event": "added", "id": "r-1", "at": "2026-11-19T08:00:00Z", "category": "style",
                    "text": "Wants answers short", "evidence": evidence })
        ),
    )
    .unwrap();
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        let nudged = last_said(ctx).starts_with("[NyPi harness] You ended this activation");
        Some(if opened.starts_with("[Global Duty Review") {
            FauxResponse::text("NOTHING")
        } else if nudged && tool_results(ctx) == 0 {
            FauxResponse::tool_call(
                "c1",
                "conclude_activation",
                json!({ "disposition": "noted_only", "reason": "the owner only shared the news" }),
            )
        } else if nudged {
            FauxResponse::text("Noted: nothing to do.")
        } else {
            FauxResponse::text("The owner shared news.")
        })
    });
    let chat_model = FauxProvider::new(vec![]);
    let runtime = runtime_as_set(home.path(), work.path());
    let (chat, _events) = chat::start(runtime, options(&chat_model, &principal_model));
    let principal = chat.principal().clone();
    let told = principal
        .wake(Trigger::user_signal(
            "The owner's sister had a baby",
            "normal",
            "Owner: my sister had a baby!".into(),
            String::new(),
            None,
        ))
        .unwrap();
    let idle = principal.wake(Trigger::Idle { why: "manual".into(), digest: "Nothing is due.".into() }).unwrap();
    until("both decisions", || DecisionJournal::new(&paths).load().len() == 2).await;

    let requests = principal_model.requests();
    // conclude_activation ends the activation: no reply after it is asked for (decision D113).
    assert_eq!(requests.len(), 3, "the owner's: the reply, then the nudge answered by the conclusion; the review: one");
    let system = &requests[0].system_prompt;
    assert!(requests.iter().all(|request| &request.system_prompt == system), "one system prompt for all");
    assert!(system.contains("<portrait>") && system.contains("Wants answers short"), "{system}");
    assert!(system.contains("behind the General Manager of the user's affairs") && !system.contains("{{"), "{system}");
    assert!(!system.contains("Today is") && !system.contains("## Tasks"), "{system}");
    let opening = text_of(&match &requests[0].messages[0] {
        Message::User(user) => user.content.clone(),
        other => panic!("{other:?}"),
    });
    assert!(opening.starts_with("<situational_radar>\nToday is ") && opening.contains("## Tasks"), "{opening}");

    let decisions = DecisionJournal::new(&paths).load();
    let decided = decisions.iter().find(|d| d.activation_id == told).unwrap();
    assert_eq!(decided.disposition, "noted_only: the owner only shared the news");
    assert!(
        read_activation(&paths, &told).unwrap().iter().any(|event| matches!(event, ActivationEvent::Nudged { .. }))
    );
    assert!(
        !read_activation(&paths, &idle).unwrap().iter().any(|event| matches!(event, ActivationEvent::Nudged { .. }))
    );
}

/// Material that came in is disposed of too (decision D89): an inbound activation that ends
/// having done nothing about the note is nudged once, like the user's request.
#[tokio::test]
async fn inbound_material_left_unhandled_is_nudged() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "principal": { "enforceDisposition": "always" } }).to_string(),
    )
    .unwrap();
    let principal_model = FauxProvider::answering(|ctx| {
        let nudged = last_said(ctx).starts_with("[NyPi harness] You ended this activation");
        Some(if nudged && tool_results(ctx) == 0 {
            FauxResponse::tool_call(
                "c1",
                "conclude_activation",
                json!({ "disposition": "noted_only", "reason": "a newsletter, nothing to file" }),
            )
        } else if nudged {
            FauxResponse::text("Noted.")
        } else {
            FauxResponse::text("Looked at the material.")
        })
    });
    let chat_model = FauxProvider::new(vec![]);
    let runtime = runtime_as_set(home.path(), work.path());
    let (chat, _events) = chat::start(runtime, options(&chat_model, &principal_model));
    let material = chat
        .principal()
        .wake(Trigger::Inbound {
            source: "the inbound webhook".into(),
            note: "00-inbox/2611-newsletter.md".into(),
            text: "This week's newsletter.".into(),
        })
        .unwrap();
    until("the decision", || !DecisionJournal::new(&paths).load().is_empty()).await;
    assert!(
        read_activation(&paths, &material).unwrap().iter().any(|event| matches!(event, ActivationEvent::Nudged { .. }))
    );
    assert_eq!(DecisionJournal::new(&paths).load()[0].disposition, "noted_only: a newsletter, nothing to file");
}

/// A Principal that starts a task named by the signal's topic, and reviews each settlement as
/// `review` says (by how many reviews it was asked for so far).
fn principal_reviewing(review: impl Fn(usize) -> FauxResponse + Send + Sync + 'static) -> FauxProvider {
    let reviews = Arc::new(AtomicUsize::new(0));
    FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            review(reviews.fetch_add(1, Ordering::SeqCst))
        } else {
            let topic = opened.lines().find_map(|line| line.strip_prefix("User: ")).unwrap_or("the request");
            FauxResponse::tool_call("p1", "start_task", json!({ "topic": topic }))
        })
    })
}

fn tell_the_user() -> FauxResponse {
    FauxResponse::tool_call(
        "p2",
        "stimulate_chat",
        json!({ "kind": "result", "headline": "The files are counted", "must_convey": ["Three files."] }),
    )
}

/// Chat that phrases a stimulus as its headline and the first fact, and says "Hi." otherwise.
fn phrasing_chat() -> FauxProvider {
    FauxProvider::answering(|ctx| {
        let said = last_said(ctx);
        Some(if said.contains("[The Principal asks you") {
            let mut lines = said.lines().skip_while(|line| !line.starts_with("[The Principal asks you"));
            let headline = lines.nth(1).unwrap_or_default().to_string();
            let fact = said.split("What they must hear:\n- ").nth(1).and_then(|rest| rest.lines().next());
            FauxResponse::text(&format!("{headline} / {}", fact.unwrap_or_default()))
        } else {
            FauxResponse::text("Hi.")
        })
    })
}

fn review_settings(home: &std::path::Path) {
    let settings = json!({ "sandbox": "off", "chat": { "review": "always" }, "retry": { "baseDelayMs": 300 } });
    std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
}

/// A review whose model call fails is not the end of the task (decision D104): it stays in the
/// pool, nothing tells the user yet, and the review runs again after a short hold. The second
/// one tells the user.
#[tokio::test]
async fn a_review_that_fails_is_held_and_run_again() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: counted 3 files.")));
    let principal_model = principal_reviewing(|n| match n {
        0 => FauxResponse::error("the request was rejected: unknown field in the schema"),
        _ => tell_the_user(),
    });
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    chat.principal().wake(signal("Count the files", None)).unwrap();
    let (mut failed, mut reviewed, mut told) = (None, None, None);
    while reviewed.is_none() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::ActivationFinished { decision, .. } if decision.disposition == "error" => {
                assert!(reviewed.is_none(), "no verdict before the review ran again");
                assert!(decision.summary.contains("unknown field in the schema"), "{}", decision.summary);
                assert_eq!(chat.pool().views().len(), 1, "the task is still the pool's");
                failed = Some(decision);
            }
            ModuleEvent::Reviewed { accepted, said, round, .. } => reviewed = Some((accepted, said, round)),
            ModuleEvent::Replied { text, stimulus: true, .. } => told = Some(text),
            _ => {}
        }
    }
    let failed = failed.expect("the first review failed");
    assert_eq!(reviewed, Some((true, true, 0)));
    assert_eq!(told.as_deref(), Some("The files are counted / Three files."));
    assert!(chat.pool().views().is_empty(), "released once reviewed");
    let decisions = DecisionJournal::new(&paths).load();
    let reviews: Vec<_> = decisions.iter().filter(|d| d.trigger_kind == "taskSettled").collect();
    assert_eq!(reviews.len(), 2, "{decisions:#?}");
    assert_eq!(reviews[0].activation_id, failed.activation_id);
    assert!(reviews[1].topic.contains("again") && reviews[1].stimulated_chat, "{:?}", reviews[1]);
}

/// A review that fails twice lets the task go with the user told what it reported and that it
/// went unreviewed, so the chain never ends in silence (principle B6).
#[tokio::test]
async fn a_review_that_fails_twice_tells_the_user_what_the_task_reported() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: counted 3 files.")));
    let principal_model = principal_reviewing(|_| FauxResponse::error("the request was rejected: bad schema"));
    let chat_model = phrasing_chat();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&chat_model, &principal_model));
    chat.principal().wake(signal("Count the files", None)).unwrap();
    let (mut reviewed, mut told) = (Vec::new(), None);
    while reviewed.is_empty() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::Reviewed { accepted, said, round, .. } => reviewed.push((accepted, said, round)),
            ModuleEvent::Replied { text, stimulus: true, .. } => told = Some(text),
            _ => {}
        }
    }
    assert_eq!(reviewed, [(true, true, 0)], "through, and the user is told rather than shown the raw report");
    assert!(told.unwrap().starts_with("A task finished, but reviewing it failed"));
    let note =
        chat_model.requests().into_iter().map(|ctx| last_said(&ctx)).find(|said| said.contains("reviewing it failed"));
    let note = note.unwrap();
    assert!(note.contains("finished: Done: counted 3 files.") && note.contains("bad schema"), "{note}");
    // The task's report and evidence open beneath the message (decision D114).
    assert!(note.contains("attached beneath your message"), "{note}");
    assert!(chat.pool().views().is_empty());
    let errors = DecisionJournal::new(&paths).load().into_iter().filter(|d| d.disposition == "error").count();
    assert_eq!(errors, 2);
}

/// A reply that fails with a transient error is retried within the activation (decision D104),
/// from the same request, and the retry is in the audit log.
#[tokio::test]
async fn a_transient_failure_is_retried_within_the_activation() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "sandbox": "off", "retry": { "baseDelayMs": 10 } });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let principal_model = FauxProvider::new(vec![
        FauxResponse::error("503 Service Unavailable"),
        FauxResponse::text("Handled after a retry."),
    ]);
    let runtime = runtime_as_set(home.path(), work.path());
    let (chat, _events) = chat::start(runtime, options(&FauxProvider::new(vec![]), &principal_model));
    chat.principal().wake(signal("Note the news", None)).unwrap();
    until("the decision", || !DecisionJournal::new(&paths).load().is_empty()).await;
    let decision = DecisionJournal::new(&paths).load().remove(0);
    assert_eq!(decision.summary, "Handled after a retry.");
    assert_ne!(decision.disposition, "error");
    let requests = principal_model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].messages.len(), 1, "the failed reply is not sent again");
    let audit = std::fs::read_dir(paths.audit()).unwrap().next().unwrap().unwrap().path();
    let audit = std::fs::read_to_string(audit).unwrap();
    assert!(audit.contains("auto_retry_start") && audit.contains("\"source\":\"principal\""), "{audit}");
}

/// Each task the Principal starts works in a runtime of its own with a new session (decision
/// D104): the next one at the same folder does not inherit the last one's transcript, and the
/// conversation's own session, where chat keeps its history, never moves.
#[tokio::test]
async fn each_task_the_principal_starts_begins_with_a_clean_transcript() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (alpha, beta) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "chat": { "review": "always" } }).to_string(),
    )
    .unwrap();
    let worker = FauxProvider::answering(|ctx| {
        let topic = last_said(ctx).lines().next().unwrap_or_default().trim_start_matches("Topic: ").to_string();
        Some(FauxResponse::text(&format!("Done: did {topic}.")))
    });
    let principal_model = principal_reviewing(|_| tell_the_user());
    let chat_model = phrasing_chat();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&chat_model, &principal_model));
    chat.say("hello there");
    loop {
        if let ModuleEvent::Replied { .. } = next(&mut events).await {
            break;
        }
    }
    let session = chat.worker().session_id();
    for (topic, folder) in [("task-alpha-one", &alpha), ("task-alpha-two", &alpha), ("task-beta", &beta)] {
        chat.principal().wake(signal(topic, Some(Focus::here(folder.path())))).unwrap();
        loop {
            if let ModuleEvent::Replied { stimulus: true, .. } = next(&mut events).await {
                break;
            }
        }
    }
    let requests = worker.requests();
    let first_of = |topic: &str| {
        requests.iter().find(|ctx| last_said(ctx).starts_with(&format!("Topic: {topic}"))).expect(topic).clone()
    };
    let two = format!("{:?}", first_of("task-alpha-two").messages);
    assert!(!two.contains("task-alpha-one"), "the second task at the folder starts clean: {two}");
    let beta_seen = format!("{:?}", first_of("task-beta").messages);
    assert!(!beta_seen.contains("task-alpha"), "{beta_seen}");
    assert_eq!(chat.worker().session_id(), session, "the conversation's session stays");
    let history = std::fs::read_to_string(home.path().join("chat").join(format!("{session}.json"))).unwrap();
    assert!(history.contains("hello there"), "chat's history holds its first turn");
    assert_eq!(history.matches("[The Principal asks you").count(), 3, "and each result it told");
    let last = chat_model.requests().pop().unwrap();
    assert!(format!("{:?}", last.messages).contains("hello there"), "chat still sees the first turn");
}

/// A review the Principal ends with conclude_activation (holding the result, say) is said to
/// be told (decision D104), so the worker's raw report is not passed on behind its back, and
/// chat is handed neither round's result as one already shown.
#[tokio::test]
async fn a_concluded_review_is_not_passed_on_raw_and_a_sent_back_round_stays_the_principals() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "chat": { "review": "always" } }).to_string(),
    )
    .unwrap();
    let worker =
        FauxProvider::answering(|ctx| Some(FauxResponse::text(&format!("Done: round {}.", tool_results(ctx)))));
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            let task = opened.lines().find_map(|line| line.strip_prefix("Task: ")).unwrap_or_default();
            let task = task.split_whitespace().next().unwrap_or_default().to_string();
            if opened.contains("Sent back so far: 0 time(s)") {
                FauxResponse::tool_call(
                    "p2",
                    "continue_task",
                    json!({ "task_id": task, "critique": "Check it once more." }),
                )
            } else {
                FauxResponse::tool_call(
                    "p3",
                    "conclude_activation",
                    json!({ "disposition": "waiting_on_running_task", "reason": "told with the rest later" }),
                )
            }
        } else {
            FauxResponse::tool_call("p1", "start_task", json!({ "topic": "Check the backup" }))
        })
    });
    let chat_model = phrasing_chat();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&chat_model, &principal_model));
    chat.principal().wake(signal("Check the backup", None)).unwrap();
    let mut verdicts = Vec::new();
    while verdicts.len() < 2 {
        if let ModuleEvent::Reviewed { accepted, said, round, .. } = next(&mut events).await {
            verdicts.push((accepted, said, round));
        }
    }
    assert_eq!(verdicts, [(false, false, 1), (true, true, 1)]);
    // The round sent back went on in the task's own runtime, with what it had done before.
    let second = format!("{:?}", worker.requests().pop().unwrap().messages);
    assert!(second.contains("Topic: Check the backup") && second.contains("Done: round 0."), "{second}");
    assert!(second.contains("[Review of your report on this task, round 1"), "{second}");
    chat.say("anything new?");
    loop {
        if let ModuleEvent::Replied { .. } = next(&mut events).await {
            break;
        }
    }
    let asked = format!("{:?}", chat_model.requests().pop().unwrap().messages);
    assert!(!asked.contains("[task result"), "neither round is handed to chat as shown: {asked}");
}

/// A steer can stop the command a worker is stuck on (decision D104): the task status shows the
/// command running and for how long, steer_task with interrupt_current_tool stops only that
/// call, and the worker takes the instruction on its next turn and finishes.
#[tokio::test]
async fn a_steer_can_stop_the_command_a_worker_is_stuck_on() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "chat": { "review": "always" } }).to_string(),
    )
    .unwrap();
    let worker = FauxProvider::answering(|ctx| {
        Some(if last_said(ctx).starts_with("Stop waiting") {
            FauxResponse::text("Done: used the cached copy.")
        } else {
            FauxResponse::tool_call("w1", "bash", json!({ "command": "sleep 30" }))
        })
    });
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            tell_the_user()
        } else if opened.starts_with("[Schedule") {
            FauxResponse::tool_call(
                "p2",
                "steer_task",
                json!({ "message": "Stop waiting for the download; use the cached copy.", "interrupt_current_tool": true }),
            )
        } else {
            FauxResponse::tool_call("p1", "start_task", json!({ "topic": "Fetch the dataset" }))
        })
    });
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    let principal = chat.principal().clone();
    principal.wake(signal("Fetch the dataset", None)).unwrap();
    until("the command runs", || chat.pool().describe(None).contains("bash sleep 30 (running for")).await;
    let started = Instant::now();
    principal
        .wake(Trigger::SchedulePrompt {
            occurrence: None,
            schedule: "s-1".into(),
            text: "Look in on the fetch.".into(),
            goal: None,
            focus: None,
        })
        .unwrap();
    let reviewed = loop {
        if let ModuleEvent::Reviewed { accepted, .. } = next(&mut events).await {
            break accepted;
        }
    };
    assert!(reviewed && started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    let steered = principal_model
        .requests()
        .into_iter()
        .find(|ctx| first_said(ctx).starts_with("[Schedule") && after_a_tool(ctx));
    let steered = format!("{:?}", steered.unwrap().messages.last());
    assert!(steered.contains("was stopped"), "{steered}");
    let requests = worker.requests();
    let resumed =
        requests.iter().find(|ctx| last_said(ctx).starts_with("Stop waiting")).expect("the steer reached the worker");
    assert_eq!(tool_results(resumed), 1, "the stopped call has its result");
    let review =
        principal_model.requests().into_iter().find(|ctx| first_said(ctx).starts_with("[A task settled")).unwrap();
    assert!(first_said(&review).contains("Status the worker reported: Done"), "{}", first_said(&review));
}

/// A Principal that starts one task with `start` for a signal, and reviews a settlement by
/// telling the user.
fn principal_starting(start: serde_json::Value) -> FauxProvider {
    FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            tell_the_user()
        } else {
            FauxResponse::tool_call("p1", "start_task", start.clone())
        })
    })
}

/// The `10-workspaces/...` folder a text names, when it names one.
fn workspace_named(text: &str) -> Option<String> {
    let at = text.find("10-workspaces/")?;
    Some(text[at..].split(|c: char| c == '/' || c.is_whitespace()).take(2).collect::<Vec<_>>().join("/"))
}

/// A `direct` task that settles Done goes to the user through chat with no review (decision
/// D105): no activation but the one that started it, its answer scrubbed of secrets, the task
/// let go, and a line in the decision journal. A quick instruction gets no workspace and none
/// of the conversation.
/// Decision D150: how a settlement ended is a typed fact beside its words, and what decides by
/// it (a `direct` task's delivery, the hold for its siblings, the dossier) reads the fact. A
/// story kept before then names none: its kind is the word its status begins with, read once as
/// the line is read, so an older story decides as it did.
#[test]
fn a_settlements_kind_is_typed_and_an_older_story_reads_the_same() {
    use nypi_core::principal::Settled;
    use nypi_core::status::StatusKind;
    let settled = |status_kind: StatusKind, status: &str| Settled {
        task: "t-1".into(),
        ledger_task: None,
        round: 0,
        workspace: None,
        brief: Default::default(),
        status_kind,
        status: status.into(),
        answer: "It works.".into(),
        evidence: String::new(),
        review_attempts: 0,
    };
    // Written now: the kind is on the line, under a name that is not the trigger's own tag.
    let trigger = Trigger::TaskSettled(Box::new(settled(StatusKind::Done, "Done: it works")));
    let line = serde_json::to_value(&trigger).unwrap();
    assert_eq!((line["kind"].as_str(), line["statusKind"].as_str()), (Some("taskSettled"), Some("done")));
    assert_eq!(serde_json::from_value::<Trigger>(line.clone()).unwrap(), trigger);
    // The fact decides, whatever the words begin with.
    let odd = settled(StatusKind::Blocked, "Done with the first half; the rest needs a key");
    assert!(!odd.done());
    let read: Settled = serde_json::from_value(serde_json::to_value(&odd).unwrap()).unwrap();
    assert_eq!(read, odd);

    // An older story: no `statusKind` on the line.
    let older = |status: &str| {
        let mut older = line.clone();
        older.as_object_mut().unwrap().remove("statusKind");
        older["status"] = json!(status);
        older
    };
    for (status, kind) in [
        ("Done: it works", StatusKind::Done),
        ("Done", StatusKind::Done),
        ("Blocked: which branch?", StatusKind::Blocked),
        ("Failed: the build broke", StatusKind::Failed),
        ("Continuing: back at nine", StatusKind::Continuing),
        ("the build broke", StatusKind::Failed),
    ] {
        let Trigger::TaskSettled(read) = serde_json::from_value::<Trigger>(older(status)).unwrap() else {
            panic!("a settlement reads as one")
        };
        assert_eq!((read.status_kind, read.status.as_str()), (kind, status));
        assert_eq!(read.done(), status.starts_with("Done"), "{status}: as it was decided before");
    }
    // A batch kept before then reads the same way, task by task.
    let mut batch = json!({ "kind": "taskSettledBatch", "tasks": [older("Done: a"), older("Blocked: b")] });
    for task in batch["tasks"].as_array_mut().unwrap() {
        task.as_object_mut().unwrap().remove("kind");
    }
    let batch: Trigger = serde_json::from_value(batch).unwrap();
    let done: Vec<bool> = batch.settled_tasks().iter().map(|settled| settled.done()).collect();
    assert_eq!(done, [true, false]);
}

#[tokio::test]
async fn a_direct_task_that_settles_done_reaches_the_user_without_a_review() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://weather/key").unwrap(), "sk-weather-5521-value").unwrap();
    // A plain reply, with no status line: Done under the default settings.
    let worker = FauxProvider::answering(|_| {
        Some(FauxResponse::text("Tomorrow is sunny, 21 C (asked with key sk-weather-5521-value)."))
    });
    let principal_model = principal_starting(json!({
        "instruction": "Look up tomorrow's weather at api.example.com.",
        "workspace": false,
        "review_policy": "direct",
    }));
    let chat_model = phrasing_chat();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&chat_model, &principal_model));
    chat.principal().wake(signal("What is the weather tomorrow?", None)).unwrap();
    let (mut reviewed, mut told) = (None, None);
    while reviewed.is_none() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::Reviewed { accepted, said, round, .. } => reviewed = Some((accepted, said, round)),
            ModuleEvent::Replied { text, stimulus: true, .. } => told = Some(text),
            _ => {}
        }
    }
    assert_eq!(reviewed, Some((true, true, 0)), "through, and told by chat rather than shown raw");
    let told = told.unwrap();
    assert!(told.starts_with("Look up tomorrow's weather at api.example.com / Tomorrow is sunny, 21 C"), "{told}");
    let asked = format!("{:?}", chat_model.requests());
    assert!(!asked.contains("sk-weather-5521-value"), "the answer is scrubbed before chat sees it");
    assert!(chat.pool().views().is_empty(), "the task is let go");
    // One activation in all, the one that started the task; the Principal never read the result.
    let created = activation_lines(&paths).into_iter().filter(|line| line.state == "created").count();
    assert_eq!(created, 1);
    assert!(!principal_model.requests().iter().any(|ctx| first_said(ctx).starts_with("[A task settled")));
    let decisions = DecisionJournal::new(&paths).load();
    let delivered = decisions.iter().find(|d| d.trigger_kind == "taskDelivered").expect("a line of it");
    assert!(delivered.stimulated_chat && delivered.disposition == "delivered_direct", "{delivered:?}");
    // Its ledger task is named on what chat was asked to say (decision D114): its report and
    // evidence open beneath the bubble, not in the prose.
    let turns = nypi_core::chat::read_turns(&paths);
    let told_turn = turns.iter().find(|turn| turn.origin == "principalStimulus").expect("told");
    let stimulus = told_turn.stimulus.as_ref().unwrap();
    assert_eq!(stimulus.task_ids.len(), 1, "{stimulus:?}");
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger()).load();
    assert!(ledger.contains_key(&nypi_core::ledger::TaskId(stimulus.task_ids[0].clone())), "a ledger id: {stimulus:?}");
    assert!(stimulus.must_convey.iter().all(|fact| !fact.contains("nypi tasks show")), "{stimulus:?}");
    // The instruction was enough: no workspace, and none of the conversation.
    let given = last_said(&worker.requests()[0]);
    assert!(!given.contains("<conversation_context>") && !given.contains("10-workspaces/"), "{given}");
    let made = std::fs::read_dir(home.path().join("vault/10-workspaces")).map(|dir| dir.count()).unwrap_or(0);
    assert_eq!(made, 0, "nothing is left in the vault");
}

/// A `direct` task that wrote a report has its report delivered, not its closing line.
#[tokio::test]
async fn a_direct_task_with_a_report_delivers_the_report() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let worker = FauxProvider::answering(|ctx| {
        let workspace = workspace_named(&last_said(ctx)).unwrap_or_default();
        Some(if tool_results(ctx) == 0 {
            FauxResponse::tool_call(
                "w1",
                "vault_write",
                json!({ "path": format!("{workspace}/report.md"), "content": "Three mirrors answer; the fastest is the second." }),
            )
        } else {
            FauxResponse::text("Done: the report is written.")
        })
    });
    let principal_model = principal_starting(json!({
        "instruction": "Find which mirror answers fastest.",
        "workspace": true,
        "review_policy": "direct",
    }));
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    chat.principal().wake(signal("Which mirror is fastest?", None)).unwrap();
    let told = loop {
        if let ModuleEvent::Replied { text, stimulus: true, .. } = next(&mut events).await {
            break text;
        }
    };
    assert!(told.ends_with("/ Three mirrors answer; the fastest is the second."), "{told}");
    assert!(!principal_model.requests().iter().any(|ctx| first_said(ctx).starts_with("[A task settled")));
}

/// A `direct` task that fails is the Principal's to recover from (decision D105): it is
/// reviewed at once, as an immediate one is.
#[tokio::test]
async fn a_direct_task_that_fails_wakes_the_principal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Failed: the weather service refused it.")));
    let principal_model = principal_starting(json!({
        "instruction": "Look up tomorrow's weather at api.example.com.",
        "review_policy": "direct",
    }));
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    chat.principal().wake(signal("What is the weather tomorrow?", None)).unwrap();
    let (mut reviewed, mut told) = (None, None);
    while reviewed.is_none() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::Reviewed { accepted, said, .. } => reviewed = Some((accepted, said)),
            ModuleEvent::Replied { text, stimulus: true, .. } => told = Some(text),
            _ => {}
        }
    }
    assert_eq!(reviewed, Some((true, true)));
    assert_eq!(told.as_deref(), Some("The files are counted / Three files."), "the review's words, not the task's");
    let review = principal_model.requests().into_iter().find(|ctx| first_said(ctx).starts_with("[A task settled"));
    let review = first_said(&review.expect("the Principal reviewed it"));
    assert!(review.contains("Status the worker reported: Failed"), "{review}");
    assert!(review.contains("The worker's reply:\nFailed: the weather service refused it."), "{review}");
    assert!(!review.contains("wrote no report.md"), "{review}");
    let decisions = DecisionJournal::new(&paths).load();
    assert!(decisions.iter().any(|d| d.trigger_kind == "taskSettled"), "{decisions:?}");
    assert!(!decisions.iter().any(|d| d.trigger_kind == "taskDelivered"), "{decisions:?}");
}

/// Workspaces are the Principal's to choose (decision D105), and so is the conversation: a
/// quick instruction gets neither, `workspace: true` gets a workspace, a `done_when` gets one
/// unless declined, and a topic alone still carries the user's words (decision D82).
#[tokio::test]
async fn workspaces_and_the_conversation_go_only_to_tasks_that_need_them() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: done.")));
    let call = |id: &str, arguments: serde_json::Value| FauxStep::ToolCall {
        id: id.into(),
        name: "start_task".into(),
        arguments,
    };
    let starts = vec![
        call("s1", json!({ "instruction": "quick-lookup of the time in Tokyo" })),
        call("s2", json!({ "instruction": "declined-workspace check", "done_when": "it answers", "workspace": false })),
        call("s3", json!({ "instruction": "asked-workspace refactor of the parser", "workspace": true })),
        call("s4", json!({ "topic": "topic-only fix of the importer", "done_when": "the import test passes" })),
        call("s5", json!({ "instruction": "quoted-words summary", "include_conversation": true })),
    ];
    let principal_model = FauxProvider::answering(move |ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Started them.")
        } else {
            FauxResponse { steps: starts.clone(), stop_reason: StopReason::ToolUse, error: None }
        })
    });
    let settings = json!({ "sandbox": "off", "tasks": { "maxConcurrent": 5 } });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&FauxProvider::new(vec![]), &principal_model));
    chat.principal().wake(signal("Please fix the importer the way I said", None)).unwrap();
    until("every task asked its worker", || worker.requests().len() >= 5).await;
    let given = |marker: &str| {
        worker.requests().iter().map(last_said).find(|said| said.contains(marker)).unwrap_or_else(|| panic!("{marker}"))
    };
    let conversation = "<conversation_context>\nUser: Please fix the importer the way I said";
    for marker in ["quick-lookup", "declined-workspace"] {
        let text = given(marker);
        assert!(workspace_named(&text).is_none() && !text.contains("<conversation_context>"), "{text}");
    }
    let asked = given("asked-workspace");
    assert!(!asked.contains("<conversation_context>"), "{asked}");
    let asked_at = workspace_named(&asked).expect("asked for, so made");
    let brief = std::fs::read_to_string(home.path().join("vault").join(&asked_at).join("brief.md")).unwrap();
    assert!(!brief.contains("## Done when"), "no placeholder for what was not stated: {brief}");
    assert!(!asked.contains("append a `## Done when`"), "the worker is not told to set it: {asked}");
    let topic = given("topic-only");
    assert!(topic.contains(conversation), "a topic alone carries the user's words: {topic}");
    let topic_at = workspace_named(&topic).expect("done_when stated, so made");
    let brief = std::fs::read_to_string(home.path().join("vault").join(&topic_at).join("brief.md")).unwrap();
    assert!(brief.contains("## Done when\nthe import test passes"), "{brief}");
    let quoted = given("quoted-words");
    assert!(quoted.contains(conversation) && workspace_named(&quoted).is_none(), "{quoted}");
    let made = std::fs::read_dir(home.path().join("vault/10-workspaces")).unwrap().count();
    assert_eq!(made, 2, "only the two that needed one");
}

/// A Principal that answers an activation's opening with `first`, and anything after a tool's
/// result with a closing line, counted by the test.
fn principal_once(first: FauxResponse) -> FauxProvider {
    FauxProvider::answering(move |ctx| {
        Some(if after_a_tool(ctx) { FauxResponse::text("Closing line.") } else { first.clone() })
    })
}

fn calls(steps: Vec<(&str, &str, serde_json::Value)>) -> FauxResponse {
    let steps = steps
        .into_iter()
        .map(|(id, name, arguments)| FauxStep::ToolCall { id: id.into(), name: name.into(), arguments })
        .collect();
    FauxResponse { steps, stop_reason: StopReason::ToolUse, error: None }
}

/// The decision journal's line for `activation`, once it is there.
async fn decided(paths: &Paths, activation: &str) -> nypi_core::principal::Decision {
    let mut found = None;
    until("the decision", || {
        found = DecisionJournal::new(paths).load().into_iter().find(|d| d.activation_id == activation);
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// A call that ends the activation ends it at once (decision D113): conclude_activation, alone
/// or after a store's write in the same reply, and start_task or stimulate_chat with
/// `done: true`, take one model call, with no closing reply asked for; the journal sums the
/// activation up from what it did, and no nudge follows.
#[tokio::test]
async fn a_call_that_ends_the_activation_takes_one_model_call() {
    let conclude =
        || ("c1", "conclude_activation", json!({ "disposition": "noted_only", "reason": "the user only shared news" }));
    let write =
        ("w1", "vault_write", json!({ "path": "00-inbox/news.md", "content": "The user's sister had a baby." }));
    let start =
        ("s1", "start_task", json!({ "instruction": "Look up the time in Tokyo.", "workspace": false, "done": true }));
    let tell = (
        "t1",
        "stimulate_chat",
        json!({ "kind": "result", "headline": "The backup is fine", "must_convey": ["It ran at 03:00."], "done": true }),
    );
    let cases: Vec<(FauxResponse, &str)> = vec![
        (calls(vec![conclude()]), "noted_only: the user only shared news"),
        (calls(vec![write, conclude()]), "noted_only: the user only shared news"),
        (calls(vec![start]), "Started t-"),
        (calls(vec![tell]), "Told the user: The backup is fine."),
    ];
    for (first, summary) in cases {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        std::fs::write(
            home.path().join("settings.json"),
            json!({ "sandbox": "off", "principal": { "enforceDisposition": "always" } }).to_string(),
        )
        .unwrap();
        let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: 14:00.")));
        let principal_model = principal_once(first);
        let runtime = runtime_working(home.path(), work.path(), &worker);
        let (chat, _events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
        let activation = chat.principal().wake(signal("Some news", None)).unwrap();
        let decision = decided(&paths, &activation).await;
        assert_eq!(principal_model.requests().len(), 1, "{summary}: one model call");
        assert!(decision.summary.starts_with(summary), "{decision:?}");
        let events = read_activation(&paths, &activation).unwrap();
        assert!(!events.iter().any(|event| matches!(event, ActivationEvent::Nudged { .. })), "{summary}");
    }
}

/// Decision D220: a decision put to the Chairman through `ask_chairman` disposes of the
/// activation and, with `done: true`, ends it in one model call; the journal says it asked, and
/// the activation's story keeps the question with the matter it is of. Both tools are offered,
/// and `stimulate_chat`'s schema has no question.
#[tokio::test]
async fn a_question_for_the_chairman_disposes_of_the_activation_and_its_story_keeps_the_matter() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "sandbox": "off", "principal": { "enforceDisposition": "always" } }).to_string(),
    )
    .unwrap();
    let ask = (
        "a1",
        "ask_chairman",
        json!({ "category": "money", "headline": "The annual plan is cheaper", "must_convey": ["$96 a year."],
                "ask_user": "Buy the annual plan?", "done": true }),
    );
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done.")));
    let principal_model = principal_once(calls(vec![ask]));
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    let activation = chat.principal().wake(signal("Should we save on the plan?", None)).unwrap();
    let decision = decided(&paths, &activation).await;
    assert_eq!(principal_model.requests().len(), 1, "one model call");
    assert_eq!(decision.disposition, "stimulated_chat, asked_chairman");
    assert!(decision.summary.starts_with("Told the user: The annual plan is cheaper."), "{decision:?}");
    let events = read_activation(&paths, &activation).unwrap();
    let asked = events.iter().find_map(|event| match event {
        ActivationEvent::StimulatedChat { stimulus, .. } => Some(stimulus.clone()),
        _ => None,
    });
    let asked = asked.expect("the story keeps what chat was asked to put");
    assert_eq!(asked.category, Some(nypi_core::principal::ChairmanMatter::Money));
    assert_eq!(asked.ask_user.as_deref(), Some("Buy the annual plan?"));
    assert!(!events.iter().any(|event| matches!(event, ActivationEvent::Nudged { .. })));
    let tools = &principal_model.requests()[0].tools;
    let tool = |name: &str| tools.iter().find(|tool| tool.name == name).unwrap_or_else(|| panic!("{name} offered"));
    assert!(tool("stimulate_chat").parameters["properties"].get("ask_user").is_none());
    assert!(tool("stimulate_chat").parameters["properties"].get("choices").is_none());
    assert!(tool("ask_chairman").parameters["properties"].get("category").is_some());
}

/// A call in the same reply that failed keeps the activation going (decision D113), so the
/// Principal sees the failure and can recover.
#[tokio::test]
async fn a_failed_sibling_keeps_the_activation_going() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let escape = ("w1", "vault_write", json!({ "path": "../../escaped.md", "content": "x" }));
    let conclude = ("c1", "conclude_activation", json!({ "disposition": "noted_only", "reason": "filed it" }));
    let principal_model = principal_once(calls(vec![escape, conclude]));
    let runtime = runtime(home.path(), work.path());
    let (chat, _events) = chat::start(runtime, options(&FauxProvider::new(vec![]), &principal_model));
    let activation = chat.principal().wake(signal("File this", None)).unwrap();
    let decision = decided(&paths, &activation).await;
    let requests = principal_model.requests();
    assert_eq!(requests.len(), 2, "the failure is shown to the model");
    assert!(format!("{:?}", requests[1].messages).contains("leaves the vault"), "{:?}", requests[1].messages);
    assert_eq!(decision.summary, "Closing line.");
}

/// An urgent `P0` user interrupt (`[[INTERRUPT]]`) suspends a running `P0` activation and runs
/// ahead of it before the suspended `P0` resumes (instead of immediately resuming the suspended
/// `P0` because both share `Priority::P0`).
#[tokio::test]
async fn an_urgent_user_signal_interrupts_a_running_user_activation_and_runs_first() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let started = Arc::new(tokio::sync::Notify::new());
    let held = Arc::new(tokio::sync::Notify::new());
    let order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let principal_model = FauxProvider::answering({
        let (started, held, order) = (started.clone(), held.clone(), order.clone());
        let first_attempt = Arc::new(AtomicUsize::new(0));
        move |ctx| {
            let opened = first_said(ctx);
            if opened.contains("Stop that now") {
                order.lock().unwrap().push("interrupt".into());
                return Some(FauxResponse::tool_call(
                    "c1",
                    "conclude_activation",
                    json!({ "disposition": "already_handled", "reason": "stopped per user request" }),
                ));
            }
            if first_attempt.fetch_add(1, Ordering::SeqCst) == 0 {
                started.notify_one();
                return Some(FauxResponse {
                    steps: vec![FauxStep::Hold(held.clone()), FauxStep::Text("Never finishes first.".into())],
                    stop_reason: StopReason::Stop,
                    error: None,
                });
            }
            order.lock().unwrap().push("resumed".into());
            Some(FauxResponse::tool_call(
                "c2",
                "conclude_activation",
                json!({ "disposition": "already_handled", "reason": "user stopped it" }),
            ))
        }
    });
    let runtime = runtime(home.path(), work.path());
    let (chat, _events) = chat::start(runtime, options(&FauxProvider::new(vec![]), &principal_model));
    let slow = chat.principal().wake(signal("Research everything", None)).unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified()).await.unwrap();

    let interrupt = chat
        .principal()
        .wake(Trigger::user_signal("Stop that now", "interrupt", "User: Stop that now".into(), String::new(), None))
        .unwrap();
    let interrupt_decision = decided(&paths, &interrupt).await;
    assert!(interrupt_decision.summary.contains("stopped per user request"), "{interrupt_decision:?}");
    let slow_decision = decided(&paths, &slow).await;
    assert!(slow_decision.summary.contains("user stopped it"), "{slow_decision:?}");
    assert_eq!(*order.lock().unwrap(), ["interrupt", "resumed"], "interrupt ran before suspended P0 resumed");
    let story = read_activation(&paths, &slow).unwrap();
    assert!(
        story
            .iter()
            .any(|e| matches!(e, ActivationEvent::Suspended { by_activation, .. } if *by_activation == interrupt))
    );
    assert!(story.iter().any(|e| matches!(e, ActivationEvent::Resumed { delta_summary, .. } if delta_summary.contains("stopped per user request"))));
}

/// A request of the user's that joins the activation under way is told to be over, with the trace
/// it goes on in (decision D136): whoever asked follows that one from here, and nothing else will
/// carry the trace they know.
#[tokio::test]
async fn a_request_that_joins_names_the_trace_it_goes_on_in() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (started, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let principal_model = FauxProvider::answering({
        let (started, gate) = (started.clone(), gate.clone());
        move |ctx| {
            if tool_results(ctx) > 0 || last_said(ctx).contains("And the wind") {
                return Some(FauxResponse::text("Both noted."));
            }
            started.notify_one();
            Some(FauxResponse {
                steps: vec![
                    FauxStep::Hold(gate.clone()),
                    FauxStep::ToolCall {
                        id: "g1".into(),
                        name: "goals".into(),
                        arguments: json!({ "action": "list" }),
                    },
                ],
                stop_reason: StopReason::ToolUse,
                error: None,
            })
        }
    });
    let runtime = runtime(home.path(), work.path());
    let (chat, mut events) = chat::start(runtime, options(&FauxProvider::new(vec![]), &principal_model));
    let first = chat.principal().wake(signal("What is the weather?", None).with_trace("turn-1")).unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified()).await.unwrap();
    let second = chat.principal().wake(signal("And the wind?", None).with_trace("turn-2")).unwrap();
    let mut finished = Vec::new();
    while finished.len() < 2 {
        if let ModuleEvent::ActivationFinished { decision, .. } = next(&mut events).await {
            gate.notify_one();
            finished.push((decision.activation_id, decision.trace_id, decision.joined_trace));
        }
    }
    let trace = |trace: &str| Some(trace.to_string());
    assert_eq!(finished, [(second, trace("turn-2"), trace("turn-1")), (first, trace("turn-1"), None)]);
}

/// A batch review that sent one task back and then failed (decision D131): the task sent back
/// is the next round's, and the one it had not handled yet is not taken as accepted; it is
/// reviewed again, and only that review lets it go, with the user told.
#[tokio::test]
async fn a_batch_review_that_fails_after_sending_one_back_reviews_the_rest_again() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let gate = Arc::new(Notify::new());
    // The first round of each task waits until both are working, so they settle as a batch.
    let worker = FauxProvider::answering({
        let gate = gate.clone();
        move |ctx| {
            Some(if format!("{:?}", ctx.messages).contains("[Review of your report") {
                FauxResponse::text("Done: checked again.")
            } else {
                held(&gate, "Done: first round.")
            })
        }
    });
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[2 tasks settled") {
            if after_a_tool(ctx) {
                FauxResponse::error("the request was rejected: bad schema")
            } else {
                let task = opened.lines().find_map(|line| line.strip_prefix("Task: ")).unwrap_or_default();
                let task = task.split_whitespace().next().unwrap_or_default().to_string();
                FauxResponse::tool_call("p2", "continue_task", json!({ "task_id": task, "critique": "Check again." }))
            }
        } else if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            tell_the_user()
        } else {
            let start = |topic: &str| json!({ "topic": topic, "review_policy": "batch_unless_failed" });
            FauxResponse {
                steps: vec![
                    FauxStep::ToolCall { id: "s1".into(), name: "start_task".into(), arguments: start("Count A") },
                    FauxStep::ToolCall { id: "s2".into(), name: "start_task".into(), arguments: start("Count B") },
                ],
                stop_reason: StopReason::ToolUse,
                error: None,
            }
        })
    });
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    chat.principal().wake(signal("Count both", None)).unwrap();
    until("both tasks working", || chat.pool().running() == 2).await;
    // Let both first rounds finish, however late each began to wait.
    let release = tokio::spawn({
        let (gate, pool) = (gate.clone(), chat.pool().clone());
        async move {
            while pool.views().iter().any(|view| view.settled.is_none() && view.round == 0) {
                gate.notify_waiters();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    });
    let mut verdicts: Vec<(String, bool, bool, u32)> = Vec::new();
    while verdicts.iter().filter(|(_, accepted, _, _)| *accepted).count() < 2 {
        if let ModuleEvent::Reviewed { task, accepted, said, round, .. } = next(&mut events).await {
            verdicts.push((task, accepted, said, round));
        }
    }
    release.abort();
    let sent_back: Vec<_> = verdicts.iter().filter(|(_, accepted, _, _)| !accepted).collect();
    assert_eq!(sent_back.len(), 1, "{verdicts:?}");
    let other = verdicts.iter().find(|(task, ..)| *task != sent_back[0].0).unwrap().0.clone();
    let of_other: Vec<_> = verdicts.iter().filter(|(task, ..)| *task == other).collect();
    assert_eq!(of_other, [&(other.clone(), true, true, 0)], "let go only by a review that told the user: {verdicts:?}");
    let decisions = DecisionJournal::new(&Paths { home: home.path().to_path_buf() }).load();
    let again = format!("Review task {other} again");
    assert!(decisions.iter().any(|d| d.topic.starts_with(&again)), "it was reviewed again: {decisions:#?}");
}

/// A settlement the full queue has no room for (decision D131) is not left in the pool unsaid:
/// its task is let go and the user is told what it reported.
#[tokio::test]
async fn a_settlement_dropped_from_a_full_queue_is_let_go_and_told() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({
        "sandbox": "off",
        "chat": { "review": "always" },
        "principal": { "maxActivationsQueued": 1 },
    });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: counted 3 files.")));
    let busy = Arc::new(Notify::new());
    let principal_model = FauxProvider::answering({
        let busy = busy.clone();
        move |ctx| Some(if after_a_tool(ctx) { FauxResponse::text("Handled.") } else { held(&busy, "Noted.") })
    });
    let chat_model = phrasing_chat();
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&chat_model, &principal_model));
    // The Principal is busy with one request, and material that came in fills its queue.
    chat.principal().wake(signal("First thing", None)).unwrap();
    until("the Principal busy", || principal_model.requests().len() == 1).await;
    let inbound = Trigger::Inbound { source: "webhook".into(), note: "a note".into(), text: "news".into() };
    chat.principal().wake(inbound).unwrap();
    until("the queue full", || chat.principal().status().queued.len() == 1).await;
    // A task settles now: its review has no room.
    let brief = nypi_core::task_pool::TaskBrief { instruction: "count the files".into(), ..Default::default() };
    let started = chat.pool().start(brief, nypi_core::pulse::PulseSource::module("test"), None).await.unwrap();
    let (mut reviewed, mut told) = (None, None);
    while reviewed.is_none() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::Reviewed { task, accepted, said, round, .. } => {
                assert_eq!(task, started.task.0);
                reviewed = Some((accepted, said, round));
            }
            ModuleEvent::Replied { text, stimulus: true, .. } => told = Some(text),
            _ => {}
        }
    }
    assert_eq!(reviewed, Some((true, true, 0)));
    assert!(told.unwrap().contains("too much queued"));
    assert!(chat.pool().views().is_empty(), "the task was let go");
    busy.notify_waiters();
}

/// Drop the Tokio runtime with a Principal turn and a worker still running. The only
/// information shared with the next hub is the home on disk.
#[test]
fn hub_restart_reconciles_spawned_tasks_queued_requests_and_held_reviews() {
    use nypi_core::ledger::Ledger;
    use nypi_core::principal::Decision;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_owned() };
    // This recovery fixture explicitly assigns its tasks to the native worker.
    nypi_core::config::Settings::save_global(&paths, &["tasks", "runnerOrder"], json!(["native"])).unwrap();
    let boot = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let inbound = || Trigger::Inbound { source: "fixture".into(), note: "incoming".into(), text: "Material".into() };
    let (parent, queued, decided, held_id, sibling) = boot().block_on(async {
        let worker = FauxProvider::answering(|ctx| {
            Some(if format!("{:?}", ctx.messages).contains("short assignment") {
                FauxResponse::text("Done: short assignment complete.")
            } else {
                held(&Arc::default(), "Waiting.")
            })
        });
        let principal = FauxProvider::answering(|ctx| {
            let task = |id, topic| {
                FauxResponse::tool_call(
                    id,
                    "start_task",
                    json!({ "topic": topic, "runner": "native", "review_policy": "batch_unless_failed" }),
                )
            };
            Some(match tool_results(ctx) {
                0 => task("s1", "long assignment"),
                1 => task("s2", "short assignment"),
                _ => held(&Arc::default(), "Waiting."),
            })
        });
        let runtime = runtime_working(home.path(), work.path(), &worker);
        let (chat, _events) = chat::start_in_hub(runtime, options(&phrasing_chat(), &principal)).unwrap();
        let handle = chat.principal();
        let parent = handle.wake(signal("Start both tasks", None).with_trace("turn-parent")).unwrap();
        until("one held batch settlement", || handle.status().queued.iter().any(|a| a.kind == "taskSettled")).await;
        let held_id = handle.status().queued.into_iter().find(|a| a.kind == "taskSettled").unwrap().id;
        let ledger = Ledger::new(paths.ledger()).snapshot();
        assert_eq!(ledger.len(), 2);
        let sibling = ledger.values().find(|t| !t.state.is_terminal()).unwrap().id.clone();
        let queued = handle.wake(inbound()).unwrap();
        let decided = handle.wake(inbound()).unwrap();
        // The process can also die after appending a decision but before indexing its finish.
        handle
            .journal()
            .append(Decision {
                activation_id: decided.clone(),
                summary: "Already decided".into(),
                ..Default::default()
            })
            .unwrap();
        (parent, queued, decided, held_id, sibling)
    });
    let second = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else {
            FauxResponse::tool_call(
                "done",
                "conclude_activation",
                json!({ "disposition": "completed", "reason": "checked" }),
            )
        })
    });
    boot().block_on(async {
        let (chat, _) =
            chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &second)).unwrap();
        let handle = chat.principal();
        until("the recovered queued request finished", || {
            handle.journal().load().iter().any(|d| d.activation_id == queued)
        })
        .await;
        let decisions = handle.journal().load();
        let reconciled = decisions.iter().find(|d| d.activation_id == parent).unwrap();
        assert_eq!(reconciled.trace_id.as_deref(), Some("turn-parent"));
        assert_eq!(reconciled.tasks_touched.len(), 2);
        assert_eq!(decisions.iter().filter(|d| d.activation_id == decided).count(), 1);
        assert!(handle.status().queued.iter().any(|a| a.id == held_id));
        assert!(matches!(read_activation(&paths, &decided).unwrap().last(), Some(ActivationEvent::Finished { .. })));

        // The sibling settles in the new process. Its review takes the held dossier with it.
        let story = read_activation(&paths, &held_id).unwrap();
        let Some(ActivationEvent::Created { trigger, .. }) = story.first() else { panic!("missing settlement") };
        let Trigger::TaskSettled(mut other) = trigger.as_ref().clone() else { panic!("wrong trigger") };
        other.task = sibling.0.clone();
        let last = handle.wake(Trigger::TaskSettled(other)).unwrap();
        until("the batch review finished", || handle.journal().load().iter().any(|d| d.activation_id == last)).await;
        let batch = handle.journal().load().into_iter().find(|d| d.activation_id == last).unwrap();
        assert_eq!(batch.tasks_touched.len(), 2);
        assert!(
            activation_lines(&paths)
                .iter()
                .any(|line| line.id == held_id && line.state == "joined" && line.summary == last)
        );
        assert_eq!(Ledger::new(paths.ledger()).snapshot().len(), 2);
    });
    // A further restart consumes none of the finished work.
    boot().block_on(async {
        let model = FauxProvider::new(vec![]);
        let (chat, _) =
            chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        tokio::task::yield_now().await;
        assert!(chat.principal().status().queued.is_empty());
        assert!(model.requests().is_empty());
    });
}

/// Before any tool is admitted an interrupted model request can start from its original words.
#[test]
fn hub_restart_resumes_a_guarded_start_without_effects_under_its_original_id() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let boot = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let id = boot().block_on(async {
        let model = FauxProvider::answering(|_| Some(held(&Arc::default(), "Never delivered.")));
        let (chat, _) =
            chat::start_in_hub(runtime(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        let id = chat.principal().wake(signal("Check the calendar", None)).unwrap();
        until("the first model request", || !model.requests().is_empty()).await;
        id
    });
    boot().block_on(async {
        let model = FauxProvider::answering(|_| Some(FauxResponse::text("Checked.")));
        let (chat, _) =
            chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        until("the interrupted request completed", || {
            chat.principal().journal().load().iter().any(|d| d.activation_id == id)
        })
        .await;
        assert!(first_said(&model.requests()[0]).contains("Check the calendar"));
        assert_eq!(
            read_activation(chat.principal().paths(), &id)
                .unwrap()
                .iter()
                .filter(|e| matches!(e, ActivationEvent::Created { .. }))
                .count(),
            1
        );
    });
}

/// The typed story can predate its index after a crash. A join claim can predate the
/// parent's copy, and a dispatched tool can predate its receipt. Each has its own outcome.
#[tokio::test]
async fn orphaned_stories_recover_joined_words_without_repeating_an_uncertain_dispatch() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_owned() };
    for (id, words) in
        [("a-parent", "First request"), ("a-child", "Further instructions"), ("a-uncertain", "Already dispatched")]
    {
        let event = ActivationEvent::Created {
            at: chrono::Utc::now().to_rfc3339(),
            priority: nypi_core::principal::Priority::P0,
            topic: words.into(),
            trigger: Box::new(signal(words, None)),
            trace_id: Some(format!("turn-{id}")),
            cause: None,
        };
        nypi_vault::jsonl::append(&paths.activation_log(id), &event).unwrap();
    }
    nypi_vault::jsonl::append(
        &paths.activation_log("a-child"),
        &ActivationEvent::JoinedTo { at: "t".into(), parent: "a-parent".into() },
    )
    .unwrap();
    nypi_vault::jsonl::append(
        &paths.activation_log("a-uncertain"),
        &ActivationEvent::Dispatching { at: "t".into(), tool: "start_task".into(), call_id: "c1".into() },
    )
    .unwrap();
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("Handled.")));
    let (chat, _) =
        chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
    let handle = chat.principal();
    until("the parent decided", || handle.journal().load().iter().any(|d| d.activation_id == "a-parent")).await;
    let request = first_said(&model.requests()[0]);
    assert!(request.contains("First request") && request.contains("Further instructions"));
    let decisions = handle.journal().load();
    let uncertain = decisions.iter().find(|d| d.activation_id == "a-uncertain").unwrap();
    assert_eq!(uncertain.disposition, "interrupted");
    assert_eq!(uncertain.trace_id.as_deref(), Some("turn-a-uncertain"));
    assert!(decisions.iter().all(|d| d.activation_id != "a-child"));
    assert!(
        activation_lines(&paths).iter().any(|l| l.id == "a-child" && l.state == "joined" && l.summary == "a-parent")
    );
    // A retry of the same accepted id, even after it finished, cannot enqueue another turn.
    handle.wake_caused("a-parent".into(), signal("Duplicate", None), None).unwrap();
    assert_eq!(
        read_activation(&paths, "a-parent")
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ActivationEvent::Created { .. }))
            .count(),
        1
    );
    assert!(model.requests().iter().all(|ctx| !first_said(ctx).contains("Already dispatched")));
}

/// Neither a marker nor the fallback from a failed chat provider can claim a failed handoff.
#[tokio::test]
async fn chat_reports_a_failed_durable_handoff() {
    for reply in [FauxResponse::text("Checking.\n[[PRINCIPAL]]"), FauxResponse::error("bad request")] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let model = FauxProvider::new(vec![]);
        let (chat, mut events) =
            chat::start(runtime(home.path(), work.path()), options(&FauxProvider::new(vec![reply]), &model));
        let paths = chat.principal().paths().clone();
        std::fs::create_dir_all(paths.activations_index()).unwrap();
        chat.say("Look up the calendar");
        loop {
            match next(&mut events).await {
                ModuleEvent::ChatFailed { delegated, error, .. } => {
                    assert!(!delegated);
                    assert!(error.contains("handoff failed"));
                    break;
                }
                ModuleEvent::Replied { signalled: true, .. } => panic!("claimed handoff before acceptance"),
                _ => {}
            }
        }
        until("the turn's record", || !chat::read_turns(&paths).is_empty()).await;
        assert!(chat::read_turns(&paths).last().unwrap().signals_fired.is_empty());
        assert!(model.requests().is_empty());
    }
}

/// The hub's own start fails loudly when the Principal's accepted work cannot be restored: an
/// activation's story that does not read is an error from `start_in_hub`, never a conversation
/// whose Principal silently never runs. Planes that recover nothing (`chat::start`) still open.
#[tokio::test]
async fn planes_whose_principal_cannot_recover_do_not_open() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.activation_logs().join("a-bad.jsonl")).unwrap();
    let model = FauxProvider::new(vec![]);
    let opened = chat::start_in_hub(runtime(home.path(), work.path()), options(&phrasing_chat(), &model));
    let Err(error) = opened else { panic!("the planes opened on a Principal that cannot recover") };
    assert!(error.to_string().contains("could not recover the Principal's work"), "{error}");
    // Outside the hub nothing is recovered, so nothing stops these planes opening.
    let (chat, _) = chat::start(runtime(home.path(), work.path()), options(&phrasing_chat(), &model));
    assert!(chat.principal().wake(signal("Still here?", None)).is_ok());
}

/// A `direct` task's Done accepted before a crash (or a move) is delivered at the next start,
/// once, whether the Principal was busy and never reached it, or chat was already holding it to
/// tell, or it was told and only its receipt was left (in `direct.json`, or as chat's turn with
/// no journal line): one journal line and one message each, and a further restart delivers
/// nothing again.
#[tokio::test]
async fn a_direct_settlement_left_by_a_crash_is_delivered_once_at_the_next_start() {
    use nypi_core::principal::{Decision, Settled, Stimulus};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let settled = |task: &str, answer: &str| Settled {
        task: task.into(),
        ledger_task: None,
        round: 0,
        workspace: None,
        brief: nypi_core::task_pool::TaskBrief {
            instruction: format!("Look up {task}."),
            review_policy: nypi_core::task_pool::ReviewPolicy::Direct,
            ..Default::default()
        },
        status_kind: nypi_core::status::StatusKind::Done,
        status: "Done: looked".into(),
        answer: answer.into(),
        evidence: String::new(),
        review_attempts: 0,
    };
    // Three accepted before the stop. `a-told` was told and journaled: only its receipt is left.
    // `a-kept` reached chat's queue, not the journal. `a-left` the busy Principal never reached.
    DecisionJournal::new(&paths)
        .append(Decision {
            activation_id: "a-told".into(),
            trigger_kind: "taskDelivered".into(),
            disposition: "delivered_direct".into(),
            ..Default::default()
        })
        .unwrap();
    let pending = json!([
        { "id": "a-told", "settled": settled("t-told", "Told already.") },
        { "id": "a-kept", "settled": settled("t-kept", "Kept in chat's queue.") },
        { "id": "a-left", "settled": settled("t-left", "Sunny tomorrow.") },
        { "id": "a-said", "settled": settled("t-said", "Said before the crash.") },
    ]);
    std::fs::create_dir_all(home.path().join("principal")).unwrap();
    std::fs::write(home.path().join("principal/direct.json"), pending.to_string()).unwrap();
    let kept = Stimulus {
        activation: "a-kept".into(),
        kind: "result".into(),
        headline: "Look up t-kept.".into(),
        must_convey: vec!["Kept in chat's queue.".into()],
        direct: Some("a-kept".into()),
        ..Default::default()
    };
    std::fs::create_dir_all(home.path().join("chat")).unwrap();
    std::fs::write(home.path().join("chat/stimuli.json"), json!([{ "id": "w-kept", "stimulus": kept }]).to_string())
        .unwrap();
    // `a-said` was told by chat (its turn is logged, it left chat's queue), and the hub stopped
    // before the journal's line: only the receipt is written now, never a second message.
    let said = Stimulus { activation: "a-said".into(), direct: Some("a-said".into()), ..kept.clone() };
    let turn = json!({ "turnId": "c-said", "origin": "principalStimulus", "stimulus": said, "replyText": "Said." });
    std::fs::write(home.path().join("chat/turns.jsonl"), format!("{turn}\n")).unwrap();

    let told = |paths: &Paths| {
        chat::read_turns(paths)
            .into_iter()
            .filter(|turn| turn.origin == "principalStimulus")
            .filter_map(|turn| turn.stimulus.and_then(|stimulus| stimulus.direct))
            .collect::<Vec<_>>()
    };
    let delivered =
        |paths: &Paths, id: &str| DecisionJournal::new(paths).load().iter().filter(|d| d.activation_id == id).count();
    let model = FauxProvider::new(vec![]);
    {
        let (_chat, _events) =
            chat::start_in_hub(runtime(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        until("both left deliveries told", || told(&paths).len() >= 3).await;
        until("the receipts gone", || {
            std::fs::read_to_string(home.path().join("principal/direct.json")).is_ok_and(|text| text == "[]")
        })
        .await;
    }
    let mut once = told(&paths);
    once.sort();
    assert_eq!(once, ["a-kept", "a-left", "a-said"], "each told once, the ones already told not again");
    assert_eq!((delivered(&paths, "a-told"), delivered(&paths, "a-kept"), delivered(&paths, "a-left")), (1, 1, 1));
    assert_eq!(delivered(&paths, "a-said"), 1, "the receipt chat's turn proved owed");
    {
        let (_chat, _events) =
            chat::start_in_hub(runtime(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(told(&paths).len(), 3, "a further restart tells nothing again");
    assert_eq!((delivered(&paths, "a-kept"), delivered(&paths, "a-left"), delivered(&paths, "a-said")), (1, 1, 1));
    assert!(model.requests().is_empty(), "no activation of the Principal's for any of them");
}

/// A settled task the Principal cannot take (its handoff fails) is not stranded: the pool lets
/// it go, and whoever holds its report for the verdict hears the review ended, unsaid, so the
/// report is shown as it is.
#[tokio::test]
async fn a_settlement_the_principal_cannot_take_is_let_go_and_shown() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let stories = paths.activation_logs();
    // The worker's turn is when the task runs: from then, no new activation's story can be
    // written (the folder of stories is a file), so no activation can be accepted.
    let worker = FauxProvider::answering(move |_| {
        let _ = std::fs::remove_dir_all(&stories);
        let _ = std::fs::write(&stories, "not a folder");
        Some(FauxResponse::text("Done: counted three files."))
    });
    let principal_model = principal_starting(
        json!({ "instruction": "Count the files.", "workspace": false, "review_policy": "immediate" }),
    );
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, mut events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    chat.principal().wake(signal("How many files?", None)).unwrap();
    let reviewed = loop {
        if let ModuleEvent::Reviewed { accepted, said, round, .. } = next(&mut events).await {
            break (accepted, said, round);
        }
    };
    assert_eq!(reviewed, (true, false, 0), "ended unsaid, so the report is shown as it is");
    until("the pool let it go", || chat.pool().views().is_empty()).await;
    assert!(!principal_model.requests().iter().any(|ctx| first_said(ctx).starts_with("[A task settled")));
}

/// A scheduled prompt's occurrence is consumed only once its activation's start is written: a
/// start the store refuses leaves the occurrence accepted and the activation held, and it runs,
/// once, when the store takes writes again.
#[tokio::test]
async fn a_scheduled_prompt_whose_start_cannot_be_written_keeps_its_occurrence() {
    use nypi_core::schedule::{Action, Firing, Handoff, ScheduleStore, Trigger as When};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let gate = Arc::new(Notify::new());
    let model = {
        let gate = gate.clone();
        FauxProvider::answering(move |ctx| {
            Some(if after_a_tool(ctx) {
                FauxResponse::text("Handled.")
            } else if first_said(ctx).contains("Hold the line") {
                held(&gate, "Held.")
            } else {
                FauxResponse::tool_call(
                    "c",
                    "conclude_activation",
                    json!({ "disposition": "completed", "reason": "watered" }),
                )
            })
        })
    };
    let (chat, _events) = chat::start(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model));
    let handle = chat.principal();
    handle.wake(signal("Hold the line", None)).unwrap();
    until("the first activation runs", || !model.requests().is_empty()).await;

    let store = ScheduleStore::new(paths.schedules());
    let schedule = store
        .add(When::Every { minutes: 60 }, Action::Prompt { text: "Water the plants".into() }, "test", work.path(), true)
        .unwrap();
    let firing = Firing { schedule: store.get(&schedule).unwrap(), observed: None, at: chrono::Utc::now() };
    let number = store.record_fired(&firing).unwrap().unwrap();
    let trigger = Trigger::SchedulePrompt {
        schedule: schedule.clone(),
        occurrence: Some(number),
        text: "Water the plants".into(),
        goal: None,
        focus: None,
    };
    let id = nypi_core::principal::new_activation_id();
    handle.wake_caused(id.clone(), trigger, None).unwrap();
    until("the prompt queued", || handle.status().queued.iter().any(|a| a.id == id)).await;
    let handoff = || store.get(&schedule).unwrap().outstanding.get(&number).copied();
    assert_eq!(handoff(), Some(Handoff::Accepted));

    // From here the index refuses writes: the prompt's start cannot be recorded.
    let index = paths.activations_index();
    std::fs::remove_file(&index).unwrap();
    std::fs::create_dir_all(&index).unwrap();
    gate.notify_one();
    let tried =
        || read_activation(&paths, &id).unwrap().iter().any(|event| matches!(event, ActivationEvent::Started { .. }));
    until("its start was tried", tried).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let watered = || {
        let asked = model.requests();
        asked.iter().filter(|ctx| !after_a_tool(ctx) && first_said(ctx).contains("Water the plants")).count()
    };
    assert_eq!(watered(), 0, "nothing of it ran");
    assert_eq!(handoff(), Some(Handoff::Accepted), "its occurrence is still the hub's to start");
    assert!(handle.status().queued.iter().any(|a| a.id == id), "it is held, not lost");

    std::fs::remove_dir(&index).unwrap();
    until("it ran once the store took writes", || {
        DecisionJournal::new(&paths).load().iter().any(|d| d.activation_id == id)
    })
    .await;
    assert_eq!(watered(), 1);
    assert_eq!(handoff(), None, "consumed once its start was written");
}

/// A review that failed makes its retry durable before it is closed. A hub that stopped between
/// the two finds both open: the failed one is closed as superseded and only the retry reviews,
/// so the task is reviewed once, not twice.
#[tokio::test]
async fn a_failed_review_left_open_beside_its_retry_is_closed_not_run_again() {
    use nypi_core::principal::Settled;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    review_settings(home.path());
    let paths = Paths { home: home.path().to_path_buf() };
    let settled = |attempts: u8| Settled {
        task: "t-0a0b0c0d0e0f".into(),
        ledger_task: None,
        round: 0,
        workspace: None,
        brief: nypi_core::task_pool::TaskBrief { instruction: "Count the files.".into(), ..Default::default() },
        status_kind: nypi_core::status::StatusKind::Done,
        status: "Done: three files".into(),
        answer: "Three files.".into(),
        evidence: String::new(),
        review_attempts: attempts,
    };
    let story = |id: &str, attempts: u8, started: bool| {
        let created = ActivationEvent::Created {
            at: chrono::Utc::now().to_rfc3339(),
            priority: Priority::P1,
            topic: "Count the files.".into(),
            trigger: Box::new(Trigger::TaskSettled(Box::new(settled(attempts)))),
            trace_id: Some(id.into()),
            cause: None,
        };
        let mut lines = vec![serde_json::to_string(&created).unwrap()];
        if started {
            let start = ActivationEvent::Started { at: chrono::Utc::now().to_rfc3339(), guarded: true };
            lines.push(serde_json::to_string(&start).unwrap());
        }
        std::fs::create_dir_all(paths.activation_logs()).unwrap();
        std::fs::write(paths.activation_log(id), lines.join("\n") + "\n").unwrap();
    };
    story("a-failed", 0, true);
    story("a-retry", 1, false);
    let model = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) { FauxResponse::text("Handled.") } else { tell_the_user() })
    });
    let (chat, _events) =
        chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
    until("the retry reviewed", || DecisionJournal::new(&paths).load().iter().any(|d| d.activation_id == "a-retry"))
        .await;
    let decisions = DecisionJournal::new(&paths).load();
    let failed = decisions.iter().find(|d| d.activation_id == "a-failed").expect("the failed review closed");
    assert_eq!(failed.disposition, "error", "{failed:?}");
    assert!(matches!(read_activation(&paths, "a-failed").unwrap().last(), Some(ActivationEvent::Finished { .. })));
    let asked = model.requests();
    let reviews =
        asked.iter().filter(|ctx| !after_a_tool(ctx) && first_said(ctx).starts_with("[A task settled")).count();
    assert_eq!(reviews, 1, "reviewed once, by the retry");
    drop(chat);
}

/// A failed batch review can mix attempts: a task reviewed for the first time goes to a retry,
/// while one whose review had failed before is to be told as it stands. A hub that stopped after
/// the retry was made durable and before that task was told closes the failed review and tells
/// the user of the second task then; one already told (its `StimulatedChat` in the story) is not
/// told again, and the first task is reviewed once, by the retry.
#[tokio::test]
async fn a_mixed_batch_left_open_beside_its_retry_tells_what_the_retry_does_not_hold() {
    use nypi_core::principal::{Settled, Stimulus};
    const FIRST: &str = "t-0a0b0c0d0e01";
    const SECOND: &str = "t-0a0b0c0d0e02";
    let settled = |task: &str, attempts: u8| Settled {
        task: task.into(),
        ledger_task: None,
        round: 0,
        workspace: None,
        brief: nypi_core::task_pool::TaskBrief {
            instruction: format!("Count the files of {task}."),
            ..Default::default()
        },
        status_kind: nypi_core::status::StatusKind::Done,
        status: "Done: three files".into(),
        answer: "Three files.".into(),
        evidence: String::new(),
        review_attempts: attempts,
    };
    let told_of_second = |paths: &Paths| {
        read_activation(paths, "a-failed")
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(event, ActivationEvent::StimulatedChat { stimulus, .. }
                    if stimulus.task_ids.iter().any(|id| id == SECOND))
            })
            .count()
    };
    for already_told in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        review_settings(home.path());
        let paths = Paths { home: home.path().to_path_buf() };
        let created = |id: &str, trigger: Trigger| ActivationEvent::Created {
            at: chrono::Utc::now().to_rfc3339(),
            priority: Priority::P1,
            topic: "Count the files.".into(),
            trigger: Box::new(trigger),
            trace_id: Some(id.into()),
            cause: None,
        };
        let write = |id: &str, events: Vec<ActivationEvent>| {
            let lines: Vec<String> = events.iter().map(|event| serde_json::to_string(event).unwrap()).collect();
            std::fs::create_dir_all(paths.activation_logs()).unwrap();
            std::fs::write(paths.activation_log(id), lines.join("\n") + "\n").unwrap();
        };
        // The batch of a first-time task and one already reviewed once; its retry holds only the first.
        let batch = Trigger::TaskSettledBatch { tasks: vec![settled(FIRST, 0), settled(SECOND, 1)] };
        let mut failed = vec![
            created("a-failed", batch),
            ActivationEvent::Started { at: chrono::Utc::now().to_rfc3339(), guarded: true },
        ];
        if already_told {
            let stimulus = Stimulus {
                activation: "a-failed".into(),
                kind: "update".into(),
                headline: "A task finished, but reviewing it failed".into(),
                must_convey: vec!["Three files.".into()],
                task_ids: vec![SECOND.into()],
                task_rounds: [(SECOND.to_owned(), 0)].into(),
                trace_id: Some("a-failed".into()),
                ..Default::default()
            };
            failed.push(ActivationEvent::StimulatedChat { at: chrono::Utc::now().to_rfc3339(), stimulus });
        }
        write("a-failed", failed);
        write("a-retry", vec![created("a-retry", Trigger::TaskSettled(Box::new(settled(FIRST, 1))))]);
        let model = FauxProvider::answering(|ctx| {
            Some(if after_a_tool(ctx) { FauxResponse::text("Handled.") } else { tell_the_user() })
        });
        let (chat, _events) =
            chat::start_in_hub(runtime_as_set(home.path(), work.path()), options(&phrasing_chat(), &model)).unwrap();
        until("the retry reviewed", || {
            DecisionJournal::new(&paths).load().iter().any(|d| d.activation_id == "a-retry")
        })
        .await;
        let decisions = DecisionJournal::new(&paths).load();
        let closed = decisions.iter().find(|d| d.activation_id == "a-failed").expect("the failed review closed");
        assert_eq!(closed.disposition, "error", "{closed:?}");
        let story = read_activation(&paths, "a-failed").unwrap();
        assert!(matches!(story.last(), Some(ActivationEvent::Finished { .. })), "{story:?}");
        assert_eq!(told_of_second(&paths), 1, "the second task told once (already told: {already_told})");
        // The first task is the retry's alone: never told beside it, and reviewed once.
        assert!(!story.iter().any(|event| matches!(event, ActivationEvent::StimulatedChat { stimulus, .. }
            if stimulus.task_ids.iter().any(|id| id == FIRST))));
        let reviews = model
            .requests()
            .iter()
            .filter(|ctx| !after_a_tool(ctx) && first_said(ctx).starts_with("[A task settled"))
            .count();
        assert_eq!(reviews, 1, "reviewed once, by the retry");
        drop(chat);
    }
}

/// Settings for the batch tests: reviews on, a small queue of the Principal's.
fn small_queue_settings(home: &std::path::Path, queued: usize) {
    let settings = json!({
        "sandbox": "off",
        "chat": { "review": "always" },
        "retry": { "baseDelayMs": 300 },
        "principal": { "maxActivationsQueued": queued },
        "tasks": { "maxConcurrent": 32 },
    });
    std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
}

/// The activations let go because the queue was full, by the index's lines.
fn dropped_full(paths: &Paths) -> usize {
    activation_lines(paths)
        .iter()
        .filter(|line| line.state == "finished" && line.summary.contains("queue was full"))
        .count()
}

/// What the Principal was asked to open, its first call of each activation only.
fn openings(model: &FauxProvider) -> Vec<String> {
    model.requests().iter().filter(|ctx| !after_a_tool(ctx)).map(first_said).collect()
}

/// Thirty-two tasks started together settle as one review (decision D87), however small the
/// Principal's queue and whatever already waits in it: their settlements are joined into one
/// activation before it asks for a place, so none is dropped for want of room.
#[tokio::test]
async fn thirty_two_siblings_settle_as_one_review_in_a_small_queue() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    small_queue_settings(home.path(), 2);
    let paths = Paths { home: home.path().to_path_buf() };
    let gate = Arc::new(Notify::new());
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: counted.")));
    let principal_model = {
        let gate = gate.clone();
        FauxProvider::answering(move |ctx| {
            let opened = first_said(ctx);
            Some(if opened.contains("Start them all") {
                if after_a_tool(ctx) {
                    held(&gate, "Started.")
                } else {
                    let start = |n: usize| FauxStep::ToolCall {
                        id: format!("s{n}"),
                        name: "start_task".into(),
                        arguments: json!({ "topic": format!("Count part {n}"), "review_policy": "batch_unless_failed" }),
                    };
                    FauxResponse { steps: (0..32).map(start).collect(), stop_reason: StopReason::ToolUse, error: None }
                }
            } else if after_a_tool(ctx) {
                FauxResponse::text("Handled.")
            } else if opened.contains("tasks settled") || opened.starts_with("[A task settled") {
                tell_the_user()
            } else {
                FauxResponse::tool_call(
                    "c",
                    "conclude_activation",
                    json!({ "disposition": "completed", "reason": "read" }),
                )
            })
        })
    };
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    let handle = chat.principal();
    handle.wake(signal("Start them all", None)).unwrap();
    until("the first activation runs", || !principal_model.requests().is_empty()).await;
    // One waits in the queue already: room for one more.
    handle
        .wake(Trigger::Inbound { source: "fixture".into(), note: "incoming".into(), text: "Material".into() })
        .unwrap();
    until("all thirty-two settled and waiting", || {
        let views = chat.pool().views();
        views.len() == 32 && views.iter().all(|view| view.settled.is_some())
    })
    .await;
    until("their review queued", || handle.status().queued.iter().any(|a| a.kind == "taskSettledBatch")).await;
    gate.notify_one();
    until("the batch reviewed", || {
        DecisionJournal::new(&paths).load().iter().any(|d| d.trigger_kind == "taskSettledBatch")
    })
    .await;
    let decisions = DecisionJournal::new(&paths).load();
    assert_eq!(dropped_full(&paths), 0, "nothing dropped");
    let batch = decisions.iter().find(|d| d.trigger_kind == "taskSettledBatch").unwrap();
    assert_eq!(batch.tasks_touched.len(), 32, "{batch:?}");
    let reviews: Vec<_> = openings(&principal_model).into_iter().filter(|o| o.contains("settled")).collect();
    assert_eq!(reviews.len(), 1, "one review of all of them: {reviews:?}");
    assert!(reviews[0].starts_with("[32 tasks settled"), "{}", reviews[0]);
}

/// A settlement reviewed at once (one that failed) that finds the queue full is let go and told
/// alone: the Done sibling held for it stays held rather than being taken out of its hold only to
/// be dropped too, and is reviewed with the last sibling once there is room.
#[tokio::test]
async fn a_lead_the_full_queue_drops_leaves_its_held_siblings_held() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    small_queue_settings(home.path(), 2);
    let paths = Paths { home: home.path().to_path_buf() };
    let (gate, b_gate, c_gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()), Arc::new(Notify::new()));
    let worker = {
        let (b_gate, c_gate) = (b_gate.clone(), c_gate.clone());
        FauxProvider::answering(move |ctx| {
            let said = format!("{:?}", ctx.messages);
            Some(if said.contains("Part B") {
                FauxResponse {
                    steps: vec![FauxStep::Hold(b_gate.clone()), FauxStep::Text("Failed: part B broke.".into())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else if said.contains("Part C") {
                held(&c_gate, "Done: part C.")
            } else {
                FauxResponse::text("Done: part A.")
            })
        })
    };
    let principal_model = {
        let gate = gate.clone();
        FauxProvider::answering(move |ctx| {
            let opened = first_said(ctx);
            Some(if opened.contains("Start the three parts") {
                if after_a_tool(ctx) {
                    held(&gate, "Started.")
                } else {
                    let start = |part: &str| FauxStep::ToolCall {
                        id: format!("s-{part}"),
                        name: "start_task".into(),
                        arguments: json!({ "instruction": format!("Part {part}."), "review_policy": "batch_unless_failed" }),
                    };
                    FauxResponse {
                        steps: vec![start("A"), start("B"), start("C")],
                        stop_reason: StopReason::ToolUse,
                        error: None,
                    }
                }
            } else if after_a_tool(ctx) {
                FauxResponse::text("Handled.")
            } else if opened.contains("tasks settled") || opened.starts_with("[A task settled") {
                tell_the_user()
            } else {
                FauxResponse::tool_call(
                    "c",
                    "conclude_activation",
                    json!({ "disposition": "completed", "reason": "read" }),
                )
            })
        })
    };
    let runtime = runtime_working(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&phrasing_chat(), &principal_model));
    let handle = chat.principal();
    handle.wake(signal("Start the three parts", None)).unwrap();
    until("the first activation runs", || !principal_model.requests().is_empty()).await;
    for _ in 0..2 {
        let inbound = Trigger::Inbound { source: "fixture".into(), note: "incoming".into(), text: "Material".into() };
        handle.wake(inbound).unwrap();
    }
    // Part A is Done while B and C work: held for them.
    until("part A held", || handle.status().queued.iter().any(|a| a.kind == "taskSettled")).await;
    let held_a = handle.status().queued.into_iter().find(|a| a.kind == "taskSettled").unwrap().id;
    // Part B fails: reviewed at once, but the queue is full.
    b_gate.notify_one();
    until("part B dropped", || dropped_full(&paths) > 0).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(handle.status().queued.iter().any(|a| a.id == held_a), "part A is still held for part C");
    assert_eq!(dropped_full(&paths), 1, "only the lead was dropped");

    gate.notify_one();
    until("the inbound material handled", || {
        DecisionJournal::new(&paths).load().iter().filter(|d| d.trigger_kind == "inbound").count() == 2
    })
    .await;
    c_gate.notify_one();
    until("parts A and C reviewed together", || {
        DecisionJournal::new(&paths).load().iter().any(|d| d.trigger_kind == "taskSettledBatch")
    })
    .await;
    let decisions = DecisionJournal::new(&paths).load();
    let batch = decisions.iter().find(|d| d.trigger_kind == "taskSettledBatch").unwrap();
    assert_eq!(batch.tasks_touched.len(), 2, "{batch:?}");
    assert_eq!(dropped_full(&paths), 1);
}
