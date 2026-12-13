//! The daemon's tests: a conversation over the hub's socket and the pumps, threads, focus, and
//! nodes behind it; the runtimes they make, and the scripted model that answers a conversation's
//! three planes, are what other tests of the hub use too (`daemon::tests::runtime`, `planes`).

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_core::outbox::Outbox;
use nypi_core::runtime::{RuntimeOptions, SessionMode};

use super::*;
use tokio::io::AsyncBufReadExt;

/// These offline harnesses deliberately assign their scripts to the two native planes.
pub(crate) fn native_planes(home: &Path) {
    for plane in ["tasks", "principal"] {
        nypi_core::config::Settings::save_global(
            &Paths { home: home.into() },
            &[plane, "runnerOrder"],
            serde_json::json!(["native"]),
        )
        .unwrap();
    }
}

pub(crate) fn runtime(home: &Path, work: &Path, faux: &FauxProvider) -> Runtime {
    runtime_on(home, work, faux, None)
}

/// The same, as a thread on a hub's bus.
pub(crate) fn runtime_on(home: &Path, work: &Path, faux: &FauxProvider, pulses: Option<PulseBus>) -> Runtime {
    runtime_at(home, work, faux, pulses, None)
}

/// The same, with its place on another device.
pub(crate) fn runtime_at(
    home: &Path,
    work: &Path,
    faux: &FauxProvider,
    pulses: Option<PulseBus>,
    place: Option<nypi_core::place::Remote>,
) -> Runtime {
    native_planes(home);
    Runtime::new(RuntimeOptions {
        pulses,
        place,
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::Ephemeral,
        active_tasks: true,
        ..Default::default()
    })
    .unwrap()
}

/// The runtime of a hub's conversation: it reaches the devices in `nodes` and works where
/// each message's sender is.
/// The hub's conversation on `runtime`, running no channel.
pub(crate) fn primary(runtime: Runtime) -> Arc<PrimaryStream> {
    PrimaryStream::new(runtime, &Outlets::default()).expect("the conversation opens")
}

/// A channel port whose input can be observed before any runtime is allowed to handle it.
pub(crate) fn paused_input(
    mut port: super::Port,
) -> (
    super::Port,
    tokio::sync::mpsc::UnboundedSender<crate::shell::Input>,
    tokio::sync::mpsc::UnboundedReceiver<crate::shell::Input>,
) {
    let (commands, queue) = tokio::sync::mpsc::unbounded_channel();
    port.commands = commands.downgrade();
    (port, commands, queue)
}

/// Release an intercepted delivery, with its original receipt, to the hub shell.
pub(crate) fn resume_input(port: &super::Port, input: crate::shell::Input) {
    port.commands.upgrade().unwrap().send(input).unwrap();
}

/// Ask the real Inspector about a harmless echo without running any subprocess. Return its denial.
pub(crate) fn harmless_approval(inspector: Arc<nypi_core::inspector::Inspector>) -> tokio::task::JoinHandle<bool> {
    tokio::spawn(async move {
        let arguments = json!({ "command": "echo would git push" });
        let call = nypi_ai::ToolCall {
            id: "check".into(),
            name: "bash".into(),
            arguments: arguments.clone(),
            arguments_error: None,
        };
        inspector
            .before_tool_call_as(&nypi_core::guardian::ApprovalOrigin::Nypi, &call, &arguments, None)
            .await
            .is_some()
    })
}

/// A notifier with no way out but the hub's channels, of which there are none.
pub(crate) fn nowhere(paths: &Paths) -> Notifier {
    Notifier::of_outlets(paths, Outlets::default())
}

/// A record as the pump takes it, from the JSON an interface reads.
pub(crate) fn typed(record: Value) -> Outgoing {
    Outgoing::new(serde_json::from_value::<crate::records::HubRecord>(record).unwrap())
}

pub(crate) fn routed(home: &Path, work: &Path, faux: &FauxProvider, nodes: &Arc<crate::nodes::Nodes>) -> Runtime {
    native_planes(home);
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::Primary,
        active_tasks: true,
        devices: Some(nodes.clone()),
        ..Default::default()
    })
    .unwrap()
}

/// A hub's settings for a test whose task works at another device. That device is a node made of
/// this computer, which hosts whatever coding agent is installed here, and a device's harness is
/// the device's to offer (decision D110): the hub names NyPi's own worker, so no test starts a
/// real agent wherever it runs.
pub(crate) const ON_THE_NATIVE_WORKER: &str = r#"{ "sandbox": "off", "tasks": { "defaultRunner": "native" } }"#;

/// A connection previews only the edits the worker's next turn would consume. It never consumes
/// them for the worker and an unknown reference cannot replace the last actual selection.
#[tokio::test]
async fn a_reconnected_terminal_describes_the_next_models_without_consuming_a_change() {
    use nypi_ai::ThinkingLevel::{High, Off};

    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    let save = |key: &[&str], value: &str| nypi_core::config::Settings::save_global(&paths, key, json!(value)).unwrap();
    // The runtime helper supplies an explicit startup model, even when the file names another.
    save(&["defaultModel"], "fixture/unavailable-at-startup");
    let mut runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
    runtime.agent.config.api_key = Some("fixture-only".into());
    let mut alternate = faux_model();
    alternate.provider = "offline-greeting-fixture".into();
    alternate.reasoning = true;
    let alternate_id = alternate.reference();
    runtime.registry.add(alternate);
    let hub = Hub::new(Hello::default(), &mut runtime, false);
    let first = hub.hello();
    assert_eq!((first.model(), first.chat.as_deref(), first.has_key), ("faux/faux-1", Some("faux/faux-1"), true));

    save(&["defaultModel"], &alternate_id);
    save(&["defaultThinking"], "high");
    let changed = hub.hello();
    assert_eq!(changed.model(), alternate_id);
    assert_eq!(changed.thinking.as_deref(), Some("high"));
    assert!(!changed.has_key);
    assert_eq!(runtime.model().reference(), "faux/faux-1");
    let (events, _receiver) = mpsc::unbounded_channel();
    runtime.refresh_live(&events).unwrap();
    assert_eq!((runtime.model().reference(), runtime.thinking()), (alternate_id.clone(), High));

    // A later terminal selection wins over file edits that this runtime has already applied.
    runtime.set_model("faux/faux-1").unwrap();
    assert_eq!(hub.hello().model(), "faux/faux-1");
    assert_eq!(runtime.thinking(), Off);
    save(&["defaultModel"], "missing/worker");
    save(&["chat", "model"], "missing/chat");
    assert_eq!(hub.hello().model(), runtime.model().reference());
    assert_eq!(hub.hello().chat.as_deref(), Some("faux/faux-1"));
    // A job reports no conversation plane.
    let mut job = runtime_on(home.path(), work.path(), &FauxProvider::new(vec![]), None);
    assert!(Hub::new(Hello::default(), &mut job, true).hello().chat.is_none());
}

/// Which plane of a conversation asks the scripted model. A thread started as the hub starts it
/// gives all three the runtime's one model (decision D152), so they are told apart by what each
/// is given: the Principal alone holds `stimulate_chat`, a worker has the device's shell, and the
/// rest is chat (its first reply has no tool at all, its lookup only reads).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asks {
    Chat,
    Principal,
    Worker,
}

pub(crate) fn asks(request: &nypi_ai::Context) -> Asks {
    let has = |name: &str| request.tools.iter().any(|tool| tool.name == name);
    if has("stimulate_chat") {
        Asks::Principal
    } else if has("bash") {
        Asks::Worker
    } else {
        Asks::Chat
    }
}

/// One scripted model for a conversation's three planes, each answered in turn from a script of
/// its own.
pub(crate) fn planes(chat: Vec<FauxResponse>, principal: Vec<FauxResponse>, worker: Vec<FauxResponse>) -> FauxProvider {
    use std::collections::VecDeque;
    let scripts = Mutex::new([VecDeque::from(chat), VecDeque::from(principal), VecDeque::from(worker)]);
    FauxProvider::answering(move |request| scripts.lock().unwrap()[asks(request) as usize].pop_front())
}

/// `planes` for a conversation whose every message is work: chat hands each on, the Principal
/// starts a task for each of `instructions`, and the workers answer from `worker` in turn.
pub(crate) fn working(instructions: &[&str], worker: Vec<FauxResponse>) -> FauxProvider {
    let chat = instructions.iter().map(|_| FauxResponse::text("On it.\n[[PRINCIPAL]]")).collect();
    planes(chat, starting(instructions), worker)
}

/// The Principal's script for starting a task for each of `instructions`.
pub(crate) fn starting(instructions: &[&str]) -> Vec<FauxResponse> {
    let start = |(n, instruction): (usize, &&str)| {
        let call = FauxResponse::tool_call(&format!("p{n}"), "start_task", json!({ "instruction": instruction }));
        [call, FauxResponse::text("Started.")]
    };
    instructions.iter().enumerate().flat_map(start).collect()
}

/// The requests `faux` got from one plane, in order.
pub(crate) fn asked(faux: &FauxProvider, plane: Asks) -> Vec<nypi_ai::Context> {
    faux.requests().into_iter().filter(|request| asks(request) == plane).collect()
}

fn asked_of(faux: &FauxProvider, plane: Asks) -> usize {
    asked(faux, plane).len()
}

