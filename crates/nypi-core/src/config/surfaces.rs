//! The settings of what NyPi is reached through and kept running as (`settings.json`'s `hub`,
//! `relay`, `board`, `channels`, `notify`, and `update`): how machines and browsers find the hub,
//! which services the supervisor keeps, where notices go, and where releases come from. All of it
//! is the user's alone: no folder, here or on a device, may set any (`project.rs`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardSettings {
    /// The supervisor starts the board and starts it again when it stops.
    pub enabled: bool,
    pub port: u16,
    /// Serve on this machine only. A service that starts at login should not be on whatever
    /// network the machine joins unless the owner says so.
    pub local: bool,
}

impl Default for BoardSettings {
    fn default() -> Self {
        BoardSettings { enabled: true, port: 7878, local: true }
    }
}

/// The channels things reach Lucia through besides the interfaces (decision D81).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChannelSettings {
    pub webhook: WebhookSettings,
    pub telegram: TelegramChannelSettings,
    pub wechat: WechatSettings,
}

/// A personal WeChat binding is created on the hub by the user.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WechatSettings {
    pub enabled: bool,
}

/// The Telegram channel (decisions D91, D100): whether the hub runs it, and where its bot token
/// comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TelegramChannelSettings {
    /// The hub runs Telegram as a channel, when a bot token is set (decision D66, step 1).
    pub enabled: bool,
    /// The handle of the bot token in the secret store (`cred://channels/telegram`, set with
    /// `nypi secrets set channels/telegram`). Without one, `TELEGRAM_BOT_TOKEN` is read.
    pub bot_token_secret: Option<String>,
}

impl Default for TelegramChannelSettings {
    fn default() -> Self {
        TelegramChannelSettings { enabled: true, bot_token_secret: None }
    }
}

/// The inbound webhook: other programs of the owner's (a share sheet shortcut, a mail hook, a
/// chat bridge) hand Lucia something to file. Off unless turned on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebhookSettings {
    pub enabled: bool,
    /// Where it listens: this machine only, or its address in the tailnet.
    pub listen: String,
    /// The handle of the secret a caller must show (`nypi secrets set channels/webhook`).
    pub secret: String,
}

impl Default for WebhookSettings {
    fn default() -> Self {
        // 7681 is the hub's, 7682 the relay's (decision D100).
        WebhookSettings { enabled: false, listen: "127.0.0.1:7683".into(), secret: "cred://channels/webhook".into() }
    }
}

/// An entry built into the program (decisions D93, D97): where a machine first finds its hub,
/// and where a browser reaches the board. Unset in public builds, which work on the local
/// network until the user names an entry; someone building NyPi for their own domain sets
/// `NYPI_DEFAULT_ENTRY=host:port` when building.
pub const DEFAULT_ENTRY: Option<&str> = option_env!("NYPI_DEFAULT_ENTRY");

/// The port a hub takes machines on directly (decision D94).
pub const HUB_PORT: u16 = 7681;
/// Where the relay listens unless told otherwise: behind Cloudflare Tunnel or a reverse proxy
/// on the same machine (decision D94).
pub const RELAY_LISTEN: &str = "127.0.0.1:7682";

/// How machines reach this hub (decisions D80, D93, D94).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HubSettings {
    /// The supervisor starts the hub (`nypi hub run`) and starts it again when it stops or hangs.
    pub enabled: bool,
    /// The folder the hub works in; the user's home directory unless set.
    pub cwd: Option<String>,
    /// The addresses the hub takes machines on directly, with pinned TLS. `[]` opens no port:
    /// machines then come through the entry only. One address as a string is taken too.
    #[serde(deserialize_with = "addresses")]
    pub listen: Vec<String>,
    /// `host:port` of a port forwarded on the router to this hub, offered to nodes as a direct
    /// address.
    pub public_address: Option<String>,
    /// Ask the router for a port by UPnP-IGD or NAT-PMP, and offer it to nodes.
    pub port_mapping: bool,
    /// Announce the hub on the local network by mDNS (`_nypi._tcp`).
    pub lan_discovery: bool,
    /// How often a linked personal node's standby copy is brought up to date, in minutes
    /// (decision D95); a decision of the Principal brings it forward, at most once a minute.
    pub standby_minutes: f64,
    /// How long a planned move waits for the Principal's activation to end before it is cut off
    /// and taken up again by the new hub.
    pub handover_wait_seconds: u64,
    /// How long the hub must have been silent before `nypi hub here --force` takes over.
    pub force_after_seconds: u64,
}

impl Default for HubSettings {
    fn default() -> Self {
        HubSettings {
            enabled: true,
            cwd: None,
            listen: vec![format!("0.0.0.0:{HUB_PORT}"), format!("[::]:{HUB_PORT}")],
            public_address: None,
            port_mapping: false,
            lan_discovery: true,
            standby_minutes: 5.0,
            handover_wait_seconds: 60,
            force_after_seconds: 120,
        }
    }
}

/// The relay this machine runs for the hub behind the entry (decision D94): HTTP and WebSocket,
/// meant to sit behind Cloudflare or a reverse proxy, which serves the entry's certificate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RelaySettings {
    /// The supervisor keeps `nypi relay run` going.
    pub enabled: bool,
    pub listen: String,
    /// The fingerprint of the only hub key the relay takes. None: the first hub to register
    /// claims the relay.
    pub hub_key: Option<String>,
    /// The most one relayed link may carry, in kilobits per second each way; 0 for no limit.
    pub max_kbps_per_link: u64,
    /// Take the client's address from what the proxy in front says: true when the relay is
    /// reached only through Cloudflare or a reverse proxy. It is believed only from a connection
    /// on loopback, where that proxy is (decision D99).
    pub trust_proxy: bool,
    /// The one header the proxy sets the client's address in (`X-Real-IP`, say). None: the first
    /// of `CF-Connecting-IP`, `X-Real-IP`, and the last address of `X-Forwarded-For`.
    pub trusted_header: Option<String>,
    /// New connections one address may open in a minute.
    pub per_ip_per_minute: u32,
    /// Connections waiting for the hub to answer them, at most.
    pub max_waiting: usize,
}

