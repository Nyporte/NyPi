//! The hub's channels (decision D81): the ways things reach Lucia, and she the owner, that are
//! not an interface somebody sits at. A channel runs inside the daemon for as long as it does,
//! hands what comes in to the conversation through the same port an interface on the socket
//! uses, and may carry a notice out. Telegram is one (two-way: the
//! owner talks, hears, and answers there); the inbound webhook is another (one-way: other
//! programs of the owner's hand something in to be filed).
//!
//! Adding a channel is implementing `Channel` and naming it in `Channels::from_settings`. A
//! channel holds no model, no session, and no tool: what it takes in becomes a command for the
//! conversation, and the conversation's own rules apply to everything that follows.
//!
//! The channels a daemon runs are where its notices go too (decision D83): the hub hands them to
//! every notifier it makes (`notify::Outlets`, decision D128), every notice is offered to each
//! of them (`deliver_notice`) before the notifier's own ways out, and a service a channel runs
//! (Telegram) is not reached a second time from the notifier.

use std::sync::Arc;

use async_trait::async_trait;
use nypi_core::config::{Paths, Settings};
use tokio_util::sync::CancellationToken;

use crate::daemon::{Port, log};

pub mod telegram;
pub mod webhook;
pub mod wechat;

#[async_trait]
pub trait Channel: Send + Sync + 'static {
    /// The channel's name, as records, notices, and the heartbeat name it.
    fn name(&self) -> &'static str;

    /// A live binding service appears as a channel only while a bound account is running.
    fn active(&self) -> bool {
        true
    }

    /// Take what comes in on this channel and hand it to the conversation through `port`, until
    /// `shutdown`. A channel that cannot start says why in the log and returns.
    async fn run(self: Arc<Self>, port: Port, shutdown: CancellationToken);

    /// Tell the owner `text` on this channel. False when it cannot reach them now (it is not
    /// running, nobody is paired, it only takes things in).
    async fn deliver_notice(&self, text: &str) -> bool;
}

/// Register the exchange before dispatch, and keep the provider's message outstanding until
/// the shell handles it. The response and any later model output still use the normal record stream.
async fn prompt<K: Clone + PartialEq>(
    port: &Port,
    tracker: &mut nypi_hub_proto::ExchangeTracker<K>,
    key: K,
    text: &str,
    files: &[nypi_core::attachments::UserAttachment],
) -> bool {
    let id = format!("{}{}", crate::daemon::CHANNEL_ID, uuid::Uuid::now_v7().simple());
    tracker.sent(id.clone(), key);
    if port.submit(crate::link::message_with(&id, text, files, None)).await {
        true
    } else {
        tracker.unsent(&id);
        false
    }
}

/// A settled task's user-facing lines, in the same order on every channel.
fn report_lines(settled: &crate::records::Settled) -> Vec<String> {
    settled
        .answer()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .chain(settled.sources.clone())
        .chain(crate::records::settled_note(settled).map(|n| n.sentence()))
        .collect()
}

/// Validate and store a channel attachment through the vault's one ingestion path.
async fn store_attachment(
    paths: &Paths,
    name: String,
    bytes: Vec<u8>,
) -> anyhow::Result<nypi_core::attachments::UserAttachment> {
    let root = paths.vault();
    tokio::task::spawn_blocking(move || {
        let vault = nypi_vault::vault::Vault::open(&root)?;
        nypi_core::attachments::store(&vault, &name, &bytes)
    })
    .await?
    .map_err(anyhow::Error::from)
}

/// The channels a hub runs.
#[derive(Clone, Default)]
pub struct Channels(Vec<Arc<dyn Channel>>);

impl Channels {
    /// The channels the settings turn on. `telegram` is the Telegram channel's setup, when its
    /// bot token is there and no other process holds the bridge.
    pub fn from_settings(paths: &Paths, settings: &Settings, telegram: Option<telegram::Setup>) -> Channels {
        let mut channels: Vec<Arc<dyn Channel>> = Vec::new();
        if let Some(setup) = telegram {
            channels.push(Arc::new(telegram::TelegramChannel::new(setup)));
        }
        if settings.channels.webhook.enabled {
            match webhook::IngestWebhookChannel::new(paths, &settings.channels.webhook) {
                Ok(channel) => channels.push(Arc::new(channel)),
                // Not started rather than started open: a webhook without its secret takes nothing.
                Err(error) => log(&format!("the inbound webhook is off: {error:#}")),
            }
        }
        Channels(channels)
    }

