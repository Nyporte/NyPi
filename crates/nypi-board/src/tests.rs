//! The board end to end: a real runtime (faux provider) links to a running board, the board
//! shows its approval, and the owner's answer and stop reach the run.

use std::time::Duration;

use futures::StreamExt;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Message, text_of};
use nypi_board_proto::{InboxItem, Now, SpanLabel, Step, StoryStep, TaskDetail};
use nypi_core::board_link::CommittedLog;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::{Value, json};

use super::*;
use nypi_core::board_link::FlightReport;
use tokio::net::UnixListener;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A page of one file, so what the board does with the page's files is tested without a build.
static PAGE: &[(&str, &[u8])] =
    &[("index.html", b"<!doctype html><title>NyPi board</title>"), ("manifest.webmanifest", b"{\"name\":\"NyPi\"}")];

fn test_host() -> Host {
    Host { assets: PAGE }
}

struct Client {
    http: reqwest::Client,
    address: String,
}

impl Client {
    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(format!("{}{path}", self.address)).header("cookie", format!("nypi_board={TOKEN}"))
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        self.get(path).send().await.unwrap().json().await.unwrap()
    }

    async fn act(&self, csrf: &str, action: Value) -> Value {
        let request = self.http.post(format!("{}/api/action", self.address));
        let request = request.header("cookie", format!("nypi_board={TOKEN}")).header("x-board-csrf", csrf);
        request.json(&action).send().await.unwrap().json().await.unwrap()
    }

    /// The home screen once it shows what `ready` looks for.
    async fn now_until(&self, what: &str, ready: impl Fn(&Now) -> bool) -> Now {
        for _ in 0..100 {
            let now: Now = self.json("/api/now").await;
            if ready(&now) {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the board never showed {what}");
    }
}

/// A board as the hub hosts it (decision D127): it holds the home's desk, so every runtime made
/// afterwards in this test's process reports to it.
async fn start_board(home: &std::path::Path) -> Client {
    hosted_board(home, LOOK_HOSTED).await.1
}

/// A board as the hub hosts it, looking at the planes' logs itself every `look`.
async fn hosted_board(home: &std::path::Path, look: Duration) -> (Arc<Board>, Client) {
    let paths = Paths { home: home.to_path_buf() };
    let (desk, reports) = Desk::open(home).expect("one board for the home");
    let board = Board::with_look(paths, test_host(), TOKEN.into(), Some(desk), look);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(start(board.clone(), listener, Some(reports), tokio_util::sync::CancellationToken::new()));
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    (board, Client { http, address })
}

/// Hand the board `report` as a runtime of the process would.
fn report(home: &std::path::Path, report: Report) {
    Desk::of(home).expect("a board holds the desk").hand(report);
}

/// Chat's turn `id` in flight, as its reporter tells it whole.
fn chat_began(id: &str) -> Report {
    use nypi_core::flight::{FlightMeta, FlightOrigin, FlightTracker, Keeping, Plane};
    let mut meta = FlightMeta::new(Plane::Chat, id);
    meta.origin_kind = FlightOrigin::UserSay;
    meta.model = "fast".into();
    meta.turn_id = Some(format!("turn-{id}"));
    Report::Flight(FlightReport::Began(Box::new(FlightTracker::new(meta, Keeping::Whole).flight().clone())))
}

/// A piece chat's turn `id` wrote.
fn chat_wrote(id: &str, thinking: bool, text: &str) -> Report {
    use nypi_core::flight::{FlightChange, FlightKey, Plane};
    let key = FlightKey { plane: Plane::Chat, id: id.into() };
    Report::Flight(FlightReport::Changed { key, change: FlightChange::Delta { thinking, text: text.into() } })
}

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        // Saved, so a task's evidence manifest can be drawn from its session.
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap()
}

#[tokio::test]
async fn the_owner_answers_an_approval_and_stops_a_run_from_the_board() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let client = start_board(home.path()).await;

    let locked = client.http.get(format!("{}/api/now", client.address)).send().await.unwrap();
    assert_eq!(locked.status(), 401);
    let linked = client.http.get(format!("{}/task/x?token={TOKEN}", client.address)).send().await.unwrap();
    assert_eq!(linked.status(), 303);
    assert_eq!(linked.headers()["location"], "/task/x", "the token leaves the address bar");

    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("t1", "bash", json!({ "command": "git push origin main" })),
        FauxResponse::text("Blocked: the push was not approved."),
        FauxResponse::tool_call("t2", "bash", json!({ "command": "sleep 30" })),
        FauxResponse::text("Failed: stopped."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    client.now_until("the process", |now| now.processes.len() == 1).await;

    let live = client.get("/api/live?watch=*").send().await.unwrap();
    assert_eq!(live.headers()["content-type"], "text/event-stream");
    let mut live = live.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), live.next()).await.unwrap().unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).starts_with("event: now\ndata: {\"event\":\"now\""));

    let run = tokio::spawn(async move {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime.prompt("push it", &tx).await.unwrap();
        (runtime, outcome)
    });
    let now = client
        .now_until("the approval", |now| now.inbox.iter().any(|item| matches!(item, InboxItem::Approval { .. })))
        .await;
    let Some(InboxItem::Approval { id, summary, task, .. }) =
        now.inbox.iter().find(|item| matches!(item, InboxItem::Approval { .. }))
    else {
        panic!("{:?}", now.inbox)
    };
    assert_eq!(summary, "git push origin main");
    assert!(task.is_some(), "the approval names its task");
    assert!(matches!(now.processes[0].step, Step::Approval { .. }));

    let forged = client.act("wrong", json!({ "action": "approve", "id": id })).await;
    assert_eq!(forged["ok"], false, "an action without the page's CSRF value is refused");
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    let denied = client.act(&csrf, json!({ "action": "deny", "id": id, "reason": "keep it local" })).await;
    assert_eq!(denied["ok"], true, "{denied}");

    let (mut runtime, outcome) = tokio::time::timeout(Duration::from_secs(10), run).await.unwrap().unwrap();
    let result = outcome.new_messages.iter().find_map(|m| match m {
        Message::ToolResult(r) => Some(r.clone()),
        _ => None,
    });
    let result = result.unwrap();
    assert!(result.is_error && text_of(&result.content).contains("keep it local"));
    let again = client.act(&csrf, json!({ "action": "approve", "id": id })).await;
    assert_eq!(again["ok"], false, "an answered approval is gone");

    // The task's story, from the audit log.
    let tasks = Ledger::new(Paths { home: home.path().to_path_buf() }.ledger()).load();
    let task_id = tasks.keys().next().unwrap().0.clone();
    let detail: TaskDetail = client.json(&format!("/api/task/{task_id}")).await;
    let titles: Vec<String> = detail
        .steps
        .iter()
        .filter_map(|s| match s {
            StoryStep::Note { what, .. } => Some(format!("{what:?}")),
            StoryStep::Tool { name, .. } => Some(format!("tool {name}")),
            StoryStep::Ended { status, .. } => Some(format!("ended {status:?}")),
            _ => None,
        })
        .collect();
    assert!(
        titles.starts_with(&[
            "tool bash".into(),
            r#"ApprovalAsked { tool: "bash" }"#.into(),
            "ApprovalAnswered { approved: false }".into()
        ]),
        "{titles:?}"
    );
    assert_eq!(titles.last().map(String::as_str), Some("ended Blocked"), "{titles:?}");
    let activity: Vec<Value> = client.json("/api/activity?kind=task").await;
    assert_eq!(activity.len(), 1);
    assert_eq!((&activity[0]["kind"], &activity[0]["state"]), (&json!("task"), &json!("blocked")));
    // Its note, without the status word the standing beside it already says (decision D148).
    assert_eq!(activity[0]["detail"], "the push was not approved.");
    // A kind or a standing there is not names no row, as before the tags were typed.
    for none in ["kind=nothing", "state=nothing", "kind=task&state=done"] {
        let rows: Vec<Value> = client.json(&format!("/api/activity?{none}")).await;
        assert!(rows.is_empty(), "{none}: {rows:?}");
    }
    let blocked: Vec<Value> = client.json("/api/activity?state=blocked").await;
    assert_eq!(blocked.len(), 1);

    // Stop a run that would otherwise sleep for half a minute.
    let run = tokio::spawn(async move {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        runtime.prompt("wait a while", &tx).await.unwrap();
        runtime
    });
    let now = client.now_until("the sleeping tool", |now| matches!(now.processes[0].step, Step::Tool { .. })).await;
    let process = now.processes[0].id.clone();
    let stopped = client.act(&csrf, json!({ "action": "stop", "process": process })).await;
    assert_eq!(stopped["ok"], true, "{stopped}");
    let runtime = tokio::time::timeout(Duration::from_secs(10), run).await.expect("the stop reached the run").unwrap();
    client.now_until("the idle process", |now| now.processes[0].step == Step::Idle).await;
    let idle = client.act(&csrf, json!({ "action": "message", "process": process, "text": "hi" })).await;
    assert_eq!(idle["ok"], false, "nothing to steer");

    // A runtime that is gone leaves the board: its thread on the pulse bus ends with it, and
    // with that the link the bus was holding.
    drop(runtime);
    client.now_until("the process to leave", |now| now.processes.is_empty()).await;
}