pub(crate) struct Client {
    pub(crate) lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Client {
    /// Attach to the home thread.
    pub(crate) async fn attach(socket: &Path) -> Self {
        Self::attach_with(socket, json!({ "type": "attach" })).await
    }

    pub(crate) async fn attach_with(socket: &Path, attach: Value) -> Self {
        let (read, write) = UnixStream::connect(socket).await.unwrap().into_split();
        let mut client = Client { lines: BufReader::new(read).lines(), write };
        client.send(attach).await;
        client
    }

    pub(crate) async fn send(&mut self, command: Value) {
        write_record(&mut self.write, &command.to_string()).await.unwrap();
    }

    pub(crate) async fn next_of(&mut self, kind: &str) -> Value {
        let wait = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let line = self.lines.next_line().await.unwrap().expect("the hub closed the connection");
                let record: Value = serde_json::from_str(&line).unwrap();
                if record["type"] == kind {
                    return record;
                }
            }
        });
        wait.await.unwrap_or_else(|_| panic!("no {kind} record"))
    }
}

#[tokio::test]
async fn every_client_sees_the_work_and_leaving_does_not_stop_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = planes(
        vec![FauxResponse::text("Noted."), FauxResponse::text("On it.\n[[PRINCIPAL]]")],
        starting(&["Push it."]),
        vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed.\n\nDone: pushed."),
        ],
    );
    let socket = home.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(runtime(home.path(), work.path(), &faux), listener, shutdown.clone(), None));

    let mut terminal = Client::attach(&socket).await;
    let hello = terminal.next_of("daemon_hello").await;
    assert_eq!((hello["busy"].clone(), hello["clients"].clone()), (json!(false), json!(1)));
    assert_eq!((hello["agent"].clone(), hello["model"].clone()), (json!("Lucia"), json!("faux/faux-1")));
    assert_eq!(hello["chat"], "faux/faux-1", "chat is in front, on the work's model while none is named for it");
    let mut second = Client::attach(&socket).await;
    assert_eq!(second.next_of("daemon_hello").await["clients"], 2);

    // One asks; both see chat's answer, and no task is made of small talk.
    terminal.send(json!({ "id": "a", "type": "prompt", "message": "note this" })).await;
    assert_eq!(terminal.next_of("response").await["data"]["disposition"], "started");
    let seen = second.next_of("chat_settled").await;
    assert_eq!((seen["reply"].clone(), seen["working"].clone()), (json!("Noted."), json!(false)));
    assert_eq!(terminal.next_of("chat_settled").await["trace_id"], seen["trace_id"]);

    // A task that waits for an approval outlives the client that asked for it; whoever
    // attaches next is shown the question and can answer it.
    terminal.send(json!({ "id": "b", "type": "prompt", "message": "push it" })).await;
    let asked = terminal.next_of("approval_request").await;
    drop(terminal);
    drop(second);
    let mut phone = Client::attach(&socket).await;
    let hello = phone.next_of("daemon_hello").await;
    assert_eq!(hello["busy"], true);
    assert_eq!(hello["lanes"].as_array().map(Vec::len), Some(1), "the task at work is told: {hello}");
    let replayed = phone.next_of("approval_request").await;
    assert_eq!(
        (replayed["id"].clone(), replayed["summary"].clone()),
        (asked["id"].clone(), json!("echo would git push"))
    );
    phone.send(json!({ "type": "approval_response", "id": replayed["id"], "approved": true })).await;
    let settled = phone.next_of("agent_settled").await;
    assert_eq!(settled["status"]["text"], "pushed.");
    assert!(settled["lane"].is_string(), "the work is a task of the pool's: {settled}");

    // The answered question is not asked again, and nothing is left working.
    let mut later = Client::attach(&socket).await;
    let hello = later.next_of("daemon_hello").await;
    assert_eq!((hello["busy"].clone(), hello["clients"].clone()), (json!(false), json!(2)));
    later.send(json!({ "id": "s", "type": "get_state" })).await;
    assert_eq!(later.next_of("response").await["data"]["isStreaming"], false, "no approval was replayed first");
    let by = |plane| asked_of(&faux, plane);
    assert_eq!((by(Asks::Chat), by(Asks::Principal), by(Asks::Worker)), (2, 2, 2));

    shutdown.cancel();
    daemon.await.unwrap();
}

/// What the hub's service starts ends with it (decision D130): an interface still attached when
/// the hub stops is let go, rather than kept on a conversation nobody serves.
#[tokio::test]
async fn a_stopped_hub_lets_its_interfaces_go() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![]);
    let socket = home.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(runtime(home.path(), work.path(), &faux), listener, shutdown.clone(), None));
    let mut terminal = Client::attach(&socket).await;
    terminal.next_of("daemon_hello").await;

    shutdown.cancel();
    daemon.await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_)) = terminal.lines.next_line().await {}
    })
    .await;
    assert!(closed.is_ok(), "the interface's connection closed with the hub");
    assert!(UnixStream::connect(&socket).await.is_err(), "and nothing takes another");
}

#[tokio::test]
async fn every_interface_is_on_the_one_conversation_and_work_is_done_where_each_is() {
    let home = tempfile::tempdir().unwrap();
    let (hub_folder, site, api) = (home.path().join("hub"), home.path().join("site"), home.path().join("api"));
    for folder in [&hub_folder, &site, &api] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    std::fs::write(site.join("notes.txt"), "the site's notes").unwrap();
    std::fs::write(api.join("notes.txt"), "the api's notes").unwrap();
    let read = |id: &str| FauxResponse::tool_call(id, "read", json!({ "path": "notes.txt" }));
    let faux = working(
        &["Read the notes.", "Read these notes too."],
        vec![
            read("r1"),
            FauxResponse::text("Read them.\n\nDone: read the site's notes."),
            read("r2"),
            FauxResponse::text("Read them too.\n\nDone: read the api's notes."),
        ],
    );
    let paths = Paths { home: home.path().to_path_buf() };
    let nodes = crate::nodes::Nodes::open(&paths);
    let socket = home.path().join("d.sock");
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve_with(
        routed(home.path(), &hub_folder, &faux, &nodes),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes.clone()),
    ));

    // Terminals in two folders and one that names none: one conversation, each greeted
    // with where it is.
    let mut in_site = Client::attach_with(&socket, json!({ "type": "attach", "cwd": site })).await;
    let hello = in_site.next_of("daemon_hello").await;
    assert!(hello["cwd"].as_str().unwrap().ends_with("/site"), "{hello}");
    assert!(hello["focus"]["cwd"].as_str().unwrap().ends_with("/site"), "{hello}");
    assert!(hello["sessionFile"].as_str().unwrap().contains("/sessions/primary/"), "{hello}");
    assert_eq!(hello["tasks"], json!([]), "nothing is being worked on yet");
    let mut at_home = Client::attach(&socket).await;
    let home_hello = at_home.next_of("daemon_hello").await;
    assert_eq!(home_hello["session"], hello["session"], "there is one conversation");
    assert!(home_hello["cwd"].as_str().unwrap().ends_with("/hub"), "no word: the hub's own folder");
    let mut in_api = Client::attach_with(&socket, json!({ "type": "attach", "cwd": api })).await;
    let api_hello = in_api.next_of("daemon_hello").await;
    assert_eq!((api_hello["session"].clone(), api_hello["clients"].clone()), (hello["session"].clone(), json!(3)));

    // What one asks is done where that one is, and all of them see it.
    in_site.send(json!({ "id": "a", "type": "prompt", "message": "read the notes" })).await;
    for interface in [&mut in_site, &mut in_api, &mut at_home] {
        assert_eq!(interface.next_of("agent_settled").await["status"]["text"], "read the site's notes.");
    }
    in_api.send(json!({ "id": "b", "type": "prompt", "message": "and these" })).await;
    assert_eq!(in_site.next_of("agent_settled").await["status"]["text"], "read the api's notes.");
    let requests = asked(&faux, Asks::Worker);
    let result = |request: &nypi_ai::Context| match request.messages.last() {
        Some(nypi_ai::Message::ToolResult(result)) => nypi_ai::text_of(&result.content),
        other => panic!("no tool result: {other:?}"),
    };
    assert!(result(&requests[1]).contains("the site's notes"), "{}", result(&requests[1]));
    assert!(result(&requests[3]).contains("the api's notes"), "{}", result(&requests[3]));
    // One conversation: chat's second request holds the first exchange, whoever said it.
    let chat = asked(&faux, Asks::Chat);
    assert!(format!("{:?}", chat[1].messages).contains("read the notes"), "{:?}", chat[1].messages);
    // Each task records where it worked.
    let tasks = nypi_core::ledger::Ledger::new(paths.ledger()).load();
    let folders: Vec<String> = tasks.values().map(|task| task.cwd.display().to_string()).collect();
    assert!(folders.iter().any(|f| f.ends_with("/site")) && folders.iter().any(|f| f.ends_with("/api")), "{folders:?}");

    // An interface that moves says so, and its next message is done there.
    at_home.send(json!({ "type": "focus", "cwd": site })).await;
    assert!(at_home.next_of("focused").await["focus"]["cwd"].as_str().unwrap().ends_with("/site"));
    at_home.send(json!({ "type": "focus", "cwd": home.path().join("gone") })).await;
    assert!(at_home.next_of("hub_refused").await["reason"].as_str().unwrap().contains("is not a folder"));

    // A folder that does not exist is refused, and so is a connection that says it is a node.
    let mut nowhere = Client::attach_with(&socket, json!({ "type": "attach", "cwd": home.path().join("gone") })).await;
    assert!(nowhere.next_of("hub_refused").await["reason"].as_str().unwrap().contains("is not a folder"));
    let mut node = Client::attach_with(&socket, json!({ "type": "attach", "role": "node" })).await;
    let refused = node.next_of("hub_refused").await;
    assert!(refused["reason"].as_str().unwrap().contains("a node does not attach"), "{refused}");
    shutdown.cancel();
    daemon.await.unwrap();
}

