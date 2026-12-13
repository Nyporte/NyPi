//! Proactive reports (principles A3, B6): run results, stalls, unanswered approvals, and watchdog
//! alerts reach the user out of band, so someone who walked away from the terminal still hears
//! about them. Ordinary outlets receive each notice: paired Telegram chats (send-only, so
//! it works beside a running bridge), desktop notifications, webhooks, and commands such as
//! sendmail (`notify.channels`). What nobody is watching goes through the outbox first (`post`,
//! decision D57): it is recorded before it is sent, sent again when no channel took it, and shown
//! by the next front end the user opens. On macOS a desktop notice goes to NyPi.app when it is
//! installed (decision D103), so it carries the app's name and icon; `osascript` is left for a
//! machine with no app bundle, and for an app that does not take the notice (decision D136).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nypi_agent::AgentEvent;
use nypi_core::config::{NotifyChannel, Paths, Settings, WebhookFormat, expand_secrets};
use nypi_core::inspector::AlertLevel;
use nypi_core::ledger::TaskId;
use nypi_core::outbox::{Outbox, PushReceipt};
use nypi_core::runtime::{RunOutcome, Runtime, RuntimeEvent};
use nypi_core::status::StatusKind;
use nypi_vault::secrets::{Handle, SecretStore};
use serde_json::{Value, json};

use crate::channels::Channels;
use crate::channels::telegram::api::{Access, TelegramApi};
use crate::records::{HubRecord, agent_event};

/// Construct the provider's HTTP body without putting message content into the URL.
fn webhook_request(
    client: &reqwest::Client,
    url: &str,
    format: WebhookFormat,
    title: &str,
    text: &str,
) -> reqwest::RequestBuilder {
    match format {
        WebhookFormat::Wecom => {
            // WeCom accepts at most 2048 UTF-8 bytes. The outbox retains the complete notice.
            let mut content = format!("{title}\n{text}");
            if content.len() > 2048 {
                let tail = "…（全文见 NyPi 发件箱）";
                content.truncate(content.floor_char_boundary(2048 - tail.len()));
                content.push_str(tail);
            }
            client.post(url).json(&json!({"msgtype":"text","text":{"content":content}}))
        }
        WebhookFormat::Serverchan => client.post(url).form(&[("title", "NyPi"), ("desp", text)]),
        WebhookFormat::Slack => client.post(url).json(&json!({ "text": format!("*{title}*\n{text}") })),
        WebhookFormat::Discord => client.post(url).json(&json!({ "content": format!("**{title}**\n{text}") })),
        WebhookFormat::Json => client.post(url).json(&json!({ "title": title, "text": text, "source": "nypi" })),
        WebhookFormat::Text => client.post(url).header("Title", title).body(text.to_string()),
    }
}

/// Fallbacks store only handles. Their fixed HTTPS destinations are constructed at dispatch and
/// never formatted into a diagnostic, even if the service echoes its request in an error.
struct WechatFallback {
    format: WebhookFormat,
    key: Option<Handle>,
}

impl WechatFallback {
    fn configured(settings: &Settings) -> Vec<Self> {
        settings
            .notify
            .channels
            .iter()
            .filter_map(|channel| {
                let NotifyChannel::Webhook { url, format, headers, key_secret } = channel else { return None };
                if !matches!(format, WebhookFormat::Wecom | WebhookFormat::Serverchan) {
                    return None;
                }
                let key = key_secret
                    .as_deref()
                    .filter(|name| name.starts_with("cred://") && url.is_empty() && headers.is_empty())
                    .and_then(|name| Handle::parse(name).ok());
                Some(Self { format: *format, key })
            })
            .collect()
    }

    fn name(&self) -> &'static str {
        if self.format == WebhookFormat::Wecom { "WeCom" } else { "ServerChan" }
    }

    /// Restrict the key to one opaque provider identifier, including on ServerChan's URL path.
    fn request(
        &self,
        client: &reqwest::Client,
        home: &Path,
        title: &str,
        text: &str,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let handle =
            self.key.as_ref().ok_or_else(|| anyhow::anyhow!("configure only a cred:// keySecret for this webhook"))?;
        let key = SecretStore::open(home)
            .and_then(|store| store.get(handle))
            .map_err(|_| anyhow::anyhow!("cannot read the webhook key"))?
            .ok_or_else(|| anyhow::anyhow!("webhook key is missing"))?;
        let key = key.expose();
        anyhow::ensure!(
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid webhook key"
        );
        let url = if self.format == WebhookFormat::Wecom {
            format!("https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key={key}")
        } else {
            format!("https://sctapi.ftqq.com/{key}.send")
        };
        Ok(webhook_request(client, &url, self.format, title, text))
    }

    /// Discard all provider prose and transport details including headers, reasons and request URLs.
    async fn receipt(format: WebhookFormat, response: reqwest::Response) -> anyhow::Result<()> {
        anyhow::ensure!(response.status().is_success(), "webhook returned HTTP {}", response.status().as_u16());
        let (bytes, over) = nypi_core::tools::body::read_limited(response, 16 << 10)
            .await
            .map_err(|_| anyhow::anyhow!("webhook response failed"))?;
        anyhow::ensure!(!over && webhook_accepted(format, &bytes), "webhook did not accept the notice");
        Ok(())
    }
}

/// Both providers can reject a message in an HTTP 200 response.
fn webhook_accepted(format: WebhookFormat, bytes: &[u8]) -> bool {
    let field = match format {
        WebhookFormat::Wecom => "errcode",
        WebhookFormat::Serverchan => "code",
        _ => return false,
    };
    serde_json::from_slice::<Value>(bytes).ok().and_then(|v| v[field].as_i64()) == Some(0)
}

/// How often front ends check for stalls.
pub const STALL_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// Desktop notifications show a line or two; the rest is in the other channels.
const DESKTOP_CHARS: usize = 240;
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

enum Channel {
    /// Send-only, for a process that runs no Telegram channel of its own: the chats are read
    /// from the paired file at each notice, so one paired later is reached too.
    Telegram {
        api: TelegramApi,
        access: PathBuf,
    },
    Desktop,
    /// The URL may hold a secret; it is never printed, only its host.
    Webhook {
        url: String,
        format: WebhookFormat,
        headers: BTreeMap<String, String>,
    },
    Command {
        command: Vec<String>,
        stdin: Option<String>,
    },
}

impl Channel {
    fn describe(&self) -> String {
        match self {
            Channel::Telegram { access, .. } => match Access::load(access) {
                Ok(current) => format!("Telegram ({} paired chat(s))", current.allowed_chat_ids.len()),
                Err(error) => format!("Telegram: {error}"),
            },
            Channel::Desktop => "desktop notification".into(),
            Channel::Webhook { url, format, .. } => {
                let parsed = reqwest::Url::parse(url).ok();
                let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("?");
                format!("webhook to {host} ({format:?})")
            }
            Channel::Command { command, .. } => format!("command {}", command.first().cloned().unwrap_or_default()),
        }
    }
}

/// The channels a hub runs (decision D83), which every notice of the hub is offered first. The
/// hub makes one and hands it to every notifier it makes (decision D128); a process that runs
/// no channel has an empty one.
#[derive(Clone, Default)]
pub struct Outlets(std::sync::Arc<std::sync::Mutex<Option<Channels>>>);

impl Outlets {
    /// These are the channels from now on.
    pub fn set(&self, channels: Channels) {
        *self.0.lock().unwrap() = Some(channels);
    }

    /// No channel runs any more (the hub stopped).
    pub fn clear(&self) {
        self.0.lock().unwrap().take();
    }

    fn current(&self) -> Option<Channels> {
        self.0.lock().unwrap().clone()
    }

    /// Whether a channel named `name` carries notices here.
    fn carries(&self, name: &str) -> bool {
        self.current().is_some_and(|channels| channels.names().contains(&name))
    }

    /// Offer `text` to the channels: those that took it.
    async fn deliver(&self, text: &str, wechat_only: bool) -> Sent {
        let mut sent = Sent::default();
        if let Some(channels) = self.current() {
            let accepted = channels.deliver_notice(text, wechat_only).await;
            if accepted.contains(&crate::channels::wechat::NAME) {
                sent.wechat_push = Some(PushReceipt::Accepted);
            }
            sent.delivered = accepted.into_iter().map(str::to_string).collect();
        }
        sent
    }
}

/// Delivers notices to ordinary outlets and chooses one route to WeChat.
pub struct Notifier {
    label: String,
    /// The NyPi home.
    home: std::path::PathBuf,
    /// The channels the hub runs, offered each notice first.
    outlets: Outlets,
    channels: Vec<Channel>,
    /// Keep unavailable fallbacks in their configured order so an unaccepted notice stays owed.
    fallbacks: Vec<WechatFallback>,
    /// Standalone senders ask the daemon to try its primary channel first.
    use_hub_wechat: bool,
    /// Running hubs pick up user edits to the fallback list at their next notice.
    live_fallbacks: Option<nypi_core::config::KeptSettings>,
    /// Channels that could not be set up, for `nypi notify test`.
    pub problems: Vec<String>,
    /// One client for every webhook notice, so its connections and TLS sessions are reused.
    client: reqwest::Client,
}

