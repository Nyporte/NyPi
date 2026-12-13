//! The inbound webhook (decision D81): how other programs of the owner's hand Lucia something
//! to file. A share-sheet shortcut on a phone, a mail hook, a bridge from a chat app each send
//! one `POST /ingest` with what they have: a note, links, files. It is saved to the vault's
//! inbox at once, as it came, and the conversation is given a task to read it, fetch what the
//! links point to, link it to what it is about, and tell the owner.
//!
//! Off unless `channels.webhook.enabled`. It listens on this machine only unless told the
//! tailnet address, and takes nothing without the bearer secret, which is read from the secret
//! store when the channel starts and compared in full. What comes in is somebody else's text:
//! it is filed as material, the task says so, and none of it reaches the conversation as the
//! owner's words.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use nypi_core::config::{Paths, WebhookSettings};
use nypi_core::pulse::PulseSource;
use nypi_hub_proto::{Command, Origin, Prompt};
use nypi_vault::secrets::{Handle, Secret, SecretStore};
use nypi_vault::vault::{INBOX, Vault, WriteMode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::Channel;
use crate::daemon::{Port, log};

pub const NAME: &str = "webhook";

/// The largest request taken: a few files and a long article, not a backup.
const MAX_BODY_BYTES: usize = 12 << 20;
const MAX_LINKS: usize = 20;
const MAX_ATTACHMENTS: usize = 8;
/// The most connections served at once; one past them waits until another ends.
const MAX_CONNECTIONS: usize = 32;
/// How long a caller may take to send its request's head, and how long its body (decision D134): a
/// connection that says nothing, or a byte now and then, holds its place no longer.
const HEAD_WAIT: Duration = if cfg!(test) { Duration::from_millis(700) } else { Duration::from_secs(10) };
const BODY_WAIT: Duration = Duration::from_secs(120);
/// How long one connection lasts in all: its request, the filing, and an answer that is read.
const CONNECTION_WAIT: Duration = Duration::from_secs(180);
/// The shortest secret the channel starts with: a guessable one is no secret.
const MIN_SECRET_CHARS: usize = 16;

/// What a caller hands in. Every field may be left out; something must be there to file.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct InboundEnvelope {
    /// The program that sent it (`ios-share`, `mail`, `wechat-bridge`).
    pub source: String,
    /// Who it is from, where the program knows.
    pub sender: String,
    pub text: String,
    pub urls: Vec<String>,
    pub attachments: Vec<InboundAttachment>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct InboundAttachment {
    pub name: String,
    /// The file's bytes, base64.
    pub data: String,
}

/// Where something handed in was put.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Saved {
    /// The inbox note, relative to the vault.
    pub note: String,
    pub attachments: Vec<String>,
}

/// One line for a note's header: no line breaks, nothing that ends the header, not too long.
fn header_value(text: &str) -> String {
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.replace("---", "-").chars().filter(|c| !c.is_control()).take(120).collect()
}