/// Decision D122: the board's connection only speaks. What it says is the user's, its place
/// is checked like any interface's, nothing of the conversation comes back on it, and it is
/// never counted as somebody reading, so a result nobody saw still reaches the user.
#[tokio::test]
async fn a_speaker_is_heard_but_reads_nothing_and_counts_as_nobody() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![FauxResponse::text("Noted the deploy.")]);
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.hub_socket().parent().unwrap()).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(
        runtime(home.path(), work.path(), &faux),
        UnixListener::bind(paths.hub_socket()).unwrap(),
        shutdown.clone(),
        None,
    ));

    // A speaker's attach line (decision D122), as any program may still send it.
    let speaking = ToHub::Attach {
        cwd: None,
        node: None,
        answers: false,
        role: nypi_hub_proto::ClientRole::Interface,
        follows: false,
    };
    let mut speaker = Client::attach_with(&paths.hub_socket(), serde_json::to_value(&speaking).unwrap()).await;
    let hello = speaker.next_of("daemon_hello").await;
    assert_eq!(hello["clients"], 0, "a speaker is nobody reading");
    let hub_folder: AmbientFocus = serde_json::from_value(hello["focus"].clone()).expect("the hub says where it is");
    // Its place is checked as any interface's, and it hears the answer.
    let focus = |cwd: &Path| json!({ "type": "focus", "cwd": cwd });
    speaker.send(focus(&home.path().join("gone"))).await;
    assert!(speaker.next_of("hub_refused").await["reason"].as_str().unwrap().contains("is not a folder"));
    speaker.send(focus(work.path())).await;
    let moved: AmbientFocus = serde_json::from_value(speaker.next_of("focused").await["focus"].clone()).unwrap();
    assert_eq!(moved.cwd, nypi_core::protected::real_path(work.path()));
    speaker.send(focus(&hub_folder.cwd)).await;
    let back: AmbientFocus = serde_json::from_value(speaker.next_of("focused").await["focus"].clone()).unwrap();
    assert_eq!(back, hub_folder);

    speaker.send(serde_json::to_value(crate::link::message("c-1", "note the deploy")).unwrap()).await;
    // Nobody reads the conversation: chat's answer is posted for the user.
    let mut told = Vec::new();
    for _ in 0..100 {
        told = Outbox::new(paths.outbox()).load();
        if !told.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(told.len(), 1, "an answer nobody saw reaches the user");
    assert_eq!(told[0].text, "Noted the deploy.");
    let quiet = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match speaker.lines.next_line().await {
                // The hub's answer to its own line is its, not the conversation's.
                Ok(Some(line)) if line.contains("\"response\"") => continue,
                other => return other,
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "nothing of the conversation comes back to a speaker: {quiet:?}");

    let mut terminal = Client::attach_with(&paths.hub_socket(), json!({ "type": "attach" })).await;
    assert_eq!(terminal.next_of("daemon_hello").await["clients"], 1, "the terminal is the one reader");
    shutdown.cancel();
    daemon.await.unwrap();
}

/// A board the hub hosts, as far as the hub sees it: it keeps the voice it was given.
#[derive(Default)]
struct HeldVoice(std::sync::Mutex<Option<crate::board_host::Voice>>);

impl crate::board_host::HostedBoard for HeldVoice {
    fn attach(&self, voice: crate::board_host::Voice) {
        *self.0.lock().unwrap() = Some(voice);
    }
    fn serve_public(&self, _: Box<dyn crate::board_host::Connection>) {}
    fn stop(&self) {}
}

/// Decision D127: the board the hub hosts says what the user says straight into the one
/// conversation, its place checked as an interface's is, and is never counted as somebody
/// reading, so a result nobody saw still reaches the user.
#[tokio::test]
async fn the_hosted_boards_voice_is_heard_its_place_checked_and_it_counts_as_nobody() {
    use crate::board_host::{Place, Said};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![FauxResponse::text("Noted the deploy.")]);
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.hub_socket().parent().unwrap()).unwrap();
    let board = Arc::new(HeldVoice::default());
    let network = Network { board: Some(board.clone()), ..Network::direct_only(None) };
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve_hub(
        runtime(home.path(), work.path(), &faux),
        UnixListener::bind(paths.hub_socket()).unwrap(),
        shutdown.clone(),
        None,
        None,
        network,
    ));
    let mut voice = None;
    for _ in 0..100 {
        voice = board.0.lock().unwrap().clone();
        if voice.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let voice = voice.expect("the hub gives its board a voice");
    let gone = home.path().join("gone").display().to_string();
    assert!(
        matches!(voice.say(&Place::Folder(gone), "lost", &[], None), Said::Refused(why) if why.contains("is not a folder"))
    );
    voice.typing("note the dep");
    let folder = work.path().join("notes on lab");
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let place = Place::of(None, folder.to_str());
    assert_eq!(voice.say(&place, "note the deploy", &[], Some("c-question".into())), Said::Sent);
    // Nobody reads the conversation: chat's answer is posted for the user.
    let mut told = Vec::new();
    for _ in 0..100 {
        told = Outbox::new(paths.outbox()).load();
        if !told.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(told.len(), 1, "an answer nobody saw reaches the user");
    assert_eq!(told[0].text, "Noted the deploy.");
    let turns = nypi_core::chat::turns(&paths);
    let sent = turns.iter().find(|t| t.origin == "userSay").unwrap();
    assert_eq!(sent.focus, Some(nypi_core::place::Focus::here(&folder)));
    assert_eq!(sent.input.as_ref().unwrap().reply_to.as_deref(), Some("c-question"));
    shutdown.cancel();
    daemon.await.unwrap();
    assert_eq!(voice.say(&Place::Hub, "after", &[], None), Said::NoHub, "a stopped hub's voice says so");
}

#[tokio::test]
async fn an_interface_that_cannot_answer_does_not_count_as_someone_to_ask() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = working(
        &["Push it."],
        vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Done: left it unpushed, as it was not approved."),
        ],
    );
    let socket = home.path().join("d.sock");
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(
        runtime(home.path(), work.path(), &faux),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
    ));
    // `nypi -p` waits for the result but has nobody at it to answer.
    let mut print = Client::attach_with(&socket, json!({ "type": "attach", "answers": false })).await;
    print.next_of("daemon_hello").await;
    print.send(json!({ "id": "p", "type": "prompt", "message": "push it" })).await;
    let asked = print.next_of("approval_request").await;
    let paths = Paths { home: home.path().to_path_buf() };
    let mut told = Vec::new();
    for _ in 0..50 {
        told = Outbox::new(paths.outbox()).load();
        if !told.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(told.len(), 1, "the owner is told an approval waits");
    assert!(told[0].text.starts_with("Lucia needs your approval to run bash"), "{}", told[0].text);
    print.send(json!({ "type": "approval_response", "id": asked["id"], "approved": false })).await;
    assert_eq!(print.next_of("agent_settled").await["status"]["text"], "left it unpushed, as it was not approved.");
    assert_eq!(Outbox::new(paths.outbox()).load().len(), 1, "the result was seen by the waiting interface");
    shutdown.cancel();
    daemon.await.unwrap();
}

/// Decision D152: every conversation has chat in front, also in a home that names one model and
/// nothing for chat. A message is answered by chat as she writes it, and small talk starts no task.
#[tokio::test]
async fn a_message_is_answered_by_chat_whatever_the_settings_name() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![FauxResponse::text("Good morning! Nothing is running.")]);
    let socket = home.path().join("d.sock");
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(
        runtime(home.path(), work.path(), &faux),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
    ));
    let mut terminal = Client::attach(&socket).await;
    let hello = terminal.next_of("daemon_hello").await;
    assert_eq!(hello["chat"], "faux/faux-1", "the interface is told what chat runs on: the work's model");
    terminal.send(json!({ "id": "a", "type": "prompt", "message": "good morning" })).await;
    let mut streamed = false;
    let settled = loop {
        let line = terminal.lines.next_line().await.unwrap().unwrap();
        let record: Value = serde_json::from_str(&line).unwrap();
        streamed |= record["type"] == "message_update" && record["module"] == "chat";
        assert_ne!(record["type"], "task_started", "small talk is not handed to the worker");
        if record["type"] == "chat_settled" {
            break record;
        }
    };
    assert!(streamed, "her reply reaches the interface as she writes it");
    assert_eq!(
        (settled["reply"].clone(), settled["working"].clone()),
        (json!("Good morning! Nothing is running."), json!(false))
    );
    assert!(settled["trace_id"].is_string(), "what chat takes names its trace: {settled}");
    assert_eq!(asked(&faux, Asks::Chat).len(), 1, "and nobody else was asked");
    assert_eq!(faux.requests().len(), 1);
    shutdown.cancel();
    daemon.await.unwrap();
}

