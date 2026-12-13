//! Secrets kept out at the runtime's choke points, through the whole runtime with the faux
//! provider and a local HTTP server: every tool's result is scrubbed (a file read, the shell, a
//! request that named no credential), the session file and the audit log hold no secret, a
//! secret that JSON text would escape included, and the tools that write what a later prompt
//! reads (memory, the self prompt, goals) or send it on (`http_request`) refuse a raw one.

#[path = "fixtures/native.rs"]
mod native;

use std::convert::Infallible;
use std::net::SocketAddr;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Message, text_of};
use nypi_core::config::Paths;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_vault::secrets::{Handle, SecretStore};
use serde_json::json;
use tokio::sync::mpsc;

/// A secret with a newline, a quote, and a backslash: escaped in JSON text.
const PEM: &str = "-----BEGIN KEY-----\nQx7\"Zr8\\Wv5\nKp3Lm2Nb4\n-----END KEY-----";
const TOKEN: &str = "tok-4f9a-very-secret";
/// What prose says before a real token, which must not hide it.
const BEARER_AFTER_PROSE: &str =
    "We send it as a bearer token, as before.\nAuthorization: Bearer abcdef0123456789abcdef0123";

/// A server whose every answer holds the secret, as a debugging page might.
async fn leaking_server() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let service = service_fn(|_: Request<hyper::body::Incoming>| async move {
                    let body = format!("config:\n{PEM}\ntoken={TOKEN}\n");
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
                });
                let _ =
                    hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
            });
        }
    });
    address
}

fn tool_results(messages: &[Message]) -> Vec<(String, bool)> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((text_of(&r.content), r.is_error)),
            _ => None,
        })
        .collect()
}

fn holds_secret(text: &str) -> bool {
    text.contains("Qx7") || text.contains("Kp3") || text.contains(TOKEN)
}

#[tokio::test]
async fn secrets_are_kept_out_of_results_the_session_and_the_audit_log() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store = SecretStore::open(home.path()).unwrap();
    store.set(&Handle::parse("tls/key").unwrap(), PEM).unwrap();
    store.set(&Handle::parse("api/main").unwrap(), TOKEN).unwrap();
    std::fs::write(home.path().join("settings.json"), json!({ "sandbox": "off" }).to_string()).unwrap();
    std::fs::write(work.path().join("notes.txt"), format!("the key:\n{PEM}\n")).unwrap();
    let server = leaking_server().await;
    let key = "sk-live-9aF3kLmN0pQrStUvWx";
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("r1", "read", json!({ "path": "notes.txt" })),
        FauxResponse::tool_call("b1", "bash", json!({ "command": "cat notes.txt" })),
        FauxResponse::tool_call("h1", "http_request", json!({ "url": format!("http://{server}/config") })),
        FauxResponse::tool_call("h2", "http_request", json!({ "url": format!("http://{server}/q?api_key={key}") })),
        FauxResponse::tool_call(
            "h3",
            "http_request",
            json!({ "url": format!("http://{server}/post"), "method": "POST", "body": BEARER_AFTER_PROSE }),
        ),
        FauxResponse::tool_call("m1", "memory", json!({ "action": "remember", "text": BEARER_AFTER_PROSE })),
        FauxResponse::tool_call("s1", "self_prompt", json!({ "action": "append", "text": format!("Use {key}.") })),
        FauxResponse::tool_call("g1", "goals", json!({ "action": "add", "text": format!("Rotate {key}") })),
        FauxResponse::text("Done: looked."),
    ]);
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(Paths { home: home.path().to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt(&format!("Look at my notes. The token is {TOKEN}."), &tx).await.unwrap();
    let results = tool_results(&outcome.new_messages);
    assert_eq!(results.len(), 8, "{results:?}");

    // What the read, the shell, and an unauthenticated request bring back is scrubbed.
    for (text, is_error) in &results[..3] {
        assert!(!is_error && !holds_secret(text), "{results:?}");
        assert!(text.contains("[REDACTED:cred://tls/key]"), "{results:?}");
    }
    assert!(results[2].0.contains("[REDACTED:cred://api/main]"), "{results:?}");
    // A raw secret is refused where a call or a store would keep it, a bearer token after prose
    // that mentions one too.
    for (text, is_error) in &results[3..] {
        assert!(*is_error && text.contains("looks like it holds"), "{results:?}");
        assert!(!text.contains(key) && !text.contains("abcdef0123456789abcdef0123"), "{results:?}");
    }
    assert!(results[3].0.contains("cred://") && results[5].0.contains("cred://"), "{results:?}");
    assert!(results[4].0.contains("bearer token") && results[5].0.contains("bearer token"), "{results:?}");

    let session = std::fs::read_to_string(runtime.session_path()).unwrap();
    assert!(!holds_secret(&session), "{session}");
    assert!(session.contains("[REDACTED:cred://api/main]"), "the user's words are kept, scrubbed");
    for file in std::fs::read_dir(Paths { home: home.path().to_path_buf() }.audit()).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!holds_secret(&text), "{text}");
    }
    assert!(!std::fs::read_to_string(home.path().join("goals.md")).unwrap_or_default().contains(key));
}