/// The three planes on the board (decision D86): a conversation with chat, the Principal, and
/// a worker on scripted models leaves its logs, and every new endpoint shows them step by step,
/// linked to each other, with no secret in any answer.
#[tokio::test]
async fn the_planes_are_shown_step_by_step_and_linked() {
    use nypi_board_proto::{
        ActivationDetail, ActivationKind, ActivationState, ActivationStep, ChatView, GoalGroup, TurnOrigin,
        VaultNoteText, VaultView,
    };
    use nypi_core::chat::{self, ChatOptions, ModuleEvent};

    const SECRET: &str = "sk-board-test-0000-secret";
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        json!({ "principal":{"runnerOrder":["native"]}, "tasks":{"runnerOrder":["native"]}, "chat": { "model": "faux/faux-1", "review": "always" }, "sandbox": "off" }).to_string(),
    )
    .unwrap();
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/key").unwrap(), SECRET).unwrap();
    // A goal with its campaign in the vault.
    let goals = nypi_core::goals::GoalsFile::new(paths.goals());
    let goal = goals.add(nypi_core::goals::Term::Short, "Open the shop", &Default::default(), "test").unwrap();
    let change = nypi_core::goals::Change { vault: Some("10-projects/shop".into()), ..Default::default() };
    goals.update(&goal, &change, "test").unwrap();
    std::fs::create_dir_all(paths.vault().join("10-projects/shop")).unwrap();
    let plan = format!("# Shop\n\n## Workstreams & Milestones\n- [~] price list\n\nKey: {SECRET}\n");
    std::fs::write(paths.vault().join("10-projects/shop/plan.md"), plan).unwrap();

    let first_said = |ctx: &nypi_ai::Context| {
        let opening = ctx
            .messages
            .iter()
            .find_map(|m| match m {
                Message::User(user) => Some(text_of(&user.content)),
                _ => None,
            })
            .unwrap_or_default();
        nypi_core::principal::activation_text(&opening).to_string()
    };
    let last_said = |ctx: &nypi_ai::Context| {
        ctx.messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::User(user) => Some(text_of(&user.content)),
                _ => None,
            })
            .unwrap_or_default()
    };
    let mid_turn = |ctx: &nypi_ai::Context| matches!(ctx.messages.last(), Some(Message::ToolResult(_)));
    let chat_model = FauxProvider::answering(move |ctx| {
        Some(if last_said(ctx).contains("[The Principal asks you") {
            FauxResponse::text("The price list is done.")
        } else {
            FauxResponse::text("On it.\n[[PRINCIPAL]]")
        })
    });
    let goal_id = goal.clone();
    let principal_model = FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if mid_turn(ctx) {
            FauxResponse::text("Decided.")
        } else if opened.starts_with("[A task settled") {
            FauxResponse::tool_call(
                "p2",
                "stimulate_chat",
                json!({ "kind": "result", "headline": "Price list", "must_convey": ["The price list is done."] }),
            )
        } else {
            FauxResponse::tool_call(
                "p1",
                "start_task",
                json!({ "instruction": "Write the price list.", "done_when": "the list is in the vault", "goal": goal_id }),
            )
        })
    });
    let worker_model = FauxProvider::answering(|_| {
        Some(FauxResponse::text(&format!("Wrote it; the key is {SECRET}.\n\nDone: the price list is written.")))
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let options = ChatOptions {
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(principal_model.stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime, options);
    chat.say("Please write the price list for the shop.");
    let mut replies = 0;
    let mut reviewed = false;
    while replies < 2 || !reviewed {
        match tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap() {
            ModuleEvent::Replied { .. } => replies += 1,
            ModuleEvent::Reviewed { .. } => reviewed = true,
            _ => {}
        }
    }
    // The decisions are written as the activations finish, just after these events.
    for _ in 0..100 {
        if nypi_core::principal::DecisionJournal::new(&paths).load().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let client = start_board(home.path()).await;
    let mut answers: Vec<String> = Vec::new();
    let mut fetch = async |path: &str| -> String {
        let text = client.get(path).send().await.unwrap().text().await.unwrap();
        answers.push(text.clone());
        text
    };

    // Chat: the owner's turn with its signal, linked to the activation; the stimulus turn.
    let view: ChatView = serde_json::from_str(&fetch("/api/chat").await).unwrap();
    let owners = view.turns.iter().find(|turn| turn.origin == TurnOrigin::UserSay).unwrap();
    // Handed up by the reply's marker (decision D114): no tool, nothing of the marker shown.
    assert!(owners.tool_calls.is_empty() && owners.reply_text == "On it.", "{owners:?}");
    let signalled = owners.signals[0].activation.clone();
    let told = view.turns.iter().find(|turn| turn.origin == TurnOrigin::PrincipalStimulus).unwrap();
    assert_eq!(told.stimulus.as_ref().unwrap().must_convey, ["The price list is done."]);
    assert_eq!(told.reply_text, "The price list is done.");
    // The task the review told of opens beneath the bubble, by its ledger id.
    let task_ids = told.stimulus.as_ref().unwrap().task_ids.clone();
    assert_eq!(task_ids.len(), 1, "{told:?}");
    assert!(
        told.attachments
            .iter()
            .any(|a| matches!(a, nypi_board_proto::TurnAttachment::Report { task_id, title, .. } if *task_id == task_ids[0] && title == "Write the price list")),
        "{:?}",
        told.attachments
    );

    // The Principal: two activations, the owner's and the review, both finished. Each is reached
    // from the conversation: by the turn that signalled it, and by the turn it had chat tell.
    let now: Now = serde_json::from_str(&fetch("/api/now").await).unwrap();
    let principal = &now.planes.principal;
    assert!(principal.active.is_none(), "{principal:?}");
    assert_eq!(principal.decisions_today, 2);
    let reviewed = told.stimulus.as_ref().unwrap().activation.clone();
    let detail: ActivationDetail = serde_json::from_str(&fetch(&format!("/api/activation/{signalled}")).await).unwrap();
    let review: ActivationDetail = serde_json::from_str(&fetch(&format!("/api/activation/{reviewed}")).await).unwrap();
    let kinds = [&review.row, &detail.row].map(|row| (row.kind, row.state));
    assert_eq!(
        kinds,
        [
            (ActivationKind::TaskSettled, ActivationState::Finished),
            (ActivationKind::UserSignal, ActivationState::Finished)
        ]
    );
    let owner_row = &detail.row;
    assert_eq!((owner_row.id.as_str(), owner_row.goals.clone()), (signalled.as_str(), vec![goal.clone()]));
    // How each was disposed of (decision D87).
    assert_eq!(owner_row.disposition, "tasks_touched");
    assert!(review.row.disposition.contains("stimulated_chat"), "{:?}", review.row);
    let task_id = owner_row.tasks[0].clone();

    // The owner's activation, step by step: its model turn, the start_task linking the task.
    assert!(detail.trigger.contains("Please write the price list") && detail.started.is_some());
    assert!(detail.steps.iter().any(|step| matches!(
        step,
        ActivationStep::Tool { name, task: Some(task), .. } if name == "start_task" && *task == task_id
    )));
    assert!(matches!(detail.steps.last(), Some(ActivationStep::Finished { .. })));
    // What it was handed before its first call: the campaign the owner's words name (D88).
    let briefing = detail.briefing.as_ref().expect("a briefing pack");
    let plan =
        briefing.items.iter().find(|item| item.kind == nypi_board_proto::BriefingKind::Plan).expect("the shop's plan");
    assert_eq!(plan.path.as_deref(), Some("10-projects/shop/plan.md"));
    assert!(plan.text.contains("- [~] price list"));
    assert!(review.steps.iter().any(|step| matches!(step, ActivationStep::Stimulus { .. })));
    let missing = client.get("/api/activation/a-none").send().await.unwrap();
    assert_eq!(missing.status(), 404);

    // The task: up to its goal and activation, its plan and workspace, the review's verdict.
    let task: TaskDetail = serde_json::from_str(&fetch(&format!("/api/task/{task_id}")).await).unwrap();
    assert_eq!((task.goal_id.as_deref(), task.activation.as_deref()), (Some(goal.as_str()), Some(signalled.as_str())));
    assert!(task.plan.as_ref().unwrap().text.contains("- [~] price list"));
    assert!(task.brief.as_ref().unwrap().contains("Write the price list."));
    assert!(task.steps.iter().any(|step| matches!(step, StoryStep::Review { accepted: true, .. })), "{:?}", task.steps);
    assert_eq!(task.rounds, 0);
    // And what the Principal reviewed it by: no report.md, the manifest of its session (D87).
    assert!(task.report.is_none());
    // Typed for the page (D159): the report cites nothing, so no step is listed.
    let manifest = task.manifest.as_ref().expect("the manifest");
    assert!(manifest.entries.is_empty(), "{manifest:?}");
    assert!(task.verified_refs.is_empty() && !task.unchecked_change);

    // Now: the planes, and the task under its goal.
    assert!(now.planes.chat.has_model, "{:?}", now.planes.chat);
    let group: &GoalGroup = now.campaigns.iter().find(|group| group.goal.is_some()).unwrap();
    let card = group.goal.as_ref().unwrap();
    assert_eq!((card.id.as_str(), card.plan.as_deref()), (goal.as_str(), Some("10-projects/shop/plan.md")));
    assert_eq!(group.tasks[0].id, task_id);

    // The vault: the goal with its plan, the folders, and a note read through the vault.
    let vault: VaultView = serde_json::from_str(&fetch("/api/vault").await).unwrap();
    assert_eq!(vault.goals[0].tasks, 1);
    let projects = vault.folders.iter().find(|folder| folder.name == "10-projects").unwrap();
    assert!(projects.notes.iter().any(|note| note.path == "10-projects/shop/plan.md"));
    let note: VaultNoteText = serde_json::from_str(&fetch("/api/vault?path=10-projects/shop/plan.md").await).unwrap();
    assert!(note.text.contains("price list"));
    let outside = client.get("/api/vault?path=../settings.json").send().await.unwrap();
    assert_eq!(outside.status(), 400, "only notes of the vault");

    // What no client reads is not served (decision D147), the System map among it since
    // decision D151.
    for gone in ["/api/principal", "/api/system", "/api/topology"] {
        assert_eq!(client.get(gone).send().await.unwrap().status(), 404, "{gone}");
    }

    // The live stream sends the conversation and the activation.
    let live = client.get(&format!("/api/live?chat=1&activation={signalled}")).send().await.unwrap();
    let mut live = live.bytes_stream();
    let mut seen = String::new();
    while !(seen.contains("event: chat") && seen.contains("event: activation")) {
        let chunk = tokio::time::timeout(Duration::from_secs(5), live.next()).await.unwrap().unwrap().unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    answers.push(seen);

    for answer in &answers {
        assert!(!answer.contains(SECRET), "a secret reached the board: {answer}");
    }

    // Saying something from the board goes to the daemon's conversation; without one, it says so.
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    let said = client.act(&csrf, json!({ "action": "say", "text": "hello" })).await;
    assert_eq!(said["ok"], false);
    // A board the hub hosts before the hub's conversation is up says to try again.
    assert_eq!(said["outcome"], json!({ "code": "hubStarting" }), "{said}");
}

/// A chat turn already in flight when the Chat screen opens is shown at once (decision D89):
/// `/api/chat` carries what chat is doing, as the process's link last said.
#[tokio::test]
async fn the_chat_screen_opens_on_a_turn_in_flight() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let view: nypi_board_proto::ChatView = client.json("/api/chat").await;
    assert!(view.live.is_none(), "nothing in flight");

    report(home.path(), chat_began("p-1"));
    report(home.path(), chat_wrote("p-1", false, "Atlas renews"));
    let mut live = None;
    for _ in 0..100 {
        let view: nypi_board_proto::ChatView = client.json("/api/chat").await;
        if view.live.is_some() {
            live = view.live;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let live = live.expect("the turn in flight");
    assert!(matches!(live.step, Step::Writing { .. }) && live.tail == "Atlas renews", "{live:?}");
    assert_eq!((live.turn_id.as_deref(), live.brief), (Some("turn-p-1"), false), "what it is about, whole");
    let now: Now = client.json("/api/now").await;
    assert_eq!(now.planes.chat.live.map(|live| live.text), Some("Atlas renews".into()), "/api/now has it whole");
}

/// A page opened in the middle of a turn has everything written so far, from `/api/chat` and
/// from the live stream's first events, and then each piece once (decision D101).
#[tokio::test]
async fn a_page_opened_mid_turn_catches_up_and_then_streams() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    report(home.path(), chat_began("p-1"));
    report(home.path(), chat_wrote("p-1", true, "Check the renewal."));
    report(home.path(), chat_wrote("p-1", false, "Atlas renews "));
    let mut caught = None;
    for _ in 0..100 {
        let view: nypi_board_proto::ChatView = client.json("/api/chat").await;
        if let Some(live) = view.live.filter(|live| live.seq == 2) {
            caught = Some(live);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let caught = caught.expect("the turn in flight");
    assert_eq!((caught.thinking.as_str(), caught.text.as_str()), ("Check the renewal.", "Atlas renews "));

    // The stream opens on the whole flight, then brings the next piece with its number.
    let response = client.get("/api/live?chat=1").send().await.unwrap();
    let mut body = response.bytes_stream();
    let mut seen = String::new();
    let read_until = async |body: &mut _, seen: &mut String, what: &str| {
        let body: &mut (dyn futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin) = body;
        while !seen.contains(what) {
            let chunk = tokio::time::timeout(Duration::from_secs(5), body.next()).await.unwrap().unwrap().unwrap();
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    };
    read_until(&mut body, &mut seen, "event: plane\n").await;
    read_until(&mut body, &mut seen, "\n\n").await;
    let first_plane = seen.split("event: plane\ndata: ").nth(1).unwrap().split("\n\n").next().unwrap().to_string();
    let first: nypi_board_proto::LiveEvent = serde_json::from_str(&first_plane).unwrap();
    let nypi_board_proto::LiveEvent::Plane { live } = first else { panic!("{first_plane}") };
    assert_eq!((live.text.as_str(), live.seq), ("Atlas renews ", 2));
    report(home.path(), chat_wrote("p-1", false, "on 3 June."));
    // The piece itself, not chat's view, which the stream sends as it opens with the flight whole.
    read_until(&mut body, &mut seen, "\"text\":\"on 3 June.\"").await;
    let delta = seen.split("event: planeDelta\ndata: ").nth(1).unwrap().split("\n\n").next().unwrap();
    let delta: nypi_board_proto::LiveEvent = serde_json::from_str(delta).unwrap();
    assert!(matches!(delta, nypi_board_proto::LiveEvent::PlaneDelta { seq: 3, thinking: false, .. }), "{delta:?}");
}

/// A join request is an inbox card on the board (decision D93), answered with its buttons.
#[tokio::test]
async fn a_join_request_is_answered_on_the_board() {
    use nypi_mesh::pairing::{self, JoinAnswer, NewRequest, PeerKind, Trust};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let request = pairing::open_request(
        &paths,
        NewRequest {
            kind: PeerKind::Machine,
            name: "macbook".into(),
            system: "macos aarch64".into(),
            from: "192.168.1.30:51000".into(),
            code: "482913".into(),
            key: "ab".into(),
            instance_id: "i".into(),
        },
    )
    .unwrap();
    let client = start_board(home.path()).await;
    let now = client.now_until("the request", |now| !now.inbox.is_empty()).await;
    let InboxItem::Join { name, code, asker, .. } = &now.inbox[0] else { panic!("{:?}", now.inbox) };
    assert_eq!((name.as_str(), code.as_str(), asker.as_str()), ("macbook", "482913", "machine"));
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    let admitted = client.act(&csrf, json!({ "action": "admit", "code": "482913", "execOnly": true })).await;
    assert_eq!(admitted["ok"], true, "{admitted}");
    assert_eq!(
        pairing::request(&paths, &request.id).unwrap().answer,
        Some(JoinAnswer::Admit { trust: Trust::ExecOnly })
    );
    let again = client.act(&csrf, json!({ "action": "refuse", "code": "482913" })).await;
    assert_eq!(again["ok"], false, "the first answer counts: {again}");
}

/// A browser through the entry (decision D94): the relay passes it to the hub, the hub to the
/// board's public socket. Without a session it gets only the gate page, and once its button is
/// pressed the page that waits to be admitted (the local token is not taken there); the user is
/// asked where join requests go; admitted, its
/// cookie opens the board and its live stream; what it sees is scrubbed; and removing it ends
/// the session at once.
#[tokio::test]
async fn a_browser_through_the_entry_is_admitted_like_a_machine() {
    use nypi_core::config::RelaySettings;
    use nypi_mesh::pairing::{self, JoinAnswer, PeerKind, Peers, Trust};
    const SECRET: &str = "sk-entry-0123456789abcdef";
    let (home, work, relay_home) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/key").unwrap(), SECRET).unwrap();

    // The board as the hub hosts it (decision D127): on a runtime of its own, handed the entry's
    // browsers in the process.
    let hosted = super::host(&paths, test_host(), true, 0).unwrap();

    // The relay, and the hub registered at it.
    let relay = nypi_mesh::relay::Relay::new(
        &Paths { home: relay_home.path().to_path_buf() },
        nypi_hub::mesh::relay(&RelaySettings::default()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let entry = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(nypi_mesh::relay::serve(listener, relay.clone()));
    nypi_mesh::instance::Instance::new_hub(&paths, "mini").unwrap().save(&paths).unwrap();
    let faux = FauxProvider::new(vec![]);
    let shutdown = tokio_util::sync::CancellationToken::new();
    let network = nypi_hub::daemon::Network {
        listeners: Vec::new(),
        directions: nypi_mesh::direct::Directions::fixed(Vec::new(), Vec::new()),
        lan: None,
        entry: Some(entry.clone()),
        follow_entry: false,
        public_address: None,
        port_mapping: false,
        board: Some(hosted.clone()),
        admin: Default::default(),
    };
    tokio::spawn(nypi_hub::daemon::serve_hub(
        runtime(home.path(), work.path(), &faux),
        UnixListener::bind(home.path().join("d.sock")).unwrap(),
        shutdown.clone(),
        None,
        Some(nypi_hub::nodes::Nodes::open(&paths)),
        network,
    ));
    for _ in 0..500 {
        if relay.has_hub() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(relay.has_hub());

    let browser = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let phone = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)";
    // Looking asks nothing (decision D104): the gate page, without a cookie or a request.
    let gate = browser
        .get(format!("{entry}/"))
        .header("user-agent", phone)
        .header("cf-connecting-ip", "203.0.113.20")
        .send()
        .await
        .unwrap();
    assert_eq!(gate.status(), 200);
    assert!(gate.headers().get("set-cookie").is_none());
    assert!(gate.text().await.unwrap().contains("action=\"/pair?next=/\""));
    assert!(pairing::pending(&paths).is_empty(), "no request for a look");
    // The button asks, and the browser goes on to the page that waits.
    let asked = browser
        .post(format!("{entry}/pair?next=/"))
        .header("user-agent", phone)
        .header("cf-connecting-ip", "203.0.113.20")
        .send()
        .await
        .unwrap();
    assert_eq!(asked.status(), 303);
    assert_eq!(asked.headers().get("location").unwrap(), "/");
    let set = asked.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("Secure") && set.contains("SameSite=Strict"), "{set}");
    let cookie = set.split(';').next().unwrap().to_string();
    let waiting = browser.get(format!("{entry}/")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(waiting.status(), 401);
    let page = waiting.text().await.unwrap();
    let request = pairing::pending(&paths).pop().expect("a request");
    assert_eq!((request.kind, request.from.as_str()), (PeerKind::Browser, "203.0.113.20"));
    assert!(page.contains(&nypi_node::identity::spaced(&request.code)), "the page shows the code: {page}");

    // Nothing of the board without a session, and the local token is not taken here.
    for with in [cookie.clone(), format!("nypi_board={TOKEN}")] {
        let locked = browser.get(format!("{entry}/api/now")).header("cookie", with).send().await.unwrap();
        assert_eq!(locked.status(), 401);
        assert!(locked.text().await.unwrap().contains("not admitted"));
    }

    // The user is told where join requests go; a browser is never admitted as exec-only.
    for _ in 0..500 {
        if std::fs::read_to_string(paths.outbox()).unwrap_or_default().contains(&request.code) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(std::fs::read_to_string(paths.outbox()).unwrap_or_default().contains(&request.code));
    let exec_only = pairing::answer(&paths, &request.code, JoinAnswer::Admit { trust: Trust::ExecOnly });
    assert!(exec_only.unwrap_err().contains("browser"));
    pairing::answer(&paths, &request.code, JoinAnswer::Admit { trust: Trust::Personal }).unwrap();

    // Admitted: the page goes on, and the cookie opens the board.
    let get = |path: &str| browser.get(format!("{entry}{path}")).header("cookie", &cookie).header("user-agent", phone);
    let admitted = get("/chat?activation=a-1").send().await.unwrap();
    assert_eq!(admitted.status(), 303);
    assert_eq!(admitted.headers().get("location").unwrap(), "/chat?activation=a-1", "the query is kept (D99)");
    let peers = Peers::open(&paths).list();
    let admitted = peers.values().find(|peer| peer.kind == PeerKind::Browser).expect("in the register");
    assert_eq!((admitted.name.as_str(), admitted.trust), ("iphone-browser", Trust::Personal));
    assert!(!peers.keys().any(|key| cookie.contains(key.as_str())), "the register keeps a hash, not the cookie");
    assert_eq!(get("/api/now").send().await.unwrap().status(), 200);

    // What it sees is scrubbed: another browser whose user agent carries a secret asks, and the
    // admitted one sees the request without the secret.
    let other =
        browser.post(format!("{entry}/pair")).header("user-agent", format!("curl {SECRET}")).send().await.unwrap();
    assert_eq!(other.status(), 303);
    let mut shown = String::new();
    for _ in 0..100 {
        shown = get("/api/now").send().await.unwrap().text().await.unwrap();
        if shown.contains("curl") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(shown.contains("curl") && !shown.contains(SECRET), "{shown}");

    // The live stream works through the entry, and ends when the browser is removed.
    let mut live = get("/api/live").send().await.unwrap().bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(10), live.next()).await.unwrap().unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("data:"), "{first:?}");
    assert_eq!(Peers::open(&paths).remove("iphone-browser").unwrap(), 1);
    let ended = tokio::time::timeout(Duration::from_secs(10), async { while let Some(Ok(_)) = live.next().await {} });
    assert!(ended.await.is_ok(), "the stream ended");
    assert_eq!(get("/api/now").send().await.unwrap().status(), 401, "and the session with it");
    shutdown.cancel();
}

/// Decision D99: the page's files carry an `ETag` and are revalidated (`304 Not Modified` while the
/// browser has them, `private, no-cache`), while the API keeps `no-store`.
#[tokio::test]
async fn the_pages_files_are_revalidated_and_the_api_is_never_stored() {
    let fresh = web::file_response("board.js", b"console.log(1)", false, None);
    assert_eq!(fresh.status(), 200);
    let tag = fresh.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(fresh.headers().get("cache-control").unwrap(), "private, no-cache");
    let again = web::file_response("board.js", b"console.log(1)", false, Some(&tag));
    assert_eq!(again.status(), 304);
    assert_eq!(again.headers().get("etag").unwrap().to_str().unwrap(), tag);
    let body = http_body_util::BodyExt::collect(again.into_body()).await.unwrap().to_bytes();
    assert!(body.is_empty(), "no body with a 304");
    let weak = format!("W/{tag}, \"other\"");
    assert_eq!(web::file_response("board.js", b"console.log(1)", false, Some(&weak)).status(), 304);
    let changed = web::file_response("board.js", b"console.log(2)", false, Some(&tag));
    assert_eq!(changed.status(), 200, "another file, another tag");

    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let api = client.get("/api/now").send().await.unwrap();
    assert_eq!(api.headers().get("cache-control").unwrap(), "no-store");
    {
        let page = client.get("/").send().await.unwrap();
        let tag = page.headers().get("etag").expect("the page is tagged").clone();
        assert_eq!(page.headers().get("cache-control").unwrap(), "private, no-cache");
        let again = client.get("/").header("if-none-match", tag).send().await.unwrap();
        assert_eq!(again.status(), 304);
    }
}

/// `nypi board` while a board runs opens it where the user is (decision D102): NyPi.app on a Mac
/// that has it, else the default browser at the link.
#[test]
fn a_running_board_is_opened_in_the_app_or_the_browser() {
    let link = "http://127.0.0.1:7878/?token=t";
    if cfg!(target_os = "macos") {
        assert_eq!(opener(link, None), Some(("open", vec![link.to_string()])));
        let app = std::path::Path::new("/Applications/NyPi.app");
        assert_eq!(opener(link, Some(app)), Some(("open", vec!["-a".to_string(), app.display().to_string()])));
    }
}

/// One request of a browser through the entry, handed to the board in the process as the hub
/// hands it over (decision D127): the status, the head (lowercased), and the body.
async fn public_request(board: &Arc<Board>, head: &str) -> (u16, String, String) {
    use tokio::io::AsyncWriteExt;
    let (mut browser, hub_side) = tokio::io::duplex(1 << 16);
    tokio::spawn(web::serve_public(board.clone(), Box::new(hub_side)));
    let request = format!("{head}\r\nHost: nypi.example.com\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    browser.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut browser, &mut answer).await.unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let (top, body) = answer.split_once("\r\n\r\n").unwrap_or((answer.as_str(), ""));
    let status = top.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    (status, top.to_ascii_lowercase(), body.to_string())
}

fn header_of(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| line.strip_prefix(&format!("{name}: ")).map(str::to_string))
}

/// Decision D104: a browser without a session that only looks (`GET`, `HEAD`: a monitor, a link
/// preview, a crawler) gets the gate page and makes no join request; only its button
/// (`POST /pair`) asks, once, and the browser then waits and is admitted as before.
#[tokio::test]
async fn looking_through_the_entry_asks_nothing_and_the_button_asks_once() {
    use nypi_mesh::pairing::{self, JoinAnswer, Trust};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);

    for _ in 0..50 {
        let (status, head, body) = public_request(&board, "GET / HTTP/1.1").await;
        assert_eq!(status, 200);
        assert!(header_of(&head, "set-cookie").is_none(), "{head}");
        assert_eq!(header_of(&head, "cache-control").as_deref(), Some("no-store"));
        assert!(body.contains("action=\"/pair?next=/\"") && body.contains("申请访问"), "{body}");
        let (status, head, body) = public_request(&board, "HEAD / HTTP/1.1").await;
        assert_eq!(status, 200);
        assert!(header_of(&head, "set-cookie").is_none() && body.is_empty(), "{head}{body}");
    }
    assert!(pairing::pending(&paths).is_empty(), "no request for a look");
    assert!(!paths.join_requests().exists(), "and the day's count is untouched");

    // Where the browser was going is carried by the button, as a path of the board's own.
    let (_, _, body) = public_request(&board, "GET /chat?activation=a-1 HTTP/1.1").await;
    assert!(body.contains("action=\"/pair?next=/chat%3Factivation%3Da-1\""), "{body}");
    assert!(body.contains("href=\"/chat?activation=a-1\""), "an admitted browser that came from elsewhere: {body}");
    for other in ["PUT / HTTP/1.1", "POST / HTTP/1.1", "DELETE /chat HTTP/1.1", "GET /pair HTTP/1.1"] {
        let (status, ..) = public_request(&board, other).await;
        let expected = if other.starts_with("GET") { 200 } else { 405 };
        assert_eq!(status, expected, "{other}");
    }
    assert_eq!(public_request(&board, "POST /api/action HTTP/1.1").await.0, 401);
    assert!(pairing::pending(&paths).is_empty());

    // The button asks: one request, the pending session's cookie, and on to where it was going.
    let (status, head, _) = public_request(&board, "POST /pair?next=%2F%2Fevil.example.com HTTP/1.1").await;
    assert_eq!(status, 303);
    assert_eq!(header_of(&head, "location").as_deref(), Some("/"), "never off the board");
    let (status, head, _) = public_request(&board, "POST /pair?next=%2Fchat%3Factivation%3Da-1 HTTP/1.1").await;
    assert_eq!(status, 303);
    assert_eq!(header_of(&head, "location").as_deref(), Some("/chat?activation=a-1"));
    let set = header_of(&head, "set-cookie").expect("the pending session's cookie");
    assert!(set.contains("httponly") && set.contains("secure") && set.contains("samesite=strict"), "{set}");
    let cookie = set.split(';').next().unwrap().to_string();
    assert_eq!(pairing::pending(&paths).len(), 2);
    let with = |line: &str| format!("{line}\r\nCookie: {cookie}");

    // Pressed again, the button asks nothing more.
    let (status, head, _) = public_request(&board, &with("POST /pair?next=%2Fchat HTTP/1.1")).await;
    assert_eq!((status, header_of(&head, "location").as_deref()), (303, Some("/chat")));
    assert!(header_of(&head, "set-cookie").is_none());
    assert_eq!(pairing::pending(&paths).len(), 2);

    // Waiting, then admitted: the same cookie is the session.
    let (status, _, body) = public_request(&board, &with("GET /chat?activation=a-1 HTTP/1.1")).await;
    assert_eq!(status, 401);
    let request =
        pairing::pending(&paths).into_iter().find(|request| body.contains(&nypi_node::identity::spaced(&request.code)));
    let request = request.expect("the waiting page shows this browser's code");
    assert_eq!(public_request(&board, &with("GET /api/now HTTP/1.1")).await.0, 401);
    pairing::answer(&paths, &request.code, JoinAnswer::Admit { trust: Trust::Personal }).unwrap();
    let (status, head, _) = public_request(&board, &with("GET /chat?activation=a-1 HTTP/1.1")).await;
    assert_eq!((status, header_of(&head, "location").as_deref()), (303, Some("/chat?activation=a-1")));
    assert_eq!(public_request(&board, &with("GET /api/now HTTP/1.1")).await.0, 200);
}

/// DESIGN-5: every page a browser gets before it is admitted, and the page that says the board's
/// own is not built, speak the board's language (`<html lang=zh-CN>`, a viewport for a phone)
/// and hold nothing the Content-Security-Policy refuses: no `<style>` and no `<script>`, only
/// inline `style` attributes. Routes, statuses, the form, and the CSP itself are as they were.
#[tokio::test]
async fn the_entrys_pages_speak_chinese_and_need_no_style_or_script() {
    use nypi_mesh::pairing::{self, JoinAnswer};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    let page_like = |status: u16, head: &str, body: &str, words: &str| {
        assert!(body.starts_with("<!doctype html><html lang=zh-CN>"), "{status}: {body}");
        assert!(body.contains("name=viewport") && body.contains("<title>NyPi 看板</title>"), "{body}");
        assert!(body.contains(words), "{status}: {body}");
        let lower = body.to_ascii_lowercase();
        assert!(!lower.contains("<style") && !lower.contains("<script"), "{body}");
        let csp = header_of(head, "content-security-policy").expect("the page has the CSP");
        assert!(
            csp.contains("style-src 'self'; style-src-attr 'unsafe-inline'") && !csp.contains("unsafe-eval"),
            "{csp}"
        );
        assert_eq!(header_of(head, "content-type").as_deref(), Some("text/html; charset=utf-8"));
    };
    // The gate page: one form, to the same route, with where the browser was going.
    let (status, head, body) = public_request(&board, "GET /chat HTTP/1.1").await;
    assert_eq!(status, 200);
    page_like(status, &head, &body, "申请访问");
    assert!(body.contains("<form method=post action=\"/pair?next=/chat\">"), "{body}");
    // Asked from another site's page.
    let (status, head, body) =
        public_request(&board, "POST /pair?next=%2F HTTP/1.1\r\nSec-Fetch-Site: cross-site").await;
    assert_eq!(status, 403);
    page_like(status, &head, &body, "请求不是来自本页面");
    // Asked: the waiting page shows the code and goes on by itself.
    let (status, head, _) = public_request(&board, "POST /pair?next=%2F HTTP/1.1").await;
    assert_eq!(status, 303);
    let cookie = header_of(&head, "set-cookie").unwrap().split(';').next().unwrap().to_string();
    let with = |line: &str| format!("{line}\r\nCookie: {cookie}");
    let (status, head, body) = public_request(&board, &with("GET / HTTP/1.1")).await;
    assert_eq!(status, 401);
    page_like(status, &head, &body, "允许这个浏览器访问");
    assert!(body.contains("<meta http-equiv=refresh content=3>") && body.contains("验证码"), "{body}");
    // Refused: a page that says so, and the session's cookie taken back.
    let code = pairing::pending(&paths)[0].code.clone();
    pairing::answer(&paths, &code, JoinAnswer::Refuse).unwrap();
    let (status, head, body) = public_request(&board, &with("GET / HTTP/1.1")).await;
    assert_eq!(status, 403);
    page_like(status, &head, &body, "未获准访问");
    assert!(header_of(&head, "set-cookie").is_some_and(|set| set.contains("max-age=0")), "{head}");

    // With no page built, the board's own page says so in the same words.
    let bare = Board::new(paths.clone(), Host::bare(), TOKEN.into(), None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let stop = tokio_util::sync::CancellationToken::new();
    tokio::spawn(start(bare, listener, None, stop.clone()));
    let response = reqwest::Client::new()
        .get(format!("{address}/"))
        .header("cookie", format!("nypi_board={TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let head = format!(
        "content-security-policy: {}\ncontent-type: {}",
        response.headers()["content-security-policy"].to_str().unwrap(),
        response.headers()["content-type"].to_str().unwrap()
    );
    let body = response.text().await.unwrap();
    page_like(200, &head, &body, "看板页面尚未构建");
    assert!(body.contains("<code>scripts/build-board.sh</code>"), "{body}");
    stop.cancel();
}

/// D205: choosing paid native execution for Worker does not also choose it for a legacy
/// automatic Principal. Its model remains in the original harness's namespace after reload.
#[tokio::test]
async fn a_worker_order_does_not_move_a_legacy_principal_or_its_model() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let legacy = json!({
        "tasks": { "defaultRunner": "codex" },
        "principal": { "runner": "auto", "acpModel": "codex-fixture", "fallbackToNative": false }
    });
    std::fs::write(paths.settings(), legacy.to_string()).unwrap();
    let client = start_board(home.path()).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap();
    let before: Value = client.json("/api/settings").await;
    assert_eq!(before["principal"]["order"], json!(["codex"]));
    assert_eq!(before["principal"]["models"]["codex"], "codex-fixture");

    let change = json!({ "action": "setRunnerOrder", "role": "worker", "expectedOrder": ["codex"], "order": ["native", "codex"] });
    assert_eq!(client.act(csrf, change).await["ok"], true);
    let after: Value = client.json("/api/settings").await;
    assert_eq!(after["worker"]["order"], json!(["native", "codex"]));
    assert_eq!(after["principal"], before["principal"]);
}

/// The actual telemetry endpoint must count a worker answer and its independently billed
/// post-task reflection, even when both model requests use the same provider and model.
#[tokio::test]
async fn telemetry_counts_paid_background_calls_and_their_reported_usage() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    std::fs::write(paths.settings(), json!({"reflection":{"mode":"always"}}).to_string()).unwrap();
    let provider = FauxProvider::new(vec![
        FauxResponse::text("Done: checked."),
        FauxResponse::text(r#"{"lessons":["Keep the receipt"],"skill_proposals":[]}"#),
    ]);
    let mut model = faux_model();
    model.cost.input = 10.0;
    model.cost.output = 20.0;
    let board = start_board(home.path()).await;
    let mut run = Runtime::new(RuntimeOptions {
        paths: Some(paths.clone()),
        cwd: work.path().into(),
        model: Some(model.reference()),
        extra_model: Some(model),
        stream_fn: Some(provider.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let result = run.prompt("Check the receipt", &sink).await.unwrap();
    assert_eq!(result.answer, "Done: checked.");
    run.wait_reflections(Duration::from_secs(5)).await;
    assert_eq!(provider.requests().len(), 2);
    let telemetry: Value = board.json("/api/telemetry?days=1").await;
    let rows = telemetry["byModel"].as_array().unwrap();
    let row = rows.iter().find(|row| row["model"] == "faux/faux-1").unwrap();
    assert_eq!(row["calls"], 2, "both model requests were made: {row}");
    assert_eq!((row["inputTokens"].as_u64(), row["outputTokens"].as_u64()), (Some(20), Some(10)));
    let billed = 2.0 * (10.0 * 10.0 + 5.0 * 20.0) / 1_000_000.0;
    assert!((row["cost"].as_f64().unwrap() - billed).abs() < 1e-9);
    let service = &telemetry["byService"][0];
    assert_eq!((&service["service"], &service["calls"]), (&json!("reflection"), &json!(1)));
    assert!((telemetry["daily"][0]["serviceCost"].as_f64().unwrap() - billed / 2.0).abs() < 1e-9);
}

/// The Settings page (decision D106): every model setting and prompt is served, scrubbed like
/// every answer; the actions change only what they name, and refuse what is not a setting.
#[tokio::test]
async fn the_settings_page_reads_and_changes_models_and_prompts() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), r#"{ "envFiles": [], "entry": "nypi.example.com:443" }"#).unwrap();
    std::fs::write(paths.models(), serde_json::to_string(&[faux_model()]).unwrap()).unwrap();
    let client = start_board(home.path()).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();

    // An ordinary GET cannot launch a probe. Disabled local harnesses return a typed
    // diagnostic to a same-origin probe without looking up any real program or credentials.
    let endpoint = "/api/settings/runners";
    assert_eq!(client.get(endpoint).send().await.unwrap().status().as_u16(), 403);
    for name in ["agy", "codex"] {
        nypi_core::config::Settings::save_global(&paths, &["tasks", name, "enabled"], json!(false)).unwrap();
    }
    let result = client.get(endpoint).header("x-nypi-probe", "models").send().await.unwrap();
    let catalog: Value = result.json().await.unwrap();
    assert_eq!(catalog["agents"]["agy"]["state"], "unavailable");
    assert_eq!(catalog["agents"]["codex"]["state"], "unavailable");
    let view: nypi_board_proto::SettingsView = client.json("/api/settings").await;
    assert_eq!(view.models.len(), nypi_core::live_settings::MODEL_SLOTS.len());
    assert!(view.catalog.iter().any(|model| model.reference == "faux/faux-1"));
    assert!(view.prompts.iter().any(|prompt| prompt.name == "principal" && !prompt.edited));

    let chosen = client.act(&csrf, json!({ "action": "setModel", "key": "chat.model", "model": "faux/faux-1" })).await;
    assert_eq!(chosen["ok"], true, "{chosen}");
    let unknown = client.act(&csrf, json!({ "action": "setModel", "key": "chat.model", "model": "nobody/none" })).await;
    assert_eq!(unknown["ok"], false);
    let thinking = client.act(&csrf, json!({ "action": "setThinking", "key": "chat.thinking", "level": "low" })).await;
    assert_eq!(thinking["ok"], true, "{thinking}");
    assert_eq!(view.principal.order, ["agy"]);
    let shown: Now = client.json("/api/now").await;
    assert_eq!(shown.planes.principal.model, "agy", "the Principal's card names what it runs on");
    let runner = client
        .act(
            &csrf,
            json!({ "action": "setRunnerOrder", "role": "principal", "expectedOrder": ["agy"], "order": ["native"] }),
        )
        .await;
    assert_eq!(runner["ok"], true, "{runner}");
    let nobody =
        client.act(&csrf, json!({ "action": "setRunnerOrder", "role": "principal", "expectedOrder": ["native"], "order": ["nobody"] })).await;
    assert_eq!(nobody["ok"], false);
    let forged = client
        .act(
            "not-the-csrf",
            json!({ "action": "setRunnerOrder", "role": "principal", "expectedOrder": ["native"], "order": ["agy"] }),
        )
        .await;
    assert_eq!(forged["ok"], false, "{forged}");
    let fallback = client
        .act(&csrf, json!({ "action": "setRunnerModel", "role":"worker", "runner":"codex", "model":"worker-model" }))
        .await;
    assert_eq!(fallback["ok"], true, "{fallback}");
    let level = client
        .act(&csrf, json!({ "action": "setRunnerThinking", "role":"principal", "runner":"codex", "level":"xhigh" }))
        .await;
    assert_eq!(level["ok"], true, "{level}");
    let loud = client
        .act(&csrf, json!({ "action": "setRunnerThinking", "role":"worker", "runner":"codex", "level":"loud" }))
        .await;
    assert_eq!((loud["ok"].clone(), loud["outcome"]["code"].clone()), (json!(false), json!("unknownThinking")));
    let invalid = client.act(&csrf, json!({ "action": "savePrompt", "name": "chat", "text": "Be brief." })).await;
    assert_eq!(invalid["ok"], false, "missing required placeholders must be refused");
    let custom = "Be brief, {{agent_name}}, for {{user_ref}} work.";
    let saved = client.act(&csrf, json!({ "action": "savePrompt", "name": "chat", "text": custom })).await;
    assert_eq!(saved["ok"], true, "{saved}");
    let forged = client.act("not-the-csrf", json!({ "action": "savePrompt", "name": "chat", "text": custom })).await;
    assert_eq!(forged["ok"], false, "an action needs the board's CSRF value");

    let view: nypi_board_proto::SettingsView = client.json("/api/settings").await;
    let chat = view.models.iter().find(|slot| slot.key == "chat.model").unwrap();
    assert_eq!((chat.model.as_deref(), chat.thinking.as_deref()), (Some("faux/faux-1"), Some("low")));
    assert_eq!(view.principal.order, ["native"]);
    assert_eq!(view.worker.models["codex"].as_deref(), Some("worker-model"));
    assert_eq!(
        (view.principal.thinking["codex"].as_deref(), view.worker.thinking["codex"].as_deref()),
        (Some("xhigh"), None)
    );
    let prompt = view.prompts.iter().find(|prompt| prompt.name == "chat").unwrap();
    assert!(prompt.edited && prompt.text == custom);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(paths.settings()).unwrap()).unwrap();
    assert_eq!(file["entry"], "nypi.example.com:443", "the rest of the settings is kept");

    let reset = client.act(&csrf, json!({ "action": "resetPrompt", "name": "chat" })).await;
    assert_eq!(reset["ok"], true);
    assert!(!paths.prompt_dir().join("chat.md").exists());
}

/// The observability endpoints of decision D107 serve what the planes logged, stitched, and a
/// secret written into any of those logs never reaches the page.
#[tokio::test]
async fn traces_brain_schedules_and_telemetry_are_served_without_secrets() {
    use nypi_board_proto::{
        BrainSummary, ChatView, MemoryList, Plane, SchedulesView, SelfView, Telemetry, TraceDetail, TraceList,
    };

    use super::fixture::{Home, chain};

    const SECRET: &str = "sk-board-test-1111-secret";
    let home = Home::new();
    let store = nypi_vault::secrets::SecretStore::open(&home.paths.home).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/key").unwrap(), SECRET).unwrap();
    std::fs::write(home.paths.settings(), json!({ "agentName": "Lucia" }).to_string()).unwrap();
    chain(&home, SECRET);
    // The secret in every store the Brain view reads.
    let memories = nypi_vault::episodic::MemoryStore::new(home.paths.memory());
    memories
        .append(&nypi_vault::episodic::MemoryEvent::Added {
            id: "m-1".into(),
            at: home.ago(60),
            text: format!("The shop's key is {SECRET}"),
            tags: vec!["shop".into()],
            kind: Default::default(),
            importance: 0.5,
            provenance: Default::default(),
            emotion: None,
            sensitive: false,
            embedding: None,
        })
        .unwrap();
    let self_prompt = home.paths.self_prompt("Lucia");
    std::fs::create_dir_all(self_prompt.parent().unwrap()).unwrap();
    std::fs::write(&self_prompt, format!("Remember {SECRET}\n")).unwrap();
    let reflections = nypi_core::reflection::reflections_dir(&home.paths);
    std::fs::create_dir_all(&reflections).unwrap();
    std::fs::write(reflections.join("2026-11-20-t-1.md"), format!("# Reflection\n\n## Lessons\n- {SECRET}\n")).unwrap();
    nypi_core::portrait::Portrait::new(home.paths.portrait())
        .append(&nypi_core::portrait::PortraitEvent::Added {
            id: "tr-1".into(),
            at: home.ago(60),
            category: nypi_core::portrait::Category::Preference,
            text: "Pastes keys".into(),
            evidence: vec![nypi_core::portrait::Evidence {
                quote: format!("use {SECRET}"),
                pulse: "p".into(),
                session: "s".into(),
                at: home.ago(60),
            }],
        })
        .unwrap();
    nypi_core::outbox::Outbox::new(home.paths.outbox())
        .queue(nypi_core::inspector::AlertLevel::Warning, "run", &format!("Leaked {SECRET}"), None)
        .unwrap();
    {
        use nypi_core::review_log::{Outcome, Pass, PassLog, Why};
        PassLog::new(home.paths.dmn_passes())
            .append(&Pass {
                at: home.ago(30),
                tokens: 10,
                task: Some("t-1".into()),
                note: Some(format!("Found {SECRET}")),
                ..Pass::now(Why::Quiet, Outcome::Note)
            })
            .unwrap();
    }
    nypi_core::schedule::ScheduleStore::new(home.paths.schedules())
        .add(
            nypi_core::schedule::Trigger::Every { minutes: 15 },
            nypi_core::schedule::Action::Prompt { text: format!("Rotate {SECRET}") },
            "lucia",
            std::path::Path::new("/work"),
            true,
        )
        .unwrap();

    let client = start_board(&home.paths.home).await;
    let mut answers: Vec<String> = Vec::new();
    let mut fetch = async |path: &str| -> String {
        let response = client.get(path).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        let text = response.text().await.unwrap();
        answers.push(text.clone());
        text
    };

    let list: TraceList = serde_json::from_str(&fetch("/api/traces").await).unwrap();
    assert_eq!(list.traces[0].id, "c-1");
    assert_eq!(list.traces[0].planes, [Plane::Chat, Plane::Principal, Plane::Worker]);
    let found: TraceList = serde_json::from_str(&fetch("/api/traces?turn=c-2&anomaly=retry").await).unwrap();
    assert_eq!(found.traces.len(), 1);
    let detail: TraceDetail = serde_json::from_str(&fetch("/api/trace/c-1").await).unwrap();
    assert!(
        detail.spans.iter().any(
            |span| matches!(&span.label, SpanLabel::Said { text } if text.starts_with("Run the tests, the key is"))
        )
    );
    assert!(detail.spans.iter().any(|span| span.id == "task:t-1/tool:w1"));
    let missing = client.get("/api/trace/c-none").send().await.unwrap();
    assert_eq!(missing.status(), 404);
    let chat: ChatView = serde_json::from_str(&fetch("/api/chat").await).unwrap();
    assert!(chat.turns.iter().all(|turn| turn.trace_id.as_deref() == Some("c-1")), "{:?}", chat.turns);

    let summary: BrainSummary = serde_json::from_str(&fetch("/api/brain/summary").await).unwrap();
    assert_eq!((summary.agent.as_str(), summary.memories), ("Lucia", 1));
    let list: MemoryList = serde_json::from_str(&fetch("/api/brain/memories?q=shop").await).unwrap();
    assert!(list.memories[0].text.starts_with("The shop's key is"));
    fetch("/api/brain/portrait").await;
    let own: SelfView = serde_json::from_str(&fetch("/api/brain/self").await).unwrap();
    assert!(own.text.starts_with("Remember") && own.reflections.len() == 1);
    let review: nypi_board_proto::ReviewView = serde_json::from_str(&fetch("/api/brain/review").await).unwrap();
    assert_eq!(
        (review.passes.len(), review.passes[0].why, review.passes[0].outcome),
        (1, nypi_board_proto::ReviewWhy::Quiet, nypi_board_proto::ReviewOutcome::Note)
    );
    fetch("/api/brain/assets").await;
    let schedules: SchedulesView = serde_json::from_str(&fetch("/api/schedules").await).unwrap();
    assert!(schedules.schedules[0].text.starts_with("Rotate") && schedules.schedules[0].next_fire.is_some());
    let telemetry: Telemetry = serde_json::from_str(&fetch("/api/telemetry?days=7").await).unwrap();
    assert_eq!(telemetry.daily.len(), 7);
    assert!(telemetry.tools.iter().any(|tool| tool.name == "bash"));
    let principal = telemetry.by_plane.iter().find(|plane| plane.plane == Plane::Principal).unwrap();
    assert!(principal.cache_hit_pct.is_some() && principal.cost > 0.0, "{principal:?}");
    let _: Now = serde_json::from_str(&fetch("/api/now").await).unwrap();
    let unknown = client.get("/api/brain/nothing").send().await.unwrap();
    assert_eq!(unknown.status(), 404);

    for answer in &answers {
        assert!(!answer.contains(SECRET), "a secret reached the board: {answer}");
    }
}

/// A draft the page says the user is writing (decision D120) is passed to the hub once per burst,
/// cut to a bound, and never when blank: each one opens a link to the hub.
#[test]
fn typing_is_passed_on_once_per_burst_and_cut_to_a_bound() {
    let last = Mutex::new(None);
    let start = Instant::now();
    assert_eq!(typing_due(&last, "   ", start), None, "a blank draft is not passed on");
    assert_eq!(typing_due(&last, " Book the ", start).as_deref(), Some("Book the"));
    assert_eq!(typing_due(&last, "Book the train", start + Duration::from_millis(100)), None, "within the gap");
    assert_eq!(typing_due(&last, "Book the train", start + TYPING_GAP).as_deref(), Some("Book the train"));
    let long = "é".repeat(TYPING_CHARS + 50);
    let cut = typing_due(&last, &long, start + TYPING_GAP * 2).unwrap();
    assert_eq!(cut.chars().count(), TYPING_CHARS, "cut by characters, not bytes");
    // A poisoned lock does not stop the board.
    let poisoned = std::sync::Arc::new(Mutex::new(None));
    let held = poisoned.clone();
    let _ = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        panic!("poison it");
    })
    .join();
    assert!(typing_due(&poisoned, "Still here", start).is_some());
}

/// The week's cost is the read model's (decision D121): it sums the workers' calls of its days,
/// reading each audit file's model calls once and only what was appended since.
#[test]
fn the_weeks_cost_counts_only_its_days_and_follows_appends() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.audit()).unwrap();
    let file = paths.audit().join(format!("{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
    let now = chrono::Utc::now();
    let ago = |days: i64| (now - chrono::Duration::days(days)).to_rfc3339();
    let call = |ts: &str, cost: f64| {
        json!({ "payload": { "message": { "role": "assistant", "usage": { "cost": { "total": cost } } },
            "type": "message_end" }, "source": "agent", "ts": ts })
        .to_string()
    };
    std::fs::write(&file, format!("{}\n{}\n", call(&ago(3), 0.5), call(&ago(0), 9.0))).unwrap();
    let reads = nypi_core::read_model::ReadCache::new();
    let (start, end) =
        ((now - chrono::Duration::days(8)).timestamp_millis(), (now - chrono::Duration::days(1)).timestamp_millis());
    let week = |reads: &nypi_core::read_model::ReadCache| {
        nypi_core::read_model::Economics::over(reads, &paths, start, end).unwrap().total.usage.cost
    };
    assert_eq!(week(&reads), 0.5);
    let read = reads.stats().audit_bytes_read;
    writeln!(std::fs::OpenOptions::new().append(true).open(&file).unwrap(), "{}", call(&ago(2), 0.25)).unwrap();
    assert_eq!(week(&reads), 0.75);
    let appended = reads.stats().audit_bytes_read - read;
    assert!(appended > 0 && appended < 300, "only the appended line was read: {appended} bytes");
}

/// A board on a home with one secret in its store, looking at the planes' logs itself every
/// `look`, and how to reach it.
async fn board_looking_every(home: &std::path::Path, look: Duration) -> (Arc<Board>, Client) {
    let store = nypi_vault::secrets::SecretStore::open(home).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://deploy/key").unwrap(), DEPLOY_SECRET).unwrap();
    hosted_board(home, look).await
}

const DEPLOY_SECRET: &str = "sk-deploy-9f8e7d6c5b4a39281706";

/// A live stream read event by event.
struct Events<S> {
    stream: S,
    buffer: String,
}

impl<S: futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin> Events<S> {
    /// Events (name, data) as they come, until `done` is satisfied with all read so far; None
    /// when `within` passes first.
    async fn until(
        &mut self,
        within: Duration,
        done: impl Fn(&[(String, Value)]) -> bool,
    ) -> Option<Vec<(String, Value)>> {
        let mut read = Vec::new();
        let deadline = tokio::time::Instant::now() + within;
        loop {
            while let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let name = block.lines().find_map(|line| line.strip_prefix("event: ")).map(str::to_string);
                let data = block.lines().find_map(|line| line.strip_prefix("data: "));
                if let (Some(name), Some(data)) = (name, data) {
                    read.push((name, serde_json::from_str(data).unwrap()));
                }
            }
            if done(&read) {
                return Some(read);
            }
            let chunk = tokio::time::timeout_at(deadline, self.stream.next()).await.ok()??.ok()?;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
}

/// An independent subscriber may keep the old snapshot hot during sleep. Reopening still
/// reads canonical files before its first event, including a report moved into the archive.
#[tokio::test]
async fn reconnect_reads_the_settled_task_and_turn_before_sending_the_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths { home: dir.path().to_owned() };
    let (_board, client) = hosted_board(dir.path(), Duration::from_secs(3600)).await;
    let at = chrono::Utc::now().to_rfc3339();
    let id = "t-reconnect";
    append_line(
        &paths.ledger(),
        &json!({"event":"created","task":id,"at":at,"goal":"Check the report","prompt":"check","owner":"lucia","origin":"cli","sessionId":"s","cwd":"/","pid":0}),
    );
    let open = || async {
        Events { stream: client.get("/api/live?chat=1").send().await.unwrap().bytes_stream(), buffer: String::new() }
    };
    let complete = |events: &[(String, Value)]| events.iter().any(|(k, _)| k == "chat");
    let mut other = open().await;
    assert!(other.until(Duration::from_secs(5), complete).await.is_some());
    let mut sleeping = open().await;
    sleeping.until(Duration::from_secs(5), complete).await.unwrap();
    drop(sleeping);
    append_line(&paths.ledger(), &json!({"event":"workspace","task":id,"at":at,"workspace":"10-workspaces/check"}));
    append_line(&paths.ledger(), &json!({"event":"state","task":id,"at":at,"state":"done","note":"Done"}));
    append_line(
        &paths.chat_turns(),
        &json!({"at":at,"turnId":"c-offline","origin":"principalStimulus","replyText":"Done."}),
    );
    let vault = nypi_vault::vault::Vault::open(&paths.vault()).unwrap();
    vault.write("10-workspaces/check/report.md", "Archived result", nypi_vault::vault::WriteMode::Replace).unwrap();
    vault.archive("10-workspaces/check", "2026-01").unwrap();
    let mut resumed = open().await;
    let events = resumed.until(Duration::from_secs(5), complete).await.unwrap();
    let first = &events.iter().find(|(k, _)| k == "now").unwrap().1["now"];
    assert!(first["graph"].as_array().unwrap().iter().any(|r| r["id"] == id && r["state"] == "done"));
    assert!(
        events.iter().find(|(k, _)| k == "chat").unwrap().1["chat"]["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["turnId"] == "c-offline")
    );
    let report: Value = client.json("/api/task/t-reconnect/report?round=0").await;
    let detail: Value = client.json("/api/task/t-reconnect").await;
    assert_eq!(report["text"], "Archived result");
    assert_eq!(detail["report"], "Archived result");
}

/// Whether a stream's events hold chat's view with turn `id`, and a trace of that turn.
fn told_of_turn(read: &[(String, Value)], id: &str) -> bool {
    // Whole as the stream opened, or among the turns that changed since (decision D127).
    let chat = read.iter().any(|(name, data)| {
        let turns = match name.as_str() {
            "chat" => &data["chat"]["turns"],
            "chatTurns" => &data["turns"],
            _ => return false,
        };
        turns.as_array().is_some_and(|turns| turns.iter().any(|t| t["turnId"] == id))
    });
    let traced = read.iter().any(|(name, data)| {
        name == "traces"
            && data["traces"].as_array().is_some_and(|traces| {
                traces.iter().any(|t| t["turnIds"].as_array().is_some_and(|turns| turns.iter().any(|t| t == id)))
            })
    });
    chat && traced
}

/// A user turn of chat's as its log keeps it, ended now, with the deploy key in its words.
fn user_turn(id: &str) -> Value {
    json!({ "turnId": id, "at": chrono::Utc::now().to_rfc3339(), "origin": "userSay",
        "userText": format!("Deploy it, the key is {DEPLOY_SECRET}"), "replyText": "On it.",
        "tokens": 10, "cost": 0.0001, "model": "faux/chat-1", "durationMs": 800 })
}

fn append_line(path: &std::path::Path, line: &Value) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}

/// Wait for the trace feed's first read, which only keeps what a page reads as it opens.
async fn feed_read(board: &Board) {
    for _ in 0..250 {
        if board.feed.reads() > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the trace feed never read the traces");
}

/// Decision D122: a plane's hint, sent over the process's link to `board.sock` when it writes a
/// record, wakes the streams that show that log at once (their own look is ten minutes away
/// here), and the trace it changed goes out to the streams that follow traces, whole and
/// scrubbed of the secret store's values.
#[tokio::test]
async fn a_planes_hint_wakes_its_streams_at_once_and_the_changed_trace_goes_out_scrubbed() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let (board, client) = board_looking_every(home.path(), Duration::from_secs(600)).await;
    // A process with a runtime links to the board: its link is what carries the hint.
    let faux = FauxProvider::new(vec![]);
    let _runtime = runtime(home.path(), work.path(), &faux);
    client.now_until("the process", |now| now.processes.len() == 1).await;

    let live = client.get("/api/live?chat=1&traces=1").send().await.unwrap();
    let mut events = Events { stream: live.bytes_stream(), buffer: String::new() };
    let opened = events.until(Duration::from_secs(5), |read| read.iter().any(|(name, _)| name == "now")).await;
    assert!(opened.is_some(), "the home screen comes first");
    feed_read(&board).await;

    let written = std::time::Instant::now();
    append_line(&paths.chat_turns(), &user_turn("c-9"));
    nypi_core::board_link::committed(&paths.chat_turns(), CommittedLog::ChatTurn, vec!["c-9".into()]);
    let read = events.until(Duration::from_secs(3), |read| told_of_turn(read, "c-9")).await;
    let read = read.expect("the turn and its trace, at the hint");
    assert!(written.elapsed() < Duration::from_secs(3), "long before the stream's own look");
    let trace = read
        .iter()
        .find(|(name, data)| name == "traces" && data["traces"][0]["turnIds"][0] == "c-9")
        .map(|(_, data)| data["traces"][0].clone())
        .unwrap();
    assert_eq!(trace["origin"], "user");
    assert_eq!(trace["title"]["kind"], "said");
    let title = trace["title"]["text"].as_str().unwrap();
    assert!(title.starts_with("Deploy it, the key is") && !title.contains(DEPLOY_SECRET), "{title}");
    let everything = serde_json::to_string(&read).unwrap();
    assert!(!everything.contains(DEPLOY_SECRET), "no event carries the secret");

    // A hint for a log this stream does not show wakes nothing of it.
    nypi_core::board_link::committed(&paths.ledger(), CommittedLog::Ledger, vec!["t-1".into()]);
    let quiet = events.until(Duration::from_millis(600), |read| read.iter().any(|(name, _)| name == "chat")).await;
    assert!(quiet.is_none(), "no chat event for a task's record");
}

/// Decision D122: with no hint (no process links to this board, or a hint was lost), a stream
/// and the trace feed still find what was written, at their own look.
#[tokio::test]
async fn without_a_hint_the_streams_find_what_was_written_at_their_own_look() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (board, client) = board_looking_every(home.path(), Duration::from_millis(300)).await;
    let live = client.get("/api/live?chat=1&traces=1").send().await.unwrap();
    let mut events = Events { stream: live.bytes_stream(), buffer: String::new() };
    assert!(events.until(Duration::from_secs(5), |read| read.iter().any(|(name, _)| name == "now")).await.is_some());
    feed_read(&board).await;
    assert!(board.hub.processes().is_empty(), "nothing links to this board");

    append_line(&paths.chat_turns(), &user_turn("c-10"));
    let read = events.until(Duration::from_secs(5), |read| told_of_turn(read, "c-10")).await;
    let read = read.expect("the turn and its trace, at the look");
    assert!(!serde_json::to_string(&read).unwrap().contains(DEPLOY_SECRET));
}

/// Item of decision D104: a page out of sight opens its stream with `passive=1`, which brings the
/// same events and does not count as a viewer, so the hub is not kept from sending its notices
/// (Telegram, the outbox) by a hidden tab or NyPi.app's menu-bar item; a stream without it does.
/// A home with no `chat/turns.jsonl` yet gets chat's (empty) view at once all the same, so the
/// page shows its welcome rather than waiting on a view that never comes.
#[tokio::test]
async fn a_passive_stream_brings_the_same_events_without_counting_as_a_viewer() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    // The streams' own look is ten minutes away: what comes, comes as they open.
    let (board, client) = board_looking_every(home.path(), Duration::from_secs(600)).await;
    assert!(!paths.chat_turns().exists(), "a fresh home");
    let opened = |read: &[(String, Value)]| {
        read.iter().any(|(name, _)| name == "now") && read.iter().any(|(name, _)| name == "chat")
    };

    let passive = client.get("/api/live?chat=1&watch=*&traces=1&passive=1").send().await.unwrap();
    let mut passive = Events { stream: passive.bytes_stream(), buffer: String::new() };
    let read = passive.until(Duration::from_secs(5), opened).await.expect("the home screen and chat's view");
    let chat = read.iter().find(|(name, _)| name == "chat").map(|(_, data)| data["chat"].clone()).unwrap();
    assert_eq!(chat["turns"], json!([]), "chat's empty view, not nothing");
    assert_eq!(board.hub.viewers(), 0, "a passive stream is no one reading");

    let active = client.get("/api/live?chat=1&watch=*&traces=1").send().await.unwrap();
    let mut active = Events { stream: active.bytes_stream(), buffer: String::new() };
    assert!(active.until(Duration::from_secs(5), opened).await.is_some(), "the same events");
    assert_eq!(board.hub.viewers(), 1, "an active stream is somebody reading");

    drop(active);
    // The passive stream goes on bringing what changes: here, what chat is doing, as its runtime
    // tells the board. The closed stream finds it is closed as it tries to send it.
    report(home.path(), chat_began("p-1"));
    let told =
        |read: &[(String, Value)]| read.iter().any(|(name, data)| name == "plane" && data["live"]["id"] == "p-1");
    assert!(passive.until(Duration::from_secs(5), told).await.is_some(), "what a plane does reaches it");
    for _ in 0..250 {
        if board.hub.viewers() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(board.hub.viewers(), 0, "closed, the active one counts no more; the passive one never did");
}

/// A decision's choices reach the page with the stimulus they came with (decision D144), scrubbed
/// like the rest of the answer; a stimulus logged before has none, and none are written.
#[tokio::test]
async fn a_stimulus_carries_its_choices_to_the_page_scrubbed() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (_board, client) = board_looking_every(home.path(), Duration::from_secs(600)).await;
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/key").unwrap(), "tok-4f9a-very-secret").unwrap();
    let at = chrono::Utc::now().to_rfc3339();
    append_line(
        &paths.chat_turns(),
        &json!({ "turnId": "c-0", "at": at, "origin": "principalStimulus", "replyText": "Done.",
            "stimulus": { "activation": "a-0", "kind": "result", "headline": "Done", "mustConvey": ["Done."] } }),
    );
    append_line(
        &paths.chat_turns(),
        &json!({ "turnId": "c-1", "at": at, "origin": "principalStimulus", "replyText": "The fix is ready.",
            "stimulus": { "activation": "a-1", "kind": "question", "headline": "The fix is ready", "mustConvey": [],
                "choices": [
                    { "label": "Merge it", "reply": "Merge with tok-4f9a-very-secret.", "description": "Tests pass.", "recommended": true },
                    { "label": "Not now", "reply": "Not now." }
                ] } }),
    );
    let body = client.get("/api/chat").send().await.unwrap().text().await.unwrap();
    assert!(!body.contains("tok-4f9a"), "{body}");
    let view: nypi_board_proto::ChatView = serde_json::from_str(&body).unwrap();
    let stimulus = |id: &str| view.turns.iter().find(|turn| turn.turn_id == id).unwrap().stimulus.clone().unwrap();
    assert!(stimulus("c-0").choices.is_empty());
    assert_eq!(
        stimulus("c-1").choices,
        [
            nypi_board_proto::DecisionChoiceView {
                label: "Merge it".into(),
                reply: "Merge with [REDACTED:cred://shop/key].".into(),
                description: Some("Tests pass.".into()),
                recommended: true,
            },
            nypi_board_proto::DecisionChoiceView {
                label: "Not now".into(),
                reply: "Not now.".into(),
                ..Default::default()
            },
        ]
    );
    let raw: Value = serde_json::from_str(&body).unwrap();
    let turns = raw["turns"].as_array().unwrap();
    let old = turns.iter().find(|turn| turn["turnId"] == "c-0").unwrap();
    assert!(old["stimulus"].get("choices").is_none(), "{old}");
}

/// Decision D86 with D101: every answer and event is scrubbed as a value, before it is written as
/// JSON. A secret holding a newline, quotes, a backslash, and a tab is escaped in JSON text
/// (`\n`, `\"`), where scrubbing the text would no longer find it.
#[tokio::test]
async fn a_secret_with_newlines_quotes_and_backslashes_never_leaves_the_board() {
    const AWKWARD: &str = "line-one\nsk-\"quoted\"\\back\tslash-9f8e";
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (_board, client) = board_looking_every(home.path(), Duration::from_secs(600)).await;
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/awkward").unwrap(), AWKWARD).unwrap();
    let turn = json!({ "turnId": "c-1", "at": chrono::Utc::now().to_rfc3339(), "origin": "userSay",
        "userText": format!("Use {AWKWARD} for the shop"), "replyText": "On it." });
    append_line(&paths.chat_turns(), &turn);
    let escaped = serde_json::to_string(AWKWARD).unwrap();
    let escaped = escaped.trim_matches('"');
    let leaks = |text: &str| text.contains(AWKWARD) || text.contains(escaped) || text.contains("sk-\\\"quoted");

    let body = client.get("/api/chat").send().await.unwrap().text().await.unwrap();
    assert!(!leaks(&body), "{body}");
    let view: nypi_board_proto::ChatView = serde_json::from_str(&body).expect("still JSON");
    let said = view.turns[0].user_text.as_deref().unwrap();
    assert_eq!(said, "Use [REDACTED:cred://shop/awkward] for the shop");

    let live = client.get("/api/live?chat=1").send().await.unwrap();
    let mut live = Events { stream: live.bytes_stream(), buffer: String::new() };
    let read = live
        .until(Duration::from_secs(5), |read| read.iter().any(|(name, _)| name == "chat"))
        .await
        .expect("chat's view as the stream opens");
    let chat = &read.iter().find(|(name, _)| name == "chat").unwrap().1;
    assert_eq!(chat["chat"]["turns"][0]["userText"], "Use [REDACTED:cred://shop/awkward] for the shop");
    assert!(!leaks(&live.buffer) && !leaks(&serde_json::to_string(&read).unwrap()));
}

/// The token in a link sets the cookie and sends the browser on to where the link pointed, on
/// this board only: a protocol-relative address (`//host/`) would leave for another host.
#[tokio::test]
async fn a_link_with_the_token_never_sends_the_browser_off_the_board() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let away = client.http.get(format!("{}//evil.example.com/x?token={TOKEN}", client.address)).send().await.unwrap();
    assert_eq!(away.status(), 303);
    assert_eq!(away.headers()["location"], "/");
    assert!(away.headers()["set-cookie"].to_str().unwrap().starts_with("nypi_board="));
    let own = client.http.get(format!("{}/trace/c-1?turn=a&token={TOKEN}", client.address)).send().await.unwrap();
    assert_eq!(own.headers()["location"], "/trace/c-1?turn=a", "a deep link of the board's own is kept");
}

/// Decision D133: a token in a page's address goes also when the browser has the cookie already,
/// the current token or an old one, with the rest of the address as it was; the API, which no
/// address bar shows, answers as it did.
#[tokio::test]
async fn a_token_leaves_the_address_bar_when_the_cookie_is_there_already() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let cookie = format!("nypi_board={TOKEN}");
    let get = async |path: &str| {
        client.http.get(format!("{}{path}", client.address)).header("cookie", &cookie).send().await.unwrap()
    };
    let linked = get(&format!("/traces?q=a%20b&token={TOKEN}&origin=chat")).await;
    assert_eq!(linked.status(), 303);
    assert_eq!(linked.headers()["location"], "/traces?q=a%20b&origin=chat");
    let old = get("/?token=an-old-one").await;
    assert_eq!((old.status().as_u16(), old.headers()["location"].to_str().unwrap()), (303, "/"));
    let spelled = get(&format!("/?%74oken={TOKEN}")).await;
    assert_eq!(spelled.headers()["location"], "/");
    let away = get(&format!("//evil.example.com/x?token={TOKEN}")).await;
    assert_eq!((away.status().as_u16(), away.headers()["location"].to_str().unwrap()), (303, "/"));
    assert_eq!(get("/traces?q=a").await.status(), 200, "nothing to take off: no redirect");
    assert_eq!(get(&format!("/api/hello?token={TOKEN}")).await.status(), 200, "the API is not redirected");
    // Without the cookie, a token that is not the board's lets nobody in.
    let stranger = client.http.get(format!("{}/?token=an-old-one", client.address)).send().await.unwrap();
    assert_eq!(stranger.status(), 401);
    assert!(stranger.headers().get("set-cookie").is_none());
}

/// Decision D94: the gate page's button (`POST /pair`) asks only from the gate page itself. A
/// browser on another site's page says so (`Sec-Fetch-Site`, `Origin`), and is refused before
/// any request is opened, so such a page cannot use up the day's join requests.
#[tokio::test]
async fn pairing_is_asked_only_from_the_gate_page_itself() {
    use nypi_mesh::pairing;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    let press = "POST /pair?next=%2F HTTP/1.1";
    for refused in [
        "Sec-Fetch-Site: cross-site",
        "Sec-Fetch-Site: same-site",
        "Origin: https://evil.example.com",
        "Origin: null",
        "Origin: https://nypi.example.com.evil.example.com",
        // The browser's own word wins over an `Origin` that would match.
        "Sec-Fetch-Site: cross-site\r\nOrigin: https://nypi.example.com",
    ] {
        let (status, head, body) = public_request(&board, &format!("{press}\r\n{refused}")).await;
        assert_eq!(status, 403, "{refused}");
        assert!(header_of(&head, "set-cookie").is_none(), "{refused}");
        assert!(body.contains("请求不是来自本页面"), "{body}");
    }
    assert!(pairing::pending(&paths).is_empty(), "nothing was asked");
    assert!(!paths.join_requests().exists(), "and the day's count is untouched");
    for allowed in [
        "Sec-Fetch-Site: same-origin\r\nOrigin: https://nypi.example.com",
        // Behind a proxy that rewrote `Host`, the browser's `Sec-Fetch-Site` is enough.
        "Sec-Fetch-Site: same-origin\r\nOrigin: https://board.example.com",
        // A browser too old for `Sec-Fetch-Site`, on the board's own host.
        "Origin: https://NYPI.example.com",
        // A program: no browser to borrow, held by the day's limit.
        "User-Agent: curl/8",
    ] {
        let (status, head, _) = public_request(&board, &format!("{press}\r\n{allowed}")).await;
        assert_eq!(status, 303, "{allowed}");
        assert!(header_of(&head, "set-cookie").is_some(), "{allowed}");
        let waiting = pairing::pending(&paths);
        assert_eq!(waiting.len(), 1, "{allowed}");
        // Out of the way: only three may wait at once.
        pairing::forget_request(&paths, &waiting[0].id);
    }
}

/// Decision D127: the hub hosts the board in its own process, on a runtime of the board's own.
/// `run/board.json` names the hub's process, so NyPi.app and `nypi board --link` find it as before;
/// a runtime the hub makes afterwards reports to it; and it goes with the hub.
#[tokio::test]
async fn the_hub_hosts_the_board_in_its_own_process() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hosted = super::host(&paths, test_host(), true, 0).unwrap();
    let serving = running(&paths).expect("board.json names the board");
    assert_eq!(serving.pid, std::process::id(), "the hub's own process");
    assert!(super::host(&paths, test_host(), true, 0).is_err(), "one board for a home in a process");
    let token = web::token(&paths, false).unwrap();
    let http = reqwest::Client::new();
    let address = format!("http://127.0.0.1:{}", serving.port);
    let faux = FauxProvider::new(vec![]);
    let _runtime = runtime(home.path(), work.path(), &faux);
    let mut cards = 0;
    for _ in 0..100 {
        let now: Now = http
            .get(format!("{address}/api/now"))
            .header("cookie", format!("nypi_board={token}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        cards = now.processes.len();
        if cards == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cards, 1, "the hub's runtime reports to its board");
    drop(hosted);
    assert!(running(&paths).is_none(), "the board goes with the hub");
}

/// Decision D132: a board the hub hosts says so in `run/board.json`, so a second hub starting
/// beside it never stops that hub as a board of its own; a file from before says nothing and is
/// read as a board of its own.
#[tokio::test]
async fn a_hosted_board_says_it_is_the_hubs() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let hosted = super::host(&paths, test_host(), true, 0).unwrap();
    assert!(running(&paths).expect("board.json names the board").hosted, "the hub's own board");
    drop(hosted);
    let older: Serving = serde_json::from_str(r#"{"pid":1,"started":"","port":7878,"local":true}"#).unwrap();
    assert!(!older.hosted, "a file written before D132");
}

/// Decision D132: NyPi.app is found by the executable its bundle really holds (`NyPiApp`).
#[test]
fn the_app_is_found_by_its_executable() {
    let base = tempfile::tempdir().unwrap();
    let (empty, real) = (base.path().join("Empty.app"), base.path().join("NyPi.app"));
    std::fs::create_dir_all(empty.join("Contents/MacOS")).unwrap();
    std::fs::write(empty.join("Contents/MacOS/NyPi"), b"").unwrap();
    std::fs::create_dir_all(real.join("Contents/MacOS")).unwrap();
    std::fs::write(real.join("Contents/MacOS/NyPiApp"), b"").unwrap();
    assert_eq!(super::app_among([empty.clone(), real.clone()]), Some(real));
    assert_eq!(super::app_among([empty]), None, "a bundle with the old name only is not the app");
}

/// Decision D132: a file of the page that is not there is a 404, never the page in its place;
/// the page's own base and a screen's address are still the page.
#[tokio::test]
async fn a_missing_file_of_the_page_is_not_found() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let missing = client.get("/assets/board-0000.js").send().await.unwrap();
    assert_eq!(missing.status(), 404);
    assert_ne!(missing.headers()["content-type"], "text/html; charset=utf-8");
    for page in ["/assets/", "/assets/index.html", "/task/t-1", "/"] {
        let response = client.get(page).send().await.unwrap();
        assert_eq!(response.status(), 200, "{page}");
        assert!(response.text().await.unwrap().contains("<title>NyPi board</title>"), "{page}");
    }
}

/// Decision D158: the page's manifest is behind the board's lock like every file of the page, and
/// the page asks for it with its credentials: a browser fetches a manifest without its cookies
/// unless the link says `crossorigin="use-credentials"`, and the board answered that with 401.
#[tokio::test]
async fn the_manifest_is_locked_and_the_page_asks_for_it_with_its_cookie() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let address = format!("{}/assets/manifest.webmanifest", client.address);
    assert_eq!(client.http.get(&address).send().await.unwrap().status(), 401, "no cookie, no manifest");
    let manifest = client.get("/assets/manifest.webmanifest").send().await.unwrap();
    assert_eq!(manifest.status(), 200);
    assert_eq!(manifest.headers()["content-type"], "application/manifest+json");

    let index = include_str!("../../nypi-board-ui/index.html");
    let link = index.lines().find(|line| line.contains("rel=\"manifest\"")).expect("the page names its manifest");
    assert!(link.contains("crossorigin=\"use-credentials\""), "{link}");
}

/// Decision D132: the board's token is the user's alone, also when a token kept from before
/// was left readable by others.
#[test]
fn the_board_token_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let file = home.path().join("run/board.token");
    let made = web::token(&paths, false).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(web::token(&paths, false).unwrap(), made, "the token kept");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "made owner-only again");
    assert_ne!(web::token(&paths, true).unwrap(), made, "a fresh one replaces it");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
}