/// A running NyPi.app looks at `run/app-notices/` every second; one that has not taken a notice by
/// now hangs, or is not there.
const APP_TAKES: Duration = Duration::from_secs(4);
/// The same, for an app just started.
const APP_STARTS: Duration = Duration::from_secs(8);
/// How long a rewritten outbox's old file is watched: far longer than another process takes
/// between opening the outbox and having written its line.
const COMPACTED_WATCH: Duration = Duration::from_secs(1);

/// The client a notifier's webhooks share. It follows no redirect: a notice, with the headers its
/// webhook was given, goes to the address the user wrote and to no other.
fn webhook_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(SEND_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        // A default client follows redirects. It would panic too: this fails only without TLS.
        .expect("an HTTP client with the built-in TLS")
}

impl Notifier {
    /// Telegram (when enabled, with a token and a paired chat) plus `notify.channels`. None when
    /// no channel is usable.
    pub fn from_runtime(runtime: &Runtime) -> Option<Self> {
        Self::from_settings(&runtime.settings, &runtime.paths, &runtime.cwd, true)
    }

    pub fn from_settings(settings: &Settings, paths: &Paths, cwd: &Path, telegram: bool) -> Option<Self> {
        let notifier = Self::build(settings, paths, cwd, telegram);
        notifier.reaches_anything().then_some(notifier)
    }

    /// The notifier of a hub's runtime: its own channels, after the channels the hub runs, which
    /// it always has, even with no channel of its own.
    pub fn of_hub(runtime: &Runtime, outlets: &Outlets) -> Self {
        let mut notifier = Self::build(&runtime.settings, &runtime.paths, &runtime.cwd, true).with_outlets(outlets);
        notifier.live_fallbacks = Some(nypi_core::config::KeptSettings::home(&runtime.paths));
        notifier
    }

    /// No channel of its own: only those the hub runs.
    #[cfg(test)]
    pub(crate) fn of_outlets(paths: &Paths, outlets: Outlets) -> Self {
        Notifier {
            label: String::new(),
            home: paths.home.clone(),
            outlets,
            fallbacks: Vec::new(),
            use_hub_wechat: false,
            live_fallbacks: None,
            channels: Vec::new(),
            problems: Vec::new(),
            client: webhook_client(),
        }
    }

    /// Offer each notice to the channels the hub runs first.
    pub fn with_outlets(mut self, outlets: &Outlets) -> Self {
        self.outlets = outlets.clone();
        self
    }

    /// Whether a notice has anywhere to go.
    pub fn reaches_anything(&self) -> bool {
        !self.channels.is_empty()
            || !self.fallbacks.is_empty()
            || self.use_hub_wechat
            || self.outlets.current().is_some()
    }

    /// Every channel that could be set up, and what went wrong with the others.
    pub fn build(settings: &Settings, paths: &Paths, cwd: &Path, telegram: bool) -> Self {
        let place = place(cwd);
        let mut notifier = Notifier {
            label: format!("{} · {place}", settings.agent_name),
            home: paths.home.clone(),
            outlets: Outlets::default(),
            fallbacks: WechatFallback::configured(settings),
            use_hub_wechat: settings.channels.wechat.enabled,
            live_fallbacks: None,
            channels: Vec::new(),
            problems: Vec::new(),
            client: webhook_client(),
        };
        if telegram && settings.notify.telegram {
            let access = paths.telegram_access();
            match TelegramApi::from_settings(paths, settings) {
                Ok(Some(api)) => match Access::load(&access) {
                    Ok(current) if !current.allowed_chat_ids.is_empty() => {
                        notifier.channels.push(Channel::Telegram { api, access })
                    }
                    Ok(_) => notifier
                        .problems
                        .push("Telegram: no chat is paired yet (nypi status shows the pairing code)".into()),
                    Err(error) => notifier.problems.push(format!("Telegram: {error}")),
                },
                Ok(None) => notifier
                    .problems
                    .push("Telegram: no bot token (TELEGRAM_BOT_TOKEN, or channels.telegram.botTokenSecret)".into()),
                Err(why) => notifier.problems.push(format!("Telegram: {why}")),
            }
        }
        for config in &settings.notify.channels {
            match config {
                NotifyChannel::Desktop => notifier.channels.push(Channel::Desktop),
                NotifyChannel::Webhook { url, format, headers, key_secret } => {
                    if matches!(format, WebhookFormat::Wecom | WebhookFormat::Serverchan) {
                        continue;
                    }
                    if url.is_empty() || key_secret.is_some() {
                        notifier.problems.push("webhook needs a URL".into());
                        continue;
                    }
                    let expanded = expand_secrets(url).and_then(|url| {
                        let headers = headers
                            .iter()
                            .map(|(k, v)| expand_secrets(v).map(|v| (k.clone(), v)))
                            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
                        Ok((url, headers))
                    });
                    match expanded {
                        Ok((url, headers)) => {
                            notifier.channels.push(Channel::Webhook { url, format: *format, headers })
                        }
                        Err(error) => notifier.problems.push(format!("webhook: {error:#}")),
                    }
                }
                NotifyChannel::Command { command, stdin } if !command.is_empty() => {
                    notifier.channels.push(Channel::Command { command: command.clone(), stdin: stdin.clone() })
                }
                NotifyChannel::Command { .. } => notifier.problems.push("command channel: `command` is empty".into()),
            }
        }
        notifier
    }

    /// Where a notice goes: the channels the hub runs, then the notifier's own.
    pub fn channels(&self) -> Vec<String> {
        let running = self.outlets.current().map(|channels| channels.names()).unwrap_or_default();
        let running = running.into_iter().filter(|name| *name != "webhook").map(str::to_string);
        running
            .chain(self.own().map(Channel::describe))
            .chain(self.fallbacks.iter().map(|f| f.name().to_owned()))
            .collect()
    }

    /// The notifier's own channels, without a Telegram the hub's channel already carries.
    fn own(&self) -> impl Iterator<Item = &Channel> {
        let telegram_runs = self.outlets.carries(crate::channels::telegram::NAME);
        self.channels.iter().filter(move |channel| !(telegram_runs && matches!(channel, Channel::Telegram { .. })))
    }

    /// Deliver `text` to the configured outlets. Returns one message per channel that failed; callers that run
    /// in a terminal UI ignore them rather than print over the screen.
    pub async fn send(&self, text: &str) -> Vec<String> {
        self.send_all(text).await.failed
    }

    /// Send `text` and say which channels took it. It is scrubbed first, as the
    /// secret store reads now: a notice leaves the machine whole, and a run's report or an error
    /// may quote what a tool saw.
    pub async fn send_all(&self, text: &str) -> Sent {
        self.deliver(text, false).await
    }

    /// Once ordinary outlets have taken the notice, retry the outstanding WeChat delivery.
    async fn deliver(&self, text: &str, push_only: bool) -> Sent {
        self.deliver_with(text, push_only, reqwest::RequestBuilder::send).await
    }

    /// Send a provider request through the supplied transport. Tests exercise the same URI,
    /// body, receipt parsing and fallback order without contacting a provider.
    async fn deliver_with<F>(&self, text: &str, push_only: bool, post: impl Fn(reqwest::RequestBuilder) -> F) -> Sent
    where
        F: Future<Output = reqwest::Result<reqwest::Response>>,
    {
        let text = &nypi_core::shared::live_scrubber(&self.home).scrub(text);
        // The channels the hub runs first; the hub's Telegram channel is the one that reaches
        // Telegram there, never a second, send-only one.
        let labelled = match self.label.is_empty() {
            true => text.to_string(),
            false => format!("[{}] {text}", self.label),
        };
        // An already heard notice needs only a WeChat receipt. Try ClawBot again on each retry:
        // the owner may have reopened the window while the webhook was unavailable.
        let mut sent = self.outlets.deliver(&labelled, push_only).await;
        if self.use_hub_wechat
            && self.outlets.current().is_none()
            && crate::channels::wechat::via_hub(&Paths { home: self.home.clone() }, &labelled).await
        {
            sent.delivered.push(crate::channels::wechat::NAME.into());
            sent.wechat_push = Some(PushReceipt::Accepted);
        }
        let global = self.live_fallbacks.as_ref().map(|settings| settings.now(crate::daemon::log));
        let primary_enabled = global.as_ref().map_or(self.use_hub_wechat, |s| s.channels.wechat.enabled);
        let live = global.as_ref().map(WechatFallback::configured);
        let fallbacks = live.as_deref().unwrap_or(&self.fallbacks);
        let title = format!("NyPi · {}", self.label);
        if sent.wechat_push != Some(PushReceipt::Accepted) {
            for fallback in fallbacks {
                sent.wechat_push = Some(PushReceipt::Pending);
                let send = async {
                    let request = fallback.request(&self.client, &self.home, &title, text)?;
                    let response = post(request).await.map_err(|_| anyhow::anyhow!("webhook connection failed"))?;
                    WechatFallback::receipt(fallback.format, response).await
                };
                match send.await {
                    Ok(()) => {
                        sent.delivered.push(fallback.name().into());
                        sent.wechat_push = Some(PushReceipt::Accepted);
                        break;
                    }
                    Err(error) => sent.failed.push(format!("{}: {error}", fallback.name())),
                }
            }
        }
        if !push_only {
            for channel in self.own() {
                match tokio::time::timeout(SEND_TIMEOUT, self.send_one(channel, text))
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
                {
                    Ok(()) => sent.delivered.push(channel.describe()),
                    Err(error) => sent.failed.push(format!("{}: {error:#}", channel.describe())),
                }
            }
        }
        if primary_enabled && sent.wechat_push.is_none() {
            // A closed ClawBot window can reopen. An ordinary receipt cannot satisfy WeChat,
            // including on a retry after another outlet has already accepted this notice.
            sent.wechat_push = Some(PushReceipt::Pending);
            sent.failed.push("WeChat could not deliver the notice".into());
        }
        sent
    }

