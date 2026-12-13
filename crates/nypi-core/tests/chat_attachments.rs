//! What the user attaches to a message reaches chat and what chat hands on (decision D141), with
//! scripted models: chat's first reply sees an image as an image and a small text file as an
//! excerpt; the next turn sees only the line that names the image; a `[[PRINCIPAL]]` hand-up
//! gives the Principal the same files; and the turn log keeps their names, never their bytes.

#[path = "fixtures/native.rs"]
mod native;

use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{ContentBlock, Context, Message, text_of};
use nypi_core::attachments::{self, UserAttachment};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_vault::vault::Vault;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// A small PNG: its signature, then bytes enough that their base64 is unmistakable.
fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0u8..96).map(|n| n.wrapping_mul(53).wrapping_add(7)));
    bytes
}

fn stored(home: &Path, name: &str, bytes: &[u8]) -> UserAttachment {
    let vault = Vault::open(&home.join("vault")).unwrap();
    attachments::store(&vault, name, bytes).unwrap()
}

fn runtime(home: &Path, work: &Path, worker: &FauxProvider) -> Runtime {
    std::fs::write(home.join("settings.json"), json!({ "sandbox": "off" }).to_string()).unwrap();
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

/// The last user message of a request.
fn latest(ctx: &Context) -> &[ContentBlock] {
    ctx.messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User(user) => Some(user.content.as_slice()),
            _ => None,
        })
        .unwrap_or_default()
}

fn images(blocks: &[ContentBlock]) -> Vec<(String, String)> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image { data, mime_type } => Some((mime_type.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

fn every_image(ctx: &Context) -> usize {
    ctx.messages
        .iter()
        .map(|message| match message {
            Message::User(user) => images(&user.content).len(),
            _ => 0,
        })
        .sum()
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

/// Every file under `root` whose bytes hold `needle`.
fn holding(root: &Path, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if let Ok(bytes) = std::fs::read(&path)
                && String::from_utf8_lossy(&bytes).contains(needle)
            {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

fn turns(home: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(home.join("chat/turns.jsonl")) else { return Vec::new() };
    text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
}

/// Chat's first reply is shown the image and the excerpt; the hand-up it asks for gives the
/// Principal the same files; the next turn sees only the line that names the image; and nothing
/// NyPi keeps holds the image's base64.
#[tokio::test]
async fn chat_sees_what_the_user_attached_and_hands_it_on_by_name() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let shot = stored(home.path(), "shot.png", &png());
    let notes = stored(home.path(), "notes.txt", b"the build broke at step three\n");
    let encoded = base64::engine::general_purpose::STANDARD.encode(png());
    let chat_model = FauxProvider::answering(|ctx| {
        Some(match images(latest(ctx)).is_empty() {
            true => FauxResponse::text("Noted."),
            false => FauxResponse::text("A lighthouse, and a broken build. I'll look into it. [[PRINCIPAL]]"),
        })
    });
    let principal = FauxProvider::answering(|_| Some(FauxResponse::text("Looked.")));
    let worker = FauxProvider::new(vec![]);
    let options = ChatOptions {
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(principal.stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime(home.path(), work.path(), &worker), options);

    chat.say_from_with("What happened here?", None, vec![shot.clone(), notes.clone()]);
    let reply = replied(&mut events).await;
    assert!(!reply.contains("[[PRINCIPAL]]"), "the marker is taken off: {reply}");

    let first = chat_model.requests()[0].clone();
    let said = latest(&first);
    assert_eq!(images(said), vec![("image/png".to_string(), encoded.clone())], "the image as an image");
    let words = text_of(said);
    assert!(words.starts_with("What happened here?"), "{words}");
    assert!(words.contains("vault path attachments/shot.png; on this computer at"), "{words}");
    assert!(words.contains("shot.png (shown below)"), "{words}");
    assert!(words.contains("the build broke at step three"), "the excerpt: {words}");

    until("the Principal was woken", || !principal.requests().is_empty()).await;
    let opened = principal.requests()[0].clone();
    let opening = opened
        .messages
        .iter()
        .find_map(|message| match message {
            Message::User(user) => Some(user.content.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(images(&opening), vec![("image/png".to_string(), encoded.clone())], "handed on");
    let handed = text_of(&opening);
    assert!(handed.contains("attachments/notes.txt"), "{handed}");

    chat.say("And now?");
    assert_eq!(replied(&mut events).await, "Noted.");
    let next = chat_model.requests().last().unwrap().clone();
    assert_eq!(every_image(&next), 0, "the image is shown once, then named: {:?}", next.messages);
    assert!(format!("{:?}", next.messages).contains("shot.png (attachments/shot.png)"), "its line stays");

    until("the turns were logged", || turns(home.path()).len() >= 2).await;
    let logged = turns(home.path());
    let names: Vec<&str> = logged[0]["userAttachments"]
        .as_array()
        .expect("the attachments are named")
        .iter()
        .filter_map(|attached| attached["path"].as_str())
        .collect();
    assert_eq!(names, ["attachments/shot.png", "attachments/notes.txt"]);
    assert_eq!(logged[0]["userText"], "What happened here?");
    assert!(logged[1].get("userAttachments").is_none(), "a turn with none names none");

    until("the Principal's activation settled", || !principal.requests().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let kept = holding(home.path(), &encoded[..64]);
    assert!(kept.is_empty(), "no base64 of the image is kept: {kept:?}");
}

/// A message of attachments alone is taken: the model is shown what was attached, and the turn
/// log keeps the summary the user is shown in place of words.
#[tokio::test]
async fn attachments_alone_are_a_message() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let shot = stored(home.path(), "shot.png", &png());
    let chat_model = FauxProvider::answering(|_| Some(FauxResponse::text("A lighthouse.")));
    let worker = FauxProvider::new(vec![]);
    let options = ChatOptions {
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime(home.path(), work.path(), &worker), options);
    chat.say_from_with("", None, vec![shot]);
    assert_eq!(replied(&mut events).await, "A lighthouse.");
    assert_eq!(images(latest(&chat_model.requests()[0])).len(), 1);
    until("the turn was logged", || !turns(home.path()).is_empty()).await;
    assert_eq!(turns(home.path())[0]["userAttachments"][0]["name"], "shot.png");
}

/// Two valid messages cannot spend each other's attachment allowance, including files-only
/// messages. Both traces settle and the turn log keeps the ninth file in its own turn.
#[tokio::test]
async fn eight_files_then_one_keep_their_turns_and_traces() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let files: Vec<_> = (0..9).map(|n| stored(home.path(), &format!("note-{n}.txt"), b"a note")).collect();
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("Noted.")));
    let options =
        ChatOptions { stream_fn: Some(model.stream_fn()), principal_stream_fn: Some(model.stream_fn()), reads: None };
    let (chat, mut events) = chat::start(runtime(home.path(), work.path(), &model), options);
    let first = chat.say_from_with("", None, files[..8].to_vec());
    let second = chat.say_from_with("", None, files[8..].to_vec());
    assert_ne!(first, second);
    replied(&mut events).await;
    replied(&mut events).await;
    until("both turns recorded", || turns(home.path()).len() == 2).await;
    let recorded = turns(home.path());
    for (turn, id, expected) in [(&recorded[0], first, &files[..8]), (&recorded[1], second, &files[8..])] {
        assert_eq!(turn["turnId"], id);
        assert_eq!(turn["userAttachments"], serde_json::to_value(expected).unwrap());
        assert_eq!(turn["input"], serde_json::json!({ "replyTo": null }));
    }
    until("attachment-only turns settle their queued messages", || !chat.is_busy()).await;
}