#[tokio::test]
async fn a_chat_reply_nobody_saw_reaches_the_user_and_one_followed_by_work_does_not() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hub = Hub::new(Hello::default(), &mut runtime(home.path(), work.path(), &FauxProvider::new(vec![])), false);
    let (out, records) = mpsc::unbounded_channel();
    let pumping = tokio::spawn(pump(hub.clone(), records, Teller::new(paths.clone(), nowhere(&paths)), None));
    let mut watching = hub.lines.subscribe();
    let mut feed = async |record: Value| {
        out.send(typed(record)).unwrap();
        watching.recv().await.unwrap();
    };
    // Chat's own turn is not work under way.
    feed(json!({ "type": "agent_start", "module": "chat" })).await;
    assert!(!hub.busy.load(Ordering::SeqCst));
    // She handed work over: the task's report will be the result, so the reply is not a notice.
    feed(json!({ "type": "chat_settled", "reply": "On it.", "working": true })).await;
    feed(json!({ "type": "agent_start", "module": "worker" })).await;
    assert!(hub.busy.load(Ordering::SeqCst));
    assert!(Outbox::new(paths.outbox()).load().is_empty());
    // She answered and nothing runs: that answer is all there is, and nobody was there.
    feed(json!({ "type": "chat_settled", "reply": "The backup ran at 02:00.", "working": false })).await;
    feed(json!({ "type": "chat_failed", "error": "429", "delegated": false, "working": false })).await;
    // A channel relayed this one itself: its command came through the channel's port.
    hub.relayed.lock().unwrap().insert("tg-1".into());
    feed(json!({ "type": "response", "command": "prompt", "id": "tg-1", "success": true,
                 "data": { "disposition": "started" }, "trace_id": "c-1" }))
    .await;
    feed(json!({ "type": "chat_settled", "reply": "Sent to the chat already.", "working": false, "trace_id": "c-1" }))
        .await;
    // An id that looks like a channel's is nobody's mark: only the port's commands are relayed.
    feed(json!({ "type": "response", "command": "prompt", "id": "ch:2", "success": true,
                 "data": { "disposition": "started" }, "trace_id": "c-2" }))
    .await;
    feed(json!({ "type": "chat_settled", "reply": "Typed in a terminal that left.", "working": false,
                 "trace_id": "c-2" }))
    .await;
    // What the Principal had chat say is told even while a task runs.
    feed(json!({ "type": "chat_settled", "reply": "The report is filed.", "working": true, "stimulus": true })).await;
    let told: Vec<(AlertLevel, String)> =
        Outbox::new(paths.outbox()).load().into_iter().map(|notice| (notice.level, notice.text)).collect();
    assert_eq!(
        told,
        [
            (AlertLevel::Notice, "The backup ran at 02:00.".to_string()),
            (AlertLevel::Error, "Failed: the chat model did not answer (429)".to_string()),
            (AlertLevel::Notice, "Typed in a terminal that left.".to_string()),
            (AlertLevel::Notice, "The report is filed.".to_string()),
        ]
    );
    pumping.abort();
}

#[tokio::test]
async fn with_nobody_attached_results_and_questions_go_to_the_user() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hub = Hub::new(Hello::default(), &mut runtime(home.path(), work.path(), &FauxProvider::new(vec![])), false);
    let (out, records) = mpsc::unbounded_channel();
    let pumping = tokio::spawn(pump(hub.clone(), records, Teller::new(paths.clone(), nowhere(&paths)), None));
    let mut watching = hub.lines.subscribe();
    let mut feed = async |record: Value| {
        out.send(typed(record)).unwrap();
        watching.recv().await.unwrap();
    };

    // Somebody is attached: they see it, so nothing is posted.
    hub.clients.store(1, Ordering::SeqCst);
    feed(json!({ "type": "agent_start" })).await;
    assert!(hub.busy.load(Ordering::SeqCst));
    feed(json!({ "type": "agent_settled", "status": { "kind": "done", "text": "seen live" }, "task": "t-1" })).await;
    assert!(!hub.busy.load(Ordering::SeqCst));
    assert!(Outbox::new(paths.outbox()).load().is_empty());

    // Nobody is: the question and the result go to the outbox.
    hub.clients.store(0, Ordering::SeqCst);
    feed(json!({ "type": "approval_request", "id": "approval-1", "tool": "bash", "summary": "git push" })).await;
    assert_eq!(hub.approvals.lock().unwrap().len(), 1);
    feed(json!({ "type": "agent_settled", "status": { "kind": "blocked", "text": "need the token" }, "task": "t-2" }))
        .await;
    feed(json!({ "type": "agent_settled", "aborted": false, "error": "no API key" })).await;
    // A run's end leaves the question: a task beside it may be the one asking. Its own
    // close takes it away.
    assert_eq!(hub.approvals.lock().unwrap().len(), 1, "a settled run does not close others' questions");
    feed(json!({ "type": "approval_resolved", "id": "approval-1", "approved": false })).await;
    assert!(hub.approvals.lock().unwrap().is_empty());

    let notices = Outbox::new(paths.outbox()).load();
    let told: Vec<(&str, AlertLevel, &str)> =
        notices.iter().map(|n| (n.source.as_str(), n.level, n.text.as_str())).collect();
    assert_eq!(
        told,
        [
            ("hub", AlertLevel::Warning, "Lucia needs your approval to run bash: git push. Answer with: nypi attach"),
            ("hub", AlertLevel::Warning, "Blocked: need the token"),
            ("hub", AlertLevel::Error, "Failed: no API key"),
        ]
    );
    assert_eq!(notices[1].task, Some(TaskId("t-2".into())));
    assert!(notices.iter().all(|notice| notice.is_open()), "no channel here: they wait for the next front end");
    pumping.abort();
}

#[tokio::test]
async fn a_run_gone_quiet_and_a_question_nobody_answers_reach_the_owner() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let hub = Hub::new(Hello::default(), &mut runtime(home.path(), work.path(), &FauxProvider::new(vec![])), false);
    let mut teller = Teller::new(paths.clone(), nowhere(&paths));
    teller.notify.stall_seconds = 600;
    teller.notify.approval_seconds = 60;
    let mut watching = hub.lines.subscribe();

    // A run that has shown nothing for longer than the limit: the interfaces attached are
    // shown, and with nobody attached it goes to the outbox.
    let mut run = Run { started: Instant::now(), progress: Progress::quiet_for(Duration::from_secs(601)) };
    let started = json!({ "type": "tool_execution_start", "call_id": "c", "tool_name": "bash",
                          "arguments": { "command": "sleep 900" } });
    run.progress.observe_record(&typed(started).record);
    watch(&hub, &teller, Some(&mut run)).await;
    assert!(watching.try_recv().is_err(), "it moved a moment ago");
    let mut run = Run { started: Instant::now(), progress: Progress::quiet_for(Duration::from_secs(601)) };
    watch(&hub, &teller, Some(&mut run)).await;
    let shown: Value = serde_json::from_str(&watching.try_recv().unwrap().line()).unwrap();
    assert_eq!((shown["type"].clone(), shown["level"].clone()), (json!("alert"), json!("warning")));
    assert!(shown["message"].as_str().unwrap().starts_with("Continuing: no progress for 10m"), "{shown}");
    let told = Outbox::new(paths.outbox()).load();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].text, shown["message"]);
    watch(&hub, &teller, Some(&mut run)).await;
    assert!(watching.try_recv().is_err(), "said once per quiet period");

    // A question waits in a terminal: after a minute the owner is nudged, once.
    hub.clients.store(1, Ordering::SeqCst);
    hub.answering.store(1, Ordering::SeqCst);
    let ask = |since: Duration| Waiting {
        asked: crate::records::ApprovalAsked {
            id: "approval-1".into(),
            tool: "bash".into(),
            summary: "git push".into(),
            ..Default::default()
        },
        since: Instant::now() - since,
        next_reminder: Some(Instant::now() - since + Duration::from_secs(60)),
        presented_by: Vec::new(),
    };
    hub.approvals.lock().unwrap().insert("approval-1".into(), ask(Duration::from_secs(5)));
    watch(&hub, &teller, None).await;
    assert!(hub.approvals.lock().unwrap()["approval-1"].next_reminder.unwrap() > Instant::now(), "not yet");
    hub.approvals.lock().unwrap().insert("approval-1".into(), ask(Duration::from_secs(61)));
    // A channel with the owner on it has put the question to them already.
    let port = Port { hub: hub.clone(), commands: teller.commands.clone() };
    let paired = port.joined("telegram", true);
    // An online receiver can fail its Bot API send. Only the question actually shown is covered.
    let mut missed = ask(Duration::from_secs(61));
    missed.asked.id = "missed".into();
    hub.approvals.lock().unwrap().insert(missed.asked.id.clone(), missed);
    paired.presented("approval-1");
    let receiving = port.joined("telegram", false);
    assert_eq!(port.hello().channels, ["telegram"]);
    watch(&hub, &teller, None).await;
    assert!(hub.approvals.lock().unwrap()["approval-1"].next_reminder.unwrap() < Instant::now());
    assert!(
        hub.approvals.lock().unwrap()["missed"].next_reminder.unwrap() > Instant::now(),
        "with no outlet accepting it the reminder stays owed"
    );
    drop(paired);
    // The other instance still receives messages but cannot hold back the unanswered question.
    assert_eq!(port.hello().channels, ["telegram"]);
    let mut settings = nypi_core::config::Settings::default();
    settings.notify.channels = vec![nypi_core::config::NotifyChannel::Desktop];
    teller.notifier = Notifier::build(&settings, &paths, home.path(), false);
    // A missed attempt must not hold back another pending question when an outlet recovers.
    watch(&hub, &teller, None).await;
    assert!(hub.approvals.lock().unwrap()["approval-1"].next_reminder.is_none());
    // Move the retry into the past instead of sleeping through a real watcher interval.
    hub.approvals.lock().unwrap().get_mut("missed").unwrap().next_reminder = Some(Instant::now());
    watch(&hub, &teller, None).await;
    assert!(hub.approvals.lock().unwrap().remove("missed").unwrap().next_reminder.is_none());
    drop(receiving);
    assert!(port.hello().channels.is_empty());

    // Whoever answers, the question stops waiting for everyone.
    let (out, records) = mpsc::unbounded_channel();
    let pumping = tokio::spawn(pump(hub.clone(), records, Teller::new(paths.clone(), nowhere(&paths)), None));
    out.send(typed(json!({ "type": "approval_resolved", "id": "approval-1", "approved": true }))).unwrap();
    watching.recv().await.unwrap();
    assert!(hub.approvals.lock().unwrap().is_empty());
    pumping.abort();
}