impl Default for RelaySettings {
    fn default() -> Self {
        RelaySettings {
            enabled: false,
            listen: RELAY_LISTEN.to_string(),
            hub_key: None,
            max_kbps_per_link: 2048,
            trust_proxy: true,
            trusted_header: None,
            per_ip_per_minute: 120,
            max_waiting: 64,
        }
    }
}

/// What the supervisor does about new releases (decision D98).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    /// No checks in the background; `nypi update` still works by hand.
    Off,
    /// Check now and then, and tell the user once of each new release.
    #[default]
    Notify,
    /// Check, and apply a new release when this machine is idle (and within the window).
    Auto,
}

/// `update` in `settings.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    /// `<owner>/<repo>` on GitHub whose releases this machine takes.
    pub repo: String,
    pub mode: UpdateMode,
    pub check_interval_hours: f64,
    /// Local hours an automatic update may be applied in, such as `"02:00-05:00"`.
    pub auto_apply_window: Option<String>,
    /// Apply automatically on a machine that runs the relay too; otherwise it is only told.
    pub auto_relay: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        UpdateSettings {
            repo: UpdateSettings::default_repo(),
            mode: UpdateMode::Notify,
            check_interval_hours: 6.0,
            auto_apply_window: None,
            auto_relay: false,
        }
    }
}

impl UpdateSettings {
    /// The public repository releases come from, as `Cargo.toml` names it; a fork changes that
    /// line, or `update.repo` in `settings.json`. Kept with the setting it is the default of; the
    /// updater itself is the program's (`nypi-cli`, decision D126).
    pub fn default_repo() -> String {
        let url = env!("CARGO_PKG_REPOSITORY");
        url.trim_end_matches('/').trim_end_matches(".git").trim_start_matches("https://github.com/").to_string()
    }

    /// The mode in effect on a machine that runs the relay when `relay` is true: a relay never
    /// restarts by itself mid-rollout unless `autoRelay` says it may.
    pub fn effective_mode(&self, relay: bool) -> UpdateMode {
        match self.mode {
            UpdateMode::Auto if relay && !self.auto_relay => UpdateMode::Notify,
            mode => mode,
        }
    }
}

fn addresses<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<String>),
        One(String),
        None(()),
    }
    Ok(match OneOrMany::deserialize(deserializer)? {
        OneOrMany::Many(addresses) => addresses,
        OneOrMany::One(address) if address.trim().is_empty() => Vec::new(),
        OneOrMany::One(address) => vec![address],
        OneOrMany::None(()) => Vec::new(),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotifySettings {
    /// Push reports to paired Telegram chats from terminal sessions too.
    pub telegram: bool,
    /// Report a finished run that took at least this long (the user has probably looked away).
    pub after_seconds: u64,
    /// Report a run that has shown no progress for this long.
    pub stall_seconds: u64,
    /// Report an approval request still unanswered after this long.
    pub approval_seconds: u64,
    /// Channels besides Telegram that receive the same reports and alerts. A desktop
    /// notification unless set: being told must not depend on configuration (decision D57).
    /// `[]` turns them off.
    pub channels: Vec<NotifyChannel>,
}

/// An out-of-band channel for reports and alerts (principle A3).
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum NotifyChannel {
    /// A desktop notification (macOS Notification Center, or notify-send on Linux).
    Desktop,
    /// POST to a URL; `${NAME}` in the URL or headers resolves through the private key lookup.
    Webhook {
        /// Ordinary webhooks supply their destination. The WeChat providers have fixed HTTPS endpoints.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        url: String,
        /// WeCom and ServerChan resolve this handle only while sending.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_secret: Option<String>,
        #[serde(default)]
        format: WebhookFormat,
        #[serde(default)]
        headers: std::collections::BTreeMap<String, String>,
    },
    /// Run a program (no shell) with `{title}` and `{text}` substituted, for example sendmail.
    Command {
        command: Vec<String>,
        #[serde(default)]
        stdin: Option<String>,
    },
}

// User-supplied URLs, headers and command arguments can contain credentials.
impl std::fmt::Debug for NotifyChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Desktop => f.write_str("Desktop"),
            Self::Webhook { format, .. } => f.debug_struct("Webhook").field("format", format).finish_non_exhaustive(),
            Self::Command { .. } => f.debug_struct("Command").finish_non_exhaustive(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebhookFormat {
    /// `{"text": ...}` (Slack, Mattermost, Google Chat).
    #[default]
    Slack,
    /// WeCom group robot text JSON.
    Wecom,
    /// ServerChan Turbo form data.
    Serverchan,
    /// `{"content": ...}`.
    Discord,
    /// The text as the body, the title in a `Title` header (ntfy).
    Text,
    /// `{"title", "text", "source"}`.
    Json,
}

impl Default for NotifySettings {
    fn default() -> Self {
        NotifySettings {
            telegram: true,
            after_seconds: 120,
            stall_seconds: 600,
            approval_seconds: 60,
            channels: vec![NotifyChannel::Desktop],
        }
    }
}
