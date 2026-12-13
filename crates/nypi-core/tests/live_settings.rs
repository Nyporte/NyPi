//! What the board's Settings page saves reaches the planes without a restart (decision D106):
//! a model written into `settings.json` and a prompt written into `~/.nypi/prompt/` are read at
//! the start of the next work run, chat turn, and planning step; a run under way is not touched,
//! and a model the user then picks another way is not put back. Scripted models only.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Context, Model, StreamFn};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::principal::{DecisionJournal, Trigger};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;
use tokio::sync::mpsc;

fn second_model() -> Model {
    Model { id: "faux-2".into(), name: "Faux two".into(), ..faux_model() }
}

fn home_with(settings: serde_json::Value) -> (tempfile::TempDir, tempfile::TempDir, Paths) {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), settings.to_string()).unwrap();
    std::fs::write(paths.models(), serde_json::to_string(&[second_model()]).unwrap()).unwrap();
    (home, work, paths)
}

/// `faux`'s stream, noting the model of every request.
fn noting(faux: &FauxProvider, seen: &Arc<Mutex<Vec<String>>>) -> StreamFn {
    let (inner, seen) = (faux.stream_fn(), seen.clone());
    Arc::new(move |model: &Model, ctx: &Context, opts| {
        seen.lock().unwrap().push(model.id.clone());
        inner(model, ctx, opts)
    })
}

fn prompt_file(paths: &Paths, name: &str, text: &str) {
    std::fs::create_dir_all(paths.prompt_dir()).unwrap();
    std::fs::write(paths.prompt_dir().join(format!("{name}.md")), text).unwrap();
}

fn everything(ctx: &Context) -> String {
    format!("{}\n{:?}", ctx.system_prompt, ctx.messages)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn replied(events: &mut mpsc::UnboundedReceiver<ModuleEvent>) -> String {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("open");
        if let ModuleEvent::Replied { text, .. } = event {
            return text;
        }
    }
}

/// A live native selection survives a refused session write. No prompt goes to the old model in between.
#[tokio::test]
async fn a_live_work_selection_is_retried_before_the_next_native_request() {
    use nypi_ai::ThinkingLevel::{High, Low};
    use nypi_core::config::Settings;
    for (change_model, change_level) in [(true, false), (false, true), (true, true)] {
        let (home, work, paths) = home_with(json!({
            "defaultModel": "faux/faux-1", "defaultThinking": "low",
            "reflection": {"mode": "off"}, "portrait": {"mode": "off"}
        }));
        let first = Model { reasoning: true, ..faux_model() };
        let second = Model { reasoning: true, ..second_model() };
        std::fs::write(paths.models(), serde_json::to_string(&[second]).unwrap()).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("Saved.")]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().into(),
            paths: Some(paths.clone()),
            extra_model: Some(first),
            stream_fn: Some(noting(&faux, &seen)),
            session: SessionMode::New,
            ..Default::default()
        })
        .unwrap();
        if change_model {
            Settings::save_global(&paths, &["defaultModel"], json!("faux/faux-2")).unwrap();
        }
        if change_level {
            Settings::save_global(&paths, &["defaultThinking"], json!("high")).unwrap();
        }
        let session = runtime.session_path();
        let backup = home.path().join("saved-session");
        std::fs::rename(&session, &backup).unwrap();
        std::fs::create_dir(&session).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        assert!(runtime.prompt("first", &tx).await.is_err());
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!((runtime.model().id.as_str(), runtime.thinking()), ("faux-1", Low));

        // Repair only the file. The very next turn must pick up the original edit without a second save.
        std::fs::remove_dir(&session).unwrap();
        std::fs::rename(backup, &session).unwrap();
        runtime.prompt("second", &tx).await.unwrap();
        let expected = if change_model { "faux-2" } else { "faux-1" };
        assert_eq!(*seen.lock().unwrap(), [expected]);
        assert_eq!(runtime.thinking(), if change_level { High } else { Low });
    }
}

