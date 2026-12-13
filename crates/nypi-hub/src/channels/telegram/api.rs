//! Telegram's Bot API, as the channel in the daemon (`channels::telegram`) and the notifier use
//! it: the bot token, a small client, the long-poll that turns updates into messages (text, and
//! a photo or a document with or without a caption, decision D141), the bounded download of a
//! file a chat sent, the file of paired chats, and how a chat's approval answer is read. The
//! token is in every address the client asks, so no error it gives names one.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail};
use nypi_ai::auth::lookup_env;
use nypi_core::config::{Paths, Settings};
use nypi_vault::secrets::{Handle, SecretStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Telegram's hard limit is 4096 characters per message.
pub(crate) const MAX_MESSAGE_CHARS: usize = 4000;

/// A recognized approval command, including a reference the channel must reject locally.
pub(crate) enum Answer {
    Submit { approve: bool, id: Option<String>, reason: Option<String> },
    InvalidReference,
}

/// Parse a copied approval reference, a bare answer, or a denial with an explanation.
pub(crate) fn approval_answer(text: &str) -> Option<Answer> {
    let (command, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let approve = match command.to_lowercase().as_str() {
        "/approve" | "/yes" | "/y" => true,
        "/deny" | "/no" | "/n" => false,
        _ => return None,
    };
    let rest = rest.trim();
    let (first, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let word = first.strip_prefix('#').unwrap_or(first);
    let numeric = word.trim_start_matches(['-', '+']);
    let (id, reason) = if let Some(id) = nypi_core::inspector::ApprovalRequest::reference_target(first) {
        if !nypi_core::inspector::ApprovalRequest::is_id(id) {
            return Some(Answer::InvalidReference);
        }
        (Some(id.to_ascii_lowercase()), after.trim())
    } else if !first.is_empty()
        && (approve
            || first.starts_with('#')
            || nypi_core::inspector::ApprovalRequest::is_id(word)
            || !numeric.is_empty() && numeric.bytes().all(|byte| byte.is_ascii_digit()))
    {
        // A legacy number, a malformed reference or a mistyped approval cannot select the oldest question.
        return Some(Answer::InvalidReference);
    } else {
        (None, rest)
    };
    let reason = (!approve && !reason.is_empty()).then(|| reason.to_string());
    Some(Answer::Submit { approve, id, reason })
}

/// A message from a chat: its text (a photo's or a document's caption), and the files it sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    pub chat_id: i64,
    pub from: String,
    pub text: String,
    pub attachments: Vec<TelegramFile>,
}

/// A file a chat sent (decision D141), by Telegram's id: fetched only for a paired chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelegramFile {
    pub file_id: String,
    /// What it is kept as: a document's own name, else one made for a photo.
    pub name: String,
    /// Its size as Telegram states it, when it does.
    pub size: Option<u64>,
}

/// The message an update carries, when it is one the channel reads: text, or a photo (its largest
/// size) or a document, with or without a caption. Anything else (a sticker, a voice note, an
/// edit) is passed over.
pub(crate) fn incoming_of(update: &Value) -> Option<Incoming> {
    let message = &update["message"];
    let chat_id = message["chat"]["id"].as_i64()?;
    let mut attachments = Vec::new();
    // The largest size of a photo: by the bytes Telegram states, else by its pixels.
    let largest = message["photo"].as_array().and_then(|sizes| {
        sizes.iter().max_by_key(|size| {
            let pixels = size["width"].as_u64().unwrap_or(0) * size["height"].as_u64().unwrap_or(0);
            (size["file_size"].as_u64().unwrap_or(0), pixels)
        })
    });
    if let Some(largest) = largest
        && let Some(file_id) = largest["file_id"].as_str()
    {
        let unique = largest["file_unique_id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| update["update_id"].as_i64().unwrap_or(0).to_string());
        attachments.push(TelegramFile {
            file_id: file_id.to_string(),
            name: format!("photo-{unique}.jpg"),
            size: largest["file_size"].as_u64(),
        });
    }
    let document = &message["document"];
    if let Some(file_id) = document["file_id"].as_str() {
        let name = document["file_name"].as_str().filter(|name| !name.trim().is_empty()).unwrap_or("document");
        attachments.push(TelegramFile {
            file_id: file_id.to_string(),
            name: name.to_string(),
            size: document["file_size"].as_u64(),
        });
    }
    let text = message["text"].as_str().or(message["caption"].as_str());
    if text.is_none() && attachments.is_empty() {
        return None;
    }
    let from =
        message["from"]["username"].as_str().or(message["from"]["first_name"].as_str()).unwrap_or_default().to_string();
    Some(Incoming { chat_id, from, text: text.unwrap_or_default().to_string(), attachments })
}

/// Pull the next update only when the channel has finished its previous message. Telegram
/// confirms older updates when it receives the new offset; an unfinished file must stay there.
pub(super) fn incoming(api: TelegramApi) -> impl futures::Stream<Item = Incoming> {
    futures::stream::unfold((api, 0_i64, Vec::<Value>::new().into_iter()), |(api, mut offset, mut batch)| async move {
        loop {
            for update in batch.by_ref() {
                let Some(next) = update["update_id"].as_i64().and_then(|id| id.checked_add(1)) else { continue };
                offset = offset.max(next);
                if let Some(message) = incoming_of(&update) {
                    return Some((message, (api, offset, batch)));
                }
            }
            // One at a time: restarting during a later file cannot replay earlier messages in its batch.
            let poll = api.call(
                "getUpdates",
                json!({ "offset": offset, "limit": 1, "timeout": 50, "allowed_updates": ["message"] }),
            );
            match poll.await {
                Ok(Value::Array(updates)) => {
                    batch = updates.into_iter();
                    continue;
                }
                Ok(_) => eprintln!("telegram: getUpdates returned no update list; retrying in 5s"),
                Err(error) => eprintln!("telegram: getUpdates failed: {error:#}; retrying in 5s"),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
}

/// Minimal Telegram Bot API client.
#[derive(Clone)]
pub struct TelegramApi {
    base: String,
    /// Where the bot's files are fetched from (`<server>/file/bot<token>`).
    files: String,
    client: reqwest::Client,
}

/// The bot's token (decision D91): from the secret store when `channels.telegram.botTokenSecret`
/// names a handle, so the token is sealed on disk and scrubbed from everything NyPi writes;
/// otherwise from `TELEGRAM_BOT_TOKEN` (the process environment or env files). `Err` says why a
/// handle that was named could not be used: the channel then stays off.
pub fn bot_token(paths: &Paths, settings: &Settings) -> Result<Option<String>, String> {
    let named = settings.channels.telegram.bot_token_secret.as_deref().map(str::trim).filter(|h| !h.is_empty());
    let Some(named) = named else { return Ok(lookup_env("TELEGRAM_BOT_TOKEN")) };
    let handle = Handle::parse(named).map_err(|error| format!("channels.telegram.botTokenSecret: {error}"))?;
    let missing = || {
        format!("no secret is stored under {handle} (set one with: nypi secrets set {}/{})", handle.scope, handle.name)
    };
    // Without a store there is nothing to read, and no key to make.
    if !paths.secrets().exists() {
        return Err(missing());
    }
    let store = SecretStore::open(&paths.home).map_err(|error| format!("the secret store: {error:#}"))?;
    match store.get(&handle).map_err(|error| format!("the secret store: {error:#}"))? {
        Some(secret) => Ok(Some(secret.expose().to_string())),
        None => Err(missing()),
    }
}

impl TelegramApi {
    /// The client for the bot the settings name, or None without a token. `NYPI_TELEGRAM_API`
    /// overrides the server.
    pub fn from_settings(paths: &Paths, settings: &Settings) -> Result<Option<Self>, String> {
        let base = std::env::var("NYPI_TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".into());
        Ok(bot_token(paths, settings)?.map(|token| TelegramApi::new(&base, &token)))
    }

    pub fn new(base: &str, token: &str) -> Self {
        let server = base.trim_end_matches('/');
        TelegramApi {
            base: format!("{server}/bot{token}"),
            files: format!("{server}/file/bot{token}"),
            client: reqwest::Client::builder().timeout(Duration::from_secs(90)).build().expect("HTTP client builds"),
        }
    }

    /// Call `method`; returns the `result` field.
    pub async fn call(&self, method: &str, body: Value) -> anyhow::Result<Value> {
        let response =
            self.client.post(format!("{}/{method}", self.base)).json(&body).send().await.map_err(unaddressed)?;
        let value: Value = response.json().await.map_err(unaddressed)?;
        if value["ok"].as_bool() != Some(true) {
            bail!("Telegram {method} failed: {}", value["description"].as_str().unwrap_or("unknown error"));
        }
        Ok(value["result"].clone())
    }

    pub(crate) async fn call_quiet(&self, method: &str, body: Value) {
        let _ = self.call(method, body).await;
    }

    /// Call `method` and hand back Telegram's whole answer, `ok` or not, so the caller can read
    /// `error_code` and `parameters.retry_after`.
    async fn call_answer(&self, method: &str, body: &Value) -> anyhow::Result<Value> {
        let response =
            self.client.post(format!("{}/{method}", self.base)).json(body).send().await.map_err(unaddressed)?;
        response.json().await.map_err(unaddressed)
    }

    /// The bytes of the file a chat sent as `file_id` (decision D141), at most `max_bytes`: refused
    /// when Telegram states more, and cut off once more than that has come, counted as it comes.
    pub async fn download(&self, file_id: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
        let file = self.call("getFile", json!({ "file_id": file_id })).await?;
        let too_large = |size: u64| anyhow!("it is {size} bytes, more than the {max_bytes} an attachment may be");
        if let Some(size) = file["file_size"].as_u64().filter(|size| *size > max_bytes) {
            return Err(too_large(size));
        }
        let path = file["file_path"]
            .as_str()
            .filter(|path| !path.is_empty() && !path.split('/').any(|part| part == ".."))
            .ok_or_else(|| anyhow!("Telegram gave no path for it"))?;
        let mut response = self.client.get(format!("{}/{path}", self.files)).send().await.map_err(unaddressed)?;
        if !response.status().is_success() {
            bail!("Telegram answered the download with {}", response.status());
        }
        if let Some(size) = response.content_length().filter(|size| *size > max_bytes) {
            return Err(too_large(size));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unaddressed)? {
            if bytes.len() as u64 + chunk.len() as u64 > max_bytes {
                bail!("it is more than the {max_bytes} bytes an attachment may be");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Send `text` as one message and return its id, waiting when Telegram asks to (a `429`
    /// with `retry_after`, at most twice and ten seconds each).
    pub async fn send_text_returning_id(&self, chat_id: i64, text: &str) -> anyhow::Result<i64> {
        let body = json!({ "chat_id": chat_id, "text": text });
        for _ in 0..3 {
            let answer = self.call_answer("sendMessage", &body).await?;
            if let Some(wait) = retry_after(&answer) {
                tokio::time::sleep(wait.min(Duration::from_secs(10))).await;
                continue;
            }
            if answer["ok"].as_bool() != Some(true) {
                bail!("Telegram sendMessage failed: {}", answer["description"].as_str().unwrap_or("unknown error"));
            }
            return answer["result"]["message_id"].as_i64().ok_or_else(|| anyhow::anyhow!("no message id"));
        }
        bail!("Telegram kept asking to wait")
    }

    /// Replace the text of a message sent before (decision D101).
    pub async fn edit_text(&self, chat_id: i64, message_id: i64, text: &str) -> anyhow::Result<EditOutcome> {
        let body = json!({ "chat_id": chat_id, "message_id": message_id, "text": text });
        let answer = self.call_answer("editMessageText", &body).await?;
        if let Some(wait) = retry_after(&answer) {
            return Ok(EditOutcome::Wait(wait));
        }
        if answer["ok"].as_bool() == Some(true) {
            return Ok(EditOutcome::Edited);
        }
        let description = answer["description"].as_str().unwrap_or("unknown error");
        if description.contains("message is not modified") {
            return Ok(EditOutcome::Unchanged);
        }
        if description.contains("message to edit not found") {
            return Ok(EditOutcome::Gone);
        }
        bail!("Telegram editMessageText failed: {description}")
    }

    /// Take a message away; false when Telegram would not.
    pub async fn delete_message(&self, chat_id: i64, message_id: i64) -> bool {
        let body = json!({ "chat_id": chat_id, "message_id": message_id });
        self.call_answer("deleteMessage", &body).await.is_ok_and(|answer| answer["ok"] == true)
    }

    /// Send plain text, split into Telegram-sized chunks. Failures are logged, not fatal.
    pub async fn send_text(&self, chat_id: i64, text: &str) {
        if let Err(error) = self.try_send_text(chat_id, text).await {
            eprintln!("telegram: sendMessage failed: {error:#}");
        }
    }

    /// Send, and say whether Telegram took all of it (the outbox counts a delivery only then).
    pub async fn try_send_text(&self, chat_id: i64, text: &str) -> anyhow::Result<()> {
        for chunk in split_message(text, MAX_MESSAGE_CHARS) {
            self.call("sendMessage", json!({ "chat_id": chat_id, "text": chunk })).await?;
        }
        Ok(())
    }
}

/// A client error without the address it was for: the bot's token is in every one.
fn unaddressed(error: reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(error.without_url())
}

/// What became of an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    Edited,
    /// The message already says this.
    Unchanged,
    /// Telegram asked to wait this long first (`429 Too Many Requests`).
    Wait(Duration),
    /// The message is not there any more (the user deleted it).
    Gone,
}

/// How long Telegram asked to wait, when it answered `429 Too Many Requests`.
fn retry_after(answer: &Value) -> Option<Duration> {
    (answer["error_code"] == 429)
        .then(|| Duration::from_secs(answer["parameters"]["retry_after"].as_u64().unwrap_or(1)))
}

/// Split at line boundaries where possible.
fn split_message(text: &str, max: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if current.chars().count() + line.chars().count() > max && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
        }
        if line.chars().count() > max {
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(max) {
                chunks.push(piece.iter().collect());
            }
            continue;
        }
        current.push_str(line);
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push("(empty)".into());
    }
    chunks
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    pub allowed_chat_ids: BTreeSet<i64>,
}

impl Access {
    /// An absent binding file belongs to a new installation. An existing unreadable one needs repair.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Self::parse(&bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(std::io::Error::new(error.kind(), format!("telegram.json could not be read: {}", error.kind())))
            }
        }
    }

    /// A diagnostic can be sent to a chat. It must not echo bytes from the file.
    fn parse(bytes: &[u8]) -> std::io::Result<Self> {
        serde_json::from_slice(bytes).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "telegram.json does not contain a readable paired-chat list",
            )
        })
    }

    /// Add one successfully paired chat to the current file before publishing the resulting access.
    pub(crate) fn pair(path: &Path, chat: i64) -> std::io::Result<Self> {
        nypi_vault::atomic::update(path, true, |before| {
            let mut access = before.as_deref().map(Self::parse).transpose()?.unwrap_or_default();
            access.allowed_chat_ids.insert(chat);
            let bytes = serde_json::to_vec_pretty(&access).map_err(std::io::Error::other)?;
            Ok((Some(bytes), access))
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Decision D136: the paired chats are the user's alone to read, also where an older version
    /// left the file open to others.
    #[test]
    fn the_paired_chats_are_written_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("run/telegram.json");
        let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        Access::pair(&file, 7).unwrap();
        assert_eq!(mode(), 0o600);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        Access::pair(&file, 8).unwrap();
        assert_eq!(mode(), 0o600);
        assert_eq!(Access::load(&file).unwrap().allowed_chat_ids, [7, 8].into());
    }

    /// A corrupt binding is a read error everywhere; an attempted pair keeps its original bytes.
    #[test]
    fn a_damaged_pairing_file_survives_another_pair_attempt() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("telegram.json");
        assert!(Access::load(&file).unwrap().allowed_chat_ids.is_empty());
        for damaged in [&b"{\"allowedChatIds\":[7,8]"[..], br#"{"allowedChatIds":"private-fixture"}"#] {
            std::fs::write(&file, damaged).unwrap();
            let error = Access::load(&file).err().unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert!(!error.to_string().contains("private-fixture"));
            assert!(Access::pair(&file, 9).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), damaged);
        }
    }

    /// Two independent bindings must merge into the same file even when both start together.
    #[test]
    fn concurrent_pairings_keep_both_chats() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("telegram.json");
        let ready = std::sync::Barrier::new(2);
        let pair = |chat| {
            ready.wait();
            Access::pair(&file, chat).unwrap();
        };
        std::thread::scope(|scope| {
            scope.spawn(|| pair(7));
            pair(8);
        });
        assert_eq!(Access::load(&file).unwrap().allowed_chat_ids, [7, 8].into());
    }

    /// Mock Bot API: serves queued updates once and records sent messages. An update with a
    /// trigger is held back until a sent message contains the trigger.
    pub(crate) async fn mock_bot_api(
        updates: Vec<(&'static str, Value)>,
        sent: Arc<Mutex<Vec<(i64, String)>>>,
    ) -> String {
        mock_bot_api_with(updates, sent, Arc::default(), Arc::default()).await
    }

    /// The mock, also recording every call (method and body) in
    /// `calls`, and answering the next call of a method in `limits` with `429` and its
    /// `retry_after` seconds.
    pub(crate) async fn mock_bot_api_with(
        updates: Vec<(&'static str, Value)>,
        sent: Arc<Mutex<Vec<(i64, String)>>>,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        limits: Arc<Mutex<Vec<(&'static str, u64)>>>,
    ) -> String {
        mock_bot_api_files(updates, sent, calls, limits, Files::default()).await
    }

    /// The files the mock serves, by id: the size `getFile` states (None: none), and the bytes its
    /// download path gives.
    pub(crate) type Files = Arc<Mutex<std::collections::HashMap<String, (Option<u64>, Vec<u8>)>>>;

    /// The mock, also answering `getFile` for `files` and serving them at `file/bot<token>/files/<id>`.
    pub(crate) async fn mock_bot_api_files(
        updates: Vec<(&'static str, Value)>,
        sent: Arc<Mutex<Vec<(i64, String)>>>,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        limits: Arc<Mutex<Vec<(&'static str, u64)>>>,
        files: Files,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let updates = Arc::new(Mutex::new(updates));
        let next_id = Arc::new(std::sync::atomic::AtomicI64::new(100));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let updates = updates.clone();
                let sent = sent.clone();
                let (calls, limits, next_id, files) = (calls.clone(), limits.clone(), next_id.clone(), files.clone());
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buffer).to_string();
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let length = head
                                .lines()
                                .find_map(|l| {
                                    l.to_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if body.len() >= length {
                                break (head.to_string(), body.to_string());
                            }
                        }
                    };
                    if let Some(path) = head.split_whitespace().nth(1).filter(|path| path.contains("/file/bot")) {
                        let id = path.rsplit('/').next().unwrap_or_default().to_string();
                        calls.lock().unwrap().push(("download".into(), json!(id)));
                        let bytes = files.lock().unwrap().get(&id).map(|(_, bytes)| bytes.clone()).unwrap_or_default();
                        let head =
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n";
                        // No length is said: the client counts what comes.
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&bytes).await;
                        return;
                    }
                    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let method = head
                        .split_whitespace()
                        .nth(1)
                        .and_then(|path| path.rsplit('/').next())
                        .unwrap_or("")
                        .to_string();
                    calls.lock().unwrap().push((method.clone(), body.clone()));
                    let limited = {
                        let mut limits = limits.lock().unwrap();
                        limits.iter().position(|(limited, _)| *limited == method).map(|at| limits.remove(at).1)
                    };
                    if let Some(seconds) = limited {
                        let payload = json!({ "ok": false, "error_code": 429, "description": "Too Many Requests",
                                              "parameters": { "retry_after": seconds } })
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                            payload.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                        return;
                    }
                    let result = if head.contains("/getMe") {
                        json!({ "username": "test_bot" })
                    } else if head.contains("/getFile") {
                        let id = body["file_id"].as_str().unwrap_or_default().to_string();
                        let file = files.lock().unwrap().get(&id).cloned();
                        match file {
                            Some((stated, _)) => {
                                json!({ "file_id": id, "file_size": stated, "file_path": format!("files/{id}") })
                            }
                            None => {
                                let payload =
                                    json!({ "ok": false, "description": "Bad Request: invalid file_id" }).to_string();
                                let response = format!(
                                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                    payload.len()
                                );
                                let _ = socket.write_all(response.as_bytes()).await;
                                return;
                            }
                        }
                    } else if head.contains("/getUpdates") {
                        let batch: Vec<Value> = {
                            let sent = sent.lock().unwrap();
                            let mut updates = updates.lock().unwrap();
                            // Like the provider, retain an update until a later request confirms its ID.
                            let offset = body["offset"].as_i64().unwrap_or(0);
                            let limit = body["limit"].as_u64().unwrap_or(100) as usize;
                            updates.retain(|(_, update)| update["update_id"].as_i64().is_some_and(|id| id >= offset));
                            updates
                                .iter()
                                .filter(|(trigger, _)| {
                                    trigger.is_empty() || sent.iter().any(|(_, text)| text.contains(trigger))
                                })
                                .take(limit)
                                .map(|(_, update)| update.clone())
                                .collect()
                        };
                        if batch.is_empty() {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                        Value::Array(batch)
                    } else {
                        if head.contains("/sendMessage") {
                            sent.lock().unwrap().push((
                                body["chat_id"].as_i64().unwrap_or(0),
                                body["text"].as_str().unwrap_or_default().to_string(),
                            ));
                            json!({ "message_id": next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed) })
                        } else {
                            json!(true)
                        }
                    };
                    let payload = json!({ "ok": true, "result": result }).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    pub(crate) fn update(id: i64, chat: i64, text: &str) -> Value {
        json!({ "update_id": id, "message": { "chat": { "id": chat }, "from": { "username": "u" }, "text": text } })
    }

    /// A receiver stopped while it is processing a message must see it again on a fresh poll.
    #[tokio::test]
    async fn an_update_is_confirmed_only_when_the_receiver_pulls_again() {
        use futures::StreamExt;
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let updates = vec![("", update(7, 42, "first")), ("", update(8, 42, "second"))];
        let base = mock_bot_api_with(updates, Arc::default(), calls.clone(), Arc::default()).await;
        let api = TelegramApi::new(&base, "test");
        let mut first = Box::pin(incoming(api.clone()));
        assert_eq!(first.next().await.unwrap().text, "first");
        drop(first);
        let mut restarted = Box::pin(incoming(api));
        assert_eq!(restarted.next().await.unwrap().text, "first");
        assert_eq!(restarted.next().await.unwrap().text, "second");
        let offsets: Vec<_> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "getUpdates")
            .map(|(_, body)| (body["offset"].as_i64().unwrap(), body["limit"].as_i64().unwrap()))
            .collect();
        assert_eq!(offsets, [(0, 1), (0, 1), (8, 1)]);
    }

    /// A photo is taken at its largest size, a document by its own name, each with its caption
    /// as the message's words; what is neither text nor a file is passed over (decision D141).
    #[test]
    fn photos_and_documents_are_read_with_their_captions() {
        let photo = json!({ "update_id": 9, "message": { "chat": { "id": 42 }, "from": { "username": "u" },
            "caption": "why is this red?",
            "photo": [
                { "file_id": "small", "file_unique_id": "s1", "file_size": 900, "width": 90, "height": 90 },
                { "file_id": "large", "file_unique_id": "l1", "file_size": 80_000, "width": 1280, "height": 960 },
                { "file_id": "medium", "file_unique_id": "m1", "file_size": 20_000, "width": 320, "height": 240 }
            ] } });
        let read = incoming_of(&photo).unwrap();
        assert_eq!((read.chat_id, read.text.as_str()), (42, "why is this red?"));
        assert_eq!(
            read.attachments,
            [TelegramFile { file_id: "large".into(), name: "photo-l1.jpg".into(), size: Some(80_000) }]
        );
        // Without stated sizes, by pixels; without a unique id, by the update's.
        let bare = json!({ "update_id": 10, "message": { "chat": { "id": 42 }, "photo": [
            { "file_id": "a", "width": 800, "height": 600 }, { "file_id": "b", "width": 90, "height": 90 } ] } });
        let read = incoming_of(&bare).unwrap();
        assert_eq!((read.text.as_str(), read.attachments[0].file_id.as_str()), ("", "a"));
        assert_eq!(read.attachments[0].name, "photo-10.jpg");

        let document = json!({ "update_id": 11, "message": { "chat": { "id": 42 }, "caption": "the log",
            "document": { "file_id": "d1", "file_name": "server.log", "file_size": 2048, "mime_type": "text/html" } } });
        let read = incoming_of(&document).unwrap();
        assert_eq!(read.text, "the log");
        assert_eq!(
            read.attachments,
            [TelegramFile { file_id: "d1".into(), name: "server.log".into(), size: Some(2048) }]
        );
        let unnamed = json!({ "update_id": 12, "message": { "chat": { "id": 42 }, "document": { "file_id": "d2" } } });
        assert_eq!(incoming_of(&unnamed).unwrap().attachments[0].name, "document");

        assert_eq!(incoming_of(&update(13, 42, "hi")).unwrap().attachments, []);
        let sticker = json!({ "update_id": 14, "message": { "chat": { "id": 42 }, "sticker": { "file_id": "x" } } });
        assert!(incoming_of(&sticker).is_none());
    }

    /// A file is fetched within its bound: refused before the download when Telegram states more,
    /// cut off when more comes than was stated, and no error names the address the token is in.
    #[tokio::test]
    async fn a_download_is_bounded() {
        let files: Files = Arc::default();
        files.lock().unwrap().insert("ok".into(), (Some(5), b"hello".to_vec()));
        files.lock().unwrap().insert("big".into(), (Some(10_000), vec![1; 10]));
        files.lock().unwrap().insert("liar".into(), (Some(4), vec![7; 64 * 1024]));
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let base = mock_bot_api_files(vec![], Arc::default(), calls.clone(), Arc::default(), files).await;
        let api = TelegramApi::new(&base, "123:secret-token");
        assert_eq!(api.download("ok", 100).await.unwrap(), b"hello");

        let big = api.download("big", 100).await.unwrap_err().to_string();
        assert!(big.contains("10000 bytes"), "{big}");
        let liar = api.download("liar", 1000).await.unwrap_err().to_string();
        assert!(liar.contains("more than the 1000 bytes"), "{liar}");
        let unknown = format!("{:#}", api.download("nope", 100).await.unwrap_err());
        let downloads: Vec<Value> =
            calls.lock().unwrap().iter().filter(|(method, _)| method == "download").map(|(_, id)| id.clone()).collect();
        assert_eq!(downloads, [json!("ok"), json!("liar")], "the stated size is refused before the download");

        let gone = TelegramApi::new("http://127.0.0.1:9", "123:secret-token");
        let unreachable = format!("{:#}", gone.download("ok", 100).await.unwrap_err());
        for error in [&big, &liar, &unknown, &unreachable] {
            assert!(!error.contains("secret-token"), "{error}");
        }
    }

    #[test]
    fn parses_approval_answers() {
        let parse = |t: &str| match approval_answer(t) {
            Some(Answer::Submit { approve, id, reason }) => Some((approve, id, reason)),
            _ => None,
        };
        assert_eq!(parse("/approve"), Some((true, None, None)));
        assert_eq!(parse("/approve id-0123456789ab"), Some((true, Some("0123456789ab".into()), None)));
        assert_eq!(parse("/deny too risky"), Some((false, None, Some("too risky".into()))));
        assert_eq!(
            parse("/deny #id-0123456789ab not now"),
            Some((false, Some("0123456789ab".into()), Some("not now".into())))
        );
        assert_eq!(parse("/no"), Some((false, None, None)));
        for invalid in [
            "/approve typo",
            "/deny #oops",
            "/deny -3",
            "/approve 3",
            "/deny 2",
            "/approve 18446744073709551616",
            "/deny ##2",
            "/deny id-wrong",
        ] {
            assert!(matches!(approval_answer(invalid), Some(Answer::InvalidReference)), "{invalid}");
        }
        assert!(approval_answer("approve the plan").is_none());
    }

    #[test]
    fn splits_long_messages() {
        let text = format!("{}\n{}", "a".repeat(3000), "b".repeat(3000));
        let chunks = split_message(&text, 4000);
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 4000));
    }

    /// The bot token named by handle is read from the secret store, with no environment
    /// variable (decision D91); a handle that is malformed or holds nothing keeps the channel off.
    #[test]
    fn the_bot_token_is_read_from_the_secret_store_by_handle() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let mut settings = Settings::default();
        settings.channels.telegram.bot_token_secret = Some("cred://channels/telegram".into());
        let missing = bot_token(&paths, &settings).unwrap_err();
        assert!(missing.contains("nypi secrets set channels/telegram"), "{missing}");
        assert!(!paths.secrets_key().exists(), "no key is made while there is no store");

        SecretStore::open(home.path())
            .unwrap()
            .set(&Handle::parse("cred://channels/telegram").unwrap(), "123456:sealed-bot-token")
            .unwrap();
        assert_eq!(bot_token(&paths, &settings).unwrap().as_deref(), Some("123456:sealed-bot-token"));
        let api = TelegramApi::from_settings(&paths, &settings).unwrap().unwrap();
        assert!(api.base.ends_with("/bot123456:sealed-bot-token"));

        settings.channels.telegram.bot_token_secret = Some("not a handle".into());
        assert!(bot_token(&paths, &settings).unwrap_err().contains("botTokenSecret"));
    }
}
