//! The user's private WeChat conversation. Only the QR-confirmed identity can submit an input.
//! The daemon polls one stream. A notice without a fresh reply window stays with the notifier.
mod api;
mod live;
mod media;
pub(crate) use live::{Binder, Live};

/// The stable delivery name persisted in notification receipts.
pub(crate) use nypi_core::outbox::WECHAT as NAME;
mod state;

use crate::daemon::{Port, log};
use crate::records::{FromHub, HubRecord};
use anyhow::{Result, anyhow, ensure};
use chrono::{DateTime, Utc};
use nypi_core::config::{Paths, Settings};
use nypi_hub_proto::ExchangeTracker;
use nypi_vault::secrets::{Secret, SecretStore};
use serde_json::{Value, json};
use state::{Confirmation, State};
use std::io::IsTerminal;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, broadcast};
use tokio_util::sync::CancellationToken;

/// A QR challenge stays with the process doing the polling. Only its printable content
/// crosses the local socket, and neither challenge field implements Debug.
pub(crate) struct Qr {
    client: reqwest::Client,
    ticket: String,
    base: String,
    pub(crate) content: String,
}

impl Qr {
    pub(crate) async fn request() -> Result<Self> {
        Self::at(api::client()?, api::ORIGIN).await
    }

    /// Only the fixed Tencent origin is used in production. Keep the challenge and the status
    /// poll on the same origin unless Tencent returns an allowed regional redirect.
    async fn at(client: reqwest::Client, origin: &str) -> Result<Self> {
        let reply = api::json_response(
            api::post(&client, format!("{origin}/ilink/bot/get_bot_qrcode?bot_type=3"))
                .json(&json!({"local_token_list":[]})),
        )
        .await?;
        Ok(Self {
            ticket: api::field(&reply, "qrcode")?.into(),
            base: origin.into(),
            content: api::field(&reply, "qrcode_img_content")?.into(),
            client,
        })
    }

    pub(crate) async fn confirm(self) -> Result<Confirmation> {
        let mut base = self.base;
        let expires = tokio::time::Instant::now() + Duration::from_secs(480);
        while tokio::time::Instant::now() < expires {
            let request = api::headers(
                self.client.get(format!("{base}/ilink/bot/get_qrcode_status")).query(&[("qrcode", &self.ticket)]),
            );
            let reply = api::json_response(request).await?;
            match api::field(&reply, "status")? {
                "confirmed" => return Confirmation::read(&reply),
                "wait" | "scaned" => tokio::time::sleep(Duration::from_secs(1)).await,
                "scaned_but_redirect" => {
                    base = api::origin(&format!("https://{}", api::field(&reply, "redirect_host")?))?
                }
                "need_verifycode" | "confirmed_but_need_verifycode" => {
                    anyhow::bail!("WeChat requested a PIN in the URL; this binding cannot continue")
                }
                _ => anyhow::bail!("WeChat did not confirm the binding. Run wechat-login to request a fresh QR code."),
            }
        }
        anyhow::bail!("WeChat QR code expired")
    }
}

/// Only one terminal may initiate a binding at a time. Polling the existing account continues.
pub(crate) fn login_lock(paths: &Paths) -> Result<nypi_vault::round_lock::RoundLock> {
    nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/wechat.lock"))
        .ok_or_else(|| anyhow!("another WeChat login is in progress"))
}

fn show_qr(content: &str) -> Result<()> {
    let qr = qrcode::QrCode::new(content.as_bytes())?;
    println!("Scan in WeChat and confirm the binding.\n{}", qr.render::<qrcode::render::unicode::Dense1x2>().build());
    Ok(())
}

