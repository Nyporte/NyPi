//! The hub at the entry (decision D94): its control connection to the relay, kept open with
//! backoff, and the data connections the relay asks it for. A data connection of kind `link` is
//! a machine's link, handed to `remote.rs` exactly as one that came straight over TCP: the
//! pinned TLS runs inside it. One of kind `board` is a browser's request, handed in the process to
//! the board the hub hosts (decision D127), which asks every such request for a browser session.

use super::*;
use base64::Engine;
use nypi_mesh::relay::{self, Control};
use nypi_mesh::ws::{self, Entry, Message};
use nypi_node::identity::Identity;

/// The longest wait between two tries to register with the relay.
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// The relay pings every 25 seconds; silence for this long means it is gone.
const SILENCE: Duration = Duration::from_secs(80);

/// What the hub needs at the entry.
struct AtEntry {
    entry: Entry,
    service: Service,
}

/// A retired node can use its former registration to confirm a move until the new hub
/// registers. Its service has no conversation, board, or node dispatch.
enum Service {
    Hub(Arc<remote::Remote>),
    Retired(Arc<remote::Retired>),
}

impl AtEntry {
    /// The entry as the settings write it, for a way through the relay.
    fn address(&self) -> String {
        self.entry.url().replacen("ws", "http", 1)
    }
}

/// How often a hub that follows its settings looks at the entry they name.
const ENTRY_LOOK: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(10) };

/// Keep the hub registered at its entry until dropped (decision D97): `entry` when it does not
/// `follow` the settings; else whatever `settings.json` names now, so an entry saved later with
/// `nypi hub up --entry` is taken without a restart. With no entry nothing is tried, and nothing
/// is said: the hub is on the local network only. A settings file that stops reading keeps the
/// entry of the last good read (decision D156), and the log says why once.
pub(crate) async fn follow(remote: Arc<remote::Remote>, entry: Option<String>, follow: bool) {
    let kept = nypi_core::config::KeptSettings::home(&remote.paths);
    let now = || match follow {
        true => kept.now(|why| log(&format!("warning: {why}"))).entry(),
        false => entry.clone(),
    };
    loop {
        let current = now();
        let changed = async {
            loop {
                tokio::time::sleep(ENTRY_LOOK).await;
                if follow && now() != current {
                    return;
                }
            }
        };
        match current.as_deref().and_then(Entry::parse) {
            Some(entry) => {
                let at = Arc::new(AtEntry { entry, service: Service::Hub(remote.clone()) });
                tokio::select! {
                    _ = keep(at) => {}
                    _ = changed => log("the entry changed; the hub registers at the one the settings name now"),
                }
            }
            None => changed.await,
        }
    }
}

/// Keep the hub registered at the entry until dropped.
pub(super) async fn serve_retired(entry: Option<String>, node: Arc<remote::Retired>) {
    if let Some(entry) = entry.as_deref().and_then(Entry::parse) {
        keep(Arc::new(AtEntry { entry, service: Service::Retired(node) })).await;
    }
}