/// A delegation is one call that waits for the specialist's report (decision D129): the task's
/// run settles once, with the report reviewed, and the specialist's task is its child in the
/// ledger.
#[tokio::test]
async fn a_specialists_report_comes_back_in_the_call_that_delegated() {
    use nypi_core::ledger::{Ledger, TaskState};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let dir = nypi_core::specialist::create(&paths, "builder").unwrap();
    std::fs::write(
        dir.join("profile.json"),
        r#"{"kind":"native","description":"Builds things.","model":"faux/faux-1"}"#,
    )
    .unwrap();
    let faux = working(
        &["Build the site."],
        vec![
            FauxResponse::tool_call("d1", "delegate", json!({ "specialist": "builder", "task": "Build the site." })),
            FauxResponse::text("Built.\n\nDone: the build passed."),
            FauxResponse::text("The builder reports that the build passed.\n\nDone: the site is built."),
        ],
    );
    let socket = home.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve(runtime(home.path(), work.path(), &faux), listener, shutdown.clone(), None));
    let mut terminal = Client::attach(&socket).await;
    terminal.next_of("daemon_hello").await;

    terminal.send(json!({ "id": "a", "type": "prompt", "message": "build the site" })).await;
    let settled = terminal.next_of("agent_settled").await;
    assert_eq!(settled["status"]["text"], "the site is built.", "{settled}");
    let ledger = Ledger::new(paths.ledger());
    let parent = TaskId(settled["task"].as_str().unwrap().to_string());
    assert_eq!(ledger.get(&parent).unwrap().state, TaskState::Done);
    let child = ledger.load().into_values().find(|task| task.owner == "builder").expect("the specialist's task");
    assert_eq!((child.parent.as_ref(), child.state), (Some(&parent), TaskState::Done));
    assert_eq!(asked(&faux, Asks::Worker).len(), 3);

    shutdown.cancel();
    daemon.await.unwrap();
}

#[tokio::test]
async fn an_interface_at_another_device_has_its_work_done_on_that_devices_files() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (laptop_home, site) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(home.path().join("settings.json"), ON_THE_NATIVE_WORKER).unwrap();
    std::fs::write(laptop_home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    std::fs::write(site.path().join("notes.txt"), "written on the laptop").unwrap();
    let faux = working(
        &["Read the notes."],
        vec![
            FauxResponse::tool_call("r1", "read", json!({ "path": "notes.txt" })),
            FauxResponse::text("The notes say: written on the laptop.\n\nDone: read the notes."),
        ],
    );

    // The hub, with its register of nodes on a socket of its own.
    let nodes = crate::nodes::Nodes::open(&paths);
    let node_socket = home.path().join("n.sock");
    let registering = tokio::spawn(nodes.clone().serve(UnixListener::bind(&node_socket).unwrap()));
    let socket = home.path().join("d.sock");
    let shutdown = CancellationToken::new();
    let daemon = tokio::spawn(serve_with(
        routed(home.path(), work.path(), &faux, &nodes),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes.clone()),
    ));

    // No such device yet: nobody is at a device that is away.
    let mut early =
        Client::attach_with(&socket, json!({ "type": "attach", "cwd": site.path(), "node": "laptop" })).await;
    let refused = early.next_of("hub_refused").await;
    assert!(refused["reason"].as_str().unwrap().contains("no device named laptop is connected"), "{refused}");

    // The laptop's node: another machine's rules and files, a process of its own.
    let laptop = Arc::new(
        nypi_core::device::this_computer(&Paths { home: laptop_home.path().to_path_buf() }, Some("laptop")).unwrap(),
    );
    let (read, write) = crate::nodes::dial(&node_socket).await.unwrap().into_split();
    let device = tokio::spawn(nypi_node::link::serve(laptop, read, write));
    for _ in 0..200 {
        if nodes.get("laptop").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let attach = json!({ "type": "attach", "cwd": site.path(), "node": "laptop" });
    let mut terminal = Client::attach_with(&socket, attach).await;
    let hello = terminal.next_of("daemon_hello").await;
    assert_eq!((hello["device"].clone(), hello["cwd"].clone()), (json!("laptop"), json!(site.path())));
    terminal.send(json!({ "id": "a", "type": "prompt", "message": "what do the notes say?" })).await;
    let settled = terminal.next_of("agent_settled").await;
    assert_eq!(settled["status"]["text"], "read the notes.", "{settled}");

    // The worker was told where it works and what devices there are, and the file it read was
    // the laptop's.
    let requests = asked(&faux, Asks::Worker);
    let prompt = &requests[0].system_prompt;
    let folder = site.path().display().to_string();
    assert!(prompt.contains(&format!("Working directory: {folder} on the device \"laptop\"")), "{prompt}");
    assert!(prompt.contains("<devices>") && prompt.contains("- laptop (computer"), "{prompt}");
    assert!(requests[0].tools.iter().any(|tool| tool.name == "read"));
    let Some(nypi_ai::Message::ToolResult(result)) = requests[1].messages.last() else { panic!("no tool result") };
    assert!(nypi_ai::text_of(&result.content).contains("written on the laptop"));
    // The conversation is the hub's one, kept with the hub.
    assert!(hello["sessionFile"].as_str().unwrap().contains("/sessions/primary/"), "{hello}");
    // The task says where it worked, so a resume or a fired prompt goes back to the laptop.
    let tasks = nypi_core::ledger::Ledger::new(paths.ledger()).load();
    let task = tasks.values().find(|task| task.remote.is_some()).expect("the task at the laptop");
    let remote = task.remote.clone().unwrap();
    assert_eq!((remote.device.as_str(), remote.folder.as_str()), ("laptop", folder.as_str()));

    device.abort();
    registering.abort();
    shutdown.cancel();
    daemon.await.unwrap();
}

/// Wait until `check` holds, for at most ten seconds.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