    async fn send_one(&self, channel: &Channel, text: &str) -> anyhow::Result<()> {
        let title = format!("NyPi · {}", self.label);
        match channel {
            Channel::Telegram { api, access } => {
                // One chat taking it is a delivery; the error is the last chat's that did not.
                let mut outcome = Err(anyhow::anyhow!("no Telegram chat is paired"));
                for chat in Access::load(access)?.allowed_chat_ids {
                    let reply = api.try_send_text(chat, &format!("[{}] {text}", self.label)).await;
                    if outcome.is_err() {
                        outcome = reply;
                    }
                }
                outcome
            }
            Channel::Desktop => desktop(&self.home, &title, text).await,
            Channel::Webhook { url, format, headers } => {
                let client = &self.client;
                let mut request = webhook_request(client, url, *format, &title, text);
                for (key, value) in headers {
                    request = request.header(key, value);
                }
                let response = request.send().await.map_err(|_| anyhow::anyhow!("webhook connection failed"))?;
                if !response.status().is_success() {
                    anyhow::bail!("HTTP {}", response.status());
                }
                Ok(())
            }
            Channel::Command { command, stdin } => {
                let args = json!({ "title": title, "text": text });
                let argv = nypi_core::tools::command::render_argv(command, &args).map_err(anyhow::Error::msg)?;
                let input = stdin
                    .as_deref()
                    .map(|t| nypi_core::tools::command::render(t, &args))
                    .transpose()
                    .map_err(anyhow::Error::msg)?;
                run(&argv, input).await
            }
        }
    }
}

async fn desktop(home: &Path, title: &str, text: &str) -> anyhow::Result<()> {
    // The desktop channel is on by default; tests must not pop notices on the developer's screen,
    // nor start NyPi.app, whichever crate's tests deliver one.
    if under_test() {
        return Ok(());
    }
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(DESKTOP_CHARS).collect();
    if cfg!(target_os = "macos") {
        let route = desktop_route(home, installed_app());
        if shown_by_app(home, title, &text, route, (APP_TAKES, APP_STARTS), launch_app).await? {
            return Ok(());
        }
    }
    // Arguments, not string interpolation: the text needs no AppleScript escaping.
    let argv: Vec<String> = if cfg!(target_os = "macos") {
        [
            "osascript",
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title,
            &text,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    } else if cfg!(target_os = "linux") {
        vec!["notify-send".into(), title.into(), text]
    } else {
        anyhow::bail!("desktop notifications are not supported on this system");
    };
    run(&argv, None).await
}

/// Whether this process is a test binary (decision D159): this crate's own (`cfg!(test)`), or
/// one cargo built for another crate's tests, unit or integration, which reach this code as a
/// dependency compiled without `cfg(test)`, a doctest, or a program a test started
/// (`test_context`). A `nypi` that was installed or started with `cargo run` is none of these.
fn under_test() -> bool {
    static UNDER_TEST: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let exe = std::env::current_exe().ok();
        test_context(exe.as_deref(), |name| std::env::var_os(name))
    });
    cfg!(test) || *UNDER_TEST
}

/// Whether a process run as `exe` with the environment `env` is a test's, by facts alone (so
/// tests can try every case without changing their own environment): a test binary cargo built
/// (`built_for_tests`), a doctest rustdoc built (`built_for_doctest`), a program started under
/// a test that cargo gives a scratch folder (`CARGO_TARGET_TMPDIR` set and not empty: an
/// integration test running `CARGO_BIN_EXE_nypi` hands it down), or one asked outright to show
/// no desktop notice (`NYPI_NO_DESKTOP_NOTIFY=1`). `cargo run` sets none of them.
fn test_context(exe: Option<&Path>, env: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let built = exe.is_some_and(|exe| built_for_tests(exe) || built_for_doctest(exe));
    let scratch = env("CARGO_TARGET_TMPDIR").is_some_and(|dir| !dir.is_empty());
    let asked = env("NYPI_NO_DESKTOP_NOTIFY").is_some_and(|value| value == "1");
    built || scratch || asked
}

/// Whether `exe` is a doctest rustdoc built: `rust_out`, in a `rustdoctest…` folder of its own
/// unless the doctests are kept elsewhere.
fn built_for_doctest(exe: &Path) -> bool {
    let named = exe.file_stem().is_some_and(|stem| stem == "rust_out");
    let in_scratch = exe
        .ancestors()
        .skip(1)
        .filter_map(Path::file_name)
        .any(|dir| dir.to_str().is_some_and(|dir| dir.starts_with("rustdoctest")));
    named || in_scratch
}

/// Whether `exe` is where cargo puts a test binary: `deps/<crate>-<16 hex digits>`, beside the
/// programs it builds, which carry no hash.
fn built_for_tests(exe: &Path) -> bool {
    let in_deps = exe.parent().and_then(Path::file_name).is_some_and(|dir| dir == "deps");
    let hashed = exe.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.rsplit_once('-')).is_some_and(
        |(name, hash)| !name.is_empty() && hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit()),
    );
    in_deps && hashed
}

/// Where a desktop notice goes on macOS (decision D103).
#[derive(Debug, PartialEq, Eq)]
enum DesktopRoute {
    /// To NyPi.app: it runs (`launch` None), or it is installed and is started in the background
    /// to show it.
    App { launch: Option<PathBuf> },
    /// No app bundle on this machine: `osascript`, as a development build has it.
    Script,
}

/// Hand the notice to NyPi.app and wait for macOS to accept its submission. The app atomically
/// renames the request to a receipt on acceptance. Rejection, timeout or cancellation leaves
/// the other desktop route available, even when the app's process is alive.
async fn shown_by_app(
    home: &Path,
    title: &str,
    text: &str,
    route: DesktopRoute,
    limits: (Duration, Duration),
    launch: impl AsyncFnOnce(&Path, &Path) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    let DesktopRoute::App { launch: start } = route else { return Ok(false) };
    let handed = hand_to_app(home, title, text)?;
    // Taken back however this ends: cut off by the sender's own limit, it would be shown later too.
    let _taken_back = TakenBack(&handed);
    let limit = match &start {
        None => limits.0,
        Some(app) => {
            if launch(app, home).await.is_err() {
                return Ok(false);
            }
            limits.1
        }
    };
    let receipt = handed.with_extension("accepted");
    let taken = async {
        while handed.try_exists()? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        receipt.try_exists()
    };
    match tokio::time::timeout(limit, taken).await {
        Ok(accepted) => Ok(accepted?),
        // The timeout races with an atomic rename: exactly one side can take the request.
        Err(_) => match std::fs::remove_file(&handed) {
            Ok(()) => Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(receipt.try_exists()?),
            Err(error) => Err(error.into()),
        },
    }
}

/// Reclaim the pending request and its receipt, including when the sender is cancelled.
struct TakenBack<'a>(&'a Path);

impl Drop for TakenBack<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
        let _ = std::fs::remove_file(self.0.with_extension("accepted"));
    }
}

fn desktop_route(home: &Path, installed: Option<PathBuf>) -> DesktopRoute {
    if app_running(home) {
        return DesktopRoute::App { launch: None };
    }
    match installed {
        Some(app) => DesktopRoute::App { launch: Some(app) },
        None => DesktopRoute::Script,
    }
}

/// Whether NyPi.app runs for this NyPi home: `run/app.json`, which it writes, names a live pid. It
/// may still hang: `shown_by_app` goes by what it does.
pub fn app_running(home: &Path) -> bool {
    let paths = Paths { home: home.to_path_buf() };
    paths.app_record().running().is_some_and(|status| status.pid > 0)
}

/// NyPi.app on this machine: the bundle this `nypi` is inside, else one installed in
/// `/Applications` or `~/Applications`. Its own executable is `NyPiApp`: beside `nypi` in
/// `Contents/MacOS`, a `NyPi` would be the same file on a disk that ignores case.
pub fn installed_app() -> Option<PathBuf> {
    let own = std::env::current_exe().ok().and_then(|exe| nypi_core::protected::bundle_of(&exe));
    own.into_iter()
        .chain(nypi_core::protected::app_bundles())
        .find(|app| app.join("Contents").join("MacOS").join(nypi_core::protected::APP_EXECUTABLE).is_file())
}