fn runtime_at(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    native::enable(home, &["tasks"]);
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap()
}

/// A home whose secret store holds `PEM` and `TOKEN`, and a work folder beside it.
fn home_with_secrets() -> (tempfile::TempDir, tempfile::TempDir) {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store = SecretStore::open(home.path()).unwrap();
    store.set(&Handle::parse("tls/key").unwrap(), PEM).unwrap();
    store.set(&Handle::parse("api/main").unwrap(), TOKEN).unwrap();
    std::fs::write(home.path().join("settings.json"), json!({ "sandbox": "off" }).to_string()).unwrap();
    (home, work)
}

/// The user's own `!command` (decision D133): what it printed is scrubbed before it joins the
/// model's context, and it is not given the keys NyPi was started with.
#[tokio::test]
async fn the_users_own_shell_output_is_scrubbed_before_the_model_reads_it() {
    let (home, work) = home_with_secrets();
    std::fs::write(work.path().join("notes.txt"), format!("the key:\n{PEM}\ntoken {TOKEN}\n")).unwrap();
    let faux = FauxProvider::new(vec![]);
    let mut runtime = runtime_at(home.path(), work.path(), &faux);
    let run =
        runtime.run_user_bash(&format!("cat notes.txt # {TOKEN}"), false, None, Default::default()).await.unwrap();
    assert!(run.output.contains("[REDACTED:cred://tls/key]") && !holds_secret(&run.output), "{}", run.output);
    let context = format!("{:?}", runtime.agent.messages);
    assert!(context.contains("[REDACTED:cred://api/main]") && !holds_secret(&context), "{context}");
}

/// A task's `brief.md` carries the conversation as it was said: the secrets in it are taken out
/// before it is a note (decision D133).
#[tokio::test]
async fn a_tasks_brief_is_written_without_the_secrets_the_user_said() {
    let (home, work) = home_with_secrets();
    let faux = FauxProvider::answering(|_| Some(FauxResponse::text("Done: done.")));
    let runtime = runtime_at(home.path(), work.path(), &faux);
    let vault = runtime.vault().cloned();
    let (worker, _events) = nypi_core::worker::spawn(runtime);
    let pool = nypi_core::task_pool::TaskPool::new(worker, 2, vault);
    let brief = nypi_core::task_pool::TaskBrief {
        instruction: format!("Sign in with {TOKEN}"),
        conversation: Some(format!("User: the key is {PEM}")),
        workspace: Some(true),
        ..Default::default()
    };
    pool.start(brief, nypi_core::pulse::PulseSource::module("test"), None).await.unwrap();
    let workspaces = home.path().join("vault/10-workspaces");
    let made = std::fs::read_dir(&workspaces).unwrap().next().unwrap().unwrap().path();
    let text = std::fs::read_to_string(made.join("brief.md")).unwrap();
    assert!(text.contains("Sign in with [REDACTED:cred://api/main]") && !holds_secret(&text), "{text}");
    assert!(text.contains("the key is [REDACTED:cred://tls/key]"), "{text}");
    pool.cancel_all();
}

/// A look back (decision D133): its prompt holds no secret, not even the part a cut would have
/// left, and neither do the self-prompt and the journal it writes, which are the user's alone.
#[tokio::test]
async fn a_reflection_neither_reads_nor_writes_a_secret() {
    use nypi_core::reflection::{Reflection, RunReview, SkillProposal, apply, build_prompt};
    let (home, _work) = home_with_secrets();
    let paths = Paths { home: home.path().to_path_buf() };
    let scrubber = nypi_core::shared::live_scrubber(&paths.home);
    let task = nypi_core::ledger::TaskId("t-1".into());
    let status = nypi_core::status::RunStatus {
        kind: nypi_core::status::StatusKind::Done,
        text: format!("used {TOKEN}"),
        synthesized: false,
    };
    // The message is cut at 300 characters, in the middle of the token.
    let messages = [Message::user_text(format!("{}{TOKEN} and {PEM}", "x".repeat(290)))];
    let goal = format!("rotate {PEM}");
    let review = RunReview { task: &task, goal: &goal, status: &status, answer: TOKEN, messages: &messages };
    let prompt = build_prompt(&review, &format!("The token is {TOKEN}."), "Look back.", &scrubber);
    assert!(!holds_secret(&prompt) && !prompt.contains("tok-4f9a"), "{prompt}");
    let reflection = Reflection {
        lessons: vec![format!("The key is {PEM}")],
        skill_proposals: vec![SkillProposal { skill: "keys".into(), proposal: format!("Keep {TOKEN}") }],
    };
    let applied = apply(&paths, "Lucia", &task, &goal, &reflection).await.unwrap();
    use std::os::unix::fs::PermissionsExt;
    for file in [paths.self_prompt("Lucia"), applied.journal.unwrap()] {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("[REDACTED:cred://tls/key]") && !holds_secret(&text), "{text}");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "{}", file.display());
    }
}