/// Decision D147: the home screen is made again every two seconds, and a look at an audit log
/// nothing was appended to reads none of it and goes over none of its records again. The alerts
/// are taken from the log as its lines are read: one written since the last look is in the inbox
/// at the next, none is lost between looks, a join request is still first, and a settings file
/// that does not read still says so.
#[test]
fn a_quiet_look_reads_no_audit_log_and_a_new_alert_is_in_the_next() {
    use nypi_mesh::pairing::{self, NewRequest, PeerKind};

    use super::fixture::Home;

    let home = Home::new();
    let board = Board::new(home.paths.clone(), test_host(), TOKEN.into(), None);
    let alert = |ago: i64, level: &str, message: &str| {
        home.record(ago, "alert", "", "s-1", json!({ "level": level, "message": message }))
    };
    let alerts = |now: &Now| -> Vec<String> {
        let message = |item: &InboxItem| match item {
            InboxItem::Alert { message, .. } => Some(message.clone()),
            _ => None,
        };
        now.inbox.iter().filter_map(message).collect()
    };
    let read = || board.reads.stats().audit_bytes_read;

    assert!(board.compute_now().inbox.is_empty(), "no log yet, nothing waits");
    home.audit(&[alert(40, "error", "The disk is nearly full"), alert(30, "notice", "Stretch your legs")]);
    let first = board.compute_now();
    assert_eq!(alerts(&first), ["The disk is nearly full"], "a notice is not the inbox's");
    let once = read();
    assert!(once > 0, "the log was read");

    // Nothing appended: the next looks read none of the log, and the alert is still there.
    for _ in 0..3 {
        assert_eq!(board.compute_now().inbox, first.inbox);
    }
    assert_eq!(read(), once, "a quiet look read the audit log again");

    // An alert raised since, as a module's pulse, is in the very next look, the newest first,
    // and only its line was read.
    let raised = home.pulse(
        5,
        "p-backup",
        None,
        json!({ "kind": "alert", "alert": { "level": "warning", "message": "A backup failed" } }),
    );
    home.audit(std::slice::from_ref(&raised));
    let second = board.compute_now();
    assert_eq!(alerts(&second), ["A backup failed", "The disk is nearly full"]);
    let appended = raised.to_string().len() as u64 + 1;
    assert_eq!(read() - once, appended, "only the appended line was read");

    // A join request is first, whatever else waits: someone is at a screen for it (decision
    // D93). And a settings file that does not read says so, before the log's alerts.
    pairing::open_request(
        &home.paths,
        NewRequest {
            kind: PeerKind::Machine,
            name: "laptop".into(),
            system: "linux x86_64".into(),
            from: "192.168.1.31:51000".into(),
            code: "112233".into(),
            key: "cd".into(),
            instance_id: "i".into(),
        },
    )
    .unwrap();
    std::fs::write(home.paths.settings(), r#"{ "envFiles": ["#).unwrap();
    let third = board.compute_now();
    assert!(matches!(third.inbox.first(), Some(InboxItem::Join { name, .. }) if name == "laptop"), "{:?}", third.inbox);
    let said = alerts(&third);
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[0].contains("settings.json"), "{said:?}");
    assert_eq!(said[1..], ["A backup failed", "The disk is nearly full"]);
    assert_eq!(third.inbox.len(), 4, "{:?}", third.inbox);
    assert_eq!(read() - once, appended, "none of the log was read for them");

    // Taken out, an alert stays out at the next look, and the others stay in.
    let key = second.inbox.iter().find(|item| matches!(item, InboxItem::Alert { level, .. } if level == "error"));
    board.acknowledge(key.unwrap().key()).unwrap();
    let said = alerts(&board.compute_now());
    assert!(said.len() == 2 && said[1] == "A backup failed", "{said:?}");
}