/// Leave a notice for NyPi.app in `run/app-notices/`: one owner-only file, written whole and
/// renamed. Older apps ignore the versioned request and the hub can use its ordinary fallback.
fn hand_to_app(home: &Path, title: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let folder = Paths { home: home.to_path_buf() }.app_notices();
    std::fs::create_dir_all(&folder)?;
    let name = format!("{}-{}", chrono::Utc::now().timestamp_millis(), uuid::Uuid::new_v4().simple());
    let draft = folder.join(format!("{name}.tmp"));
    let file = folder.join(format!("{name}.request"));
    let body = json!({ "title": title, "text": text, "at": chrono::Utc::now().to_rfc3339() });
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&draft)?;
    out.write_all(body.to_string().as_bytes())?;
    out.sync_all()?;
    std::fs::rename(&draft, &file)?;
    Ok(file)
}

/// Start NyPi.app in the background to show what was handed to it: no window, not in front.
async fn launch_app(app: &Path, home: &Path) -> anyhow::Result<()> {
    let argv: Vec<String> = vec![
        "open".into(),
        "-g".into(),
        "-j".into(),
        "-a".into(),
        app.display().to_string(),
        "--args".into(),
        "--notify".into(),
        "--home".into(),
        home.display().to_string(),
    ];
    run(&argv, None).await
}

async fn run(argv: &[String], stdin: Option<String>) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(if stdin.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot start {}: {e}", argv[0]))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes()).await?;
    }
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).lines().last().unwrap_or_default().to_string();
        anyhow::bail!("{} exited with {}: {detail}", argv[0], output.status);
    }
    Ok(())
}

/// The working directory's name, for labels in reports.
pub fn place(cwd: &Path) -> String {
    cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
}

/// The outcome of one round of sending.
#[derive(Default, Debug)]
pub struct Sent {
    wechat_push: Option<PushReceipt>,
    pub delivered: Vec<String>,
    pub failed: Vec<String>,
}

/// Something to tell the user that nobody may be watching for.
pub struct Notice<'a> {
    /// Which part of NyPi says it: `watchdog`, `scheduler`, `run`, `dmn`, `supervisor`.
    pub source: &'a str,
    pub level: AlertLevel,
    pub text: &'a str,
    pub task: Option<&'a TaskId>,
    /// The front end showing it to the user right now, if one is.
    pub shown_in: Option<&'a str>,
}

/// Record a notice in the outbox, then offer it to the configured outlets (decisions D57, D169). The record
/// comes first, so a process that dies mid-send, a channel that fails, or having no channel at
/// all leaves the notice open instead of lost. Returns the channels that failed.
pub async fn post(paths: &Paths, notifier: Option<&Notifier>, notice: Notice<'_>) -> Vec<String> {
    let (id, text) = queue(paths, notice);
    send_queued(paths, notifier, id.as_deref(), &text).await
}

/// Deliver an already recorded notice. The outbox owns retries if the hub stops while sending.
pub(crate) async fn send_queued(
    paths: &Paths,
    notifier: Option<&Notifier>,
    id: Option<&str>,
    text: &str,
) -> Vec<String> {
    let Some(notifier) = notifier else { return Vec::new() };
    let Some(id) = id else { return notifier.send(text).await };
    deliver_recorded(paths, &Outbox::new(paths.outbox()), notifier, id).await.failed
}

/// The outbox's part of `post`: record a notice and send it nowhere, for a process that has no
/// channel of its own; one that has sends it. Returns its id, when it could be written, and its
/// text as recorded. Files only: the board calls it off its async threads (decision D135).
pub fn queue(paths: &Paths, notice: Notice<'_>) -> (Option<String>, String) {
    // Kept as it is sent: the outbox is shown by every front end and sent again later.
    let text = nypi_core::shared::live_scrubber(&paths.home).scrub(notice.text);
    let outbox = Outbox::new(paths.outbox());
    let id = match outbox.queue(notice.level, notice.source, &text, notice.task) {
        Ok(id) => Some(id),
        Err(error) => {
            // Still try the channels: an unrecorded notice that arrives beats a silent one.
            eprintln!("warning: the notice could not be written to the outbox ({error}): {text}");
            None
        }
    };
    if let (Some(id), Some(front_end)) = (&id, notice.shown_in) {
        let _ = outbox.mark_seen(id, front_end);
    }
    (id, text)
}

/// Take what the user heard of long ago out of a large outbox (decision D136). A failure costs
/// nothing but the room: the next round tries again.
async fn compact(paths: &Paths) {
    let paths = paths.clone();
    let compacting =
        tokio::task::spawn_blocking(move || Outbox::new(paths.outbox()).compact(chrono::Utc::now(), &paths));
    if let Ok(Ok(Some(compacted))) = compacting.await {
        tokio::time::sleep(COMPACTED_WATCH).await;
        // Dropping it looks at the replaced file once more.
        let _ = tokio::task::spawn_blocking(move || drop(compacted)).await;
    }
}

/// A supervisor and a hub can both see the same fresh outbox entry. A concurrent sender leaves
/// its entry queued while this round reads the receipt, dispatches and records the outcome.
async fn deliver_recorded(paths: &Paths, outbox: &Outbox, notifier: &Notifier, id: &str) -> Sent {
    let Some(_round) = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/outbox-send.lock")) else {
        return Sent::default();
    };
    let notice = match outbox.due_notice(id, chrono::Utc::now()) {
        Ok(Some(notice)) => notice,
        Ok(None) => return Sent::default(),
        Err(error) => {
            return Sent { failed: vec![format!("outbox receipt could not be read: {error}")], ..Sent::default() };
        }
    };
    let pending = notice.wechat_push == Some(PushReceipt::Pending);
    let heard = !notice.delivered.is_empty() || notice.seen_by.is_some();
    let mut sent = notifier.deliver(&notice.text, pending && heard).await;
    let push = sent.wechat_push.or_else(|| pending.then_some(PushReceipt::Removed));
    if let Err(error) = outbox.record_attempt(id, sent.delivered.clone(), sent.failed.clone(), push) {
        // An outlet may already have accepted it. Keep that outcome and surface the missing receipt.
        let problem = format!("outbox delivery receipt could not be written: {error}");
        crate::daemon::log(&problem);
        sent.failed.push(problem);
    }
    sent
}

/// Send the open notices that are due again, and keep the outbox from growing for ever. Returns
/// how many a channel took this time.
pub async fn flush(paths: &Paths, notifier: Option<&Notifier>) -> usize {
    compact(paths).await;
    let Some(notifier) = notifier.filter(|notifier| notifier.reaches_anything()) else { return 0 };
    let outbox = Outbox::new(paths.outbox());
    let now = chrono::Utc::now();
    let mut reached = 0;
    for notice in outbox.open().into_iter().filter(|n| n.retry_due(now)) {
        let sent = deliver_recorded(paths, &outbox, notifier, &notice.id).await;
        reached += usize::from(!sent.delivered.is_empty());
    }
    reached
}

/// One terminal's offers, oldest first. Only its current offer can be acknowledged.
#[derive(Default)]
pub(super) struct MissedNotices {
    queue: std::collections::VecDeque<nypi_hub_proto::MissedNotice>,
}

impl MissedNotices {
    /// Load the hub's outstanding notices when requested; an additional request cannot change an outstanding offer.
    pub(super) fn read(&mut self, paths: &Paths) -> std::io::Result<Option<nypi_hub_proto::MissedNotice>> {
        if !self.queue.is_empty() {
            return Ok(None);
        }
        self.queue = Outbox::new(paths.outbox())
            .try_load()?
            .into_iter()
            .filter(|n| n.delivered.is_empty() && n.seen_by.is_none())
            .map(|n| nypi_hub_proto::MissedNotice { id: n.id, at: n.at, source: n.source, text: n.text })
            .collect();
        Ok(self.queue.front().cloned())
    }

    /// Commit the receipt before advancing. A stale id or a dropped connection leaves the next notice open.
    pub(super) fn displayed(
        &mut self,
        paths: &Paths,
        id: &str,
    ) -> std::io::Result<Option<nypi_hub_proto::MissedNotice>> {
        if self.queue.front().is_none_or(|offered| offered.id != id) {
            return Ok(None);
        }
        Outbox::new(paths.outbox()).mark_seen(id, "terminal")?;
        self.queue.pop_front();
        Ok(self.queue.front().cloned())
    }
}

/// One line for a missed notice: when it was raised, and what it says.
pub fn missed_line(notice: &nypi_hub_proto::MissedNotice) -> String {
    let when = chrono::DateTime::parse_from_rfc3339(&notice.at)
        .map(|t| t.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| "?".into());
    format!("While you were away ({when}, {}): {}", notice.source, notice.text)
}

tokio::task_local! {
    // The ids belong only to this command's response on this connection.
    static PENDING_DISPLAY: std::cell::RefCell<Vec<String>>;
}

/// Keep notice receipts with a carried command until its terminal confirms display.
pub(crate) async fn awaiting_display<F: std::future::Future>(answer: F) -> (F::Output, Vec<String>) {
    PENDING_DISPLAY
        .scope(Default::default(), async {
            let result = answer.await;
            (result, PENDING_DISPLAY.with(|pending| pending.take()))
        })
        .await
}