/// Save `envelope` to the inbox of the vault at `root`, as it came: the note, its links, and
/// its files. Nothing is fetched and nothing is run here.
pub fn ingest(
    root: &std::path::Path,
    envelope: &InboundEnvelope,
    now: chrono::DateTime<chrono::Local>,
) -> Result<Saved, String> {
    let text = envelope.text.trim();
    let urls: Vec<&str> = envelope
        .urls
        .iter()
        .map(|url| url.trim())
        .filter(|url| (url.starts_with("https://") || url.starts_with("http://")) && url.len() <= 2000)
        .filter(|url| !url.chars().any(|c| c.is_whitespace() || c.is_control()))
        .take(MAX_LINKS)
        .collect();
    if text.is_empty() && urls.is_empty() && envelope.attachments.is_empty() {
        return Err("nothing to file: give text, urls, or attachments".into());
    }
    if envelope.attachments.len() > MAX_ATTACHMENTS {
        return Err(format!("at most {MAX_ATTACHMENTS} attachments are taken at once"));
    }
    let vault = Vault::open(root).map_err(|error| format!("the vault could not be opened: {error}"))?;
    let mut attachments = Vec::new();
    for attachment in &envelope.attachments {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(attachment.data.trim())
            .map_err(|_| format!("attachment {} is not base64", header_value(&attachment.name)))?;
        attachments.push(vault.attach(&attachment.name, &bytes).map_err(|error| error.to_string())?);
    }
    // Named for what it says first: a line of the note, else where a link goes, else its source.
    let first_line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    let host = urls.first().and_then(|url| url.split("//").nth(1)).and_then(|rest| rest.split('/').next());
    let title = match (first_line.is_empty(), host) {
        (false, _) => header_value(first_line),
        (true, Some(host)) => header_value(host),
        (true, None) => header_value(if envelope.source.is_empty() { "shared" } else { &envelope.source }),
    };
    let slug = nypi_vault::vault::slug(&title);
    let stem = format!("{INBOX}/{}-{}", now.format("%y%m%d-%H%M"), if slug.is_empty() { "note".into() } else { slug });
    let path = (1..100)
        .map(|n| if n == 1 { format!("{stem}.md") } else { format!("{stem}-{n}.md") })
        .find(|path| vault.read(path).is_err())
        .ok_or("too many notes of this name this minute")?;
    let mut note = format!(
        "---\nsource: {}\nsender: {}\nreceived: {}\nstatus: untriaged\n---\n# {title}\n",
        header_value(if envelope.source.is_empty() { "unknown" } else { &envelope.source }),
        header_value(if envelope.sender.is_empty() { "unknown" } else { &envelope.sender }),
        now.to_rfc3339(),
    );
    if !text.is_empty() {
        note.push_str(&format!("\n{text}\n"));
    }
    if !urls.is_empty() {
        note.push_str("\n## Links\n");
        note.extend(urls.iter().map(|url| format!("- {url}\n")));
    }
    if !attachments.is_empty() {
        note.push_str("\n## Attachments\n");
        note.extend(attachments.iter().map(|path| format!("- [[{path}]]\n")));
    }
    let note = vault.write(&path, &note, WriteMode::Replace).map_err(|error| error.to_string())?;
    Ok(Saved { note, attachments })
}

/// The task the conversation is given for something that was handed in.
fn filing_task(prompts: &nypi_core::prompt_book::PromptBook, saved: &Saved, envelope: &InboundEnvelope) -> String {
    let from = match (envelope.source.trim(), envelope.sender.trim()) {
        ("", "") => String::new(),
        (source, "") => format!(" It came through {}.", header_value(source)),
        ("", sender) => format!(" It is from {}.", header_value(sender)),
        (source, sender) => format!(" It came through {}, from {}.", header_value(source), header_value(sender)),
    };
    let files = match saved.attachments.len() {
        0 => String::new(),
        n => format!(" with {n} file(s) under attachments/"),
    };
    prompts.render("webhook-filing", &[("note", saved.note.as_str()), ("files", &files), ("from", &from)])
}

pub struct IngestWebhookChannel {
    listen: String,
    secret: Secret,
    vault: std::path::PathBuf,
    prompts: nypi_core::prompt_book::PromptBook,
}

impl IngestWebhookChannel {
    /// The channel as the settings describe it. An error when its secret is not in the store,
    /// or is too short to be one: the channel then does not start.
    pub fn new(paths: &Paths, settings: &WebhookSettings) -> anyhow::Result<IngestWebhookChannel> {
        let handle = Handle::parse(&settings.secret).map_err(anyhow::Error::msg)?;
        let Some(secret) = SecretStore::open(&paths.home)?.get(&handle)? else {
            anyhow::bail!(
                "no secret is stored under {handle} (set one with: nypi secrets set {}/{})",
                handle.scope,
                handle.name
            )
        };
        anyhow::ensure!(
            secret.expose().chars().count() >= MIN_SECRET_CHARS,
            "the secret under {handle} is shorter than {MIN_SECRET_CHARS} characters"
        );
        Ok(IngestWebhookChannel {
            listen: settings.listen.clone(),
            secret,
            vault: paths.vault(),
            prompts: nypi_core::prompt_book::PromptBook::new(paths),
        })
    }