/// A supervisor or standalone notifier can use the running daemon's primary channel. A stopped
/// or unresponsive hub declines, so the caller can continue to its own configured fallbacks.
pub(crate) async fn via_hub(paths: &Paths, text: &str) -> bool {
    use tokio::io::{AsyncWriteExt, BufReader};
    let send = async {
        let mut socket = tokio::net::UnixStream::connect(paths.hub_socket()).await.ok()?;
        let request = nypi_hub_proto::Request::new(None, nypi_hub_proto::Command::WechatNotice { text: text.into() });
        socket.write_all(format!("{}\n", serde_json::to_string(&request).ok()?).as_bytes()).await.ok()?;
        let mut lines = nypi_node::lines::Lines::new(BufReader::new(socket), 64 << 10);
        let answer = lines.next_line().await.ok()??;
        let record: HubRecord = serde_json::from_str(&answer).ok()?;
        Some(matches!(record.body, FromHub::WechatDelivery { accepted: true }))
    };
    tokio::time::timeout(Duration::from_secs(10), send).await.ok().flatten().unwrap_or(false)
}

/// Both online and offline binding use the same provider flow and encrypted store.
pub async fn login(paths: &Paths) -> Result<()> {
    use tokio::io::{AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;
    ensure!(std::io::stdout().is_terminal(), "run wechat-login in an interactive terminal on the hub");
    if let Ok(socket) = UnixStream::connect(paths.hub_socket()).await {
        let (read, mut write) = socket.into_split();
        let request = nypi_hub_proto::Request::new(None, nypi_hub_proto::Command::WechatLogin);
        write.write_all(format!("{}\n", serde_json::to_string(&request)?).as_bytes()).await?;
        let mut lines = nypi_node::lines::Lines::new(BufReader::new(read), 64 << 10);
        while let Some(line) = lines.next_line().await? {
            let record: HubRecord =
                serde_json::from_str(&line).map_err(|_| anyhow!("invalid binding response from hub"))?;
            match record.body {
                FromHub::WechatQr { content } => show_qr(&content.0)?,
                FromHub::AdminResult { output, code: 0, .. } => {
                    println!("{output}");
                    return Ok(());
                }
                FromHub::AdminResult { output, .. } | FromHub::HubRefused { reason: output } => {
                    anyhow::bail!("{output}")
                }
                _ => anyhow::bail!("this hub does not support live WeChat binding"),
            }
        }
        anyhow::bail!("the hub closed the binding connection");
    }
    // An offline bind owns the home for its short setup session just as an offline terminal does.
    let _claim = crate::daemon::claim(paths)?;
    let _held = login_lock(paths)?;
    Settings::load(paths, &paths.home)?;
    let qr = Qr::request().await?;
    show_qr(&qr.content)?;
    save_binding(paths, qr.confirm().await?)?;
    println!("WeChat is bound. Start the hub with nypi hub up, then send Lucia a message.");
    Ok(())
}

fn save_binding(paths: &Paths, confirmed: Confirmation) -> Result<()> {
    let enabled = Settings::load(paths, &paths.home)?.channels.wechat.enabled;
    let store = SecretStore::open(&paths.home)?;
    State::bind(paths, &store, confirmed)?;
    if !enabled {
        Settings::save_global(paths, &["channels", "wechat", "enabled"], json!(true))?;
    }
    Ok(())
}

/// Status contains only binding, last owner input and eligibility to attempt a push.
pub fn status(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> std::io::Result<(bool, Option<String>, bool)> {
    let Some(state) = State::load(paths)? else {
        return Ok((false, None, false));
    };
    let polling = state.last_poll.is_some_and(|t| (0..100).contains(&(now - t).num_seconds()));
    Ok((
        state.authorized,
        state.inbound.map(|t| t.to_rfc3339()),
        state.fresh(now) && settings.channels.wechat.enabled && polling && crate::daemon::alive(paths, now),
    ))
}

pub(super) struct Wechat {
    paths: Paths,
    client: reqwest::Client,
    store: SecretStore,
    token: Secret,
    state: Mutex<State>,
    retry: nypi_ai::retry::RetryPolicy,
    stopped: CancellationToken,
}

impl Wechat {
    pub fn open(paths: &Paths, retry: &nypi_ai::retry::RetryPolicy) -> Result<Self> {
        let state = State::load(paths)?.ok_or_else(|| anyhow!("WeChat is not bound"))?;
        ensure!(state.authorized, "WeChat needs a new binding");
        let store = SecretStore::open(&paths.home)?;
        let token = store.get(&state.handle("bot"))?.ok_or_else(|| anyhow!("WeChat token is missing"))?;
        Ok(Self {
            paths: paths.clone(),
            client: api::client()?,
            store,
            token,
            state: Mutex::new(state),
            retry: retry.clone(),
            stopped: CancellationToken::new(),
        })
    }

    /// Bound the send independently of the 35-second long poll so fallback starts promptly.
    async fn send(&self, text: &str) -> Result<bool> {
        if self.stopped.is_cancelled() {
            return Ok(false);
        }
        let (context, owner, base, at) = {
            let s = self.state.lock().await;
            if !s.fresh(Utc::now()) {
                return Ok(false);
            }
            let Some(context) = self.store.get(&s.handle("context"))? else { return Ok(false) };
            (context, s.owner.clone(), s.base.clone(), s.inbound)
        };
        let text = nypi_core::shared::live_scrubber(&self.paths.home).scrub(text);
        let body = api::message(&owner, context.expose(), &text);
        let answer = api::json_response(
            api::call(&self.client, &base, self.token.expose(), "sendmessage", body).timeout(Duration::from_secs(6)),
        )
        .await?;
        let accepted = api::accepted(&answer);
        if !accepted {
            let mut s = self.state.lock().await;
            if s.inbound == at {
                s.context = false;
                s.save(&self.paths)?;
            }
        }
        Ok(accepted)
    }

    /// Preserve a reply or task report the channel could not send. The existing outbox retries it.
    async fn reply(&self, text: &str) {
        if !text.is_empty() && !self.send(text).await.unwrap_or(false) {
            let notice = crate::notify::Notice {
                source: "wechat",
                level: nypi_core::inspector::AlertLevel::Notice,
                text,
                task: None,
                shown_in: None,
            };
            crate::notify::queue(&self.paths, notice);
        }
    }

    /// One long poll, with its own cursor. A negative business result is never an empty page.
    async fn poll(&self) -> Result<Value> {
        let (base, cursor) = {
            let s = self.state.lock().await;
            (s.base.clone(), s.cursor.clone())
        };
        let reply = api::json_response(api::call(
            &self.client,
            &base,
            self.token.expose(),
            "getupdates",
            json!({"get_updates_buf":cursor}),
        ))
        .await?;
        if reply["ret"] == -14 || reply["errcode"] == -14 {
            let mut s = self.state.lock().await;
            s.authorized = false;
            s.save(&self.paths)?;
            anyhow::bail!("WeChat binding expired");
        }
        ensure!(api::valid_updates(&reply), "invalid WeChat update acknowledgement");
        Ok(reply)
    }

    /// Keep the cursor behind all accepted inputs. Foreign messages never update the reply window.
    async fn batch(&self, port: &Port, tracker: &mut ExchangeTracker<()>, batch: Value) -> Result<()> {
        for m in batch["msgs"].as_array().into_iter().flatten() {
            let id = m["message_id"]
                .as_u64()
                .or_else(|| m["seq"].as_u64())
                .map(|id| id.to_string())
                .or_else(|| m["client_id"].as_str().map(str::to_owned));
            {
                let mut s = self.state.lock().await;
                if !s.owns(m) || id.as_ref().is_some_and(|id| s.processed.contains(id)) {
                    continue;
                }
                s.receive(&self.store, m, Utc::now())?;
                s.save(&self.paths)?;
            }
            let mut words = Vec::new();
            let mut files = Vec::new();
            let mut rejected = false;
            let mut media_attempts = 0;
            for item in m["item_list"].as_array().into_iter().flatten() {
                match item["type"].as_u64() {
                    Some(1) => words.extend(item["text_item"]["text"].as_str()),
                    Some(3) => words.extend(item["voice_item"]["text"].as_str()),
                    Some(2 | 4) if media_attempts < nypi_core::attachments::MAX_PER_MESSAGE => {
                        media_attempts += 1;
                        match media::receive(&self.paths, &self.client, item).await {
                            Ok(file) => files.push(file),
                            Err(_) => rejected = true,
                        }
                    }
                    _ => rejected = true,
                }
            }
            if rejected {
                self.reply("微信附件未能接收，请重发图片或文件。").await;
            }
            let text = nypi_core::shared::live_scrubber(&self.paths.home).scrub(&words.join("\n"));
            if !text.trim().is_empty() || !files.is_empty() {
                ensure!(
                    super::prompt(port, tracker, (), &text, &files).await,
                    "hub stopped before handling the WeChat message"
                );
            }
            if let Some(id) = id {
                let mut s = self.state.lock().await;
                s.processed.push_back(id);
                while s.processed.len() > 256 {
                    s.processed.pop_front();
                }
                s.save(&self.paths)?;
            }
        }
        let mut s = self.state.lock().await;
        if let Some(cursor) = batch["get_updates_buf"].as_str().filter(|c| !c.is_empty()) {
            s.cursor = cursor.to_owned();
        }
        s.last_poll = Some(Utc::now());
        s.save(&self.paths)?;
        Ok(())
    }

    /// Keep the poll alive while chat and worker records arrive on a different clock.
    async fn serve(&self, port: Port) -> Result<()> {
        let mut records = port.records();
        let mut tracker = ExchangeTracker::new();
        tracker.greeted(&port.hello());
        let _registration = port.joined(NAME, false);
        let mut attempt = 0;
        loop {
            let poll = self.poll();
            tokio::pin!(poll);
            let batch = loop {
                tokio::select! {
                    result=&mut poll=>break result,
                    record=records.recv()=>match record {
                        Ok(out) if !tracker.observe(&out.record).of.is_empty()=>{
                            for line in lines(&out.record){self.reply(&line).await;}
                        }
                        Ok(_)=>{}
                        Err(broadcast::error::RecvError::Lagged(_))=>{tracker.lagged();self.reply("部分回复请在 NyPi 面板查看。").await;}
                        Err(broadcast::error::RecvError::Closed)=>return Ok(()),
                    }
                }
            };
            match batch {
                Ok(batch) => {
                    self.batch(&port, &mut tracker, batch).await?;
                    attempt = 0;
                }
                Err(error) => {
                    if !self.state.lock().await.authorized {
                        return Err(error);
                    }
                    attempt += 1;
                    let problem = nypi_ai::AssistantMessage {
                        stop_reason: nypi_ai::StopReason::Error,
                        error_message: Some(error.to_string()),
                        ..nypi_ai::AssistantMessage::empty("ilink", "", "")
                    };
                    let Some(delay) = nypi_ai::retry::retry_delay(&problem, attempt, &self.retry) else {
                        return Err(error);
                    };
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
            }
        }
    }
}

/// Only final chat text and reports for the owner's tracked exchange cross this boundary.
fn lines(record: &HubRecord) -> Vec<String> {
    match &record.body {
        FromHub::TaskReport(end) => super::report_lines(end),
        FromHub::AgentSettled(end) if record.lane.is_some() && end.review.is_none() => super::report_lines(end),
        FromHub::ChatSettled(done) => vec![done.reply.clone()],
        FromHub::ChatFailed(_) => crate::records::said_of(record).map(|w| w.sentence()).into_iter().collect(),
        FromHub::Response(r) if !r.success => {
            crate::records::said_of(record).map(|w| w.sentence()).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

#[async_trait::async_trait]
impl super::Channel for Wechat {
    fn name(&self) -> &'static str {
        NAME
    }
    async fn run(self: Arc<Self>, port: Port, shutdown: CancellationToken) {
        let _stopping = self.stopped.clone().drop_guard();
        tokio::select! {
            _=shutdown.cancelled()=>(),
            result = self.serve(port) => if result.is_err() {
                // A broken inbound channel must be visible even when the user is away.
                let text = "WeChat stopped polling. Check the binding and restart the hub.";
                log(text);
                crate::notify::queue(&self.paths, crate::notify::Notice {
                    source: "wechat", level: nypi_core::inspector::AlertLevel::Warning,
                    text, task: None, shown_in: None,
                });
            }
        }
        let mut state = self.state.lock().await;
        state.last_poll = None;
        if state.save(&self.paths).is_err() {
            log("WeChat could not save its last poll status");
        }
    }
    async fn deliver_notice(&self, text: &str) -> bool {
        self.send(text).await.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests;