#[tokio::test]
async fn the_work_model_and_its_prompt_follow_the_settings_from_the_next_run() {
    let (_home, work, paths) =
        home_with(json!({ "enforceStatusLine": false, "defaultModel": "faux/faux-1", "sandbox": "off" }));
    let faux = FauxProvider::new(vec![
        FauxResponse::text("One."),
        FauxResponse::text("Two."),
        FauxResponse::text("Three."),
        FauxResponse::text("Four."),
    ]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(noting(&faux, &seen)),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    runtime.prompt("first", &tx).await.unwrap();

    std::fs::write(
        paths.settings(),
        json!({ "enforceStatusLine": false, "defaultModel": "faux/faux-2", "sandbox": "off" }).to_string(),
    )
    .unwrap();
    prompt_file(&paths, "worker", "You are {{agent_name}}, {{user_ref}} agent, and you sign every answer.");
    assert_eq!(runtime.work_model_now(), "faux/faux-2", "a task started now gets the new model");
    runtime.prompt("second", &tx).await.unwrap();
    let requests = faux.requests();
    assert!(everything(&requests[1]).contains("you sign every answer"), "{}", everything(&requests[1]));
    assert!(!everything(&requests[1]).contains("{{agent_name}}"));
    assert!(!everything(&requests[1]).contains("{{user_ref}}"));

    // Picked another way afterwards, the model stays picked: the settings' change was taken once.
    runtime.set_model("faux/faux-1").unwrap();
    runtime.prompt("third", &tx).await.unwrap();
    // A model NyPi does not know is reported, and the run goes on on the model it has.
    std::fs::write(
        paths.settings(),
        json!({ "enforceStatusLine": false, "defaultModel": "nobody/none", "sandbox": "off" }).to_string(),
    )
    .unwrap();
    runtime.prompt("fourth", &tx).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["faux-1", "faux-2", "faux-1", "faux-1"]);
}

#[tokio::test]
async fn chat_and_planning_follow_the_settings_from_their_next_turn() {
    let settings = |chat: &str, principal: Option<&str>| json!({ "sandbox": "off", "chat": { "model": chat }, "principal": { "runnerOrder":["native"], "model": principal, "enforceDisposition": "off" } });
    let (_home, work, paths) = home_with(settings("faux/faux-1", None));
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("Fine.")));
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (chat_seen, principal_seen) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    let options = ChatOptions {
        stream_fn: Some(noting(&chat_model, &chat_seen)),
        principal_stream_fn: Some(noting(&principal_model, &principal_seen)),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime, options);
    let idle = || Trigger::Idle { why: "quiet".into(), digest: "Nothing is due.".into() };
    chat.say("hello");
    replied(&mut events).await;
    chat.principal().wake(idle()).unwrap();
    until("the first planning step", || DecisionJournal::new(&paths).load().len() == 1).await;

    std::fs::write(paths.settings(), settings("faux/faux-2", Some("faux/faux-2")).to_string()).unwrap();
    prompt_file(&paths, "chat", "Answer in riddles, {{agent_name}}, for {{user_ref}} questions.");
    prompt_file(&paths, "principal", "Plan quietly as {{agent_name}} for {{user_ref}} goals.");
    prompt_file(&paths, "principal-idle", "[Custom idle {{why}}]\n{{digest}}");
    chat.say("again");
    replied(&mut events).await;
    chat.principal().wake(idle()).unwrap();
    until("the second planning step", || DecisionJournal::new(&paths).load().len() == 2).await;

    assert_eq!(*chat_seen.lock().unwrap(), ["faux-1", "faux-2"]);
    assert_eq!(*principal_seen.lock().unwrap(), ["faux-1", "faux-2"]);
    let chat_requests = chat_model.requests();
    assert!(!chat_requests[0].system_prompt.contains("riddles"));
    assert!(
        chat_requests[1].system_prompt.starts_with("Answer in riddles, Lucia, for the user's questions."),
        "{}",
        chat_requests[1].system_prompt
    );
    let principal_requests = principal_model.requests();
    assert!(!principal_requests[0].system_prompt.contains("Plan quietly"));
    assert!(
        principal_requests[1].system_prompt.starts_with("Plan quietly as Lucia for the user's goals."),
        "{}",
        principal_requests[1].system_prompt
    );
    assert!(
        format!("{:?}", principal_requests[1].messages).contains("[Custom idle work has been quiet for ten minutes]"),
        "activation trigger prompts hot-reload too"
    );

    // Each turn and planning step logs the model it ran on, and how long it took (decision D107).
    let turns = nypi_core::chat::read_turns(&paths);
    assert_eq!(turns.iter().map(|turn| turn.model.as_str()).collect::<Vec<_>>(), ["faux/faux-1", "faux/faux-2"]);
    let decisions = DecisionJournal::new(&paths).load();
    assert_eq!(decisions[1].model, "faux/faux-2");
    assert!(decisions.iter().all(|decision| decision.duration_ms < 20_000));

    // Taken out again, both go back to the work model (decision D152).
    std::fs::write(paths.settings(), settings("", None).to_string()).unwrap();
    chat.say("once more");
    replied(&mut events).await;
    chat.principal().wake(idle()).unwrap();
    until("the third planning step", || DecisionJournal::new(&paths).load().len() == 3).await;
    assert_eq!(chat_seen.lock().unwrap().last().map(String::as_str), Some("faux-1"));
    assert_eq!(principal_seen.lock().unwrap().last().map(String::as_str), Some("faux-1"));
}