/// Decision D132: the home screen is read only while a stream follows it, so the first reader
/// after a quiet spell reads it then: what changed on disk meanwhile is in its first answer.
#[tokio::test]
async fn the_first_reader_of_the_home_screen_gets_it_current() {
    use nypi_mesh::pairing::{self, NewRequest, PeerKind};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (board, client) = hosted_board(home.path(), LOOK_HOSTED).await;
    let _: Now = client.json("/api/now").await;
    assert_eq!(board.now.receiver_count(), 0, "no stream follows the home screen");
    pairing::open_request(
        &paths,
        NewRequest {
            kind: PeerKind::Machine,
            name: "laptop".into(),
            system: "linux x86_64".into(),
            from: "192.168.1.31:51000".into(),
            code: "112233".into(),
            key: "cd".into(),
            instance_id: "i".into(),
        },
    )
    .unwrap();
    let now: Now = client.json("/api/now").await;
    assert!(now.inbox.iter().any(|item| matches!(item, InboxItem::Join { .. })), "{:?}", now.inbox);
}

/// Decision D132: a live stream ends when the board stops, and when its page went away, at
/// once: the viewer it counts goes with it, not at the next keepalive.
#[tokio::test]
async fn a_live_stream_lets_its_viewer_go_at_once() {
    let home = tempfile::tempdir().unwrap();
    let (board, client) = hosted_board(home.path(), LOOK_HOSTED).await;
    let viewers_become = |wanted: usize| {
        let board = board.clone();
        async move {
            for _ in 0..100 {
                if board.hub.viewers() == wanted {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        }
    };
    let mut gone = client.get("/api/live?watch=*").send().await.unwrap().bytes_stream();
    assert!(gone.next().await.is_some(), "the stream's first view");
    assert!(viewers_become(1).await, "the stream counts as somebody reading");
    drop(gone);
    assert!(viewers_become(0).await, "a page gone is no viewer, well before the keepalive");

    let mut open = client.get("/api/live?watch=*").send().await.unwrap().bytes_stream();
    assert!(open.next().await.is_some());
    assert!(viewers_become(1).await);
    board.stop.cancel();
    assert!(viewers_become(0).await, "the board stopping ends its streams");
    let ended = tokio::time::timeout(Duration::from_secs(5), async { while open.next().await.is_some() {} }).await;
    assert!(ended.is_ok(), "the stream ends with the board");
}

/// Distinguish an empty store, an unreadable existing store and a repaired store on the same board.
#[tokio::test]
async fn brain_and_vault_report_unreadable_stores_until_they_recover() {
    use nypi_board_proto::{BrainSummary, SelfView};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let client = start_board(home.path()).await;
    let summary = "/api/brain/summary";
    let own = "/api/brain/self";
    let vault = "/api/vault";
    for path in [summary, own, vault] {
        assert_eq!(client.get(path).send().await.unwrap().status(), 200, "{path} without a store");
    }

    // A regular file in place of the reflections directory fails both readers.
    let dir = nypi_core::reflection::reflections_dir(&paths);
    std::fs::write(&dir, "fixture").unwrap();
    for path in [summary, own] {
        assert_eq!(client.get(path).send().await.unwrap().status(), 500, "{path} with the wrong directory type");
    }
    std::fs::remove_file(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    let reflection = dir.join("2026-01-01-t-one.md");
    std::fs::write(&reflection, [0xff]).unwrap();
    assert_eq!(client.get(own).send().await.unwrap().status(), 500);
    std::fs::write(&reflection, "# Remember\n").unwrap();
    let read: SelfView = client.json(own).await;
    assert_eq!(read.reflections.len(), 1);

    // A disconnected vault and a missing layout folder remain distinguishable after an earlier successful read.
    let root = paths.vault();
    std::os::unix::fs::symlink(home.path().join("unmounted"), &root).unwrap();
    for path in [summary, vault] {
        assert_eq!(client.get(path).send().await.unwrap().status(), 500, "{path} with a disconnected vault");
    }
    std::fs::remove_file(&root).unwrap();
    std::fs::create_dir(&root).unwrap();
    let inbox = root.join("00-inbox");
    std::fs::write(&inbox, "fixture").unwrap();
    assert_eq!(client.get(vault).send().await.unwrap().status(), 500);
    std::fs::remove_file(inbox).unwrap();
    let empty: BrainSummary = client.json(summary).await;
    assert_eq!((empty.vault_notes, empty.reflections), (0, 1));
    assert_eq!(client.get(vault).send().await.unwrap().status(), 200);
}

/// Decision D135: a `settings.json` that is there and does not read is a 500 wherever settings
/// have a say, never a view made of the defaults; a Save leaves the file as it was; what no
/// setting has a say in, and a prompt's repair, still work; and the home screen and its stream go
/// on with the settings that last read, saying so in the inbox.
#[tokio::test]
async fn broken_settings_are_a_500_and_are_never_written_over() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), r#"{ "envFiles": [], "chat": { "model": "faux/faux-1" } }"#).unwrap();
    std::fs::write(paths.models(), serde_json::to_string(&[faux_model()]).unwrap()).unwrap();
    let client = start_board(home.path()).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    assert!(client.json::<Now>("/api/now").await.planes.chat.has_model);

    let broken = r#"{ "envFiles": [], "chat": { "model": "faux/faux-1" "#;
    std::fs::write(paths.settings(), broken).unwrap();
    for path in ["/api/settings", "/api/brain/summary", "/api/brain/self"] {
        let response = client.get(path).send().await.unwrap();
        assert_eq!(response.status(), 500, "{path}");
        let body: Value = response.json().await.unwrap();
        let why = body["error"].as_str().unwrap();
        assert!(why.contains("settings.json") && !why.contains(home.path().to_str().unwrap()), "{path}: {why}");
    }
    // The conversation among them: no setting has a say in what was said (decision D152).
    for path in ["/api/chat", "/api/vault", "/api/brain/memories", "/api/brain/portrait", "/api/schedules"] {
        assert_eq!(client.get(path).send().await.unwrap().status(), 200, "{path}");
    }
    let saved = client.act(&csrf, json!({ "action": "setModel", "key": "chat.model", "model": "faux/faux-1" })).await;
    assert_eq!(saved["ok"], false, "{saved}");
    let saved = client.act(&csrf, json!({ "action": "setThinking", "key": "chat.thinking", "level": "low" })).await;
    assert_eq!(saved["ok"], false, "{saved}");
    let saved = client
        .act(
            &csrf,
            json!({ "action": "setRunnerOrder", "role": "principal", "expectedOrder": ["agy"], "order": ["native"] }),
        )
        .await;
    assert_eq!(saved["ok"], false, "{saved}");
    let saved = client
        .act(&csrf, json!({ "action": "setRunnerModel", "role":"worker", "runner":"codex", "model":"worker-model" }))
        .await;
    assert_eq!(saved["ok"], false, "{saved}");
    assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), broken, "left as it was");
    let custom = "Be brief, {{agent_name}}, for {{user_ref}} work.";
    let saved = client.act(&csrf, json!({ "action": "savePrompt", "name": "chat", "text": custom })).await;
    assert_eq!(saved["ok"], true, "{saved}");

    let now: Now = client.json("/api/now").await;
    assert!(now.planes.chat.has_model, "the home is not shown as having no model: {:?}", now.planes.chat);
    let alert = now.inbox.iter().find(|item| matches!(item, InboxItem::Alert { .. })).expect("the inbox says so");
    let again: Now = client.json("/api/now").await;
    assert!(again.inbox.contains(alert), "one alert, the same at every look");
    let mut live = client.get("/api/live?chat=1").send().await.unwrap().bytes_stream();
    let mut text = String::new();
    while !text.contains("event: chat\n") {
        let piece = tokio::time::timeout(Duration::from_secs(5), live.next()).await.expect("the stream goes on");
        text.push_str(&String::from_utf8_lossy(&piece.unwrap().unwrap()));
    }
    let cleared = client.act(&csrf, json!({ "action": "acknowledge", "key": alert.key() })).await;
    assert_eq!(cleared["ok"], true);
    drop(live);
    client.now_until("the alert cleared", |now| now.inbox.is_empty()).await;

    std::fs::write(paths.settings(), r#"{ "envFiles": [] }"#).unwrap();
    assert_eq!(client.get("/api/settings").send().await.unwrap().status(), 200, "mended");
    client.now_until("no model, as the file now says", |now| !now.planes.chat.has_model).await;
}

