//! Proactive reports (principles A3, B6): run results, stalls, unanswered approvals, and watchdog
//! alerts reach the user out of band, so someone who walked away from the terminal still hears
//! about them. Every notice goes to every configured channel: paired Telegram chats (send-only, so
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
use nypi_core::outbox::Outbox;
use nypi_core::runtime::{RunOutcome, Runtime, RuntimeEvent};
use nypi_core::status::StatusKind;
use serde_json::{Value, json};

use crate::channels::Channels;
use crate::channels::telegram::api::{Access, TelegramApi};
use crate::records::{HubRecord, agent_event};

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
            Channel::Telegram { access, .. } => {
                format!("Telegram ({} paired chat(s))", Access::load(access).allowed_chat_ids.len())
            }
            Channel::Desktop => "desktop notification".into(),
            Channel::Webhook { url, format, .. } => {
                let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("?");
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
    async fn deliver(&self, text: &str) -> Sent {
        let mut sent = Sent::default();
        if let Some(channels) = self.current() {
            sent.delivered = channels.deliver_notice(text).await.into_iter().map(str::to_string).collect();
        }
        sent
    }
}

/// Sends every notice to every channel.
pub struct Notifier {
    label: String,
    /// The NyPi home.
    home: std::path::PathBuf,
    /// The channels the hub runs, offered each notice first.
    outlets: Outlets,
    channels: Vec<Channel>,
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
        (!notifier.channels.is_empty()).then_some(notifier)
    }

    /// The notifier of a hub's runtime: its own channels, after the channels the hub runs, which
    /// it always has, even with no channel of its own.
    pub fn of_hub(runtime: &Runtime, outlets: &Outlets) -> Self {
        Self::build(&runtime.settings, &runtime.paths, &runtime.cwd, true).with_outlets(outlets)
    }

    /// No channel of its own: only those the hub runs.
    pub fn of_outlets(paths: &Paths, outlets: Outlets) -> Self {
        Notifier {
            label: String::new(),
            home: paths.home.clone(),
            outlets,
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
        !self.channels.is_empty() || self.outlets.current().is_some()
    }

    /// Every channel that could be set up, and what went wrong with the others.
    pub fn build(settings: &Settings, paths: &Paths, cwd: &Path, telegram: bool) -> Self {
        let place = place(cwd);
        let mut notifier = Notifier {
            label: format!("{} · {place}", settings.agent_name),
            home: paths.home.clone(),
            outlets: Outlets::default(),
            channels: Vec::new(),
            problems: Vec::new(),
            client: webhook_client(),
        };
        if telegram && settings.notify.telegram {
            let access = paths.telegram_access();
            let paired = !Access::load(&access).allowed_chat_ids.is_empty();
            match TelegramApi::from_settings(paths, settings) {
                Ok(Some(api)) if paired => notifier.channels.push(Channel::Telegram { api, access }),
                Ok(Some(_)) => notifier
                    .problems
                    .push("Telegram: no chat is paired yet (nypi status shows the pairing code)".into()),
                Ok(None) => notifier
                    .problems
                    .push("Telegram: no bot token (TELEGRAM_BOT_TOKEN, or channels.telegram.botTokenSecret)".into()),
                Err(why) => notifier.problems.push(format!("Telegram: {why}")),
            }
        }
        for config in &settings.notify.channels {
            match config {
                NotifyChannel::Desktop => notifier.channels.push(Channel::Desktop),
                NotifyChannel::Webhook { url, format, headers } => {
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
        running.chain(self.own().map(Channel::describe)).collect()
    }

    /// The notifier's own channels, without a Telegram the hub's channel already carries.
    fn own(&self) -> impl Iterator<Item = &Channel> {
        let telegram_runs = self.outlets.carries(crate::channels::telegram::NAME);
        self.channels.iter().filter(move |channel| !(telegram_runs && matches!(channel, Channel::Telegram { .. })))
    }

    /// Send `text` everywhere. Returns one message per channel that failed; callers that run
    /// in a terminal UI ignore them rather than print over the screen.
    pub async fn send(&self, text: &str) -> Vec<String> {
        self.send_all(text).await.failed
    }

    /// Send `text` everywhere and say which channels took it. It is scrubbed first, as the
    /// secret store reads now: a notice leaves the machine whole, and a run's report or an error
    /// may quote what a tool saw.
    pub async fn send_all(&self, text: &str) -> Sent {
        let text = &nypi_core::shared::live_scrubber(&self.home).scrub(text);
        // The channels the hub runs first; the hub's Telegram channel is the one that reaches
        // Telegram there, never a second, send-only one.
        let labelled = match self.label.is_empty() {
            true => text.to_string(),
            false => format!("[{}] {text}", self.label),
        };
        let mut sent = self.outlets.deliver(&labelled).await;
        for channel in self.own() {
            match tokio::time::timeout(SEND_TIMEOUT, self.send_one(channel, text))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
            {
                Ok(()) => sent.delivered.push(channel.describe()),
                Err(error) => sent.failed.push(format!("{}: {error:#}", channel.describe())),
            }
        }
        sent
    }

    async fn send_one(&self, channel: &Channel, text: &str) -> anyhow::Result<()> {
        let title = format!("NyPi · {}", self.label);
        match channel {
            Channel::Telegram { api, access } => {
                // One chat taking it is a delivery; the error is the last chat's that did not.
                let (mut reached, mut problem) = (false, None);
                for chat in Access::load(access).allowed_chat_ids {
                    match api.try_send_text(chat, &format!("[{}] {text}", self.label)).await {
                        Ok(()) => reached = true,
                        Err(error) => problem = Some(error),
                    }
                }
                match problem {
                    Some(error) if !reached => Err(error),
                    _ => Ok(()),
                }
            }
            Channel::Desktop => desktop(&self.home, &title, text).await,
            Channel::Webhook { url, format, headers } => {
                let client = &self.client;
                let mut request = match format {
                    WebhookFormat::Slack => client.post(url).json(&json!({ "text": format!("*{title}*\n{text}") })),
                    WebhookFormat::Discord => {
                        client.post(url).json(&json!({ "content": format!("**{title}**\n{text}") }))
                    }
                    WebhookFormat::Json => {
                        client.post(url).json(&json!({ "title": title, "text": text, "source": "nypi" }))
                    }
                    WebhookFormat::Text => client.post(url).header("Title", title.clone()).body(text.to_string()),
                };
                for (key, value) in headers {
                    request = request.header(key, value);
                }
                let response = request.send().await?;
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
/// dependency compiled without `cfg(test)`. A `nypi` that was installed or started with
/// `cargo run` is neither.
fn under_test() -> bool {
    static UNDER_TEST: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::current_exe().is_ok_and(|exe| built_for_tests(&exe)));
    cfg!(test) || *UNDER_TEST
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

/// Give a notice to NyPi.app and say whether it took it. `run/app.json` is written once, at the
/// app's start, so it says which process the app is, not that it still answers: one that hangs, or
/// whose record outlived it and names another program by now, would keep the notice forever. Only
/// the notice's file being gone is the app's word; one not taken within `limits` (a running app's,
/// a started one's) is taken back, to be said another way, once.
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
    let taken = async {
        while handed.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    if tokio::time::timeout(limit, taken).await.is_ok() {
        return Ok(true);
    }
    // Removing it fails when the app took it at the last moment.
    Ok(std::fs::remove_file(&handed).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
}

/// A handed notice's file, removed if it is still there.
struct TakenBack<'a>(&'a Path);

impl Drop for TakenBack<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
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
/// renamed, which the app shows and removes.
fn hand_to_app(home: &Path, title: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let folder = Paths { home: home.to_path_buf() }.app_notices();
    std::fs::create_dir_all(&folder)?;
    let name = format!("{}-{}", chrono::Utc::now().timestamp_millis(), uuid::Uuid::new_v4().simple());
    let draft = folder.join(format!("{name}.tmp"));
    let file = folder.join(format!("{name}.json"));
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

/// Record a notice in the outbox, then send it to every channel (decision D57). The record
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
    let sent = match notifier {
        Some(notifier) => notifier.send_all(text).await,
        // Nowhere to send it from here: it waits in the outbox for a process that has.
        None => Sent::default(),
    };
    if let Some(id) = id
        && (!sent.delivered.is_empty() || !sent.failed.is_empty())
    {
        let _ = Outbox::new(paths.outbox()).record_attempt(id, sent.delivered, sent.failed.clone());
    }
    sent.failed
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

/// Send the open notices that are due again, and keep the outbox from growing for ever. Returns
/// how many a channel took this time.
pub async fn flush(paths: &Paths, notifier: Option<&Notifier>) -> usize {
    compact(paths).await;
    let Some(notifier) = notifier.filter(|notifier| notifier.reaches_anything()) else { return 0 };
    let outbox = Outbox::new(paths.outbox());
    let now = chrono::Utc::now();
    let mut reached = 0;
    for notice in outbox.open().into_iter().filter(|n| n.retry_due(now)) {
        let sent = notifier.send_all(&notice.text).await;
        reached += usize::from(!sent.delivered.is_empty());
        let _ = outbox.record_attempt(&notice.id, sent.delivered, sent.failed);
    }
    reached
}

/// The notices the user has not heard, marked as shown by `front_end`: what a front end prints
/// when it opens, so being away never means not being told.
pub fn missed(paths: &Paths, front_end: &str) -> Vec<nypi_core::outbox::Notice> {
    let outbox = Outbox::new(paths.outbox());
    let open = outbox.open();
    for notice in &open {
        let _ = outbox.mark_seen(&notice.id, front_end);
    }
    open
}

/// One line for a missed notice: when it was raised, and what it says.
pub fn missed_line(notice: &nypi_core::outbox::Notice) -> String {
    let when = chrono::DateTime::parse_from_rfc3339(&notice.at)
        .map(|t| t.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| "?".into());
    format!("While you were away ({when}, {}): {}", notice.source, notice.text)
}

/// `nypi notices`: what NyPi tried to tell the user, and whether it arrived. Listing the open
/// ones in a terminal shows them, so they are marked seen.
pub fn list(paths: &Paths, all: bool) -> anyhow::Result<i32> {
    let outbox = Outbox::new(paths.outbox());
    let notices = outbox.load();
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
        crate::outln!("{}  {when} UTC  {:<9}  {}", notice.id, notice.source, notice.state());
        crate::outln!("    {}", notice.text.split_whitespace().collect::<Vec<_>>().join(" "));
        for failure in &notice.failed {
            crate::outln!("    failed: {failure}");
        }
        if notice.is_open() {
            let _ = outbox.mark_seen(&notice.id, "nypi notices");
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
    let notifier = Notifier::build(settings, paths, cwd, true);
    for problem in &notifier.problems {
        println!("not set up: {problem}");
    }
    if notifier.channels.is_empty() {
        println!("No notification channel is set up. Add one to notify.channels in settings, for example:");
        println!("  \"notify\": {{ \"channels\": [ {{ \"type\": \"desktop\" }} ] }}");
        return 1;
    }
    let failures = notifier.send(text).await;
    for channel in notifier.channels() {
        let failed = failures.iter().find(|f| f.starts_with(&channel));
        match failed {
            Some(failure) => println!("FAILED  {failure}"),
            None => println!("sent    {channel}"),
        }
    }
    i32::from(!failures.is_empty())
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
        let away = missed(&paths, "terminal");
        assert_eq!(away.len(), 1);
        assert!(missed_line(&away[0]).starts_with("While you were away ("), "{}", missed_line(&away[0]));
        assert!(missed(&paths, "terminal").is_empty(), "shown once");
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
        assert_eq!(file.extension().unwrap(), "json");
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
        let starts = async |_: &Path, _: &Path| -> anyhow::Result<()> {
            for file in std::fs::read_dir(&folder)?.flatten() {
                std::fs::remove_file(file.path())?;
            }
            Ok(())
        };
        assert!(shown_by_app(home, "t", "x", app(), limits, starts).await.unwrap());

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
                url: format!("{base}/slack"),
                format: WebhookFormat::Slack,
                headers: BTreeMap::new(),
            },
            NotifyChannel::Webhook {
                url: format!("{base}/ntfy"),
                format: WebhookFormat::Text,
                headers: BTreeMap::new(),
            },
            NotifyChannel::Command {
                command: vec!["sh".into(), "-c".into(), format!("cat > {}", out.display())],
                stdin: Some("Subject: {title}\n\n{text}\n".into()),
            },
            NotifyChannel::Webhook {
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
        settings.notify.channels = vec![NotifyChannel::Webhook { url, format: WebhookFormat::Json, headers }];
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