/// `nypi notices`: what NyPi tried to tell the user, and whether it arrived. Listing the open
/// ones in a terminal shows them, so they are marked seen.
pub fn list(paths: &Paths, all: bool) -> anyhow::Result<i32> {
    let outbox = Outbox::new(paths.outbox());
    // An unreadable journal is actionable; only a successfully read empty one means no notices.
    let notices = outbox.try_load()?;
    let shown: Vec<_> = notices.iter().filter(|n| all || n.is_open()).collect();
    if shown.is_empty() {
        let scope = if all { "" } else { " undelivered" };
        crate::outln!("No{scope} notices in {}.", outbox.path().display());
        if !all && !notices.is_empty() {
            crate::outln!("{} notice(s) reached you; nypi notices --all lists them.", notices.len());
        }
        return Ok(0);
    }
    for notice in shown.iter().rev().take(50).rev() {
        let when = notice.at.get(..16).unwrap_or_default().replace('T', " ");
        // Confirm the complete notice reached this output before recording that it was shown.
        use std::fmt::Write as _;
        let mut text = format!("{}  {when} UTC  {:<9}  {}\n", notice.id, notice.source, notice.state());
        writeln!(text, "    {}", notice.text.split_whitespace().collect::<Vec<_>>().join(" "))?;
        for failure in &notice.failed {
            writeln!(text, "    failed: {failure}")?;
        }
        crate::output::try_write(&text, false, false)?;
        if notice.is_open()
            && notice.seen_by.is_none()
            && PENDING_DISPLAY.try_with(|pending| pending.borrow_mut().push(notice.id.clone())).is_err()
        {
            // A local command has just flushed its output. A carried command waits for its receiver.
            outbox.mark_seen(&notice.id, "nypi notices")?;
        }
    }
    Ok(0)
}

/// How loudly a finished run's report should be raised.
pub fn level_of(outcome: &RunOutcome) -> AlertLevel {
    match outcome.status.kind {
        StatusKind::Failed => AlertLevel::Error,
        StatusKind::Blocked => AlertLevel::Warning,
        StatusKind::Done | StatusKind::Continuing => AlertLevel::Notice,
    }
}

/// What `nypi notify test` reports: channels, problems, and a test notice's result.
pub async fn test(settings: &Settings, paths: &Paths, cwd: &Path, text: &str) -> i32 {
    let mut notifier = Notifier::build(settings, paths, cwd, true);
    // This explicit provider setup test exercises the fallback even during an open reply window.
    notifier.use_hub_wechat = notifier.fallbacks.is_empty() && notifier.use_hub_wechat;
    for problem in &notifier.problems {
        println!("not set up: {problem}");
    }
    if !notifier.reaches_anything() {
        println!("No notification channel is set up. Configure notify.channels first.");
        return 1;
    }
    // A diagnostic checks the configured fallback directly. Report actual attempts: a second
    // provider skipped after acceptance must never be printed as a successful delivery.
    let sent = notifier.send_all(text).await;
    for channel in &sent.delivered {
        println!("sent    {channel}");
    }
    for failure in &sent.failed {
        println!("FAILED  {failure}");
    }
    i32::from(!sent.failed.is_empty())
}