/// Decision D135: a note that may not be read is a 400 and one that is not there a 404.
#[tokio::test]
async fn a_note_refused_is_a_400_and_a_missing_one_a_404() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.vault().join("00-inbox")).unwrap();
    std::fs::write(paths.vault().join("00-inbox/kept.md"), "Kept.\n").unwrap();
    let client = start_board(home.path()).await;
    for (path, status) in
        [("00-inbox/kept.md", 200), ("00-inbox/none.md", 404), ("../settings.json", 400), ("00-inbox", 400)]
    {
        let response = client.get(&format!("/api/vault?path={path}")).send().await.unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
}

/// Decision D135: an action comes from the board's own page or from a program that names no
/// origin (NyPi.app's `BoardClient.swift`); another site's page is refused even with the cookie
/// and the CSRF value.
#[tokio::test]
async fn an_action_from_another_origin_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    let own = client.address.clone();
    for (headers, status) in [
        (vec![], 200),
        (vec![("sec-fetch-site", "same-origin")], 200),
        // The local network's plain HTTP: no `Sec-Fetch-Site`, the page's own `Origin`.
        (vec![("origin", own.as_str())], 200),
        // Behind a proxy that rewrote `Host`.
        (vec![("sec-fetch-site", "same-origin"), ("origin", "https://board.example.com")], 200),
        (vec![("sec-fetch-site", "cross-site")], 403),
        (vec![("sec-fetch-site", "same-site"), ("origin", own.as_str())], 403),
        (vec![("origin", "https://evil.example.com")], 403),
        (vec![("origin", "null")], 403),
    ] {
        let mut request = client.http.post(format!("{own}/api/action"));
        request = request.header("cookie", format!("nypi_board={TOKEN}")).header("x-board-csrf", &csrf);
        for (name, value) in &headers {
            request = request.header(*name, *value);
        }
        let response = request.json(&json!({ "action": "acknowledge", "key": "k" })).send().await.unwrap();
        assert_eq!(response.status(), status, "{headers:?}");
        let result: nypi_board_proto::ActionResult = response.json().await.unwrap();
        assert_eq!(result.ok, status == 200, "{headers:?}");
    }
}

/// Decision D135: `?limit=` is bounded whatever is asked.
#[tokio::test]
async fn the_limits_asked_for_are_clamped() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    for n in 0..planes::CHAT_TURNS + 5 {
        append_line(&paths.chat_turns(), &user_turn(&format!("c-{n}")));
    }
    let client = start_board(home.path()).await;
    for (limit, turns) in [("0", 1), ("3", 3), ("999999999", planes::CHAT_TURNS), ("many", planes::CHAT_TURNS)] {
        let view: nypi_board_proto::ChatView = client.json(&format!("/api/chat?limit={limit}")).await;
        assert_eq!(view.turns.len(), turns, "limit={limit}");
    }
    let limit = |query: &str| traces::TraceQuery::from_query(query).limit;
    assert_eq!((limit("limit=0"), limit("limit=400"), limit("")), (1, 400, 120));
    assert_eq!(limit("limit=999999999"), traces::TRACES_SHOWN);
}