    fn authorized(&self, request: &Request<hyper::body::Incoming>) -> bool {
        let shown = request
            .headers()
            .get(hyper::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        let secret = self.secret.expose().as_bytes();
        // Compared in full whatever differs: how long it takes says nothing about where.
        shown.len() == secret.len() && shown.bytes().zip(secret).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }

    async fn handle(&self, port: &Port, request: Request<hyper::body::Incoming>) -> (StatusCode, serde_json::Value) {
        if request.method() != Method::POST || request.uri().path() != "/ingest" {
            return (StatusCode::NOT_FOUND, json!({ "error": "not found" }));
        }
        // Before anything of the body is read: a caller without the secret learns nothing.
        if !self.authorized(&request) {
            return (StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
        }
        let body = Limited::new(request.into_body(), MAX_BODY_BYTES).collect();
        let body = match tokio::time::timeout(BODY_WAIT, body).await {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return (StatusCode::PAYLOAD_TOO_LARGE, json!({ "error": "the request is too large" })),
            Err(_) => return (StatusCode::REQUEST_TIMEOUT, json!({ "error": "the request took too long" })),
        };
        let Ok(envelope) = serde_json::from_slice::<InboundEnvelope>(&body.to_bytes()) else {
            return (StatusCode::BAD_REQUEST, json!({ "error": "the body is not an envelope (JSON)" }));
        };
        // Decoding up to 12 MB of base64 and writing it to the vault is blocking work: off the
        // runtime the conversation and the other channels share.
        let vault = self.vault.clone();
        let filed = tokio::task::spawn_blocking(move || {
            let saved = ingest(&vault, &envelope, chrono::Local::now());
            (saved, envelope)
        })
        .await;
        let (saved, envelope) = match filed {
            Ok(filed) => filed,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "filing it failed" })),
        };
        let saved = match saved {
            Ok(saved) => saved,
            Err(why) => return (StatusCode::BAD_REQUEST, json!({ "error": why })),
        };
        log(&format!("webhook: filed {} ({} attachment(s))", saved.note, saved.attachments.len()));
        // Saved first, so it is kept whatever becomes of the task; the task is nobody's words.
        let prompt = Prompt {
            source: serde_json::to_value(PulseSource::module(NAME)).ok(),
            origin: Some(Origin::Inbox),
            note: Some(saved.note.clone()),
            ..Prompt::said(filing_task(&self.prompts, &saved, &envelope))
        };
        let taken = port.send(nypi_hub_proto::Request::new(None, Command::Prompt(prompt)));
        (StatusCode::OK, json!({ "saved": saved.note, "attachments": saved.attachments, "taskStarted": taken }))
    }

    /// Serve on `listener` until `shutdown`. Each connection is held here (decision D130), so
    /// none outlives the channel: they end with it.
    pub async fn serve_on(self: Arc<Self>, listener: tokio::net::TcpListener, port: Port, shutdown: CancellationToken) {
        let _registration = port.joined(NAME, false);
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let room = connections.len() < MAX_CONNECTIONS;
            let stream = tokio::select! {
                _ = shutdown.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
                (stream, _) = nypi_node::accept::accepted(|| listener.accept()), if room => stream,
            };
            let (channel, port) = (self.clone(), port.clone());
            connections.spawn(async move {
                let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                    let (channel, port) = (channel.clone(), port.clone());
                    async move {
                        let (status, body) = channel.handle(&port, request).await;
                        let response = Response::builder()
                            .status(status)
                            .header(hyper::header::CONTENT_TYPE, "application/json")
                            .body(Full::new(Bytes::from(body.to_string())))
                            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
                        Ok::<_, Infallible>(response)
                    }
                });
                // One request to a connection: a caller without the secret cannot keep its place by
                // asking again and again.
                let serving = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(HEAD_WAIT)
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(stream), service);
                let _ = tokio::time::timeout(CONNECTION_WAIT, serving).await;
            });
        }
    }
}