/// Joining with approval (decision D93), over loopback TLS: the machine and the hub show the
/// same code; admitted as personal it links as a node and talks; admitted as exec-only it
/// links as a node and is refused when it asks to talk; refused and expired requests end the
/// join; an invite admits once; and a removal closes its links at once.
#[tokio::test]
async fn a_machine_joins_with_the_users_approval_and_is_held_to_its_trust() {
    use nypi_mesh::pairing::{self, JoinAnswer, Peers, Purpose, Trust};
    use tokio::io::AsyncWriteExt;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (laptop_home, site) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let laptop_paths = Paths { home: laptop_home.path().to_path_buf() };
    std::fs::write(home.path().join("settings.json"), ON_THE_NATIVE_WORKER).unwrap();
    std::fs::write(laptop_home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    std::fs::write(site.path().join("notes.txt"), "written on the laptop").unwrap();
    let faux = working(
        &["Read the notes."],
        vec![
            FauxResponse::tool_call("r1", "read", json!({ "path": "notes.txt" })),
            FauxResponse::text("Done: read the laptop's notes."),
        ],
    );
    let nodes = crate::nodes::Nodes::open(&paths);
    let socket = home.path().join("d.sock");
    let network = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = network.local_addr().unwrap().to_string();
    let shutdown = CancellationToken::new();
    nypi_mesh::instance::Instance::new_hub(&paths, "mini").unwrap().save(&paths).unwrap();
    let daemon = tokio::spawn(serve_all(
        routed(home.path(), work.path(), &faux, &nodes),
        UnixListener::bind(&socket).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes.clone()),
        Some(network),
    ));
    let hub_key = nypi_node::identity::Identity::load_or_create(&paths.hub_key()).unwrap().fingerprint();
    let mut owner = Client::attach(&socket).await;
    owner.next_of("daemon_hello").await;

    // A machine nobody admitted is told so, whatever it asks for.
    let stranger = nypi_node::identity::Identity::generate().unwrap();
    let mut link = stranger.dial(&address, &hub_key).await.unwrap();
    link.write_all(b"{\"purpose\":\"talk\"}\n").await.unwrap();
    let mut answer = BufReader::new(link).lines();
    let refused: Value = serde_json::from_str(&answer.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(refused["type"], "refused");
    assert!(refused["reason"].as_str().unwrap().contains("not admitted to this hub"), "{refused}");

    // The laptop asks to join. Both screens show the same code; the user admits it as theirs.
    let shown = Arc::new(Mutex::new(String::new()));
    let joining = tokio::spawn({
        let (laptop_paths, address, shown) = (laptop_paths.clone(), address.clone(), shown.clone());
        async move {
            pairing::join(
                &laptop_paths,
                &[nypi_mesh::pairing::Way::Direct(address.clone())],
                "laptop",
                None,
                "i-laptop",
                |code| *shown.lock().unwrap() = code.to_string(),
            )
            .await
        }
    });
    until("the request", || !pairing::pending(&paths).is_empty()).await;
    let request = pairing::pending(&paths).pop().unwrap();
    until("the code on the machine", || !shown.lock().unwrap().is_empty()).await;
    assert_eq!(request.code, *shown.lock().unwrap(), "the same code on both screens");
    assert_eq!(owner.next_of("join_request").await["code"], json!(request.code), "shown where approvals go");
    let notices = std::fs::read_to_string(paths.outbox()).unwrap_or_default();
    assert!(notices.contains(&request.code), "and as a notice for the channels");
    pairing::answer(&paths, &request.code, JoinAnswer::Admit { trust: Trust::Personal }).unwrap();
    let joined = joining.await.unwrap().unwrap();
    assert_eq!((joined.trust, joined.hub_fingerprint.as_str()), (Trust::Personal, hub_key.as_str()));
    let laptop_key = nypi_node::identity::Identity::load_or_create(&laptop_paths.device_key()).unwrap().fingerprint();
    assert_eq!(Peers::open(&paths).get(&laptop_key).unwrap().name, "laptop");
    assert!(faux.requests().is_empty(), "a join never reached the conversation");

    // As a node, under the name it was admitted as, whatever it calls itself.
    let node = Arc::new(nypi_core::device::this_computer(&laptop_paths, Some("some-other-name")).unwrap());
    let addresses = vec![nypi_mesh::pairing::Way::Direct(address.clone())];
    let linked = pairing::link(&laptop_paths, &hub_key, &addresses, Purpose::Node, 0).await.unwrap();
    let serving = tokio::spawn(nypi_node::link::serve(node, linked.read, linked.write));
    until("the node", || nodes.get("laptop").is_some()).await;
    assert!(nodes.get("some-other-name").is_none());

    // Its node link is read as a node's messages only: a prompt there runs nothing.
    let mut forged = pairing::link(&laptop_paths, &hub_key, &addresses, Purpose::Node, 0).await.unwrap();
    let prompt = json!({ "type": "prompt", "message": "delete everything" });
    forged.write.write_all(format!("{prompt}\n").as_bytes()).await.unwrap();
    let said = tokio::time::timeout(Duration::from_secs(10), forged.read.lines().next_line()).await;
    assert!(!matches!(said, Ok(Ok(Some(_))) | Err(_)), "the link is closed without an answer: {said:?}");
    assert!(faux.requests().is_empty());

    // As personal it talks; a folder it names is on the laptop, and the work is done there.
    let mut terminal = pairing::link(&laptop_paths, &hub_key, &addresses, Purpose::Talk, 0).await.unwrap();
    let attach = json!({ "type": "attach", "cwd": site.path() });
    terminal.write.write_all(format!("{attach}\n").as_bytes()).await.unwrap();
    let mut records = terminal.read.lines();
    let hello: Value = serde_json::from_str(&records.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!((hello["type"].clone(), hello["device"].clone()), (json!("daemon_hello"), json!("laptop")));
    let prompt = json!({ "id": "a", "type": "prompt", "message": "what do the notes say?" });
    terminal.write.write_all(format!("{prompt}\n").as_bytes()).await.unwrap();
    let settled = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let record: Value = serde_json::from_str(&records.next_line().await.unwrap().unwrap()).unwrap();
            if record["type"] == "agent_settled" {
                return record;
            }
        }
    })
    .await
    .expect("the run settles");
    assert_eq!(settled["status"]["text"], "read the laptop's notes.", "{settled}");

    // A second machine is admitted as exec-only, from a conversation (`/admit … exec-only`):
    // it links as a node, and is refused when it asks to talk.
    let vps_home = tempfile::tempdir().unwrap();
    let vps_paths = Paths { home: vps_home.path().to_path_buf() };
    let joining = tokio::spawn({
        let (vps_paths, address) = (vps_paths.clone(), address.clone());
        async move {
            pairing::join(&vps_paths, &[nypi_mesh::pairing::Way::Direct(address.clone())], "vps", None, "i-vps", |_| {})
                .await
        }
    });
    until("the vps's request", || !pairing::pending(&paths).is_empty()).await;
    let code = pairing::pending(&paths).pop().unwrap().code;
    let said = crate::commands::join_command(&paths, &format!("/admit {code} exec-only")).unwrap();
    assert_eq!(said, "Admitted vps as exec-only.");
    assert_eq!(joining.await.unwrap().unwrap().trust, Trust::ExecOnly);
    let vps_key = nypi_node::identity::Identity::load_or_create(&vps_paths.device_key()).unwrap().fingerprint();
    let talk = pairing::link(&vps_paths, &hub_key, &addresses, Purpose::Talk, 0).await.unwrap_err();
    assert!(talk.to_string().contains("exec-only"), "{talk:#}");
    assert!(pairing::link(&vps_paths, &hub_key, &addresses, Purpose::Node, 0).await.is_ok());
    assert_eq!(Peers::open(&paths).get(&vps_key).unwrap().trust, Trust::ExecOnly);

    // Refused, and expired: the join ends, and nothing is admitted.
    let refused_home = tempfile::tempdir().unwrap();
    let refused_paths = Paths { home: refused_home.path().to_path_buf() };
    let joining = tokio::spawn({
        let (refused_paths, address) = (refused_paths.clone(), address.clone());
        async move {
            pairing::join(
                &refused_paths,
                &[nypi_mesh::pairing::Way::Direct(address.clone())],
                "stranger",
                None,
                "i-s",
                |_| {},
            )
            .await
        }
    });
    until("the third request", || !pairing::pending(&paths).is_empty()).await;
    let code = pairing::pending(&paths).pop().unwrap().code;
    assert_eq!(crate::commands::join_command(&paths, &format!("/refuse {code}")).unwrap(), "Refused stranger.");
    let error = joining.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("refused"), "{error:#}");
    let joining = tokio::spawn({
        let (refused_paths, address) = (refused_paths.clone(), address.clone());
        async move {
            pairing::join(
                &refused_paths,
                &[nypi_mesh::pairing::Way::Direct(address.clone())],
                "stranger",
                None,
                "i-s",
                |_| {},
            )
            .await
        }
    });
    until("the fourth request", || !pairing::pending(&paths).is_empty()).await;
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(paths.join_requests()).unwrap()).unwrap();
    file["requests"][0]["expires"] = json!((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339());
    std::fs::write(paths.join_requests(), file.to_string()).unwrap();
    let error = joining.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("nobody answered"), "{error:#}");
    assert_eq!(Peers::open(&paths).list().len(), 3, "the laptop, the vps, and the hub's own machine only");

    // An invite admits once, with no question; used again it is refused.
    let code = pairing::invite(&paths, "builder", Trust::ExecOnly, chrono::Duration::hours(1)).unwrap();
    let invited_home = tempfile::tempdir().unwrap();
    let invited = Paths { home: invited_home.path().to_path_buf() };
    let joined = pairing::join(
        &invited,
        &[nypi_mesh::pairing::Way::Direct(address.clone())],
        "whatever",
        Some(&code),
        "i-b",
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!((joined.name.as_str(), joined.trust), ("builder", Trust::ExecOnly));
    let again_home = tempfile::tempdir().unwrap();
    let again = Paths { home: again_home.path().to_path_buf() };
    let error =
        pairing::join(&again, &[nypi_mesh::pairing::Way::Direct(address.clone())], "x", Some(&code), "i-x", |_| {})
            .await
            .unwrap_err();
    assert!(error.to_string().contains("invite code is unknown, used, or expired"), "{error:#}");

    // Removing the laptop closes its node and talk links at once (decision D83): a removal
    // in the hub's process, where `nypi devices remove` runs (decision D153), wakes the
    // register's look itself (decision D128).
    assert_eq!(Peers::open(&paths).remove("laptop").unwrap(), 1);
    let ended =
        tokio::time::timeout(Duration::from_secs(10), async { while let Ok(Some(_)) = records.next_line().await {} });
    assert!(ended.await.is_ok(), "the talk link was closed");
    assert!(tokio::time::timeout(Duration::from_secs(10), serving).await.is_ok(), "the node link was closed");
    let gone = pairing::link(&laptop_paths, &hub_key, &addresses, Purpose::Talk, 0).await.unwrap_err();
    assert!(gone.to_string().contains("not admitted"), "{gone:#}");

    drop(owner);
    shutdown.cancel();
    daemon.await.unwrap();
}

/// A D80 home on both sides (decision D93): the hub's register with the laptop paired as a node
/// and an interface, the laptop with two keys and `devices/hub.json`. After the move to D93's
/// files the laptop links again, as a personal node, without joining.
#[tokio::test]
async fn a_d80_device_links_again_without_joining() {
    use nypi_mesh::pairing::{Purpose, Trust};
    let (home, work, laptop_home) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let laptop = Paths { home: laptop_home.path().to_path_buf() };
    std::fs::write(home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    let nodes = crate::nodes::Nodes::open(&paths);
    let network = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = network.local_addr().unwrap().to_string();
    let hub_key = nypi_node::identity::Identity::load_or_create(&paths.hub_key()).unwrap().fingerprint();
    let node_key = nypi_node::identity::Identity::load_or_create(&laptop.device_key()).unwrap().fingerprint();
    let interface_key = nypi_node::identity::Identity::load_or_create(&laptop.interface_key()).unwrap().fingerprint();
    std::fs::create_dir_all(paths.peers().parent().unwrap()).unwrap();
    let old = json!({
        node_key.clone(): { "name": "laptop", "role": "node", "pairedAt": "2026-11-01T00:00:00Z" },
        interface_key: { "name": "laptop", "role": "interface", "pairedAt": "2026-11-01T00:00:00Z" },
    });
    std::fs::write(paths.peers(), old.to_string()).unwrap();
    std::fs::create_dir_all(laptop.paired_hub().parent().unwrap()).unwrap();
    let paired = json!({
        "node": { "address": address, "fingerprint": hub_key, "name": "laptop" },
        "interface": { "address": address, "fingerprint": hub_key, "name": "laptop" },
    });
    std::fs::write(laptop.paired_hub(), paired.to_string()).unwrap();
    let shutdown = CancellationToken::new();
    let faux = FauxProvider::new(vec![]);
    let daemon = tokio::spawn(serve_all(
        routed(home.path(), work.path(), &faux, &nodes),
        UnixListener::bind(home.path().join("d.sock")).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes.clone()),
        Some(network),
    ));
    let instance = nypi_mesh::instance::Instance::load(&laptop).unwrap();
    assert_eq!((instance.trust, instance.direct.clone()), (Trust::Personal, vec![address.clone()]));
    let ways: Vec<nypi_mesh::pairing::Way> =
        instance.direct.iter().cloned().map(nypi_mesh::pairing::Way::Direct).collect();
    let linked = nypi_mesh::pairing::link(&laptop, &instance.hub_fingerprint, &ways, Purpose::Talk, 0).await;
    let linked = linked.expect("it talks as the personal machine it was");
    assert_eq!((linked.name.as_str(), linked.trust), ("laptop", Trust::Personal));
    let peers = nypi_mesh::pairing::Peers::open(&paths).list();
    assert_eq!(peers.len(), 1, "one peer per machine");
    assert_eq!(peers.get(&node_key).unwrap().trust, Trust::Personal);
    shutdown.cancel();
    daemon.await.unwrap();
}