/// Decisions D146, D152: the inbox is the one list of what waits on the user. A task's own
/// question is never in it raw, whatever the settings name: what waits is the decision the
/// Principal asked in the conversation, from its turn until the user answers that decision or
/// dismisses it, scrubbed like every answer. The task that waits is in the tree of work.
#[tokio::test]
async fn the_inbox_holds_the_decision_asked_in_chat_and_never_a_tasks_raw_question() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    // Only the work's model is named: chat and the Principal run on it (decision D152).
    std::fs::write(paths.settings(), r#"{ "defaultModel": "faux/faux-1" }"#).unwrap();
    let at = |minutes: i64| (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    // A worker ended blocked on what it took for the user's call.
    let raw = "Blocked: the main checkout has 52 uncommitted changes, so the user must decide";
    append_line(
        &paths.ledger(),
        &json!({ "event": "created", "task": "t-raw", "at": at(30), "goal": "Fix the importer", "prompt": "Fix the importer",
            "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1", "sessionPath": null,
            "cwd": "/work", "pid": 0, "pulse": "p-1" }),
    );
    append_line(
        &paths.ledger(),
        &json!({ "event": "state", "task": "t-raw", "at": at(20), "state": "blockedOnUser", "note": raw }),
    );
    let asked = |id: &str, minutes: i64, headline: &str| {
        json!({ "turnId": id, "at": at(minutes), "origin": "principalStimulus",
            "stimulus": { "activation": "a-1", "kind": "question", "headline": headline, "askUser": "Merge it now?",
                "choices": [{ "label": "Merge", "reply": "Merge nypi/fix-importer into main.", "recommended": true },
                            { "label": "Not now", "reply": "Keep nypi/fix-importer for now." }] },
            "replyText": "The importer fix is ready on its own branch. Merge it now, or keep it for later?" })
    };
    append_line(&paths.chat_turns(), &user_turn("c-1"));
    append_line(&paths.chat_turns(), &asked("c-2", 10, &format!("The fix is ready (deployed with {DEPLOY_SECRET})")));
    let (_board, client) = board_looking_every(home.path(), LOOK_HOSTED).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();

    let now: Now = client.json("/api/now").await;
    assert!(now.planes.chat.has_model);
    let keys = |now: &Now| -> Vec<String> { now.inbox.iter().map(InboxItem::key).collect() };
    assert_eq!(keys(&now), ["decision:c-2"], "the decision asked in chat, and not the task's own note");
    let waits: Vec<_> = now.graph.iter().map(|node| (node.id.as_str(), node.state)).collect();
    assert_eq!(waits, [("t-raw", nypi_board_proto::TaskStanding::Blocked)], "the task is where work is shown");
    let InboxItem::Decision { turn_id, headline, question, choices, since } = &now.inbox[0] else { unreachable!() };
    assert_eq!((turn_id.as_str(), question.as_deref()), ("c-2", Some("Merge it now?")));
    assert_eq!(choices, &["Merge", "Not now"]);
    assert!(headline.starts_with("The fix is ready") && !headline.contains(DEPLOY_SECRET), "{headline}");
    assert!(chrono::DateTime::parse_from_rfc3339(since).is_ok());
    let wire = client.get("/api/now").send().await.unwrap().text().await.unwrap();
    assert!(wire.contains(r#""key":"decision:c-2""#), "the wire carries its key: {wire}");
    assert!(!wire.contains("52 uncommitted") && !wire.contains(DEPLOY_SECRET), "{wire}");
    // The conversation holds the same turn, by the same id: the page marks that bubble.
    let chat: nypi_board_proto::ChatView = client.json("/api/chat").await;
    assert!(
        chat.turns
            .iter()
            .any(|turn| turn.turn_id == "c-2" && turn.stimulus.as_ref().is_some_and(|s| s.choices.len() == 2))
    );

    // Dismissed: it is out, and stays out.
    let cleared = client.act(&csrf, json!({ "action": "acknowledge", "key": "decision:c-2" })).await;
    assert_eq!(cleared["ok"], true, "{cleared}");
    let now: Now = client.json("/api/now").await;
    assert!(now.inbox.is_empty(), "{:?}", now.inbox);

    // An old user turn retains its historical meaning. New unrelated turns leave both
    // questions waiting, even when the earlier card is outside the recent chat window.
    append_line(&paths.chat_turns(), &asked("c-3", 5, "An older question"));
    client.now_until("the new decision", |now| keys(now) == ["decision:c-3"]).await;
    append_line(&paths.chat_turns(), &user_turn("c-4"));
    client.now_until("the legacy answer", |now| now.inbox.is_empty()).await;
    append_line(&paths.chat_turns(), &asked("c-a", 4, "Campaign A"));
    append_line(&paths.chat_turns(), &asked("c-b", 3, "Campaign B"));
    for n in 0..planes::CHAT_TURNS {
        let mut update = user_turn(&format!("c-u{n}"));
        update["input"] = json!({ "replyTo": null });
        append_line(&paths.chat_turns(), &update);
    }
    let mut file = user_turn("c-file");
    file["input"] = json!({ "replyTo": null });
    file["userText"] = json!("");
    file["userAttachments"] = json!([{ "path": "attachments/report.txt", "name": "report.txt",
        "mimeType": "text/plain", "bytes": 4 }]);
    append_line(&paths.chat_turns(), &file);
    client.now_until("both campaigns", |now| keys(now) == ["decision:c-a", "decision:c-b"]).await;
    let chat: nypi_board_proto::ChatView = client.json("/api/chat").await;
    assert_eq!([&chat.turns[0].turn_id, &chat.turns[1].turn_id], ["c-a", "c-b"]);
    // Start with both pinned questions, then observe the removal without a fresh snapshot.
    let stream = client.get("/api/live?chat=1").send().await.unwrap().bytes_stream();
    let mut events = Events { stream, buffer: String::new() };
    let timeout = Duration::from_secs(5);
    events.until(timeout, |read| read.iter().any(|(name, _)| name == "chat")).await.expect("initial cards");
    let removed = |read: &[(String, Value)], id: &str| {
        read.iter().any(|(name, data)| {
            name == "chatTurns" && data["removed"].as_array().is_some_and(|ids| ids.contains(&json!(id)))
        })
    };
    let mut answer = user_turn("c-answer");
    answer["input"] = json!({ "replyTo": "c-a" });
    append_line(&paths.chat_turns(), &answer);
    nypi_core::board_link::committed(&paths.chat_turns(), CommittedLog::ChatTurn, vec!["c-answer".into()]);
    events.until(timeout, |read| removed(read, "c-a")).await.expect("A retired from the chat window");
    client.now_until("only B", |now| keys(now) == ["decision:c-b"]).await;
    let cleared = client.act(&csrf, json!({ "action": "acknowledge", "key": "decision:c-b" })).await;
    assert_eq!(cleared["ok"], true);
    events.until(timeout, |read| removed(read, "c-b")).await.expect("B retired by dismissal alone");
    client.now_until("B dismissed", |now| now.inbox.is_empty()).await;

    // A home that names no model at all says so (the page then leads to Settings), and still no
    // task is put before the user: what was asked in the conversation is what waits.
    append_line(&paths.chat_turns(), &asked("c-6", 1, "Asked before the settings were emptied"));
    // With a live reader the hub publishes on the writer's hint, including the settings edit.
    nypi_core::board_link::committed(&paths.chat_turns(), CommittedLog::ChatTurn, vec!["c-6".into()]);
    client.now_until("the last question", |now| keys(now) == ["decision:c-6"]).await;
    nypi_core::config::Settings::save_global(&paths, &["defaultModel"], Value::Null).unwrap();
    let now = client.now_until("no model named", |now| !now.planes.chat.has_model).await;
    assert_eq!(keys(&now), ["decision:c-6"]);
    let wire = client.get("/api/now").send().await.unwrap().text().await.unwrap();
    assert!(!wire.contains("52 uncommitted"), "{wire}");
}

/// A browser may keep a reply draft after another device dismisses the question.
#[tokio::test]
async fn a_stale_board_reply_never_enters_the_hub_conversation() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    nypi_vault::atomic::write_private(&home.path().join("run/board.token"), TOKEN.as_bytes()).unwrap();
    append_line(
        &paths.chat_turns(),
        &json!({
            "turnId": "c-draft", "origin": "principalStimulus", "replyText": "Choose a folder.",
            "stimulus": { "kind": "question", "askUser": "Which folder?" }
        }),
    );
    let hosted = host(&paths, test_host(), true, 0).unwrap();
    let network =
        nypi_hub::daemon::Network { board: Some(hosted.clone()), ..nypi_hub::daemon::Network::direct_only(None) };
    let client =
        Client { address: format!("http://127.0.0.1:{}", hosted.port().unwrap()), http: reqwest::Client::new() };
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("Got it.")));
    let stop = CancellationToken::new();
    let hub = tokio::spawn(nypi_hub::daemon::serve_hub(
        runtime(home.path(), work.path(), &model),
        UnixListener::bind(paths.hub_socket()).unwrap(),
        stop.clone(),
        None,
        None,
        network,
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while hosted.board.voice().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap();
    assert_eq!(client.act(csrf, json!({ "action": "acknowledge", "key": "decision:c-draft" })).await["ok"], true);
    let stale = client.act(csrf, json!({ "action": "say", "text": "Use the old folder", "replyTo": "c-draft" })).await;
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(stale["outcome"]["code"], "decisionClosed");
    // The same client can send an independent request once the old draft is no longer actionable.
    let ordinary = client.act(csrf, json!({ "action": "say", "text": "A fresh request" })).await;
    assert_eq!(ordinary["ok"], true, "{ordinary}");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let turns = nypi_core::chat::turns(&paths);
            if turns.iter().any(|t| t.user_text.as_deref() == Some("A fresh request")) {
                assert!(!turns.iter().any(|t| t.user_text.as_deref() == Some("Use the old folder")));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(model.requests().len(), 1);
    stop.cancel();
    hub.await.unwrap();
}

/// A device offset must not make its stale account status appear newer than a real prompt.
#[tokio::test]
async fn fleet_selects_the_latest_account_evidence_in_absolute_time() {
    use nypi_core::acp_worker::HarnessCheck;
    use nypi_node::proto::HarnessUnavailable;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    let _runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
    HarnessCheck::observed(&paths, "codex".into(), false, None, Some(HarnessUnavailable::Quota)).unwrap();
    let observed = HarnessCheck::latest(&paths).unwrap().remove("codex").unwrap().at;
    let instant = chrono::DateTime::parse_from_rfc3339(&observed).unwrap();
    let (_, client) = hosted_board(home.path(), LOOK_HOSTED).await;
    for (delta, offset) in [(-60, 7200), (60, -7200)] {
        let checked = (instant + chrono::Duration::seconds(delta))
            .with_timezone(&chrono::FixedOffset::east_opt(offset).unwrap())
            .to_rfc3339();
        let beat = json!({"pid":std::process::id(), "started":observed, "beat":observed, "clients":0,
            "busy":false, "cwd":work.path(), "local":{"identity":{"name":"hub","kind":"computer","system":"test"},
            "tools":[],"harnesses":[{"name":"codex","protocol":"acp","available":true,
            "profile":{"installed":true,"enabled":true,"passed":true,"checkedAt":checked}}]}});
        nypi_vault::atomic::write_private(&paths.hub_status(), &serde_json::to_vec(&beat).unwrap()).unwrap();
        let now: Now = client.json("/api/now").await;
        let profile = now.devices[0].harnesses[0].profile.as_ref().unwrap();
        let expected = if delta < 0 { observed.as_str() } else { checked.as_str() };
        assert_eq!(profile.checked_at.as_deref(), Some(expected));
        assert_eq!(profile.unavailable.is_some(), delta < 0);
    }
    // A fresher launch diagnostic cannot overwrite a later, confirmed prompt refusal.
    let earlier = (instant - chrono::Duration::seconds(60)).to_rfc3339();
    let later = (instant + chrono::Duration::seconds(60)).to_rfc3339();
    let beat = json!({"pid":std::process::id(),"started":observed,"beat":observed,"clients":0,
        "busy":false,"cwd":work.path(),"local":{"identity":{"name":"hub","kind":"computer","system":"test"},
        "tools":[],"harnesses":[{"name":"codex","protocol":"acp","available":true,
        "profile":{"installed":true,"enabled":true,"passed":false,"checkedAt":later,"accountCheckedAt":earlier}}]}});
    nypi_vault::atomic::write_private(&paths.hub_status(), &serde_json::to_vec(&beat).unwrap()).unwrap();
    let now: Now = client.json("/api/now").await;
    let profile = now.devices[0].harnesses[0].profile.as_ref().unwrap();
    assert_eq!(profile.checked_at.as_deref(), Some(later.as_str()));
    assert_eq!(profile.passed, Some(false));
    assert!(profile.unavailable.is_some(), "a diagnostic failure says nothing about the account");
}

/// The board must preserve unreadable dismissal history, including across startup and repair.
#[tokio::test]
async fn a_failed_dismissal_keeps_its_card_and_the_previous_receipts() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let file = acknowledged_file(&paths);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"interrupted write").unwrap();
    for id in ["c-old", "c-new"] {
        append_line(
            &paths.chat_turns(),
            &json!({
                "turnId": id, "origin": "principalStimulus", "replyText": "Choose a folder.",
                "stimulus": { "kind": "question", "askUser": "Which folder?" }
            }),
        );
    }
    let (_board, client) = board_looking_every(home.path(), LOOK_HOSTED).await;
    let hello: Value = client.json("/api/hello").await;
    let dismiss =
        || client.act(hello["csrf"].as_str().unwrap(), json!({ "action": "acknowledge", "key": "decision:c-new" }));
    let keys = |now: &Now| now.inbox.iter().map(InboxItem::key).collect::<Vec<_>>();
    // P2-11: refused as what it is, with why, and the history as it was.
    let refused_as_unsaved = |answer: &Value| {
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["outcome"]["code"], "dismissalFailed", "{answer}");
        assert!(answer["detail"].as_str().is_some_and(|detail| !detail.is_empty()), "{answer}");
    };
    let failed = dismiss().await;
    refused_as_unsaved(&failed);
    assert_eq!(std::fs::read(&file).unwrap(), b"interrupted write");
    let now: Now = client.json("/api/now").await;
    assert_eq!(keys(&now), ["alert:acknowledgements-read"]);

    // Repair the history in place while the board is serving. Preserve the earlier dismissal.
    let history = br#"["decision:c-old"]"#;
    std::fs::write(&file, history).unwrap();
    client.now_until("only the unacknowledged question", |now| keys(now) == ["decision:c-new"]).await;
    let saved = file.with_extension("saved");
    std::fs::rename(&file, &saved).unwrap();
    std::fs::create_dir(&file).unwrap();
    let unwritable = dismiss().await;
    refused_as_unsaved(&unwritable);
    assert!(std::fs::metadata(&file).unwrap().is_dir(), "nothing was written in its place");
    assert_eq!(std::fs::read(&saved).unwrap(), history, "the earlier receipt is intact");
    client
        .now_until("the card still waiting", |now| keys(now).iter().any(|key| key == "alert:acknowledgements-read"))
        .await;
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&saved, &file).unwrap();
    assert_eq!(dismiss().await["ok"], true);
    assert_eq!(read_acknowledged(&paths).unwrap(), ["decision:c-old", "decision:c-new"]);
    client.now_until("both dismissals", |now| now.inbox.is_empty()).await;
}

/// Decision D135: what was acknowledged is written whole and owner-only, and of many taken out at
/// once none is lost.
#[test]
fn acknowledgements_at_once_are_all_kept() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    std::thread::scope(|scope| {
        for n in 0..16 {
            let board = &board;
            scope.spawn(move || board.acknowledge(format!("alert:{n}")).unwrap());
        }
    });
    let file = acknowledged_file(&paths);
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let again = Board::new(paths, test_host(), TOKEN.into(), None);
    let kept = acknowledged_keys(&again.reads, &again.paths).unwrap();
    assert_eq!(*kept, (0..16).map(|n| format!("alert:{n}")).collect());
}

/// Decision D135: a connection a browser keeps open between requests ends with the board, and one
/// without the token is closed with its answer.
#[tokio::test]
async fn a_kept_connection_ends_with_the_board() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let home = tempfile::tempdir().unwrap();
    let (board, client) = hosted_board(home.path(), LOOK_HOSTED).await;
    let address = client.address.trim_start_matches("http://").to_string();
    let ask = |cookie: &str| format!("GET /api/hello HTTP/1.1\r\nHost: {address}\r\n{cookie}\r\n");
    let wait = Duration::from_secs(5);

    let mut stranger = tokio::net::TcpStream::connect(&address).await.unwrap();
    stranger.write_all(ask("").as_bytes()).await.unwrap();
    let mut answer = String::new();
    tokio::time::timeout(wait, stranger.read_to_string(&mut answer)).await.expect("closed with its answer").unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");

    let mut kept = tokio::net::TcpStream::connect(&address).await.unwrap();
    let mut buffer = vec![0; 4096];
    for _ in 0..2 {
        kept.write_all(ask(&format!("Cookie: nypi_board={TOKEN}\r\n")).as_bytes()).await.unwrap();
        let read = tokio::time::timeout(wait, kept.read(&mut buffer)).await.unwrap().unwrap();
        assert!(buffer[..read].starts_with(b"HTTP/1.1 200"), "kept open between requests");
    }
    board.stop.cancel();
    let ended = tokio::time::timeout(wait, kept.read(&mut buffer)).await.expect("ended with the board");
    assert!(matches!(ended, Ok(0) | Err(_)), "{ended:?}");
}

/// Decision D135: connections that never show the token hold a bounded number of places, and a
/// browser the board knows goes on beside them.
#[tokio::test]
async fn silent_connections_take_no_place_of_a_known_browser() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let _: Value = client.json("/api/hello").await;
    let address = client.address.trim_start_matches("http://").to_string();
    let mut silent = Vec::new();
    for _ in 0..web::STRANGERS + 8 {
        silent.push(tokio::net::TcpStream::connect(&address).await.unwrap());
    }
    let hello = tokio::time::timeout(Duration::from_secs(5), client.json::<Value>("/api/hello")).await;
    assert!(hello.is_ok(), "the connection it kept is not counted among them");
    drop(silent);
    let fresh = reqwest::Client::new().get(format!("{}/api/hello", client.address)).send();
    let fresh = tokio::time::timeout(Duration::from_secs(5), fresh).await.expect("their places are free again");
    assert_eq!(fresh.unwrap().status(), 401);
}

/// Decision D135: the same for a connection through the entry, which the hub handed over.
#[tokio::test]
async fn an_entry_connection_ends_with_the_hosted_board() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let hosted = super::host(&paths, test_host(), true, 0).unwrap();
    let (mut browser, hub_side) = tokio::io::duplex(1 << 16);
    hosted.serve_public(Box::new(hub_side));
    browser.write_all(b"GET / HTTP/1.1\r\nHost: nypi.example.com\r\n\r\n").await.unwrap();
    let mut buffer = vec![0; 1 << 14];
    let wait = Duration::from_secs(5);
    assert!(tokio::time::timeout(wait, browser.read(&mut buffer)).await.unwrap().unwrap() > 0);
    HostedBoard::stop(&*hosted);
    let ended = tokio::time::timeout(wait, async { while browser.read(&mut buffer).await.is_ok_and(|n| n > 0) {} });
    assert!(ended.await.is_ok(), "ended with the board, not at the head's timeout");
}

/// The first bytes of a PNG, enough for its type to be read.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-a-tiny-image";

impl Client {
    /// `POST /api/attachments?name=` with `body`, with the cookie and `csrf` when given.
    async fn upload(&self, name: &str, body: Vec<u8>, csrf: Option<&str>, cookie: bool) -> reqwest::Response {
        let mut request = self.http.post(format!("{}/api/attachments?name={name}", self.address));
        if cookie {
            request = request.header("cookie", format!("nypi_board={TOKEN}"));
        }
        if let Some(csrf) = csrf {
            request = request.header("x-board-csrf", csrf);
        }
        // What a browser says the file is counts for nothing (decision D141).
        request.header("content-type", "text/html").body(body).send().await.unwrap()
    }
}