/// The report for a finished run.
pub fn run_report(outcome: &RunOutcome, elapsed: Duration) -> String {
    format!("{}\n(run took {})", outcome.status, format_duration(elapsed))
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

/// A run still quiet is reported again at most this far apart.
const STALL_REPEAT_CAP: Duration = Duration::from_secs(2 * 3600);

/// Tracks when a run last made progress and what is running, to detect stalls.
pub struct Progress {
    last: Instant,
    running: HashMap<String, (String, Instant)>,
    /// Stall notices sent in this quiet period.
    reports: u32,
}

impl Default for Progress {
    fn default() -> Self {
        Progress { last: Instant::now(), running: HashMap::new(), reports: 0 }
    }
}

impl Progress {
    pub fn observe(&mut self, event: &RuntimeEvent) {
        self.moved();
        if let RuntimeEvent::Agent { event } = event {
            match event {
                AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
                    self.tool_started(call_id, tool_name, arguments)
                }
                AgentEvent::ToolExecutionEnd { call_id, .. } => {
                    self.running.remove(call_id);
                }
                _ => {}
            }
        }
    }

    /// The same, from a record of a thread (the hub watches every run this way).
    pub fn observe_record(&mut self, record: &HubRecord) {
        self.moved();
        match agent_event(record) {
            Some(AgentEvent::ToolExecutionStart { call_id, tool_name, arguments }) => {
                self.tool_started(call_id, tool_name, arguments)
            }
            Some(AgentEvent::ToolExecutionEnd { call_id, .. }) => {
                self.running.remove(call_id);
            }
            _ => {}
        }
    }

    fn moved(&mut self) {
        self.last = Instant::now();
        self.reports = 0;
    }

    fn tool_started(&mut self, call: &str, tool: &str, arguments: &Value) {
        let summary: String = crate::records::tool_line(tool, arguments).chars().take(120).collect();
        self.running.insert(call.to_string(), (format!("{tool} {summary}"), Instant::now()));
    }

    /// A run that last moved `quiet` ago.
    #[cfg(test)]
    pub fn quiet_for(quiet: Duration) -> Self {
        Progress { last: Instant::now() - quiet, ..Default::default() }
    }

    /// A stall notice when the run has been quiet for `limit`, and again each time the quiet
    /// has doubled (10 min, 20 min, 40 min, ... then every 2 h): one notice for a run that then
    /// hangs all night would be the silent stop B6 forbids.
    pub fn stall(&mut self, limit: Duration) -> Option<String> {
        self.stall_after(limit, self.last.elapsed())
    }

    fn stall_after(&mut self, limit: Duration, quiet: Duration) -> Option<String> {
        if limit.is_zero() {
            return None;
        }
        let mut next = limit;
        for _ in 0..self.reports {
            next = if next >= STALL_REPEAT_CAP { next + STALL_REPEAT_CAP } else { (next * 2).min(STALL_REPEAT_CAP) };
        }
        if quiet < next {
            return None;
        }
        self.reports += 1;
        let quiet = format_duration(quiet);
        let running: Vec<String> = self
            .running
            .values()
            .map(|(what, since)| format!("{what} (running for {})", format_duration(since.elapsed())))
            .collect();
        Some(if running.is_empty() {
            format!("Continuing: no progress for {quiet}; waiting on the model.")
        } else {
            format!("Continuing: no progress for {quiet}. Still running: {}", running.join("; "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Decision D159: a test binary cargo built is told by where it lies, so another crate's tests
    /// (`nypi-cli`'s, which deliver an update's notices) pop no notice either, while the program
    /// itself, built or installed, still shows them.
    #[test]
    fn a_test_binary_shows_no_desktop_notice_and_the_program_does() {
        assert!(built_for_tests(&std::env::current_exe().unwrap()), "this very test is one");
        assert!(under_test());
        assert!(built_for_tests(Path::new("/work/target/debug/deps/nypi_cli-0123456789abcdef")));
        assert!(built_for_tests(Path::new("/work/target/release/deps/update_flow-fedcba9876543210.exe")));
        for program in [
            "/work/target/debug/nypi",
            "/work/target/debug/deps/nypi",
            "/work/target/debug/deps/nypi-cli",
            "/work/target/debug/deps/nypi-0123",
            "/opt/nypi/bin/nypi",
            "/Applications/NyPi.app/Contents/MacOS/nypi",
        ] {
            assert!(!built_for_tests(Path::new(program)), "{program} is a program");
        }
    }

    /// P2-14: what else is a test's (a doctest, a program an integration test started, one asked
    /// to show no notice), told by facts handed in, never by changing this process's environment;
    /// a program started on its own, `cargo run` included, still shows notices.
    #[test]
    fn subprocesses_of_tests_and_doctests_are_told_apart_from_the_program() {
        use std::ffi::OsString;
        let none = |_: &str| None::<OsString>;
        let with =
            |key: &'static str, value: &'static str| move |name: &str| (name == key).then(|| OsString::from(value));
        let program = Some(Path::new("/work/target/debug/nypi"));
        assert!(!test_context(program, none), "the program, as cargo run starts it");
        assert!(!test_context(Some(Path::new("/opt/nypi/bin/nypi")), none));
        assert!(!test_context(None, none), "an executable that cannot be named is no test by itself");
        assert!(test_context(Some(Path::new("/work/target/debug/deps/cli_flow-0123456789abcdef")), none));
        assert!(test_context(Some(Path::new("/tmp/rustdoctestAbC123/rust_out")), none), "a doctest");
        assert!(test_context(Some(Path::new("/work/doctests/src_lib_rs_10_0/rust_out")), none), "a kept doctest");
        assert!(test_context(program, with("CARGO_TARGET_TMPDIR", "/work/target/tmp")), "under an integration test");
        assert!(!test_context(program, with("CARGO_TARGET_TMPDIR", "")), "set but empty");
        assert!(test_context(program, with("NYPI_NO_DESKTOP_NOTIFY", "1")));
        assert!(!test_context(program, with("NYPI_NO_DESKTOP_NOTIFY", "0")));
        assert!(!test_context(program, with("NYPI_NO_DESKTOP_NOTIFY", "")));
    }

    #[test]
    fn reports_a_stall_once_per_quiet_period() {
        let mut progress = Progress::default();
        progress.observe(&RuntimeEvent::Agent {
            event: AgentEvent::ToolExecutionStart {
                call_id: "c".into(),
                tool_name: "bash".into(),
                arguments: json!({ "command": "sleep 900" }),
            },
        });
        assert!(progress.stall(Duration::from_secs(60)).is_none());
        progress.last -= Duration::from_secs(61);
        let notice = progress.stall(Duration::from_secs(60)).unwrap();
        assert!(notice.contains("sleep 900"), "{notice}");
        assert!(progress.stall(Duration::from_secs(60)).is_none(), "reported once");
        // Still quiet: again when the quiet has doubled, then at most every two hours.
        let minute = Duration::from_secs(60);
        assert!(progress.stall_after(minute, Duration::from_secs(119)).is_none());
        assert!(progress.stall_after(minute, Duration::from_secs(120)).is_some());
        assert!(progress.stall_after(minute, Duration::from_secs(239)).is_none());
        assert!(progress.stall_after(minute, Duration::from_secs(240)).is_some());
        let mut long = Progress { reports: 20, ..Progress::default() };
        let quiet = STALL_REPEAT_CAP * 20;
        assert!(long.stall_after(minute, quiet).is_some(), "a run quiet for days is still reported");
        // Progress starts the count again.
        progress.observe(&RuntimeEvent::Alert { alert: nypi_core::inspector::Alert::new(AlertLevel::Notice, "x") });
        assert!(progress.stall_after(minute, Duration::from_secs(59)).is_none());
        assert!(progress.stall_after(minute, minute).is_some());
    }

    #[tokio::test]
    async fn a_notice_is_recorded_first_retried_when_no_channel_took_it_and_shown_when_none_ever_does() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let outbox = Outbox::new(paths.outbox());
        let notice = |text: &'static str, shown_in| Notice {
            source: "watchdog",
            level: AlertLevel::Error,
            text,
            task: None,
            shown_in,
        };

        // No channel at all: nothing is sent, and nothing is lost.
        assert!(post(&paths, None, notice("Failed: task t-1 died", None)).await.is_empty());
        assert_eq!(outbox.open().len(), 1);

        // A channel that fails, then works: the supervisor's flush delivers both open notices.
        let marker = dir.path().join("channel-works");
        let inbox = dir.path().join("inbox.txt");
        let script = format!("test -e {} && cat >> {}", marker.display(), inbox.display());
        let mut settings = Settings::default();
        settings.notify.telegram = false;
        settings.notify.channels = vec![NotifyChannel::Command {
            command: vec!["sh".into(), "-c".into(), script],
            stdin: Some("{text}\n".into()),
        }];
        let notifier = Notifier::from_settings(&settings, &paths, Path::new("/"), false).unwrap();
        let failed = post(&paths, Some(&notifier), notice("Blocked: task t-2 needs you", None)).await;
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(outbox.open().iter().map(|n| n.attempts).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(flush(&paths, Some(&notifier)).await, 0, "the first is tried and fails; the second is not due yet");
        std::fs::write(&marker, "").unwrap();
        assert_eq!(flush(&paths, Some(&notifier)).await, 0, "both wait out their backoff");
        // Backoff is over: both go out.
        let stale = std::fs::read_to_string(outbox.path()).unwrap();
        let old = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let aged: String = stale
            .lines()
            .map(|line| {
                let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
                event["at"] = old.clone().into();
                format!("{event}\n")
            })
            .collect();
        std::fs::write(outbox.path(), aged).unwrap();
        assert_eq!(flush(&paths, Some(&notifier)).await, 2);
        assert!(outbox.open().is_empty());
        let delivered = std::fs::read_to_string(&inbox).unwrap();
        assert!(delivered.contains("task t-1 died") && delivered.contains("task t-2 needs you"), "{delivered}");

        // Shown live in a front end, or never delivered and shown when one opens: both count as told.
        post(&paths, None, notice("⏰ stretch", Some("terminal"))).await;
        assert!(outbox.open().is_empty());
        post(&paths, None, notice("Failed: the nightly import", None)).await;
        let mut pending = MissedNotices::default();
        let away = pending.read(&paths).unwrap().unwrap();
        assert!(missed_line(&away).starts_with("While you were away ("), "{}", missed_line(&away));
        assert!(pending.displayed(&paths, "another-notice").unwrap().is_none());
        assert!(outbox.notice(&away.id).unwrap().seen_by.is_none());
        assert!(pending.displayed(&paths, &away.id).unwrap().is_none());
        assert!(pending.read(&paths).unwrap().is_none(), "shown once");
    }

    /// Decision D103: a desktop notice goes to NyPi.app when it runs, starts it when it is only
    /// installed, and falls back to `osascript` with no bundle; a handed notice is one owner-only
    /// file in the run folder.
    #[test]
    fn a_desktop_notice_goes_to_the_app_when_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let app = dir.path().join("Applications/NyPi.app");
        assert_eq!(desktop_route(&paths.home, None), DesktopRoute::Script);
        assert_eq!(desktop_route(&paths.home, Some(app.clone())), DesktopRoute::App { launch: Some(app.clone()) });
        std::fs::create_dir_all(paths.home.join("run")).unwrap();
        std::fs::write(paths.app_status(), json!({ "pid": u32::MAX - 1 }).to_string()).unwrap();
        assert!(!app_running(&paths.home), "a pid that is gone is not the app");
        std::fs::write(paths.app_status(), json!({ "pid": std::process::id() }).to_string()).unwrap();
        assert!(app_running(&paths.home));
        assert_eq!(desktop_route(&paths.home, Some(app)), DesktopRoute::App { launch: None });
        assert_eq!(desktop_route(&paths.home, None), DesktopRoute::App { launch: None }, "a running app is enough");

        let file = hand_to_app(&paths.home, "NyPi · Lucia · site", "Done: the deploy finished.").unwrap();
        assert_eq!(file.parent().unwrap(), paths.app_notices());
        assert_eq!(file.extension().unwrap(), "request");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        let handed: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(handed["title"], "NyPi · Lucia · site");
        assert_eq!(handed["text"], "Done: the deploy finished.");
        let left = std::fs::read_dir(paths.app_notices()).unwrap().flatten().count();
        assert_eq!(left, 1, "no draft is left behind");
    }

    /// Decision D136: a record of an app that does not answer is no delivery. The notice is taken
    /// back, so it is said once, another way; one the app takes is delivered.
    #[tokio::test]
    async fn a_desktop_notice_is_delivered_only_once_the_app_took_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let home = &paths.home;
        let limits = (Duration::from_millis(250), Duration::from_secs(10));
        let waiting = || std::fs::read_dir(paths.app_notices()).map_or(0, |files| files.flatten().count());
        let none = async |_: &Path, _: &Path| -> anyhow::Result<()> { panic!("nothing is started") };

        // `run/app.json` names a live process of NyPi's that never looks at the notices.
        std::fs::create_dir_all(home.join("run")).unwrap();
        std::fs::write(paths.app_status(), json!({ "pid": std::process::id() }).to_string()).unwrap();
        let route = desktop_route(home, None);
        assert_eq!(route, DesktopRoute::App { launch: None });
        assert!(!shown_by_app(home, "t", "x", route, limits, none).await.unwrap());
        assert_eq!(waiting(), 0, "taken back");
        assert!(!shown_by_app(home, "t", "x", DesktopRoute::Script, limits, none).await.unwrap());

        // An app that cannot be started, and one that is started and takes it.
        let app = || DesktopRoute::App { launch: Some("/Applications/NyPi.app".into()) };
        let fails = async |_: &Path, _: &Path| -> anyhow::Result<()> { anyhow::bail!("no such app") };
        assert!(!shown_by_app(home, "t", "x", app(), limits, fails).await.unwrap());
        assert_eq!(waiting(), 0);
        let folder = paths.app_notices();
        // A reader that discarded the request has no receipt for the sender.
        let rejects = async |_: &Path, _: &Path| -> anyhow::Result<()> {
            for file in std::fs::read_dir(&folder)?.flatten() {
                std::fs::remove_file(file.path())?;
            }
            Ok(())
        };
        assert!(!shown_by_app(home, "t", "x", app(), limits, rejects).await.unwrap());
        let accepts = async |_: &Path, _: &Path| -> anyhow::Result<()> {
            for file in std::fs::read_dir(&folder)?.flatten() {
                std::fs::rename(file.path(), file.path().with_extension("accepted"))?;
            }
            Ok(())
        };
        assert!(shown_by_app(home, "t", "x", app(), limits, accepts).await.unwrap());
        assert_eq!(waiting(), 0, "the sender collected its receipt");

        // Cut off while it waits (the sender's own limit), it leaves nothing to be shown later.
        let slow = (Duration::from_secs(60), Duration::from_secs(60));
        let route = DesktopRoute::App { launch: None };
        let cut = tokio::time::timeout(Duration::from_millis(50), shown_by_app(home, "t", "x", route, slow, none));
        assert!(cut.await.is_err());
        assert_eq!(waiting(), 0);
    }

    /// Decision D136: the round that sends again also keeps the outbox small, with a channel or none.
    #[tokio::test]
    async fn a_round_takes_long_heard_notices_out_of_a_large_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let old = (chrono::Utc::now() - chrono::Duration::days(365)).to_rfc3339();
        let mut log = String::new();
        for n in 0..1200 {
            let id = format!("n-{n}");
            let text = "x".repeat(1000);
            let queued = json!({ "event": "queued", "notice": id, "at": old, "level": "notice", "source": "run",
                "text": text, "task": null });
            log += &format!("{queued}\n{}\n", json!({ "event": "seen", "notice": id, "at": old, "by": "terminal" }));
        }
        std::fs::create_dir_all(paths.outbox().parent().unwrap()).unwrap();
        std::fs::write(paths.outbox(), log).unwrap();
        let outbox = Outbox::new(paths.outbox());
        let open = outbox.queue(AlertLevel::Error, "run", "not heard", None).unwrap();
        assert_eq!(outbox.load().len(), 1201);
        assert_eq!(flush(&paths, None).await, 0);
        assert_eq!(outbox.load().into_iter().map(|notice| notice.id).collect::<Vec<_>>(), [open]);
        assert!(std::fs::metadata(paths.outbox()).unwrap().len() < 1000);
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(Duration::from_secs(5)), "5s");
        assert_eq!(format_duration(Duration::from_secs(125)), "2m 5s");
        assert_eq!(format_duration(Duration::from_secs(7300)), "2h 1m");
    }
}

