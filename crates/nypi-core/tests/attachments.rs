//! What the user attaches reaches the Principal and the tasks it starts (decision D141), with
//! scripted models: NyPi's own Principal sees an image as an image on its opening message and
//! every file by its vault path; a task it starts takes the user's files unless `start_task`
//! names others, each checked against the vault's attachments; the worker sees them on its first
//! request, with their places on this computer; and once the turn is over no base64 of an image
//! is kept anywhere in NyPi's home.

#[path = "fixtures/native.rs"]
mod native;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{ContentBlock, Context, Message, StopReason, text_of};
use nypi_core::attachments::{self, UserAttachment};
use nypi_core::chat::{self, ChatOptions};
use nypi_core::config::Paths;
use nypi_core::principal::Trigger;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_vault::vault::Vault;
use serde_json::{Value, json};

/// A small PNG: its signature, then bytes enough that their base64 is unmistakable.
fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0u8..96).map(|n| n.wrapping_mul(37).wrapping_add(11)));
    bytes
}

fn stored(home: &Path, name: &str, bytes: &[u8]) -> UserAttachment {
    let vault = Vault::open(&home.join("vault")).unwrap();
    attachments::store(&vault, name, bytes).unwrap()
}

fn runtime(home: &Path, work: &Path, worker: &FauxProvider) -> Runtime {
    let settings = json!({ "sandbox": "off", "tasks": { "maxConcurrent": 4 } });
    std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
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

fn options(principal: &FauxProvider) -> ChatOptions {
    ChatOptions {
        stream_fn: Some(FauxProvider::answering(|_| Some(FauxResponse::text("Told."))).stream_fn()),
        principal_stream_fn: Some(principal.stream_fn()),
        reads: None,
    }
}

fn signal(topic: &str) -> Trigger {
    Trigger::user_signal(topic, "normal", format!("User: {topic}"), String::new(), None)
}

fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

/// The first user message of a request: an activation's opening, or a task's brief.
fn opening(ctx: &Context) -> &[ContentBlock] {
    ctx.messages
        .iter()
        .find_map(|message| match message {
            Message::User(user) => Some(user.content.as_slice()),
            _ => None,
        })
        .unwrap_or_default()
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

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(10)).await;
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

/// NyPi's own Principal sees the user's image as an image, by its vault path alone; the task it
/// starts takes the image without naming it, and the worker's first request shows it, with its
/// place on this computer. When the task has settled, nothing NyPi keeps holds the image's base64.
#[tokio::test]
async fn the_principal_sees_the_users_image_and_the_task_it_starts_takes_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let shot = stored(home.path(), "shot.png", &png());
    assert_eq!(shot.mime_type, "image/png");
    let encoded = base64::engine::general_purpose::STANDARD.encode(png());
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: a lighthouse at dusk.")));
    let principal = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Started.")
        } else {
            FauxResponse::tool_call(
                "p1",
                "start_task",
                json!({ "instruction": "Say what the picture shows.", "workspace": false, "review_policy": "direct" }),
            )
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&principal));
    chat.principal().wake(signal("What is in this picture?").with_attachments(vec![shot.clone()])).unwrap();
    until("the worker was asked", || !worker.requests().is_empty()).await;

    let first = principal.requests()[0].clone();
    let opened = opening(&first);
    assert_eq!(images(opened), vec![("image/png".to_string(), encoded.clone())], "the image as an image");
    let words = text_of(opened);
    assert!(words.contains("User: What is in this picture?"), "{words}");
    assert!(words.contains("vault path attachments/shot.png (shown below)"), "{words}");
    assert!(!words.contains("on this computer at"), "the Principal reads through the vault alone: {words}");

    let asked = worker.requests()[0].clone();
    let brief = latest(&asked);
    assert_eq!(images(brief), vec![("image/png".to_string(), encoded.clone())], "the worker sees it too");
    let brief_words = text_of(brief);
    assert!(brief_words.contains("Say what the picture shows."), "{brief_words}");
    assert!(brief_words.contains("attachments/shot.png; on this computer at"), "{brief_words}");

    until("the task was let go", || chat.pool().views().is_empty()).await;
    // Whatever the planes logged by now (sessions, activations, the ledger) is the image's name only.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let kept = holding(home.path(), &encoded[..64]);
    assert!(kept.is_empty(), "no base64 of the image is kept: {kept:?}");
}

/// `start_task` honors a list the Principal names, gives nothing for an empty one, and refuses a
/// path that is not one of the vault's attachments, telling the model why.
#[tokio::test]
async fn start_task_gives_the_files_it_names_and_refuses_a_path_outside_the_attachments() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let shot = stored(home.path(), "shot.png", &png());
    let other = stored(home.path(), "other.txt", b"the build log says: linker failed on arm64\n");
    std::fs::create_dir_all(home.path().join("vault/00-inbox")).unwrap();
    std::fs::write(home.path().join("vault/00-inbox/x.md"), "not an attachment").unwrap();
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Done: read.")));
    let call = |id: &str, arguments: Value| FauxStep::ToolCall { id: id.into(), name: "start_task".into(), arguments };
    let task = |marker: &str, attachments: Value| json!({ "instruction": format!("{marker} check"), "workspace": false, "review_policy": "direct", "attachments": attachments });
    let starts = vec![
        call("s1", task("tampered", json!(["attachments/../00-inbox/x.md"]))),
        call("s2", task("named-file", json!([other.path.clone()]))),
        call("s3", task("none-given", json!([]))),
    ];
    let once = Arc::new(AtomicBool::new(false));
    let principal = FauxProvider::answering(move |ctx| {
        Some(if after_a_tool(ctx) || once.swap(true, Ordering::SeqCst) {
            FauxResponse::text("Started what could be.")
        } else {
            FauxResponse { steps: starts.clone(), stop_reason: StopReason::ToolUse, error: None }
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker);
    let (chat, _events) = chat::start(runtime, options(&principal));
    chat.principal().wake(signal("Look at the log and the picture").with_attachments(vec![shot])).unwrap();
    until("both tasks asked their worker", || worker.requests().len() >= 2).await;
    until("the Principal read the results", || principal.requests().len() >= 2).await;

    let results: Vec<(bool, String)> = principal.requests()[1]
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some((result.is_error, text_of(&result.content))),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results[0].0 && results[0].1.starts_with("attachments: "), "refused: {results:?}");
    assert!(!results[1].0 && !results[2].0, "{results:?}");
    assert!(
        !worker.requests().iter().any(|ctx| text_of(latest(ctx)).contains("tampered check")),
        "a refused task never starts"
    );

    let given = |marker: &str| {
        worker
            .requests()
            .into_iter()
            .find(|ctx| text_of(latest(ctx)).contains(marker))
            .unwrap_or_else(|| panic!("{marker}"))
    };
    let named = given("named-file check");
    let named = latest(&named);
    assert!(images(named).is_empty(), "the image was not named, so not given");
    let words = text_of(named);
    assert!(words.contains("<attached_file name=\"other.txt\" path=\"attachments/other.txt\">"), "{words}");
    assert!(words.contains("linker failed on arm64"), "{words}");
    assert!(!words.contains("shot.png"), "{words}");
    let none = given("none-given check");
    let none = latest(&none);
    assert!(images(none).is_empty());
    assert!(!text_of(none).contains("The user attached these files"), "{}", text_of(none));
}