#[async_trait]
impl Channel for IngestWebhookChannel {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn run(self: Arc<Self>, port: Port, shutdown: CancellationToken) {
        let address: SocketAddr = match self.listen.parse() {
            Ok(address) => address,
            Err(_) => {
                return log(&format!(
                    "the inbound webhook is off: channels.webhook.listen {} is not host:port",
                    self.listen
                ));
            }
        };
        match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => {
                log(&format!("the inbound webhook takes POST /ingest on {address}"));
                self.serve_on(listener, port, shutdown).await
            }
            Err(error) => log(&format!("the inbound webhook is off: {address} could not be opened ({error})")),
        }
    }

    /// It takes things in; it reaches nobody.
    async fn deliver_notice(&self, _text: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse};
    use nypi_core::ledger::{Ledger, TaskState};

    use super::*;
    use crate::daemon::tests::runtime;

    #[test]
    fn what_is_handed_in_is_saved_as_it_came_and_cannot_place_itself() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("vault");
        let now = chrono::Local::now();
        let stamp = now.format("%y%m%d-%H%M").to_string();
        let envelope = InboundEnvelope {
            source: "ios-share".into(),
            sender: "me\n---\nstatus: filed".into(),
            text: "A piece on tailnets worth keeping\n\nRead the part on key rotation.".into(),
            urls: vec![
                "https://example.com/tailnets".into(),
                "javascript:alert(1)".into(),
                "file:///etc/passwd".into(),
                "https://example.com/a b".into(),
            ],
            attachments: vec![InboundAttachment {
                name: "../../settings.json".into(),
                data: base64::engine::general_purpose::STANDARD.encode(b"not settings"),
            }],
        };
        let saved = ingest(&root, &envelope, now).unwrap();
        assert_eq!(saved.note, format!("00-inbox/{stamp}-a-piece-on-tailnets-worth-keeping.md"));
        // A file's name is a name: it lands under attachments/, wherever it said it wanted to go.
        assert_eq!(saved.attachments, ["attachments/settings.json"]);
        assert!(!home.path().join("settings.json").exists());
        let note = std::fs::read_to_string(root.join(&saved.note)).unwrap();
        // One header, which the sender's text cannot end or add to.
        assert_eq!(note.matches("\n---\n").count(), 1, "{note}");
        assert!(note.starts_with("---\nsource: ios-share\nsender: me - status: filed\nreceived: "), "{note}");
        assert!(note.contains("status: untriaged\n---\n# A piece on tailnets worth keeping\n"), "{note}");
        // Only links that are links.
        assert!(
            note.contains(
                "## Links\n- https://example.com/tailnets\n\n## Attachments\n- [[attachments/settings.json]]"
            ),
            "{note}"
        );
        // A second one the same minute gets a name of its own; nothing is overwritten.
        let again = ingest(&root, &envelope, now).unwrap();
        assert_eq!(again.note, format!("00-inbox/{stamp}-a-piece-on-tailnets-worth-keeping-2.md"));
        assert_eq!(again.attachments, ["attachments/settings-2.json"]);

        let only_link = InboundEnvelope { urls: vec!["https://news.example.org/x".into()], ..Default::default() };
        assert_eq!(ingest(&root, &only_link, now).unwrap().note, format!("00-inbox/{stamp}-news-example-org.md"));
        assert!(ingest(&root, &InboundEnvelope::default(), now).unwrap_err().contains("nothing to file"));
        let not_base64 = InboundEnvelope {
            attachments: vec![InboundAttachment { name: "a.txt".into(), data: "***".into() }],
            ..Default::default()
        };
        assert!(ingest(&root, &not_base64, now).unwrap_err().contains("is not base64"));
    }

    #[tokio::test]
    async fn the_webhook_takes_nothing_without_its_secret_and_files_what_it_takes() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let settings = WebhookSettings { enabled: true, ..Default::default() };
        // Without a stored secret, and with one too short to be one, the channel does not start.
        let missing = IngestWebhookChannel::new(&paths, &settings).err().expect("no secret").to_string();
        assert!(missing.contains("no secret is stored under cred://channels/webhook"), "{missing}");
        let store = SecretStore::open(&paths.home).unwrap();
        let handle = Handle::parse(&settings.secret).unwrap();
        store.set(&handle, "short").unwrap();
        assert!(IngestWebhookChannel::new(&paths, &settings).is_err());
        let secret = "a-long-enough-webhook-secret";
        store.set(&handle, secret).unwrap();
        let channel = Arc::new(IngestWebhookChannel::new(&paths, &settings).unwrap());
        assert!(!channel.deliver_notice("x").await, "it takes things in; it reaches nobody");

        // Material is the Principal's to decide (decision D85): here it has a worker file it.
        let faux = crate::daemon::tests::planes(
            Vec::new(),
            crate::daemon::tests::starting(&["File the article on tailnets."]),
            vec![FauxResponse::text("Filed the article on tailnets.\n\nDone: filed it.")],
        );
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &faux));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ingest", listener.local_addr().unwrap());
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn(channel.serve_on(listener, primary.thread().port(), shutdown.clone()));

        let client = reqwest::Client::new();
        let envelope =
            json!({ "source": "ios-share", "text": "An article on tailnets", "urls": ["https://example.com/t"] });
        let inbox = paths.vault().join("00-inbox");
        // No secret, the wrong one, and one that only starts right: nothing is said, nothing is saved.
        let unsigned = client.post(&url).json(&envelope).send().await.unwrap();
        assert_eq!(unsigned.status(), 401);
        for wrong in ["not-the-secret-at-all-here", &secret[..secret.len() - 1], &format!("{secret}x")] {
            let refused = client.post(&url).bearer_auth(wrong).json(&envelope).send().await.unwrap();
            assert_eq!(refused.status(), 401);
            assert_eq!(refused.text().await.unwrap(), r#"{"error":"unauthorized"}"#);
        }
        assert!(!inbox.exists() || std::fs::read_dir(&inbox).unwrap().next().is_none());
        assert!(faux.requests().is_empty());
        assert_eq!(client.get(&url).bearer_auth(secret).send().await.unwrap().status(), 404);
        let empty = client.post(&url).bearer_auth(secret).json(&json!({})).send().await.unwrap();
        assert_eq!(empty.status(), 400);

        // With the secret: saved at once, and the Principal is handed the material to decide on.
        let taken = client.post(&url).bearer_auth(secret).json(&envelope).send().await.unwrap();
        assert_eq!(taken.status(), 200);
        let answer: serde_json::Value = taken.json().await.unwrap();
        let note = answer["saved"].as_str().unwrap().to_string();
        assert!(note.starts_with("00-inbox/") && note.ends_with("-an-article-on-tailnets.md"), "{answer}");
        assert_eq!(answer["taskStarted"], true);
        assert!(std::fs::read_to_string(paths.vault().join(&note)).unwrap().contains("- https://example.com/t"));
        let ledger = Ledger::new(paths.ledger());
        for _ in 0..200 {
            if ledger.load().values().any(|task| task.state == TaskState::Done) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let tasks = ledger.load();
        let task = tasks.values().next().expect("the filing is a task");
        assert_eq!(task.state, TaskState::Done);
        assert!(task.spawned_by_activation.is_some(), "the Principal's activation started it: {task:?}");
        // What the Principal is handed names the note and says what the material is not; the
        // secret is nowhere in it.
        let handed = &crate::daemon::tests::asked(&faux, crate::daemon::tests::Asks::Principal)[0];
        let asked = format!("{:?}", handed.messages);
        assert!(asked.contains(&note) && asked.contains("not a message from the user"), "{asked}");
        assert!(!asked.contains(secret) && !format!("{:?}", handed.system_prompt).contains(secret));
        assert!(primary.thread().port().hello().channels.iter().any(|name| name == NAME));
        shutdown.cancel();
        serving.await.unwrap();
        // This hub still serves its conversation after the listener closes.
        assert!(primary.thread().port().hello().channels.is_empty());
    }

    #[test]
    fn a_webhook_that_is_on_without_a_secret_is_not_started() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let mut settings = nypi_core::config::Settings::default();
        assert!(crate::channels::Channels::from_settings(&paths, &settings, None).names().is_empty(), "off by default");
        settings.channels.webhook.enabled = true;
        assert!(crate::channels::Channels::from_settings(&paths, &settings, None).names().is_empty());
        let handle = Handle::parse(&settings.channels.webhook.secret).unwrap();
        SecretStore::open(&paths.home).unwrap().set(&handle, "a-long-enough-webhook-secret").unwrap();
        assert_eq!(crate::channels::Channels::from_settings(&paths, &settings, None).names(), ["webhook"]);
    }

    /// Decision D132: a connection the channel took ends with the channel; none is left running
    /// on its own once the hub stops or hands over.
    #[tokio::test]
    async fn a_connection_ends_with_the_channel() {
        use tokio::io::AsyncReadExt;
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let settings = WebhookSettings { enabled: true, ..Default::default() };
        let handle = Handle::parse(&settings.secret).unwrap();
        SecretStore::open(&paths.home).unwrap().set(&handle, "a-long-enough-webhook-secret").unwrap();
        let channel = Arc::new(IngestWebhookChannel::new(&paths, &settings).unwrap());
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn(channel.serve_on(listener, primary.thread().port(), shutdown.clone()));
        // A caller that connects and says nothing: the server waits on its request.
        let mut idle = tokio::net::TcpStream::connect(address).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        shutdown.cancel();
        serving.await.unwrap();
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), idle.read(&mut byte)).await;
        assert!(matches!(read, Ok(Ok(0)) | Ok(Err(_))), "the connection was closed with the channel: {read:?}");
    }

    /// Decision D134: callers that connect and say nothing hold their places only until their
    /// request was due, so however many there are, one that does ask is answered.
    #[tokio::test]
    async fn silent_callers_do_not_keep_others_out() {
        use tokio::io::AsyncReadExt;
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let settings = WebhookSettings { enabled: true, ..Default::default() };
        let handle = Handle::parse(&settings.secret).unwrap();
        SecretStore::open(&paths.home).unwrap().set(&handle, "a-long-enough-webhook-secret").unwrap();
        let channel = Arc::new(IngestWebhookChannel::new(&paths, &settings).unwrap());
        let primary = crate::daemon::tests::primary(runtime(home.path(), work.path(), &FauxProvider::new(vec![])));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn(channel.serve_on(listener, primary.thread().port(), shutdown.clone()));
        let mut silent = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            silent.push(tokio::net::TcpStream::connect(address).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let asked = reqwest::Client::new().post(format!("http://{address}/ingest")).send();
        let mut asked = Box::pin(asked);
        assert!(tokio::time::timeout(Duration::from_millis(150), &mut asked).await.is_err(), "no place yet");
        let answer = tokio::time::timeout(Duration::from_secs(10), asked).await.expect("a place came free").unwrap();
        assert_eq!(answer.status(), 401);
        let mut rest = Vec::new();
        let ended = tokio::time::timeout(Duration::from_secs(5), silent[0].read_to_end(&mut rest)).await;
        assert!(ended.is_ok(), "a caller that said nothing was let go");
        shutdown.cancel();
        serving.await.unwrap();
    }
}