/// Someone in the middle (decision D93): a machine that holds the link to the joining machine
/// with its own key, and its own link to the hub, makes the two codes differ, so the user
/// does not admit it.
#[tokio::test]
async fn a_machine_in_the_middle_makes_the_codes_differ() {
    use nypi_node::identity::{
        Identity, confirmation_code, join_value_client, join_value_server, peer_fingerprint, server_fingerprint,
    };
    let hub = Identity::generate().unwrap();
    let middle = Identity::generate().unwrap();
    let device = Identity::generate().unwrap();
    let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_address = hub_listener.local_addr().unwrap().to_string();
    let middle_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let middle_address = middle_listener.local_addr().unwrap().to_string();
    let hub_fingerprint = hub.fingerprint();
    let hub_side = tokio::spawn(async move {
        let (tcp, _) = hub_listener.accept().await.unwrap();
        let stream = hub.acceptor().unwrap().accept(tcp).await.unwrap();
        let device = peer_fingerprint(&stream).unwrap();
        confirmation_code(&hub.fingerprint(), &device, &join_value_server(&stream).unwrap())
    });
    // The middle answers the device with its own key, and joins the hub as a machine itself.
    let middle_side = tokio::spawn(async move {
        let (tcp, _) = middle_listener.accept().await.unwrap();
        let _toward_device = middle.acceptor().unwrap().accept(tcp).await.unwrap();
        let _toward_hub = middle.dial_any(&hub_address).await.unwrap();
    });
    let stream = device.dial_any(&middle_address).await.unwrap();
    let seen = server_fingerprint(&stream).unwrap();
    let device_code = confirmation_code(&seen, &device.fingerprint(), &join_value_client(&stream).unwrap());
    middle_side.await.unwrap();
    let hub_code = hub_side.await.unwrap();
    assert_ne!(seen, hub_fingerprint, "the device saw the middle's key");
    assert_ne!(device_code, hub_code, "and the user sees two different codes");
}

#[test]
fn a_process_the_daemon_started_is_told_apart_from_the_users() {
    // 10 is the daemon; 20 is a shell it started, 30 a program that shell started; 40 is
    // the user's terminal, started by 2.
    let parents = |pid: u32| match pid {
        30 => Some(20),
        20 => Some(10),
        10 => Some(1),
        40 => Some(2),
        2 => Some(1),
        _ => None,
    };
    assert!(descends(20, 10, parents) && descends(30, 10, parents));
    assert!(!descends(40, 10, parents), "the user's own terminal");
    assert!(!descends(10, 10, parents), "the hub is not its own child");
    assert!(!descends(99, 10, parents), "a process that is already gone");
    assert!(!descends(7, 10, Some), "a table that loops ends");
    assert_eq!(parent_of(std::process::id()), Some(std::os::unix::process::parent_id()));
}

#[test]
fn the_heartbeat_says_whether_the_daemon_is_there() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let now = Utc::now();
    assert!(!alive(&paths, now), "never started");
    let mut beat = Heartbeat {
        instance_id: None,
        local: None,
        pid: std::process::id(),
        started: now.to_rfc3339(),
        beat: now.to_rfc3339(),
        clients: 0,
        busy: false,
        cwd: "/".into(),
        channels: Vec::new(),
        threads: 1,
    };
    write_heartbeat(&paths, &beat).unwrap();
    assert!(alive(&paths, now));
    assert!(!alive(&paths, now + chrono::Duration::seconds(STALE_SECONDS + 1)), "a hung hub is not alive");
    beat.pid = i32::MAX as u32 - 3;
    write_heartbeat(&paths, &beat).unwrap();
    assert!(!alive(&paths, now), "its process is gone");
    remove(&paths);
    assert!(heartbeat(&paths).is_none());
    assert_eq!(working_dir(Some("/srv/lucia")), Path::new("/srv/lucia"));

    let settled = serde_json::from_value(json!({ "status": { "kind": "done", "text": "" } })).unwrap();
    let (level, text) = crate::records::settled_report(&settled);
    assert_eq!((level, text.as_str()), (AlertLevel::Notice, "Done"));
}

#[test]
fn a_hub_from_before_d100_is_still_found_by_its_old_heartbeat() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let now = Utc::now().to_rfc3339();
    let beat = |pid: u32| Heartbeat {
        instance_id: None,
        local: None,
        pid,
        started: now.clone(),
        beat: now.clone(),
        clients: 0,
        busy: false,
        cwd: "/".into(),
        channels: Vec::new(),
        threads: 1,
    };
    assert_eq!(running_pid(&paths), None, "nothing ever ran");
    let old = paths.home.join("run").join("daemon.json");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, serde_json::to_string(&beat(std::process::id())).unwrap()).unwrap();
    assert_eq!((legacy_pid(&paths), running_pid(&paths)), (Some(std::process::id()), Some(std::process::id())));
    assert!(heartbeat(&paths).is_none(), "the old file is not the hub's heartbeat");

    std::fs::write(&old, serde_json::to_string(&beat(i32::MAX as u32 - 3)).unwrap()).unwrap();
    assert_eq!(running_pid(&paths), None, "an old hub whose process is gone");

    // Once a hub of this version has written its own, the old file is not looked at.
    std::fs::write(&old, serde_json::to_string(&beat(std::process::id())).unwrap()).unwrap();
    write_heartbeat(&paths, &beat(i32::MAX as u32 - 3)).unwrap();
    assert_eq!((legacy_pid(&paths), running_pid(&paths)), (None, None));
    assert!(paths.home.join("run").join("hub.json").exists());
}

#[tokio::test]
async fn a_focus_is_a_folder_that_exists_or_a_device_that_is_connected() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![]);
    let primary = primary(runtime(home.path(), work.path(), &faux));
    let own = nypi_core::protected::real_path(work.path());
    assert_eq!(primary.focus(None, None).unwrap(), AmbientFocus { device: None, cwd: own.clone() });
    // One spelling per folder: the real path, without `.` steps.
    assert_eq!(primary.focus(Some(&work.path().join("./")), None).unwrap().cwd, own);
    assert!(primary.focus(Some(&work.path().join("gone")), None).is_err());
    let refused = primary.focus(Some(Path::new("/srv/app")), Some("mini")).unwrap_err().to_string();
    assert!(refused.contains("no device named mini is connected"), "{refused}");
    assert!(primary.focus(None, Some("mini")).unwrap_err().to_string().contains("a folder on mini is needed"));
    assert_eq!(device_folder("laptop", "/srv/site/./"), device_folder("laptop", "/srv//site"));
    // Work recorded at a place goes back there, connected or not: its tools say if they cannot.
    let remote = DeviceFolder { device: "mini".into(), folder: "/srv/app".into() };
    assert_eq!(primary.focus_at(None, Some(&remote)).to_string(), "mini:/srv/app");
    assert_eq!(primary.focus_at(Some(Path::new("/code/site")), None).to_string(), "/code/site");
    assert_eq!(primary.totals(), (0, false, 1));
}

/// Decision D134: an interface that sends a line with no end is told so and its connection ends,
/// with the conversation as it was, instead of the line growing until the hub is killed.
#[tokio::test]
async fn an_interface_whose_line_never_ends_is_told_and_let_go() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![]);
    let primary = primary(runtime(home.path(), work.path(), &faux));
    let (interface, hub_side) = tokio::io::duplex(1 << 10);
    let (read, write) = tokio::io::split(hub_side);
    let lines = Lines::new(BufReader::new(read), 1 << 12);
    let attached = tokio::spawn(attach_from(primary.clone(), None, lines, write, None, None));
    let (heard, mut say) = tokio::io::split(interface);
    let streaming = tokio::spawn(async move {
        let mut sent = 0;
        while sent < 1 << 20 && say.write_all(&[b'x'; 256]).await.is_ok() {
            sent += 256;
        }
        sent
    });
    let mut heard = BufReader::new(heard).lines();
    let mut kinds = Vec::new();
    while let Ok(Some(line)) = tokio::time::timeout(Duration::from_secs(10), heard.next_line()).await.unwrap() {
        let record: Value = serde_json::from_str(&line).unwrap();
        if record["type"] == "hub_refused" {
            assert!(record["reason"].as_str().unwrap().contains("a line longer than 4096 bytes"), "{record}");
        }
        kinds.push(record["type"].as_str().unwrap().to_string());
    }
    assert_eq!((kinds.first().unwrap().as_str(), kinds.last().unwrap().as_str()), ("daemon_hello", "hub_refused"));
    attached.await.unwrap();
    drop(heard);
    assert!(streaming.await.unwrap() < 1 << 20, "nothing more was taken");
    assert_eq!(primary.thread().hub.attached(), 0);
}