/// A conversation's three planes on one scripted model each, in a home whose settings are
/// `settings`, with the worker's runtime started on `flag` when one is given.
fn planes_of(
    settings: serde_json::Value,
    flag: Option<&str>,
) -> (tempfile::TempDir, tempfile::TempDir, Paths, chat::ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>, Seen) {
    let (home, work, paths) = home_with(settings);
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("Fine.")));
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let seen = Seen::default();
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: flag.map(str::to_string),
        extra_model: Some(faux_model()),
        stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    let options = ChatOptions {
        stream_fn: Some(noting(&chat_model, &seen.chat)),
        principal_stream_fn: Some(noting(&principal_model, &seen.principal)),
        reads: None,
    };
    let (chat, events) = chat::start(runtime, options);
    (home, work, paths, chat, events, seen)
}

/// The model of every request chat and the Principal made.
#[derive(Default)]
struct Seen {
    chat: Arc<Mutex<Vec<String>>>,
    principal: Arc<Mutex<Vec<String>>>,
}

/// Decision D152: every conversation has chat in front, on the work model until the settings
/// name one for it. A home that names one model runs all three planes on it; a model named for
/// chat is taken at its next turn; taken out, chat is back on the work model, and follows it.
#[tokio::test]
async fn chat_runs_on_the_work_model_until_one_is_named_for_it() {
    let settings = |work: &str, chat: Option<&str>| json!({ "sandbox": "off", "defaultModel": work, "chat": { "model": chat }, "principal": { "runnerOrder":["native"], "enforceDisposition": "off" } });
    let (_home, _work, paths, chat, mut events, seen) = planes_of(settings("faux/faux-1", None), None);
    let mut says = async |what: &str| {
        chat.say(what);
        replied(&mut events).await;
        seen.chat.lock().unwrap().last().cloned().unwrap_or_default()
    };
    assert_eq!(says("hello").await, "faux-1", "one model named: chat answers on it");
    std::fs::write(paths.settings(), settings("faux/faux-1", Some("faux/faux-2")).to_string()).unwrap();
    assert_eq!(says("a model of its own").await, "faux-2");
    std::fs::write(paths.settings(), settings("faux/faux-1", None).to_string()).unwrap();
    assert_eq!(says("taken out").await, "faux-1", "back on the work model");
    std::fs::write(paths.settings(), settings("faux/faux-2", None).to_string()).unwrap();
    assert_eq!(says("the work model changed").await, "faux-2", "which it follows");
    // A name NyPi does not know is said once, and chat stays where it is.
    std::fs::write(paths.settings(), settings("faux/faux-2", Some("nobody/none")).to_string()).unwrap();
    assert_eq!(says("an unknown one").await, "faux-2");
    assert_eq!(says("and again").await, "faux-2");
    let now = chrono::Utc::now().timestamp_millis();
    let alerts = nypi_core::read_model::ReadCache::new().alerts(&paths.audit(), now + 1_000, now - 60_000).unwrap();
    let warned: Vec<String> = alerts.into_iter().map(|alert| alert.message).collect();
    assert_eq!(warned, ["chat.model: unknown model nobody/none; staying on faux/faux-2"], "{warned:?}");
    let turns = nypi_core::chat::read_turns(&paths);
    assert_eq!(turns[0].model, "faux/faux-1", "the turn log names the model each turn ran on");
}

/// The work model chat and planning fall back to is the runtime's own: one started on a model
/// the files do not name (a flag, a session taken up again) keeps all three planes on it until
/// the files name another.
#[tokio::test]
async fn the_work_model_the_planes_fall_back_to_is_the_runtimes_own() {
    let settings = |work: &str| json!({ "sandbox": "off", "defaultModel": work, "principal": { "runnerOrder":["native"], "enforceDisposition": "off" } });
    let (_home, _work, paths, chat, mut events, seen) = planes_of(settings("faux/faux-1"), Some("faux/faux-2"));
    let idle = || Trigger::Idle { why: "quiet".into(), digest: "Nothing is due.".into() };
    chat.say("hello");
    replied(&mut events).await;
    chat.principal().wake(idle()).unwrap();
    until("the first planning step", || DecisionJournal::new(&paths).load().len() == 1).await;
    assert_eq!(*seen.chat.lock().unwrap(), ["faux-2"], "the flag's model, not the file's");
    assert_eq!(*seen.principal.lock().unwrap(), ["faux-2"]);
    // Once the files change the work model it is theirs to say, from the next turn and the next
    // planning step: here to the model the runtime is on already, and then back.
    for (step, (work, on)) in [("faux/faux-2", "faux-2"), ("faux/faux-1", "faux-1")].into_iter().enumerate() {
        std::fs::write(paths.settings(), settings(work).to_string()).unwrap();
        chat.say("again");
        replied(&mut events).await;
        chat.principal().wake(idle()).unwrap();
        until("the next planning step", || DecisionJournal::new(&paths).load().len() == step + 2).await;
        assert_eq!(seen.chat.lock().unwrap().last().map(String::as_str), Some(on));
        assert_eq!(seen.principal.lock().unwrap().last().map(String::as_str), Some(on));
    }
}