/// Decision D141: a file is attached only from the board's own page (the cookie and its CSRF
/// value, as an action), bounded as it is read, and typed by its bytes, never by the browser's
/// word or its name.
#[tokio::test]
async fn a_file_is_attached_only_from_the_page_and_typed_by_its_bytes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let home = tempfile::tempdir().unwrap();
    let (board, client) = hosted_board(home.path(), LOOK_HOSTED).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();

    assert_eq!(client.upload("shot.png", PNG.to_vec(), None, true).await.status(), 403, "no CSRF value");
    assert_eq!(client.upload("shot.png", PNG.to_vec(), Some("forged"), true).await.status(), 403);
    assert_eq!(client.upload("shot.png", PNG.to_vec(), Some(&csrf), false).await.status(), 401, "no token");
    assert_eq!(client.upload("empty.txt", Vec::new(), Some(&csrf), true).await.status(), 400);

    let kept = client.upload("shot.png", PNG.to_vec(), Some(&csrf), true).await;
    assert_eq!(kept.status(), 200);
    let kept: nypi_board_proto::UserAttachment = kept.json().await.unwrap();
    assert_eq!(
        kept,
        nypi_board_proto::UserAttachment {
            path: "attachments/shot.png".into(),
            name: "shot.png".into(),
            mime_type: "image/png".into(),
            bytes: PNG.len() as u64,
        }
    );
    let on_disk = home.path().join("vault/attachments/shot.png");
    assert_eq!(std::fs::read(&on_disk).unwrap(), PNG);
    let disguised = client.upload("evil.png", b"<html><script>alert(1)</script>".to_vec(), Some(&csrf), true).await;
    let disguised: nypi_board_proto::UserAttachment = disguised.json().await.unwrap();
    assert_eq!(disguised.mime_type, "text/plain", "a name never makes bytes an image");
    let unnamed = client.upload("", b"words".to_vec(), Some(&csrf), true).await;
    assert_eq!(unnamed.json::<nypi_board_proto::UserAttachment>().await.unwrap().path, "attachments/attachment");
    let other_site = client
        .http
        .post(format!("{}/api/attachments?name=x.txt", client.address))
        .header("cookie", format!("nypi_board={TOKEN}"))
        .header("x-board-csrf", &csrf)
        .header("origin", "https://evil.example.com")
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(other_site.status(), 403, "another site's page");

    // A body said to be larger than the bound is refused before it is read.
    let mut raw = tokio::net::TcpStream::connect(client.address.trim_start_matches("http://")).await.unwrap();
    let head = format!(
        "POST /api/attachments?name=big.bin HTTP/1.1\r\nHost: x\r\nCookie: nypi_board={TOKEN}\r\nx-board-csrf: \
         {csrf}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        nypi_core::attachments::MAX_UPLOAD_BYTES + 1
    );
    raw.write_all(head.as_bytes()).await.unwrap();
    let mut answer = vec![0; 512];
    let read = tokio::time::timeout(Duration::from_secs(5), raw.read(&mut answer)).await.unwrap().unwrap();
    assert!(
        String::from_utf8_lossy(&answer[..read]).starts_with("HTTP/1.1 413"),
        "{}",
        String::from_utf8_lossy(&answer[..read])
    );

    // A browser through the entry with no admitted session attaches nothing.
    let (status, _, _) = public_request(&board, "POST /api/attachments?name=x.txt HTTP/1.1").await;
    assert_eq!(status, 401);
}

/// Decision D141: an attachment is read back only from `attachments/`; a raster image is shown
/// in the page, and every other file (SVG, HTML, text, PDF) is only ever downloaded, as bytes
/// the browser does not run.
#[tokio::test]
async fn an_attachment_is_shown_inline_only_as_a_raster_image() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let vault = nypi_vault::vault::Vault::open(&paths.vault()).unwrap();
    for (name, bytes) in [
        ("shot.png", PNG.to_vec()),
        ("logo.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>".to_vec()),
        ("page.html", b"<html><script>alert(1)</script></html>".to_vec()),
        ("notes.txt", b"plain words".to_vec()),
        ("paper.pdf", b"%PDF-1.7\n...".to_vec()),
        ("r\u{e9}sum\u{e9} \"v2\".pdf", b"%PDF-1.4".to_vec()),
    ] {
        nypi_core::attachments::store(&vault, name, &bytes).unwrap();
    }
    std::fs::write(paths.vault().join("00-inbox/private.md"), "private").unwrap();
    let client = start_board(home.path()).await;

    let locked = client.http.get(format!("{}/api/attachment?path=attachments/shot.png", client.address));
    assert_eq!(locked.send().await.unwrap().status(), 401);

    for path in ["attachments/../00-inbox/private.md", "../private.md", "/etc/passwd", "00-inbox/private.md"] {
        let response = client.get(&format!("/api/attachment?path={path}")).send().await.unwrap();
        assert_eq!(response.status(), 400, "{path}");
        assert_ne!(response.text().await.unwrap(), "private", "{path}: never served");
    }
    assert_eq!(client.get("/api/attachment?path=attachments/none.png").send().await.unwrap().status(), 404);
    assert_eq!(client.get("/api/attachment").send().await.unwrap().status(), 400);

    let image = client.get("/api/attachment?path=attachments/shot.png").send().await.unwrap();
    assert_eq!(image.status(), 200);
    let headers = image.headers().clone();
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["cache-control"], "private, max-age=31536000, immutable");
    assert!(headers.get("content-disposition").is_none(), "shown in the page");
    assert_eq!(image.bytes().await.unwrap().as_ref(), PNG);

    for name in ["logo.svg", "page.html", "notes.txt", "paper.pdf"] {
        let response = client.get(&format!("/api/attachment?path=attachments/{name}")).send().await.unwrap();
        assert_eq!(response.status(), 200, "{name}");
        let headers = response.headers();
        assert_eq!(headers["content-type"], "application/octet-stream", "{name}");
        assert_eq!(headers["x-content-type-options"], "nosniff", "{name}");
        let disposition = headers["content-disposition"].to_str().unwrap();
        assert!(disposition.starts_with(&format!("attachment; filename=\"{name}\"")), "{disposition}");
        assert_eq!(headers["cache-control"], "no-store", "{name}");
    }
    let odd = client.get("/api/attachment?path=attachments/r%C3%A9sum%C3%A9%20%22v2%22.pdf").send().await.unwrap();
    assert_eq!(odd.status(), 200);
    assert_eq!(
        odd.headers()["content-disposition"],
        "attachment; filename=\"r_sum_ _v2_.pdf\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%22v2%22.pdf"
    );
}

/// Decision D141: a message may be its attachments alone; what it names is checked against the
/// vault before anything is said, and a path outside `attachments/` or not there says nothing.
#[tokio::test]
async fn a_message_of_attachments_is_checked_before_it_is_said() {
    let home = tempfile::tempdir().unwrap();
    let client = start_board(home.path()).await;
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap().to_string();
    let kept: Value = client.upload("shot.png", PNG.to_vec(), Some(&csrf), true).await.json().await.unwrap();

    let nothing = client.act(&csrf, json!({ "action": "say", "text": " ", "attachments": [] })).await;
    assert_eq!((nothing["ok"].as_bool(), &nothing["outcome"]), (Some(false), &json!({ "code": "emptyMessage" })));
    // Its words are none, its attachment is real: it passes, and goes as far as the hub, which this
    // board does not have.
    let alone = client.act(&csrf, json!({ "action": "say", "text": "", "attachments": [kept] })).await;
    assert_eq!(alone["ok"], false);
    assert_eq!(alone["outcome"], json!({ "code": "hubStarting" }), "{alone}");

    std::fs::write(home.path().join("vault/00-inbox/private.md"), "private").unwrap();
    for path in ["attachments/../00-inbox/private.md", "00-inbox/private.md", "attachments/none.png"] {
        let tampered = json!({ "path": path, "name": "x.png", "mimeType": "image/png", "bytes": 1 });
        let refused = client.act(&csrf, json!({ "action": "say", "text": "look", "attachments": [tampered] })).await;
        assert_eq!(refused["ok"], false, "{path}");
        assert_eq!(refused["outcome"], json!({ "code": "attachmentsRefused" }), "{path}: {refused}");
        assert!(!refused["detail"].as_str().unwrap().is_empty(), "{path}: why, in NyPi's words: {refused}");
    }
}

/// Decision D141: what the user attached to a turn reaches the conversation's view by its
/// names and paths.
#[tokio::test]
async fn a_turns_attachments_are_shown_with_it() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let mut turn = user_turn("c-attached");
    turn["userAttachments"] =
        json!([{ "path": "attachments/shot.png", "name": "shot.png", "mimeType": "image/png", "bytes": 35 }]);
    append_line(&paths.chat_turns(), &turn);
    let client = start_board(home.path()).await;
    let view: nypi_board_proto::ChatView = client.json("/api/chat").await;
    let shown = view.turns.iter().find(|turn| turn.turn_id == "c-attached").expect("the turn");
    assert_eq!(
        shown.user_attachments,
        [nypi_board_proto::UserAttachment {
            path: "attachments/shot.png".into(),
            name: "shot.png".into(),
            mime_type: "image/png".into(),
            bytes: 35,
        }]
    );
}

/// Decision D157: the board's reads of logs that did not change read and parse none of them
/// again (the audit log's bytes, its records into the kept scan, the links of the traces), and
/// whatever changed is followed: an append is taken in alone, a log replaced or cut short, and
/// the next day's audit file, each read as a board with nothing kept reads them.
#[test]
fn unchanged_logs_are_read_once_and_every_change_is_followed() {
    use nypi_core::read_model::{CacheStats, ReadCache};

    use super::fixture::{Home, chain};

    let home = Home::new();
    chain(&home, "plain words");
    let board = Board::new(home.paths.clone(), test_host(), TOKEN.into(), None);
    let ask = traces::TraceQuery { hours: 168, limit: usize::MAX, ..Default::default() };
    // Every read of the board's that goes over the audit log, the ledger, and the traces' links.
    let read = || {
        let listed = traces::list(&board.reads, &board.paths, &ask, &[]).unwrap().traces;
        let now = board.compute_now();
        let spent = telemetry::build(&board.reads, &board.paths, 7, 0, chrono::Utc::now()).unwrap();
        (listed, now.graph, spent.tools)
    };
    let fresh = || {
        let reads = ReadCache::new();
        (
            traces::list(&reads, &board.paths, &ask, &[]).unwrap().traces,
            telemetry::build(&reads, &board.paths, 7, 0, chrono::Utc::now()).unwrap().tools,
        )
    };
    let same_as_fresh = |what: &str| {
        let (listed, _, tools) = read();
        assert_eq!((listed, tools), fresh(), "{what}: the kept reads read as a board with nothing kept");
    };
    let costs = |stats: CacheStats| (stats.audit_bytes_read, stats.audit_records_scanned, stats.views_built);

    let (first, graph, _) = read();
    assert!(first.iter().any(|trace| trace.id == "c-1"), "{first:?}");
    assert_eq!(graph.len(), 2, "{graph:?}");
    same_as_fresh("first");
    let quiet = board.reads.stats();
    for _ in 0..3 {
        assert_eq!(read().0, first);
    }
    let after = board.reads.stats();
    assert_eq!(costs(after), costs(quiet), "a look at unchanged logs read, took in, or built nothing");
    assert!(after.views_shared > quiet.views_shared, "the traces' links were shared");

    // A worker's call appended: only its line is read and only its record taken in, and the links
    // are not built again, since none of their logs changed.
    let call = home.assistant(100, "p-1", "s1", super::fixture::usage(7, 0, 0, 1, 0.001), &[("w9", "bash", json!({}))]);
    home.audit(std::slice::from_ref(&call));
    same_as_fresh("an append");
    let appended = board.reads.stats();
    assert_eq!(appended.audit_bytes_read - after.audit_bytes_read, call.to_string().len() as u64 + 1);
    assert_eq!(appended.audit_records_scanned - after.audit_records_scanned, 1);

    // A turn of chat: its trace is there, the links built again for it.
    home.turn(json!({ "turnId": "c-3", "at": home.ago(50), "origin": "userSay", "userText": "Hello",
        "replyText": "Hi.", "traceId": "c-3", "tokens": 3, "cost": 0.0, "model": "faux/chat-1", "durationMs": 100 }));
    assert!(read().0.iter().any(|trace| trace.id == "c-3"));
    assert!(board.reads.stats().views_built > appended.views_built);
    same_as_fresh("a turn appended");

    // The ledger replaced by another, as a restored copy is: the child task is gone from it.
    let ledger = std::fs::read_to_string(home.paths.ledger()).unwrap();
    let kept: String =
        ledger.lines().filter(|line| !line.contains("\"t-2\"")).map(|line| format!("{line}\n")).collect();
    let draft = home.paths.ledger().with_extension("draft");
    std::fs::write(&draft, kept).unwrap();
    std::fs::rename(&draft, home.paths.ledger()).unwrap();
    assert_eq!(board.compute_now().graph.len(), 1, "the home screen reads the replaced ledger");
    same_as_fresh("the ledger replaced");

    // The audit file cut short and written again in place, then the next day's begun.
    let today = home.paths.audit().join(format!("{}.jsonl", home.now.format("%Y-%m-%d")));
    let lines = std::fs::read_to_string(&today).unwrap();
    std::fs::write(&today, lines.lines().take(2).map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    same_as_fresh("the audit file cut short");
    let tomorrow =
        home.paths.audit().join(format!("{}.jsonl", (home.now + chrono::Duration::days(1)).format("%Y-%m-%d")));
    let late = home.assistant(10, "p-1", "s1", super::fixture::usage(1, 0, 0, 1, 0.0), &[("w10", "bash", json!({}))]);
    std::fs::write(&tomorrow, format!("{late}\n")).unwrap();
    same_as_fresh("the next day's audit file");
    let before = board.reads.stats();
    read();
    assert_eq!(costs(board.reads.stats()), costs(before), "and quiet again after");
}

/// Decision D157: with the look an hour away, the home screen follows what is written in the
/// hub's process at once: a join request asked and answered and a machine admitted and removed
/// (the devices folder's own signal), the register of devices, a goal and its plan, an alert,
/// and the settings.
#[tokio::test]
async fn the_home_screen_wakes_on_what_is_written_with_no_look_due() {
    use nypi_core::goals::{Change, GoalsFile, Term};
    use nypi_core::ledger::{Ledger, LedgerEvent, TaskId};
    use nypi_mesh::pairing::{self, JoinAnswer, NewRequest, PeerKind, Trust};

    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (board, _client) = hosted_board(home.path(), Duration::from_secs(3600)).await;
    let mut now = board.now.subscribe();
    async fn shows(now: &mut watch::Receiver<Arc<Now>>, what: &str, ready: impl Fn(&Now) -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if ready(&now.borrow_and_update()) {
                    return;
                }
                now.changed().await.unwrap();
            }
        });
        assert!(waited.await.is_ok(), "the home screen never showed {what}, and no look was due");
    }
    let joining = |now: &Now| now.inbox.iter().any(|item| matches!(item, InboxItem::Join { .. }));
    let device = |now: &Now, name: &str| now.devices.iter().any(|card| card.name == name);

    let request = pairing::open_request(
        &paths,
        NewRequest {
            kind: PeerKind::Machine,
            name: "laptop".into(),
            system: "linux x86_64".into(),
            from: "192.168.1.31:51000".into(),
            code: "112233".into(),
            key: "cd".into(),
            instance_id: "i".into(),
        },
    )
    .unwrap();
    shows(&mut now, "a join request", joining).await;
    pairing::answer(&paths, &request.code, JoinAnswer::Admit { trust: Trust::Personal }).unwrap();
    shows(&mut now, "the request answered", |now| !joining(now)).await;
    let peer = pairing::Peer { name: "laptop".into(), trust: Trust::Personal, ..Default::default() };
    pairing::Peers::open(&paths).add(&request.key, peer).unwrap();
    shows(&mut now, "the machine admitted", |now| device(now, "laptop")).await;
    pairing::Peers::open(&paths).remove("laptop").unwrap();
    shows(&mut now, "the machine removed", |now| !device(now, "laptop")).await;

    let register = json!({ "phone": { "report": { "identity": { "name": "phone", "kind": "android",
        "system": "android 15" }, "tools": [] }, "connected": false, "since": "2026-12-01T10:00:00+00:00" } });
    nypi_vault::atomic::write(&paths.devices(), register.to_string().as_bytes()).unwrap();
    nypi_core::board_link::committed(&paths.devices(), CommittedLog::Devices, Vec::new());
    shows(&mut now, "the register's device", |now| device(now, "phone")).await;

    let goals = GoalsFile::new(paths.goals());
    let change = Change { vault: Some("10-projects/garden".into()), ..Default::default() };
    let goal = goals.add(Term::Short, "Plant the garden", &change, "test").unwrap();
    let task = TaskId("t-1".into());
    Ledger::new(paths.ledger())
        .append_all(&[
            serde_json::from_value(json!({ "event": "created", "task": "t-1", "at": nypi_core::ledger::now(),
                "goal": "Dig the beds", "prompt": "Dig the beds", "owner": "lucia", "origin": "principal",
                "parent": null, "sessionId": "s", "sessionPath": null, "cwd": "/", "pid": 0, "pulse": null }))
            .unwrap(),
            LedgerEvent::Campaign {
                task: task.clone(),
                at: nypi_core::ledger::now(),
                goal: Some(goal.clone()),
                activation: None,
                trace_id: None,
                review_policy: Default::default(),
            },
        ])
        .unwrap();
    let card = |now: &Now| now.campaigns.iter().find_map(|group| group.goal.clone());
    shows(&mut now, "the goal's card", |now| card(now).is_some_and(|card| !card.done && card.plan.is_none())).await;
    goals.update(&goal, &Change { done: Some(true), ..Default::default() }, "test").unwrap();
    shows(&mut now, "the goal done", |now| card(now).is_some_and(|card| card.done)).await;
    let plan = paths.vault().join("10-projects/garden/plan.md");
    std::fs::create_dir_all(plan.parent().unwrap()).unwrap();
    std::fs::write(&plan, "# Plan\n").unwrap();
    nypi_core::board_link::committed(&paths.vault(), CommittedLog::VaultNote, Vec::new());
    shows(&mut now, "the goal's plan", |now| card(now).is_some_and(|card| card.plan.is_some())).await;

    let audit = paths.audit().join(format!("{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
    let alert = json!({ "payload": { "level": "error", "message": "The disk is nearly full" }, "seq": 1,
        "session": "s", "source": "alert", "ts": chrono::Utc::now().to_rfc3339() });
    std::fs::create_dir_all(audit.parent().unwrap()).unwrap();
    std::fs::write(&audit, format!("{alert}\n")).unwrap();
    nypi_core::board_link::committed(&audit, CommittedLog::Alert, Vec::new());
    shows(&mut now, "the alert", |now| now.inbox.iter().any(|item| matches!(item, InboxItem::Alert { .. }))).await;

    assert!(!board.now.borrow().planes.chat.has_model, "no model chosen yet");
    nypi_core::config::Settings::save_global(&paths, &["defaultModel"], json!("faux/faux-1")).unwrap();
    shows(&mut now, "the model chosen", |now| now.planes.chat.has_model).await;
}

/// Exercise both HTTP reads after a warm snapshot, including on systems where root can
/// bypass Unix permission bits. A directory in the file's place always fails to read as JSONL.
#[tokio::test]
async fn brain_memory_reports_storage_errors_even_after_a_successful_read() {
    use nypi_vault::episodic::{MemoryStore, NewMemory};
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths { home: dir.path().to_owned() };
    let client = start_board(dir.path()).await;
    let counts = || async {
        let list: nypi_board_proto::MemoryList = client.json("/api/brain/memories").await;
        let summary: nypi_board_proto::BrainSummary = client.json("/api/brain/summary").await;
        (list.total, summary.memories)
    };
    assert_eq!(counts().await, (0, 0));
    let path = paths.memory();
    MemoryStore::new(path.clone()).add(NewMemory { text: "kept".into(), ..Default::default() }).unwrap();
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"event\":").unwrap();
    assert_eq!(counts().await, (1, 1));
    let saved = dir.path().join("saved");
    // An ordinary account loses read access while the inode, size and mtime stay the same.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&path).is_err() {
        assert_eq!(client.get("/api/brain/memories").send().await.unwrap().status(), 500);
        assert_eq!(client.get("/api/brain/summary").send().await.unwrap().status(), 500);
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::rename(&path, &saved).unwrap();
    std::fs::create_dir(&path).unwrap();
    for endpoint in ["/api/brain/memories", "/api/brain/summary"] {
        assert_eq!(client.get(endpoint).send().await.unwrap().status(), 500);
    }
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(saved, path).unwrap();
    assert_eq!(counts().await, (1, 1));
}

/// Chat's turn `id` ended.
fn chat_ended(id: &str) -> Report {
    use nypi_core::flight::{FlightKey, Plane};
    Report::Flight(FlightReport::Ended { key: FlightKey { plane: Plane::Chat, id: id.into() }, cancelled: false })
}

/// A question of Lucia's in chat's log, waiting for the user.
fn question(id: &str) -> Value {
    json!({ "turnId": id, "at": chrono::Utc::now().to_rfc3339(), "origin": "principalStimulus",
        "replyText": "Which folder?", "stimulus": { "kind": "question", "askUser": "Which folder?" } })
}

/// The user's reply to `target` as chat's log keeps it, `pending` while it did not settle.
fn reply(id: &str, target: &str, pending: bool) -> Value {
    json!({ "turnId": id, "at": chrono::Utc::now().to_rfc3339(), "origin": "userSay", "userText": "The old one",
        "replyText": "Noted.", "input": { "replyTo": target, "pending": pending } })
}