#[cfg(test)]
mod channel_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A bound channel can lose or regain its reply window between two outbox attempts.
    struct Primary(std::sync::atomic::AtomicBool);

    #[async_trait::async_trait]
    impl crate::channels::Channel for Primary {
        fn name(&self) -> &'static str {
            crate::channels::wechat::NAME
        }
        async fn run(self: Arc<Self>, _: crate::daemon::Port, stop: tokio_util::sync::CancellationToken) {
            stop.cancelled().await;
        }
        async fn deliver_notice(&self, _: &str) -> bool {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A primary-only WeChat binding keeps its own acknowledgement across ordinary deliveries.
    #[tokio::test]
    async fn a_desktop_receipt_keeps_an_unavailable_primary_wechat_owed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().into() };
        let mut settings = Settings::default();
        settings.channels.wechat.enabled = true;
        settings.notify.channels = vec![NotifyChannel::Desktop];
        let primary = Arc::new(Primary(AtomicBool::new(false)));
        let outlets = Outlets::default();
        outlets.set(Channels::of(vec![primary.clone()]));
        let notifier = Notifier::build(&settings, &paths, dir.path(), false).with_outlets(&outlets);
        let outbox = Outbox::new(paths.outbox());
        let id = outbox.queue(AlertLevel::Notice, "run", "report", None).unwrap();

        // The desktop test outlet accepts. A fresh outbox reader must still see the WeChat debt.
        let sent = deliver_recorded(&paths, &outbox, &notifier, &id).await;
        assert_eq!(sent.delivered, ["desktop notification"]);
        let receipt = Outbox::new(paths.outbox()).notice(&id).unwrap();
        assert_eq!(receipt.wechat_push, Some(PushReceipt::Pending));
        assert!(receipt.is_open());
        // A retry while the window is closed remains pending. Only ClawBot receives the retry.
        assert_eq!(notifier.deliver("report", true).await.wechat_push, Some(PushReceipt::Pending));
        primary.0.store(true, Ordering::SeqCst);
        let sent = notifier.deliver("report", true).await;
        assert_eq!(sent.delivered, ["wechat"]);
        outbox.record_attempt(&id, sent.delivered, sent.failed, sent.wechat_push).unwrap();
        assert!(outbox.open().is_empty());
    }

    /// A stale outbox snapshot cannot authorize another external delivery.
    #[tokio::test]
    async fn an_unreadable_receipt_defers_dispatch_and_listing_reports_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().into() };
        let outbox = Outbox::new(paths.outbox());
        let id = outbox.queue(AlertLevel::Notice, "test", "message", None).unwrap();
        assert!(outbox.notice(&id).is_some());
        // A prior open snapshot cannot prove that another process has not delivered it since.
        let saved = paths.home.join("saved.jsonl");
        std::fs::rename(outbox.path(), &saved).unwrap();
        std::fs::create_dir(outbox.path()).unwrap();
        let mut notifier = Notifier::of_outlets(&paths, Outlets::default());
        notifier.channels.push(Channel::Desktop);
        let sent = deliver_recorded(&paths, &outbox, &notifier, &id).await;
        assert!(sent.delivered.is_empty());
        assert_eq!(sent.failed.len(), 1);
        assert!(list(&paths, true).is_err());
        std::fs::remove_dir(outbox.path()).unwrap();
        std::fs::rename(saved, outbox.path()).unwrap();
        assert_eq!(deliver_recorded(&paths, &outbox, &notifier, &id).await.delivered, ["desktop notification"]);
    }

    /// The send-only outlet re-reads pairing at dispatch, including after the last chat unpairs.
    #[tokio::test]
    async fn an_empty_telegram_recipient_list_does_not_close_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().into() };
        let mut notifier = Notifier::of_outlets(&paths, Outlets::default());
        notifier.channels.push(Channel::Telegram {
            api: TelegramApi::new("https://api.example.com", "unused"),
            access: paths.telegram_access(),
        });
        let outbox = Outbox::new(paths.outbox());
        let id = outbox.queue(AlertLevel::Notice, "run", "report", None).unwrap();
        let sent = deliver_recorded(&paths, &outbox, &notifier, &id).await;
        assert!(sent.delivered.is_empty());
        assert_eq!(sent.failed.len(), 1);
        assert!(outbox.notice(&id).unwrap().is_open());
    }

    #[tokio::test]
    async fn wechat_uses_one_route_and_keeps_keys_out_of_receipts() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().into() };
        let store = SecretStore::open(&paths.home).unwrap();
        for (handle, key) in [("channels/wecom", "fixture-robot-key"), ("channels/serverchan", "fixture-send-key")] {
            store.set(&Handle::parse(handle).unwrap(), key).unwrap();
        }
        let settings: Settings = serde_json::from_value(json!({"notify":{"telegram":false,"channels":[
            {"type":"webhook","format":"wecom","keySecret":"cred://channels/wecom"},
            {"type":"webhook","format":"serverchan","keySecret":"cred://channels/serverchan"}
        ]}}))
        .unwrap();
        let primary = Arc::new(Primary(AtomicBool::new(true)));
        let outlets = Outlets::default();
        outlets.set(Channels::of(vec![primary.clone()]));
        let build = || Notifier::build(&settings, &paths, dir.path(), false).with_outlets(&outlets);
        let notifier = build();
        let calls = Mutex::new(Vec::new());
        let wecom_accepts = AtomicBool::new(false);
        let serverchan_accepts = AtomicBool::new(true);
        let transport = |builder: reqwest::RequestBuilder| {
            let request = builder.build().unwrap();
            let url = request.url();
            let body = request.body().unwrap().as_bytes().unwrap();
            let reply = match url.host_str().unwrap() {
                "qyapi.weixin.qq.com" => {
                    assert_eq!(
                        (url.scheme(), url.path(), url.query()),
                        ("https", "/cgi-bin/webhook/send", Some("key=fixture-robot-key"))
                    );
                    let content: Value = serde_json::from_slice(body).unwrap();
                    assert!(!content["text"]["content"].as_str().unwrap().contains("fixture-robot-key"));
                    calls.lock().unwrap().push("wecom");
                    if wecom_accepts.load(Ordering::SeqCst) {
                        json!({"errcode":0})
                    } else {
                        json!({"errcode":42,"errmsg":format!("rejected {url}")})
                    }
                }
                "sctapi.ftqq.com" => {
                    assert_eq!((url.scheme(), url.path(), url.query()), ("https", "/fixture-send-key.send", None));
                    assert!(!String::from_utf8_lossy(body).contains("fixture-robot-key"));
                    calls.lock().unwrap().push("serverchan");
                    if serverchan_accepts.load(Ordering::SeqCst) {
                        json!({"code":0})
                    } else {
                        json!({"code":9,"message":format!("rejected {url}")})
                    }
                }
                _ => panic!("unexpected provider"),
            };
            std::future::ready(Ok(hyper::Response::new(reply.to_string()).into()))
        };
        let send = "Notice with fixture-robot-key in reported output";
        let result = notifier.deliver_with(send, false, &transport).await;
        assert_eq!(result.delivered, ["wechat"]);
        assert_eq!(result.wechat_push, Some(PushReceipt::Accepted));
        assert!(calls.lock().unwrap().is_empty());

        primary.0.store(false, Ordering::SeqCst);
        let result = notifier.deliver_with(send, false, &transport).await;
        assert_eq!(result.delivered, ["ServerChan"]);
        assert_eq!(calls.lock().unwrap().drain(..).collect::<Vec<_>>(), ["wecom", "serverchan"]);
        wecom_accepts.store(true, Ordering::SeqCst);
        let result = notifier.deliver_with(send, false, &transport).await;
        assert_eq!(result.delivered, ["WeCom"]);
        assert_eq!(calls.lock().unwrap().drain(..).collect::<Vec<_>>(), ["wecom"]);

        // Two HTTP successes with business errors do not close the notice. Reopening the
        // window after restart satisfies it without re-sending through either webhook.
        wecom_accepts.store(false, Ordering::SeqCst);
        serverchan_accepts.store(false, Ordering::SeqCst);
        let result = notifier.deliver_with(send, false, &transport).await;
        assert_eq!(result.wechat_push, Some(PushReceipt::Pending));
        let outbox = Outbox::new(paths.outbox());
        let id = outbox.queue(AlertLevel::Notice, "test", "pending", None).unwrap();
        outbox.record_attempt(&id, result.delivered, result.failed, result.wechat_push).unwrap();
        assert!(Outbox::new(paths.outbox()).open().iter().any(|n| n.id == id));
        let recorded = std::fs::read_to_string(paths.outbox()).unwrap();
        for private in ["fixture-robot-key", "fixture-send-key", "https://", "rejected"] {
            assert!(!recorded.contains(private));
            assert!(!format!("{settings:?}").contains(private));
        }
        calls.lock().unwrap().clear();
        primary.0.store(true, Ordering::SeqCst);
        let result = build().deliver_with("pending", true, &transport).await;
        outbox.record_attempt(&id, result.delivered, result.failed, result.wechat_push).unwrap();
        assert!(outbox.open().is_empty());
        assert!(calls.lock().unwrap().is_empty());

        // Rotating a key takes effect at the next dispatch using the same notifier.
        store.set(&Handle::parse("channels/serverchan").unwrap(), "second-fixture").unwrap();
        let rotated =
            notifier.fallbacks[1].request(&notifier.client, dir.path(), "NyPi", "ok").unwrap().build().unwrap();
        assert_eq!(rotated.url().path(), "/second-fixture.send");
        let invalid: Settings = serde_json::from_value(json!({"notify":{"channels":[{
            "type":"webhook","format":"wecom","keySecret":"mistaken-raw-value"
        }]}}))
        .unwrap();
        let result = Notifier::build(&invalid, &paths, dir.path(), false).send_all("test").await;
        assert_eq!(result.wechat_push, Some(PushReceipt::Pending));
        assert!(!result.failed[0].contains("mistaken-raw-value"));
    }

    #[test]
    fn wechat_webhooks_use_the_provider_payload_and_business_acknowledgement() {
        let client = webhook_client();
        let body = |format| {
            let r = webhook_request(&client, "https://push.example.com/notice", format, "NyPi", "提醒 & done")
                .build()
                .unwrap();
            r.body().unwrap().as_bytes().unwrap().to_vec()
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&body(WebhookFormat::Wecom)).unwrap(),
            json!({"msgtype":"text","text":{"content":"NyPi\n提醒 & done"}})
        );
        let private = NotifyChannel::Webhook {
            key_secret: None,
            url: "https://example.com/private-fixture".into(),
            format: WebhookFormat::Wecom,
            headers: BTreeMap::from([("X-Test".into(), "header-fixture".into())]),
        };
        assert!(!format!("{private:?}").contains("fixture"));
        let form = String::from_utf8(body(WebhookFormat::Serverchan)).unwrap();
        assert!(form.starts_with("title=NyPi&desp=") && form.contains("%26"));
        for (format, field) in [(WebhookFormat::Wecom, "errcode"), (WebhookFormat::Serverchan, "code")] {
            assert!(webhook_accepted(format, &serde_json::to_vec(&json!({field:0})).unwrap()));
            for bad in [json!({field:1}), json!({}), json!({field:"0"})] {
                assert!(!webhook_accepted(format, &serde_json::to_vec(&bad).unwrap()));
            }
        }
    }

    /// Accept requests and keep each one's head and body.
    async fn mock() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    buffer.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if body.len() >= length {
                            sink.lock().unwrap().push((head.to_string(), body.to_string()));
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
            }
        });
        (format!("http://{address}"), seen)
    }

    #[tokio::test]
    async fn webhooks_and_commands_get_every_notice() {
        let (base, seen) = mock().await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("mail.txt");
        let mut settings = Settings::default();
        settings.notify.telegram = false;
        settings.notify.channels = vec![
            NotifyChannel::Webhook {
                key_secret: None,
                url: format!("{base}/slack"),
                format: WebhookFormat::Slack,
                headers: BTreeMap::new(),
            },
            NotifyChannel::Webhook {
                key_secret: None,
                url: format!("{base}/ntfy"),
                format: WebhookFormat::Text,
                headers: BTreeMap::new(),
            },
            NotifyChannel::Command {
                command: vec!["sh".into(), "-c".into(), format!("cat > {}", out.display())],
                stdin: Some("Subject: {title}\n\n{text}\n".into()),
            },
            NotifyChannel::Webhook {
                key_secret: None,
                url: "https://hooks.example/${NYPI_TEST_UNSET_WEBHOOK_SECRET}".into(),
                format: WebhookFormat::Slack,
                headers: BTreeMap::new(),
            },
        ];
        let paths = Paths { home: dir.path().to_path_buf() };
        let notifier = Notifier::from_settings(&settings, &paths, Path::new("/work/site"), true).unwrap();
        assert_eq!(notifier.channels().len(), 3, "{:?}", notifier.channels());
        assert!(
            notifier.problems.iter().any(|p| p.contains("NYPI_TEST_UNSET_WEBHOOK_SECRET")),
            "{:?}",
            notifier.problems
        );
        assert!(notifier.channels().iter().all(|c| !c.contains("/slack")), "a webhook URL is never shown");

        let failures = notifier.send("Done: the deploy finished.").await;
        assert!(failures.is_empty(), "{failures:?}");
        let seen = seen.lock().unwrap().clone();
        let slack = seen.iter().find(|(head, _)| head.starts_with("POST /slack")).unwrap();
        let body: serde_json::Value = serde_json::from_str(&slack.1).unwrap();
        assert_eq!(body["text"], "*NyPi · Lucia · site*\nDone: the deploy finished.");
        let ntfy = seen.iter().find(|(head, _)| head.starts_with("POST /ntfy")).unwrap();
        assert!(ntfy.0.to_lowercase().contains("title: nypi · lucia · site") && ntfy.1 == "Done: the deploy finished.");
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "Subject: NyPi · Lucia · site\n\nDone: the deploy finished.\n"
        );

        let mut broken = Settings::default();
        broken.notify.telegram = false;
        broken.notify.channels = vec![NotifyChannel::Command { command: vec!["false".into()], stdin: None }];
        let notifier = Notifier::from_settings(&broken, &paths, Path::new("/"), true).unwrap();
        assert!(notifier.send("x").await[0].contains("false exited"));
        broken.notify.channels.clear();
        assert!(Notifier::from_settings(&broken, &paths, Path::new("/"), true).is_none());
    }

    /// Decision D136: a webhook that answers with a redirect failed; the notice and its headers go
    /// nowhere the user did not name.
    #[tokio::test]
    async fn a_webhook_never_follows_a_redirect() {
        let (elsewhere, seen) = mock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 8192];
                let _ = socket.read(&mut request).await;
                let answer = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {elsewhere}/taken\r\nContent-Length: 0\r\nConnection: \
                     close\r\n\r\n"
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let mut settings = Settings::default();
        settings.notify.telegram = false;
        let headers = BTreeMap::from([("X-Token".to_string(), "for this webhook alone".to_string())]);
        settings.notify.channels =
            vec![NotifyChannel::Webhook { url, key_secret: None, format: WebhookFormat::Json, headers }];
        let notifier = Notifier::from_settings(&settings, &paths, Path::new("/"), false).unwrap();
        let sent = notifier.send_all("Done: the deploy finished.").await;
        assert!(sent.delivered.is_empty() && sent.failed[0].contains("307"), "{sent:?}");
        assert!(seen.lock().unwrap().is_empty(), "nothing followed the redirect");
    }

    /// Decision D132: a notice leaves the machine scrubbed, through one client for every
    /// webhook, and is kept in the outbox scrubbed too.
    #[tokio::test]
    async fn a_notice_is_scrubbed_before_it_is_kept_or_sent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let secret = "sk-notice-secret-0123456789abcdef";
        let store = nypi_vault::secrets::SecretStore::open(&paths.home).unwrap();
        store.set(&nypi_vault::secrets::Handle::parse("cred://notify/key").unwrap(), secret).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let received = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                // One request per connection here: read until its body is in.
                loop {
                    let read = stream.read(&mut buffer).await.unwrap();
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase().strip_prefix("content-length:").map(str::to_string)
                            })
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= length {
                            bodies.push(body.to_string());
                            break;
                        }
                    }
                    if read == 0 {
                        break;
                    }
                }
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
            bodies
        });
        let settings: Settings = serde_json::from_value(json!({
            "notify": { "telegram": false, "channels": [{ "type": "webhook", "url": url, "format": "json" }] }
        }))
        .unwrap();
        let notifier = Notifier::build(&settings, &paths, home.path(), false);
        let said = format!("Failed: the server answered 401 for {secret}");
        let notice = Notice { source: "run", level: AlertLevel::Error, text: &said, task: None, shown_in: None };
        assert!(post(&paths, Some(&notifier), notice).await.is_empty());
        assert!(notifier.send(&said).await.is_empty());
        let bodies = received.await.unwrap();
        assert_eq!(bodies.len(), 2);
        for body in &bodies {
            assert!(!body.contains(secret) && body.contains("Failed: the server answered 401"), "{body}");
        }
        let kept: Vec<String> = Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect();
        assert_eq!(kept.len(), 1);
        assert!(!kept[0].contains(secret), "{kept:?}");
    }
}