async fn keep(at: Arc<AtEntry>) {
    let mut wait = Duration::from_secs(1);
    let mut told = false;
    loop {
        let started = tokio::time::Instant::now();
        match session(&at).await {
            Ok(()) => log(&format!("the relay at {} closed the hub's connection", at.entry.url())),
            Err(error) if !told || started.elapsed() > LONGEST_WAIT => {
                log(&format!("not registered at {}: {error:#}", at.entry.url()));
                told = true;
            }
            Err(_) => {}
        }
        if started.elapsed() > LONGEST_WAIT {
            wait = Duration::from_secs(1);
        }
        tokio::time::sleep(nypi_mesh::reach::jittered(wait)).await;
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

async fn session(at: &Arc<AtEntry>) -> anyhow::Result<()> {
    let (mut reader, mut writer) = ws::dial(&at.entry, relay::HUB_PATH, &[]).await?;
    let Some(Message::Text(first)) = reader.next().await? else { anyhow::bail!("the relay sent no challenge") };
    let Control::Challenge { nonce } = serde_json::from_str(&first)? else {
        anyhow::bail!("the relay sent no challenge")
    };
    let (paths, retiring) = match &at.service {
        Service::Hub(remote) => (&remote.paths, None),
        Service::Retired(node) => (&node.paths, Some(node.release.retiring_epoch)),
    };
    let key = Identity::load_or_create(&paths.hub_key())?;
    let instance = nypi_mesh::instance::Instance::load(paths).unwrap_or_default();
    let epoch = retiring.unwrap_or(instance.epoch.max(1));
    let signature = key.sign(&relay::registration(&nonce, epoch, &instance.instance_id));
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let register = Control::Register {
        public_key: encode(&key.public_key()),
        epoch,
        instance_id: instance.instance_id.clone(),
        signature: encode(&signature),
        proof: Some(nypi_mesh::epoch::prove(&key, epoch)),
    };
    writer.send(&Message::Text(serde_json::to_string(&register)?)).await?;
    let answer = tokio::time::timeout(Duration::from_secs(10), reader.next()).await??;
    match answer.map(|message| match message {
        Message::Text(text) => serde_json::from_str::<Control>(&text).ok(),
        _ => None,
    }) {
        Some(Some(Control::Registered { seen, max_kbps_per_link })) => {
            log(&format!("registered at {} at epoch {epoch} (the relay sees this hub at {seen})", at.entry.url()));
            if let Service::Hub(remote) = &at.service {
                if let Ok(seen) = seen.parse() {
                    *remote.directions.seen.lock().unwrap() = Some(seen);
                }
                remote.relay_kbps.store(max_kbps_per_link, std::sync::atomic::Ordering::SeqCst);
            }
        }
        Some(Some(Control::Refused { reason, epoch: Some(held), proof })) if held > epoch => {
            // Exactly one hub (decision D95): another holds the entry at a higher epoch. The
            // relay's word is a claim (decision D133): its hub's proof shows it, or that hub
            // itself when asked through the relay.
            if let Service::Hub(remote) = &at.service
                && !proof.is_some_and(|proof| remote.higher.shown(&proof))
            {
                remote.higher.ask(vec![nypi_mesh::pairing::Way::Relayed(at.address())]).await;
            }
            anyhow::bail!("the relay refused this hub: {reason}")
        }
        Some(Some(Control::Refused { reason, .. })) => anyhow::bail!("the relay refused this hub: {reason}"),
        _ => anyhow::bail!("the relay did not answer the registration"),
    }
    // Only pongs wait here, and a relay that pings faster than it reads gets fewer of them.
    let (say, mut said) = tokio::sync::mpsc::channel::<Message>(4);
    // Dropped with this registration, which a stopped or handed-over hub drops: the relay's
    // connection then closes instead of being kept open by its pings.
    let _writing = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        let mut pings = tokio::time::interval(Duration::from_secs(25));
        loop {
            let message = tokio::select! {
                Some(message) = said.recv() => message,
                _ = pings.tick() => Message::Ping(Vec::new()),
            };
            if writer.send(&message).await.is_err() {
                break;
            }
        }
    }));
    let mut confirmations = tokio::task::JoinSet::new();
    loop {
        match tokio::time::timeout(SILENCE, reader.next()).await {
            Err(_) => break Err(anyhow::anyhow!("the relay went silent")),
            Ok(Err(error)) => break Err(error.into()),
            Ok(Ok(None | Some(Message::Close))) => break Ok(()),
            Ok(Ok(Some(Message::Ping(bytes)))) => {
                let _ = say.try_send(Message::Pong(bytes));
            }
            Ok(Ok(Some(Message::Text(text)))) => {
                if let Ok(Control::Open { id, token, kind, from }) = serde_json::from_str(&text) {
                    let at = at.clone();
                    let retired = matches!(at.service, Service::Retired(_));
                    let opening = async move {
                        if let Err(error) = open(&at, &id, &token, &kind, from).await {
                            log(&format!("a relayed {kind} connection was not opened: {error}"));
                        }
                    };
                    if retired {
                        // A receipt query ends with its registration. A live hub's move link
                        // must outlast quiescence so it can still deliver the commit.
                        while confirmations.try_join_next().is_some() {}
                        if confirmations.len() < super::door::IN_ALL {
                            confirmations.spawn(opening);
                        }
                    } else {
                        tokio::spawn(opening);
                    }
                }
            }
            Ok(Ok(Some(_))) => {}
        }
    }
}

/// Open the data connection the relay asked for, and hand it on.
async fn open(at: &Arc<AtEntry>, id: &str, token: &str, kind: &str, from: String) -> std::io::Result<()> {
    let path = format!("{}{id}", relay::DATA_PATH);
    // Not begun after the hub's service ended: the link would hold the conversation. Once
    // dialed, `take` ends with the service itself.
    let headers = [(relay::TOKEN_HEADER, token)];
    let dial = ws::dial(&at.entry, &path, &headers);
    match &at.service {
        Service::Retired(node) => {
            if kind == "link" {
                let (reader, writer) = dial.await?;
                node.take(ws::into_stream(reader, writer), &from).await;
            }
        }
        Service::Hub(remote) => {
            let (reader, writer) = tokio::select! {
                dialed = dial => dialed?,
                _ = remote.ended.cancelled() => return Ok(()),
            };
            let stream = ws::into_stream(reader, writer);
            match kind {
                "link" => remote.take(stream, from, remote::Via::Relayed).await,
                "board" => match &remote.board {
                    Some(board) => board.serve_public(Box::new(stream)),
                    None => {
                        return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "this hub runs no board"));
                    }
                },
                _ => {}
            }
        }
    }
    Ok(())
}
