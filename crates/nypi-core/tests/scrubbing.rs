//! Secrets kept out at the runtime's choke points, through the whole runtime with the faux
//! provider and a local HTTP server: every tool's result is scrubbed (a file read, the shell, a
//! request that named no credential), the session file and the audit log hold no secret, a
//! secret that JSON text would escape included, and the tools that write what a later prompt
//! reads (memory, the self prompt, goals) or send it on (`http_request`) refuse a raw one.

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