    /// The daemon keeps the binding service even before the first QR scan.
    pub(crate) fn with_wechat(&mut self, paths: &Paths, settings: &Settings, start_bound: bool) -> wechat::Binder {
        let (channel, binder) =
            wechat::Live::new(paths, &settings.retry, start_bound && settings.channels.wechat.enabled);
        self.0.push(channel);
        binder
    }

    pub fn of(channels: Vec<Arc<dyn Channel>>) -> Channels {
        Channels(channels)
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.iter().filter(|channel| channel.active()).map(|channel| channel.name()).collect()
    }

    /// Run every channel on the conversation `port` reaches, until `shutdown`.
    pub fn spawn(&self, port: &Port, shutdown: &CancellationToken) -> Vec<tokio::task::JoinHandle<()>> {
        self.0.iter().map(|channel| tokio::spawn(channel.clone().run(port.clone(), shutdown.clone()))).collect()
    }

    /// Tell the owner `text` on every channel that can; the names of those that did.
    pub async fn deliver_notice(&self, text: &str, wechat_only: bool) -> Vec<&'static str> {
        let mut told = Vec::new();
        for channel in &self.0 {
            if (!wechat_only || channel.name() == wechat::NAME) && channel.deliver_notice(text).await {
                told.push(channel.name());
            }
        }
        told
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::notify::{Notifier, Outlets};
    use nypi_core::inspector::AlertLevel;
    use nypi_core::outbox::Outbox;

    /// A channel that writes down what it is asked to tell.
    struct Recorder(Mutex<Vec<String>>);

    #[async_trait]
    impl Channel for Recorder {
        fn name(&self) -> &'static str {
            "recorder"
        }

        async fn run(self: Arc<Self>, _port: Port, shutdown: CancellationToken) {
            shutdown.cancelled().await
        }

        async fn deliver_notice(&self, text: &str) -> bool {
            self.0.lock().unwrap().push(text.to_string());
            true
        }
    }

    fn notice(text: &str) -> crate::notify::Notice<'_> {
        crate::notify::Notice { source: "watchdog", level: AlertLevel::Warning, text, task: None, shown_in: None }
    }

    #[tokio::test]
    async fn a_notice_goes_through_the_channels_the_daemon_runs() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let outbox = Outbox::new(paths.outbox());

        // No channel runs yet: the notice waits in the outbox.
        let outlets = Outlets::default();
        let hub = Notifier::of_outlets(&paths, outlets.clone());
        crate::notify::post(&paths, Some(&hub), notice("the backup did not run")).await;
        assert_eq!(outbox.open().len(), 1);
        assert_eq!(crate::notify::flush(&paths, Some(&hub)).await, 0, "nowhere to send it yet");

        let recorder = Arc::new(Recorder(Mutex::default()));
        outlets.set(Channels::of(vec![recorder.clone()]));
        crate::notify::post(&paths, Some(&hub), notice("the build is stuck")).await;
        assert_eq!(*recorder.0.lock().unwrap(), ["the build is stuck"]);
        // The one waiting is offered again when the outbox is flushed, and both are through.
        assert_eq!(crate::notify::flush(&paths, Some(&hub)).await, 1);
        assert!(recorder.0.lock().unwrap().contains(&"the backup did not run".to_string()));
        assert!(outbox.open().is_empty(), "every notice reached the owner");

        // Through a notifier of the hub's runtime too, labelled as the notifier labels it.
        // No service of its own (the desktop's is the default): only the running channels.
        let mut settings = nypi_core::config::Settings::default();
        settings.notify.channels = Vec::new();
        let notifier = Notifier::build(&settings, &paths, home.path(), false).with_outlets(&outlets);
        crate::notify::post(&paths, Some(&notifier), notice("disk almost full")).await;
        assert!(recorder.0.lock().unwrap().last().unwrap().ends_with("] disk almost full"));

        // The hub stopped: its channels are not offered notices any more.
        outlets.clear();
        crate::notify::post(&paths, Some(&notifier), notice("after the hub")).await;
        assert_eq!(recorder.0.lock().unwrap().len(), 3);
        assert_eq!(outbox.open().len(), 1);
    }
}
