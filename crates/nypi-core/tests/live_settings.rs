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
    let settings = |chat: &str, principal: Option<&str>| json!({ "sandbox": "off", "chat": { "model": chat }, "principal": { "model": principal, "enforceDisposition": "off" } });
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
        model: Some("faux/faux-1".into()),
        stream_fn: Some(noting(&chat_model, &chat_seen)),
        principal_stream_fn: Some(noting(&principal_model, &principal_seen)),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime, options).unwrap();
    let idle = || Trigger::Idle { why: "quiet".into(), digest: "Nothing is due.".into() };
    chat.say("hello");
    replied(&mut events).await;
    chat.principal().wake(idle());
    until("the first planning step", || DecisionJournal::new(&paths).load().len() == 1).await;

    std::fs::write(paths.settings(), settings("faux/faux-2", Some("faux/faux-2")).to_string()).unwrap();
    prompt_file(&paths, "chat", "Answer in riddles, {{agent_name}}, for {{user_ref}} questions.");
    prompt_file(&paths, "principal", "Plan quietly as {{agent_name}} for {{user_ref}} goals.");
    prompt_file(&paths, "principal-idle", "[Custom idle {{why}}]\n{{digest}}");
    chat.say("again");
    replied(&mut events).await;
    chat.principal().wake(idle());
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

    // Taken out again, planning goes back to the work model; chat keeps the model it has.
    std::fs::write(paths.settings(), settings("", None).to_string()).unwrap();
    chat.say("once more");
    replied(&mut events).await;
    chat.principal().wake(idle());
    until("the third planning step", || DecisionJournal::new(&paths).load().len() == 3).await;
    assert_eq!(chat_seen.lock().unwrap().last().map(String::as_str), Some("faux-2"));
    assert_eq!(principal_seen.lock().unwrap().last().map(String::as_str), Some("faux-1"));
}