/// P2-12 (decisions D173, D174): a reply that went to Chat holds its question, so a second reply
/// sent before Chat settled the first is refused as closed; it lets go once Chat records a turn
/// addressed to it (answered, or pending, which leaves the question open for a retry), and once a
/// turn for the user that began after it ended with nothing recorded (cut off before its record).
/// A turn already in flight when the reply went is not taken for its own.
#[test]
fn a_reply_on_its_way_holds_its_question_until_chat_settles_it() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    let admitted = |target: &str| board.reply_admitted(target).unwrap();
    append_line(&paths.chat_turns(), &question("c-q"));
    board.claim_reply(admitted("c-q").expect("an open question"));
    assert!(admitted("c-q").is_none(), "a second reply while the first is on its way");
    // Interrupted, a lookup promised, or a handoff that failed: pending, and open for a retry.
    append_line(&paths.chat_turns(), &reply("c-r1", "c-q", true));
    board.claim_reply(admitted("c-q").expect("D174: answerable again"));
    assert!(admitted("c-q").is_none(), "the retry is on its way");
    append_line(&paths.chat_turns(), &reply("c-r2", "c-q", false));
    assert!(admitted("c-q").is_none(), "answered: closed by the conversation itself");

    append_line(&paths.chat_turns(), &question("c-cut"));
    board.hub.apply(chat_began("before"));
    board.claim_reply(admitted("c-cut").expect("open"));
    board.hub.apply(chat_ended("before"));
    assert!(admitted("c-cut").is_none(), "the turn in flight before the reply went is not its own");
    board.hub.apply(chat_began("taken"));
    assert!(admitted("c-cut").is_none(), "Chat is on it");
    board.hub.apply(chat_ended("taken"));
    let later = Instant::now() + REPLY_GRACE;
    assert!(board.reply_admitted_at("c-cut", later).unwrap().is_some(), "ended with no record: open again");
    board.claim_reply(admitted("c-cut").expect("open"));
    board.acknowledge("decision:c-cut".into()).unwrap();
    assert!(!board.replies.lock().unwrap().contains_key("c-cut"), "a dismissed question's claim goes with it");
    assert!(admitted("c-cut").is_none(), "dismissed stays closed");
}

/// An ordinary message of the user's, as chat's log keeps it.
fn said(id: &str) -> Value {
    json!({ "turnId": id, "at": chrono::Utc::now().to_rfc3339(), "origin": "userSay", "userText": "Also this",
        "replyText": "Sure.", "input": {} })
}

/// P2-12: Chat ends a turn's flight before it appends the turn to `chat/turns.jsonl`. In between,
/// the reply it took is still held; the record, `pending` after an interrupted turn (decision
/// D174), lets it go at once; and a turn that never writes one lets it go once `REPLY_GRACE`
/// passed since it ended. No test waits: the instant is moved on.
#[test]
fn a_reply_is_held_between_its_turns_end_and_its_record() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    let admitted = |target: &str| board.reply_admitted(target).unwrap();
    append_line(&paths.chat_turns(), &question("c-q"));
    board.claim_reply(admitted("c-q").expect("an open question"));
    board.hub.apply(chat_began("taken"));
    board.hub.apply(chat_ended("taken"));
    assert!(admitted("c-q").is_none(), "ended, its record not written yet: still on its way");
    append_line(&paths.chat_turns(), &reply("turn-taken", "c-q", true));
    board.claim_reply(admitted("c-q").expect("D174: recorded pending, open for a retry at once"));

    board.hub.apply(chat_began("retry"));
    board.hub.apply(chat_ended("retry"));
    let just_after = Instant::now() + REPLY_GRACE / 2;
    assert!(board.reply_admitted_at("c-q", just_after).unwrap().is_none(), "within the grace");
    let after = Instant::now() + REPLY_GRACE;
    assert!(board.reply_admitted_at("c-q", after).unwrap().is_some(), "no record ever came: cut off");
}

/// P2-12: messages queued ahead of a reply (an ordinary message, a reply to another question)
/// run first; each ends and records its own turn while the reply still waits in Chat's queue, and
/// none of them lets the reply's claim go. The reply's own turn, cut off before its record, does.
#[test]
fn turns_queued_ahead_of_a_reply_do_not_let_its_claim_go() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let board = Board::new(paths.clone(), test_host(), TOKEN.into(), None);
    let admitted = |target: &str| board.reply_admitted(target).unwrap();
    let later = || Instant::now() + REPLY_GRACE * 2;
    append_line(&paths.chat_turns(), &question("c-q1"));
    append_line(&paths.chat_turns(), &question("c-q2"));
    // An ordinary message in flight, then a reply to c-q1 and one to c-q2 queued behind it.
    board.hub.apply(chat_began("message"));
    board.claim_reply(admitted("c-q1").expect("open"));
    board.claim_reply(admitted("c-q2").expect("open"));
    board.hub.apply(chat_ended("message"));
    append_line(&paths.chat_turns(), &said("turn-message"));
    assert!(board.reply_admitted_at("c-q2", later()).unwrap().is_none(), "the message was not the reply");

    // Another ordinary message queued after the claims, and recorded.
    board.hub.apply(chat_began("again"));
    board.hub.apply(chat_ended("again"));
    append_line(&paths.chat_turns(), &said("turn-again"));
    assert!(board.reply_admitted_at("c-q2", later()).unwrap().is_none(), "nor a message after it");

    board.hub.apply(chat_began("q1"));
    board.hub.apply(chat_ended("q1"));
    assert!(admitted("c-q2").is_none(), "c-q1's turn just ended, its record on its way");
    append_line(&paths.chat_turns(), &reply("turn-q1", "c-q1", false));
    assert!(board.reply_admitted_at("c-q1", later()).unwrap().is_none(), "c-q1 answered");
    assert!(board.reply_admitted_at("c-q2", later()).unwrap().is_none(), "c-q2 still waits in Chat's queue");

    board.hub.apply(chat_began("q2"));
    board.hub.apply(chat_ended("q2"));
    assert!(admitted("c-q2").is_none(), "just ended");
    assert!(board.reply_admitted_at("c-q2", later()).unwrap().is_some(), "c-q2's turn ended with no record");
}

/// PERF-4b: a change the hub holds in memory alone (no file the home screen is read from moves)
/// leaves the home screen published not current from the moment it is said until a read that
/// began after it is published: a stream that opens while that read is under way waits for one
/// of its own. A change said while a read is under way leaves it not current for the next reader.
#[test]
fn a_home_screen_read_under_way_is_current_only_once_published() {
    let hub = Hub::default();
    assert!(!hub.now_is_current(), "nothing published yet");
    let read = hub.now_reading();
    hub.now_published(read);
    assert!(hub.now_is_current());

    hub.apply(Report::Left { run: 7 });
    assert!(!hub.now_is_current(), "an in-memory change said");
    let read = hub.now_reading();
    assert!(!hub.now_is_current(), "read, not yet published");
    hub.now_published(read);
    assert!(hub.now_is_current(), "published");

    let read = hub.now_reading();
    hub.apply(Report::Left { run: 8 });
    hub.now_published(read);
    assert!(!hub.now_is_current(), "a change said while it was read is not in it");
    let read = hub.now_reading();
    hub.now_published(read);
    assert!(hub.now_is_current());
}

/// PERF-4b: `refresh_now` marks the home screen current only after it published it.
#[tokio::test]
async fn a_refresh_marks_the_home_screen_current_once_it_is_published() {
    let home = tempfile::tempdir().unwrap();
    let board = Board::new(Paths { home: home.path().into() }, test_host(), TOKEN.into(), None);
    board.hub.apply(Report::Left { run: 3 });
    assert!(!board.hub.now_is_current());
    refresh_now(&board).await;
    assert!(board.hub.now_is_current());
}

/// P2-12: replies racing to one question (two tabs, a double press) reach the hub's conversation
/// once; the other is told the question is closed. A reply to a question answered already is
/// refused the same way, and nothing of it reaches the conversation.
#[tokio::test]
async fn replies_racing_to_one_question_reach_the_conversation_once() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    nypi_vault::atomic::write_private(&home.path().join("run/board.token"), TOKEN.as_bytes()).unwrap();
    append_line(&paths.chat_turns(), &question("c-done"));
    append_line(&paths.chat_turns(), &reply("c-answered", "c-done", false));
    append_line(&paths.chat_turns(), &question("c-q"));
    let hosted = host(&paths, test_host(), true, 0).unwrap();
    let network =
        nypi_hub::daemon::Network { board: Some(hosted.clone()), ..nypi_hub::daemon::Network::direct_only(None) };
    let client =
        Client { address: format!("http://127.0.0.1:{}", hosted.port().unwrap()), http: reqwest::Client::new() };
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("Got it.")));
    let stop = CancellationToken::new();
    let hub = tokio::spawn(nypi_hub::daemon::serve_hub(
        runtime(home.path(), work.path(), &model),
        UnixListener::bind(paths.hub_socket()).unwrap(),
        stop.clone(),
        None,
        None,
        network,
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while hosted.board.voice().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let hello: Value = client.json("/api/hello").await;
    let csrf = hello["csrf"].as_str().unwrap();
    let say = |text: &str, target: &str| json!({ "action": "say", "text": text, "replyTo": target });

    let late = client.act(csrf, say("Use the new folder", "c-done")).await;
    assert_eq!((late["ok"].clone(), late["outcome"]["code"].clone()), (json!(false), json!("decisionClosed")));

    let (one, two) = tokio::join!(client.act(csrf, say("Folder A", "c-q")), client.act(csrf, say("Folder B", "c-q")));
    let accepted: Vec<&Value> = [&one, &two].into_iter().filter(|answer| answer["ok"] == true).collect();
    assert_eq!(accepted.len(), 1, "{one} {two}");
    let refused = if one["ok"] == true { &two } else { &one };
    assert_eq!(refused["outcome"]["code"], "decisionClosed", "{refused}");
    let (kept, dropped) = if one["ok"] == true { ("Folder A", "Folder B") } else { ("Folder B", "Folder A") };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let turns = nypi_core::chat::turns(&paths);
            if turns
                .iter()
                .any(|t| t.user_text.as_deref() == Some(kept) && t.input.as_ref().is_some_and(|i| !i.pending))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let turns = nypi_core::chat::turns(&paths);
    assert!(!turns.iter().any(|t| t.user_text.as_deref() == Some(dropped)), "never delivered twice");
    assert!(!turns.iter().any(|t| t.user_text.as_deref() == Some("Use the new folder")));
    assert_eq!(model.requests().len(), 1, "one reply, one turn of chat's");
    let after = client.act(csrf, say("Folder C", "c-q")).await;
    assert_eq!(after["outcome"]["code"], "decisionClosed", "answered now: {after}");
    stop.cancel();
    hub.await.unwrap();
}

/// PERF-4b: a stream that opens while another follows the home screen, with nothing said or
/// written since it was read, is sent the one published, as the frame every stream shares; one
/// that opens after a change was said, or after a file it is read from changed with no word
/// (another process), reads it again first.
#[tokio::test]
async fn a_stream_opening_beside_another_is_sent_the_home_screen_published() {
    use std::sync::atomic::Ordering;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let (board, client) = hosted_board(home.path(), Duration::from_secs(3600)).await;
    let open = |query: &'static str| {
        let client = &client;
        async move { Events { stream: client.get(query).send().await.unwrap().bytes_stream(), buffer: String::new() } }
    };
    let home_screen = |read: &[(String, Value)]| read.iter().any(|(name, _)| name == "now");
    let mut first = open("/api/live").await;
    first.until(Duration::from_secs(5), home_screen).await.expect("the home screen");
    let reads = board.now_reads.load(Ordering::SeqCst);
    let mut second = open("/api/live?passive=1").await;
    second.until(Duration::from_secs(5), home_screen).await.expect("the home screen");
    assert_eq!(board.now_reads.load(Ordering::SeqCst), reads, "the one published, not read again");
    assert_eq!(board.hub.flight_followers(), 0, "a stream of the home screen alone follows no flight");
    let published = board.now.borrow().clone();
    assert!(Arc::ptr_eq(&board.now_frame(&published), &board.now_frame(&published)), "one frame for all");

    // A change said: the next stream reads it first.
    board.hub.nudge();
    let mut third = open("/api/live?passive=1").await;
    third.until(Duration::from_secs(5), home_screen).await.unwrap();
    assert!(board.now_reads.load(Ordering::SeqCst) > reads);
    for _ in 0..250 {
        if board.hub.now_is_current() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Written by another process with no word to the board: the stamps tell it.
    let reads = board.now_reads.load(Ordering::SeqCst);
    let at = chrono::Utc::now().to_rfc3339();
    append_line(
        &paths.ledger(),
        &json!({"event":"created","task":"t-elsewhere","at":at,"goal":"From a terminal",
        "prompt":"x","owner":"lucia","origin":"cli","sessionId":"s","cwd":"/","pid":0}),
    );
    let mut fourth = open("/api/live?passive=1").await;
    let read = fourth.until(Duration::from_secs(5), home_screen).await.unwrap();
    assert!(board.now_reads.load(Ordering::SeqCst) > reads);
    let now = &read.iter().find(|(name, _)| name == "now").unwrap().1["now"];
    assert!(now["graph"].as_array().unwrap().iter().any(|task| task["id"] == "t-elsewhere"), "{now}");
}

/// A run that does nothing when the user acts on it.
struct Inert;

impl nypi_core::board_link::RunControl for Inert {
    fn answer(&self, _: &str, _: bool, _: Option<String>) -> bool {
        false
    }
    fn stop(&self) {}
    fn interrupt_tool(&self) {}
    fn steer(&self, _: String) {}
}

/// PERF-4b: the home screen's shared frame is kept with the secrets it was scrubbed with. A
/// secret added to the store after it was sent is taken out of it for the next stream, though the
/// home screen itself did not change and is not read again.
#[tokio::test]
async fn a_secret_added_after_the_home_screen_was_sent_is_taken_out_for_the_next_stream() {
    use std::sync::atomic::Ordering;
    const LATER: &str = "tok-added-later-5d1c";
    let home = tempfile::tempdir().unwrap();
    let (board, client) = hosted_board(home.path(), Duration::from_secs(3600)).await;
    let control: Arc<dyn nypi_core::board_link::RunControl> = Arc::new(Inert);
    report(home.path(), Report::Joined { run: 1, card: Default::default(), control: Arc::downgrade(&control) });
    report(
        home.path(),
        Report::Approval {
            run: 1,
            event: nypi_core::inspector::ApprovalEvent::Waiting {
                id: "a-1".into(),
                tool: "bash".into(),
                summary: format!("deploy with {LATER}"),
                reason: "deploys".into(),
            },
        },
    );
    let open = || async {
        Events { stream: client.get("/api/live?passive=1").send().await.unwrap().bytes_stream(), buffer: String::new() }
    };
    let waiting = |read: &[(String, Value)]| {
        read.iter().any(|(name, data)| name == "now" && data["now"]["inbox"].to_string().contains("a-1"))
    };
    let mut first = open().await;
    let read = first.until(Duration::from_secs(5), waiting).await.expect("the approval on the home screen");
    assert!(read.iter().rev().find(|(name, _)| name == "now").unwrap().1.to_string().contains(LATER), "no secret yet");
    let reads = board.now_reads.load(Ordering::SeqCst);

    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://deploy/later").unwrap(), LATER).unwrap();
    let mut second = open().await;
    let read = second.until(Duration::from_secs(5), waiting).await.expect("the same home screen");
    let sent = read.iter().find(|(name, _)| name == "now").unwrap().1.to_string();
    assert!(!sent.contains(LATER) && sent.contains("[REDACTED:cred://deploy/later]"), "{sent}");
    assert_eq!(board.now_reads.load(Ordering::SeqCst), reads, "the home screen was not read again for it");
}

/// PERF-4b: `flights=0` takes every flight out of a stream (the ones in the air as it opens, and
/// every piece after), and only those: the home screen and the conversation come as they do
/// without it. Such a stream does not follow the flight channel at all.
#[tokio::test]
async fn a_stream_that_says_flights_0_gets_everything_but_the_flights() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let (board, client) = hosted_board(home.path(), Duration::from_secs(3600)).await;
    report(home.path(), chat_began("f-0"));
    let open = |query: &'static str| {
        let client = &client;
        async move { Events { stream: client.get(query).send().await.unwrap().bytes_stream(), buffer: String::new() } }
    };
    let opened = |read: &[(String, Value)]| {
        read.iter().any(|(name, _)| name == "now") && read.iter().any(|(name, _)| name == "chat")
    };
    let flight = |name: &str| matches!(name, "plane" | "planeDelta" | "planeTool" | "planeEnd");
    let mut quiet = open("/api/live?chat=1&flights=0&passive=1").await;
    let mut all = open("/api/live?chat=1&passive=1").await;
    let read = quiet.until(Duration::from_secs(5), opened).await.expect("the home screen and the conversation");
    assert!(!read.iter().any(|(name, _)| flight(name)), "no flight in the air as it opens: {read:?}");
    let read = all.until(Duration::from_secs(5), |read| opened(read) && read.iter().any(|(n, _)| n == "plane")).await;
    assert!(read.is_some(), "without it, the flight in the air comes as it opens");
    assert_eq!(board.hub.flight_followers(), 1, "only the stream that shows flights follows them");

    report(home.path(), chat_wrote("f-0", false, "Hello"));
    report(home.path(), chat_ended("f-0"));
    append_line(
        &paths.chat_turns(),
        &json!({ "turnId": "c-after", "at": chrono::Utc::now().to_rfc3339(),
        "origin": "userSay", "userText": "Hi", "replyText": "Hello" }),
    );
    nypi_core::board_link::committed(&paths.chat_turns(), CommittedLog::ChatTurn, vec!["c-after".into()]);
    let turn = |read: &[(String, Value)]| {
        read.iter().any(|(name, data)| name == "chatTurns" && data.to_string().contains("c-after"))
    };
    let read = all.until(Duration::from_secs(5), |read| turn(read) && read.iter().any(|(n, _)| n == "planeEnd")).await;
    assert!(read.is_some_and(|read| read.iter().any(|(n, _)| n == "planeDelta")), "the default is as it was");
    let read = quiet.until(Duration::from_secs(5), turn).await.expect("the conversation's turn");
    assert!(!read.iter().any(|(name, _)| flight(name)), "{read:?}");
}

/// PERF-5: a burst of pieces far past what the flight channel holds (here 6,000 at once, as many
/// runs writing quickly) leaves the control channel untouched: its readers miss nothing, the
/// trace feed reads no week of traces again, a record's hint comes through at once, and a stream
/// that fell behind on the pieces is told the flight whole again, never the conversation whole.
#[tokio::test]
async fn a_flood_of_pieces_never_puts_the_control_channel_behind() {
    let home = tempfile::tempdir().unwrap();
    let (board, client) = board_looking_every(home.path(), Duration::from_secs(3600)).await;
    let page = client.get("/api/live?chat=1&traces=1&passive=1").send().await.unwrap();
    let mut page = Events { stream: page.bytes_stream(), buffer: String::new() };
    let opened = |read: &[(String, Value)]| {
        read.iter().any(|(name, _)| name == "now") && read.iter().any(|(name, _)| name == "chat")
    };
    page.until(Duration::from_secs(5), opened).await.expect("the page opened");
    feed_read(&board).await;
    let whole = board.feed.whole_reads();
    let mut control = board.hub.subscribe();
    let mut never_reads = board.hub.subscribe_flights();
    const PIECES: u64 = 6_000;
    // Taken in one after another with no await between: no reader runs until the burst is over.
    board.hub.apply(chat_began("flood"));
    for _ in 0..PIECES {
        board.hub.apply(chat_wrote("flood", false, "word "));
    }
    board.hub.apply(Report::Committed { log: CommittedLog::ChatTurn, ids: vec!["c-flood".into()] });
    assert!(board.hub.pieces() > PIECES);
    assert!(
        matches!(never_reads.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))),
        "the burst went past what the flight channel holds"
    );
    let mut heard = Vec::new();
    loop {
        match control.try_recv() {
            Ok(change) => heard.push(change),
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(error) => panic!("the control channel fell behind: {error:?}"),
        }
    }
    assert!(heard.len() < 10, "{heard:?}");
    assert!(matches!(heard.last(), Some(Change::Committed { ids, .. }) if ids == &["c-flood".to_string()]));

    let read = page
        .until(Duration::from_secs(5), |read| {
            read.iter()
                .any(|(name, data)| name == "plane" && data["live"]["id"] == "flood" && data["live"]["seq"] == PIECES)
        })
        .await
        .expect("behind on the pieces, the page is told the flight whole as it stands");
    assert!(!read.iter().any(|(name, _)| name == "chat"), "the conversation is not sent whole again");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(board.feed.whole_reads(), whole, "no week of traces read again");
}