/// Decision D143: the hub beats on its first look, every `BEAT_EVERY` of awake time, and at once
/// when the machine woke, without waiting out the rest of an interval that stood still in sleep.
#[test]
fn the_hub_beats_at_once_on_a_wake() {
    let start = Instant::now();
    let at = |secs: u64| start + Duration::from_secs(secs);
    assert!(beat_due(None, false, start), "the first look beats");
    assert!(!beat_due(Some(start), false, at(5)));
    assert!(!beat_due(Some(start), false, at(10)));
    assert!(beat_due(Some(start), false, at(15)), "every fifteen seconds awake");
    assert!(beat_due(Some(start), true, at(5)), "a wake beats at once");
    assert!(BEAT_LOOK < BEAT_EVERY && BEAT_EVERY.as_secs() as i64 * 4 < STALE_SECONDS);
}

/// A hub whose Principal cannot restore the work it accepted does not start: the daemon's service
/// ends before it takes a client or runs a round, a terminal's hub start is an error, and the
/// home is left free for the next start, rather than a hub that holds the socket with a
/// Principal that never answers.
#[tokio::test]
async fn a_hub_whose_principal_cannot_recover_does_not_start() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![]);
    let paths = Paths { home: home.path().to_path_buf() };
    // An accepted activation's story that cannot be read.
    std::fs::create_dir_all(paths.activation_logs().join("a-bad.jsonl")).unwrap();

    let socket = home.path().join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let serving = serve_hub(
        runtime(home.path(), work.path(), &faux),
        listener,
        CancellationToken::new(),
        None,
        None,
        Network::direct_only(None),
    );
    let ended = tokio::time::timeout(Duration::from_secs(10), serving).await.expect("the service ended at once");
    let Ended::Failed(why) = ended else { panic!("a hub that cannot recover its Principal started") };
    assert!(why.contains("Principal"), "{why}");

    let hosted = Hosted::start(runtime(home.path(), work.path(), &faux), false, Admin::default()).await;
    let Err(error) = hosted else { panic!("a terminal held a hub whose Principal cannot recover") };
    assert!(error.to_string().contains("could not start"), "{error}");
    assert!(!paths.hub_socket().exists(), "the home is left free for the next start");
}

/// A board that, as it is stopped, has a successor hub try to take the home: the hub's socket
/// must still be held then (`Marks::release` stops the board first), or the successor's socket
/// and heartbeat could be taken away by what the ending hub does next.
struct SuccessorAtStop {
    paths: Paths,
    /// Whether the successor's claim went through while the board stopped, and how often it stopped.
    claimed: Mutex<Vec<bool>>,
}

impl crate::board_host::HostedBoard for SuccessorAtStop {
    fn attach(&self, _: crate::board_host::Voice) {}
    fn serve_public(&self, _: Box<dyn crate::board_host::Connection>) {}
    fn stop(&self) {
        self.claimed.lock().unwrap().push(claim(&self.paths).is_ok());
    }
}

/// Held by the nodes' accept loop: records, as the loop goes, whether a successor's claim went
/// through then.
struct SuccessorAtNodesStop {
    paths: Paths,
    claimed: Arc<Mutex<Vec<bool>>>,
}

impl Drop for SuccessorAtNodesStop {
    fn drop(&mut self) {
        self.claimed.lock().unwrap().push(claim(&self.paths).is_ok());
    }
}

/// A beat of a hub in another process.
fn successors_beat() -> Heartbeat {
    let now = Utc::now().to_rfc3339();
    Heartbeat {
        instance_id: None,
        local: None,
        pid: std::process::id().wrapping_add(1),
        started: now.clone(),
        beat: now,
        clients: 0,
        busy: false,
        cwd: "/".into(),
        channels: Vec::new(),
        threads: 1,
    }
}

/// P1-17: a hub that ends stops its board and the nodes' accept loop and takes away its own
/// socket, the nodes' socket, its heartbeat, and Telegram's pairing code while it still holds the
/// home, then lets go and takes away nothing more. No successor can start while the board or the
/// nodes' socket is being stopped, and one that starts afterwards keeps its fresh sockets,
/// heartbeat, and pairing code.
#[tokio::test]
async fn a_hub_that_ends_never_takes_away_its_successors_socket_or_heartbeat() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let faux = FauxProvider::new(vec![]);
    let listener = claim(&paths).unwrap();
    let node_listener = nypi_mesh::owner_socket::bind(&paths.nodes_socket(), "hub for nodes").unwrap();
    let node_socket = OwnSocket::of(&node_listener);
    let nodes_claimed = Arc::new(Mutex::new(Vec::new()));
    let node_serving = tokio::spawn({
        let held = SuccessorAtNodesStop { paths: paths.clone(), claimed: nodes_claimed.clone() };
        async move {
            let _held = held;
            loop {
                let _ = node_listener.accept().await;
            }
        }
    });
    let telegram_code = paths.home.join("run").join("telegram.code");
    std::fs::write(&telegram_code, "123456").unwrap();
    let board = Arc::new(SuccessorAtStop { paths: paths.clone(), claimed: Mutex::default() });
    let mut network = Network::direct_only(None);
    network.board = Some(board.clone());
    let shutdown = CancellationToken::new();
    let parts = Parts {
        channels: true,
        telegram: None,
        nodes: None,
        network,
        rounds: false,
        opened: None,
        node_socket: Some(node_socket),
        node_serving: Some(node_serving),
    };
    let serving =
        tokio::spawn(serve_parts(runtime(home.path(), work.path(), &faux), listener, shutdown.clone(), parts));
    until("the hub beats", || heartbeat(&paths).is_some()).await;
    assert!(claim(&paths).is_err(), "one hub per home while it runs");

    shutdown.cancel();
    let ended = tokio::time::timeout(Duration::from_secs(30), serving).await.unwrap().unwrap();
    assert!(matches!(ended, Ended::Stopped));
    assert_eq!(*board.claimed.lock().unwrap(), [false], "the board stopped while the hub still held the home");
    assert!(!paths.hub_socket().exists() && !paths.nodes_socket().exists(), "its own sockets went");
    assert!(heartbeat(&paths).is_none(), "its own heartbeat went");
    assert_eq!(
        *nodes_claimed.lock().unwrap(),
        [false],
        "the nodes' accept loop ended (its listener closed) while the hub still held the home"
    );
    assert!(!telegram_code.exists(), "Telegram's pairing code went while the hub still held the home");

    // A successor takes the home: nothing of the hub that ended touches it.
    let successor = claim(&paths).unwrap();
    let successor_nodes = nypi_mesh::owner_socket::bind(&paths.nodes_socket(), "hub for nodes").unwrap();
    write_heartbeat(&paths, &successors_beat()).unwrap();
    std::fs::write(&telegram_code, "654321").unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(std::os::unix::net::UnixStream::connect(paths.hub_socket()).is_ok());
    assert!(std::os::unix::net::UnixStream::connect(paths.nodes_socket()).is_ok());
    assert_eq!(heartbeat(&paths).unwrap().pid, successors_beat().pid);
    assert_eq!(std::fs::read_to_string(&telegram_code).unwrap(), "654321", "the successor's pairing code stays");
    drop((successor, successor_nodes));
}

/// P1-17: a hub's marks are taken away only while each is still that hub's own. A hub that let
/// its sockets go (it crashed, or was slow to clean up) and finds a successor's at the same paths
/// takes none of them away, nor the successor's heartbeat; the successor's own marks still go.
#[tokio::test]
async fn an_earlier_hubs_marks_leave_a_successors_files_alone() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let earlier = claim(&paths).unwrap();
    let earlier_nodes = nypi_mesh::owner_socket::bind(&paths.nodes_socket(), "hub for nodes").unwrap();
    let earlier_marks = Marks {
        paths: paths.clone(),
        hub: OwnSocket::of(&earlier),
        nodes: Some(OwnSocket::of(&earlier_nodes)),
        serving_nodes: None,
        channels: false,
    };
    let mut beat = successors_beat();
    beat.pid = std::process::id();
    write_heartbeat(&paths, &beat).unwrap();
    drop((earlier, earlier_nodes));

    // The successor's bind replaces the dead socket files with its own.
    let successor = claim(&paths).unwrap();
    let successor_nodes = nypi_mesh::owner_socket::bind(&paths.nodes_socket(), "hub for nodes").unwrap();
    write_heartbeat(&paths, &successors_beat()).unwrap();
    earlier_marks.release(None).await;
    assert!(std::os::unix::net::UnixStream::connect(paths.hub_socket()).is_ok(), "the successor's socket stays");
    assert!(std::os::unix::net::UnixStream::connect(paths.nodes_socket()).is_ok(), "and its nodes' socket");
    assert_eq!(heartbeat(&paths).unwrap().pid, successors_beat().pid, "and its heartbeat");

    let successor_marks = Marks {
        paths: paths.clone(),
        hub: OwnSocket::of(&successor),
        nodes: Some(OwnSocket::of(&successor_nodes)),
        serving_nodes: None,
        channels: false,
    };
    assert!(successor_marks.hub.remove() && !paths.hub_socket().exists(), "a hub's own socket goes");
    assert!(successor_marks.nodes.as_ref().unwrap().remove() && !paths.nodes_socket().exists());
}
