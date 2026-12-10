//! A link to one thread of the hub: the connection an interface holds, speaking the RPC
//! protocol over it. It goes to the daemon's socket when the daemon runs, and otherwise to a hub
//! the same process runs for itself (`daemon::Local`), so there is one way of talking to Lucia.
//! It reads the hub's records once, typed, where they arrive (`HubRecord`, decision D128), and
//! says NyPi's own lines as `ToHub`. What an interface draws and how it reads its keys is not
//! here (nypi-cli/src/client.rs). The board the hub hosts speaks for the user in the process,
//! through `board_host::Voice` (decision D127), not over a link.
//! `deliver` and `thread_session` are for a process that is not an interface: it hands the
//! daemon a prompt that is nobody's words, or asks which conversation a folder's thread holds.

use std::path::Path;

use nypi_core::config::Paths;
use nypi_core::place::DeviceFolder;
use nypi_core::runtime::Runtime;
use nypi_hub_proto::{AmbientFocus, ToHub};
use serde_json::{Value, json};

use crate::records::{FromHub, Hello, HubRecord};
use nypi_node::lines::{Lines, read_line};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::daemon::Local;

const NOT_RUNNING: &str = "The hub is not running. Start it for good with: nypi hub up\n\
                           (or run it in a terminal of its own: nypi hub run)";

/// The longest line an interface and the hub send each other, either way (decision D134): a prompt
/// with its images and a long session's messages fit, and a peer that never ends a line is cut off
/// before it fills memory.
pub const MAX_RECORD: usize = 64 << 20;

/// An interface's connection to one thread.
pub struct Link {
    lines: Lines<BufReader<Box<dyn AsyncRead + Send + Unpin>>>,
    write: Box<dyn AsyncWrite + Send + Unpin>,
    /// What the thread said about itself when this interface attached.
    pub hello: Hello,
    /// The hub this process runs for itself, when the link does not go to the daemon.
    own: Option<Local>,
}

impl Link {
    fn over(
        read: impl AsyncRead + Send + Unpin + 'static,
        write: impl AsyncWrite + Send + Unpin + 'static,
        own: Option<Local>,
    ) -> Link {
        let read: Box<dyn AsyncRead + Send + Unpin> = Box::new(read);
        Link {
            lines: Lines::new(BufReader::new(read), MAX_RECORD),
            write: Box::new(write),
            hello: Hello::default(),
            own,
        }
    }

    /// Attach to the daemon's thread at `cwd` (the home thread without one). `answers` says
    /// whether somebody at this interface can answer an approval. None when no daemon listens.
    pub async fn hub(paths: &Paths, cwd: Option<&Path>, answers: bool) -> anyhow::Result<Option<Link>> {
        let focus = cwd.map(|cwd| AmbientFocus { device: None, cwd: cwd.to_path_buf() });
        Link::attach(paths, ToHub::attach(focus.as_ref(), answers)).await
    }

    /// The hub's conversation, wherever this machine reaches it (decision D128): the hub's own
    /// socket when the hub runs here, else the hub this machine is a personal node of, the way a
    /// node links. `focus` is where this interface's owner is (a folder here, or one on a device).
    /// None when neither is there; an error when this machine is a node that cannot talk to it.
    pub async fn reach(paths: &Paths, focus: Option<&AmbientFocus>, answers: bool) -> anyhow::Result<Option<Link>> {
        if let Some(link) = Link::attach(paths, ToHub::attach(focus, answers)).await? {
            return Ok(Some(link));
        }
        Link::paired(paths, focus, answers).await
    }

    /// Attach to the daemon's thread whose place is `folder` on the device named `device`: the
    /// conversation is the hub's, and its files and shell are that device's.
    pub async fn at_device(paths: &Paths, device: &str, folder: &str, answers: bool) -> anyhow::Result<Option<Link>> {
        let focus = AmbientFocus { device: Some(device.to_string()), cwd: folder.into() };
        Link::attach(paths, ToHub::attach(Some(&focus), answers)).await
    }

    /// Where this link's work is done, as the hub said when it attached.
    pub fn focus(&self) -> Option<AmbientFocus> {
        self.hello.focus.clone()
    }

    /// Move this link's focus to `focus`, which the hub checks as it checks an attach line's: a
    /// folder that exists on the hub, or a folder on a device whose node is connected. The focus
    /// the hub took, or the hub's reason when it refused (the link is then where it was); an
    /// error when the connection is gone.
    pub async fn refocus(&mut self, focus: &AmbientFocus) -> anyhow::Result<Result<AmbientFocus, String>> {
        let line = ToHub::Focus { device: focus.device.clone(), cwd: focus.cwd.clone() };
        self.say(&line).await?;
        while let Some(record) = self.next().await? {
            match record.body {
                FromHub::Focused { focus } => return Ok(Ok(focus)),
                FromHub::HubRefused { reason } => return Ok(Err(reason)),
                // A record of the conversation, on a link that follows it.
                _ => {}
            }
        }
        anyhow::bail!("the hub closed the connection")
    }

    /// Attach to the hub this machine is a personal node of (decision D93), the way a node links
    /// (decision D94): directly when it can, else through the entry. `focus` is a folder on this
    /// machine (work asked from here is done here), or one on a device the hub reaches. None when
    /// this machine is no node of a hub; an error when it is an exec-only one, which carries out
    /// calls and cannot talk.
    pub async fn paired(paths: &Paths, focus: Option<&AmbientFocus>, answers: bool) -> anyhow::Result<Option<Link>> {
        let Some(instance) = nypi_mesh::instance::Instance::load(paths).filter(|instance| !instance.is_hub()) else {
            return Ok(None);
        };
        anyhow::ensure!(
            instance.trust == nypi_mesh::pairing::Trust::Personal,
            "this machine was admitted as exec-only: it carries out calls, and cannot talk to the hub (nypi \
             --standalone runs a session here)"
        );
        let settings = crate::mesh::read(paths);
        let reach = nypi_mesh::reach::Reach::local();
        let linked = nypi_mesh::reach::connect(paths, &settings, nypi_mesh::pairing::Purpose::Talk, &reach).await?;
        let mut link = Link::over(linked.read, linked.write, None);
        link.say(&ToHub::attach(focus, answers)).await?;
        link.greeted().await?;
        Ok(Some(link))
    }

    async fn attach(paths: &Paths, attach: ToHub) -> anyhow::Result<Option<Link>> {
        let Ok(stream) = UnixStream::connect(paths.hub_socket()).await else { return Ok(None) };
        let (read, write) = stream.into_split();
        let mut link = Link::over(read, write, None);
        link.say(&attach).await?;
        link.greeted().await?;
        Ok(Some(link))
    }

    /// Run the hub in this process on `runtime` and attach to its one thread.
    pub async fn local(runtime: Runtime, answers: bool) -> anyhow::Result<Link> {
        let (own, pipe) = Local::start(runtime, answers);
        let (read, write) = tokio::io::split(pipe);
        let mut link = Link::over(read, write, Some(own));
        link.greeted().await?;
        Ok(link)
    }

    async fn greeted(&mut self) -> anyhow::Result<()> {
        match self.next().await?.map(|first| first.body) {
            Some(FromHub::DaemonHello(hello)) => self.hello = hello,
            // `daemon_refused`, what a hub of before decision D100 says, reads as this too.
            Some(FromHub::HubRefused { reason }) => anyhow::bail!("The hub refused this connection: {reason}"),
            _ => anyhow::bail!("The connection closed before the greeting"),
        }
        Ok(())
    }

    /// Whether the link goes to a hub in this process, which ends when the interface leaves.
    pub fn is_local(&self) -> bool {
        self.own.is_some()
    }

    /// Whether this thread's Lucia has her chat module in front of the worker.
    pub fn chat(&self) -> bool {
        self.hello.chat.is_some()
    }

    /// The next record of the conversation, read once into its type. A record this version does
    /// not know is `FromHub::Unknown`.
    pub async fn next(&mut self) -> anyhow::Result<Option<HubRecord>> {
        loop {
            let Some(line) = self.lines.next_line().await? else { return Ok(None) };
            // A line that is not a record is skipped, not fatal: the next one may be the result.
            if let Ok(record) = serde_json::from_str(&line) {
                return Ok(Some(record));
            }
        }
    }

    /// An RPC command record.
    pub async fn send(&mut self, command: Value) -> anyhow::Result<()> {
        self.write.write_all(format!("{command}\n").as_bytes()).await?;
        Ok(())
    }

    /// One of NyPi's own lines.
    pub async fn say(&mut self, line: &ToHub) -> anyhow::Result<()> {
        self.send(serde_json::to_value(line)?).await
    }

    /// Leave the thread. A hub of this process is closed: what runs is stopped, reflections on
    /// the last tasks finish, and what they had to say comes back with the session's file.
    pub async fn leave(self) -> Left {
        let session = self.hello.session_file.clone().filter(|path| !path.is_empty());
        match self.own {
            Some(own) => Left::Ended { reflections: own.close().await, session },
            None => Left::Detached,
        }
    }
}

/// What leaving a thread came to.
pub enum Left {
    /// The daemon keeps the conversation.
    Detached,
    /// The conversation was this process's own and is over.
    Ended { reflections: Vec<String>, session: Option<String> },
}

impl Left {
    /// The closing lines for a terminal.
    pub fn lines(&self) -> Vec<String> {
        match self {
            Left::Detached => {
                vec!["Detached. Lucia keeps this conversation; come back with nypi in this folder.".into()]
            }
            Left::Ended { reflections, session } => {
                let mut lines: Vec<String> = reflections.iter().map(|summary| format!("[{summary}]")).collect();
                lines.extend(session.iter().map(|path| format!("Session saved: {path}")));
                lines
            }
        }
    }
}

/// A message to Lucia: it starts a run when she is idle and steers the run when she is not.
pub fn message(id: &str, text: &str) -> Value {
    json!({ "id": id, "type": "prompt", "message": text, "streamingBehavior": "steer" })
}

/// `message`, with what the user attached (decision D141): named by their vault paths, never
/// their bytes, and left out when there are none, so the line reads as before.
pub fn message_with(id: &str, text: &str, attachments: &[nypi_core::attachments::UserAttachment]) -> Value {
    let mut line = message(id, text);
    if !attachments.is_empty() {
        line["attachments"] = serde_json::to_value(attachments).unwrap_or_default();
    }
    line
}

pub fn new_id() -> String {
    format!("c-{}", uuid::Uuid::now_v7().simple())
}

/// Whether a daemon is there to attach to.
pub fn hub_running(paths: &Paths) -> bool {
    crate::daemon::alive(paths, chrono::Utc::now())
}

/// The link `nypi send` and `nypi attach` need: to the hub here or the one this machine is a
/// personal node of, or a word on how to start one.
pub async fn to_daemon(paths: &Paths, answers: bool) -> anyhow::Result<Option<Link>> {
    let link = Link::reach(paths, None, answers).await?;
    if link.is_none() {
        eprintln!("{NOT_RUNNING}");
    }
    Ok(link)
}

/// Hand the thread at `cwd` a prompt that is not the user's own words, named for where it came
/// from. It runs after whatever that thread is doing. True when the daemon took it.
pub async fn deliver(
    paths: &Paths,
    cwd: Option<&Path>,
    text: &str,
    source: &Value,
    origin: &str,
) -> anyhow::Result<bool> {
    deliver_at(paths, cwd, None, text, source, origin).await
}

/// `deliver`, to the thread at `remote` (a folder on another device) when there is one.
pub async fn deliver_at(
    paths: &Paths,
    cwd: Option<&Path>,
    remote: Option<&DeviceFolder>,
    text: &str,
    source: &Value,
    origin: &str,
) -> anyhow::Result<bool> {
    let link = match remote {
        Some(remote) => Link::at_device(paths, &remote.device, &remote.folder, false).await?,
        None => Link::hub(paths, cwd, false).await?,
    };
    let Some(mut link) = link else { return Ok(false) };
    let id = new_id();
    link.send(json!({ "id": id, "type": "prompt", "message": text, "source": source, "origin": origin })).await?;
    taken(&mut link, &id).await.map(|()| true)
}

/// Ask the running daemon's Principal for a Global Duty Review now (decision D145), handing in
/// `words` to follow its digest (none for `nypi dmn run`). False when no daemon listens, or its
/// conversation has no chat in front: there is no Principal then, and whoever asks runs the
/// review itself. An error when the hub did not take it (another review is under way).
pub async fn ask_review(paths: &Paths, words: &str, source: &Value, origin: &str) -> anyhow::Result<bool> {
    let Some(mut link) = Link::hub(paths, None, false).await? else { return Ok(false) };
    if link.hello.chat.is_none() {
        return Ok(false);
    }
    let id = new_id();
    link.send(json!({ "id": id, "type": "prompt", "message": words, "source": source, "origin": origin })).await?;
    taken(&mut link, &id).await.map(|()| true)
}

/// Wait for the hub's answer to the command `id`: an error when it refused, or left first.
async fn taken(link: &mut Link, id: &str) -> anyhow::Result<()> {
    while let Some(record) = link.next().await? {
        if let FromHub::Response(response) = record.body
            && response.answers(id)
        {
            if !response.success {
                let why = response.error.unwrap_or_else(|| "no reason given".into());
                anyhow::bail!("the hub did not take it: {why}");
            }
            return Ok(());
        }
    }
    anyhow::bail!("the hub closed the connection before taking it")
}

/// The conversation the thread at `cwd` holds (its session id), opening the thread if needed:
/// a thread that opens resumes what its conversation's last process left unfinished.
/// At `remote`, the thread is the one at that folder on that device.
pub async fn thread_session(
    paths: &Paths,
    cwd: &Path,
    remote: Option<&DeviceFolder>,
) -> anyhow::Result<Option<String>> {
    let link = match remote {
        Some(remote) => Link::at_device(paths, &remote.device, &remote.folder, false).await?,
        None => Link::hub(paths, Some(cwd), false).await?,
    };
    Ok(link.and_then(|link| link.hello.session))
}

/// Tell the running daemon that the register of paired devices changed, so the links of a
/// device no longer in it close now (decision D83). How many it closed; None when no daemon
/// listens.
pub async fn peers_changed(paths: &Paths) -> anyhow::Result<Option<u64>> {
    peers_changed_at(&paths.hub_socket()).await
}

/// `peers_changed`, for the daemon listening on `socket`.
pub async fn peers_changed_at(socket: &Path) -> anyhow::Result<Option<u64>> {
    let Ok(stream) = UnixStream::connect(socket).await else { return Ok(None) };
    let (read, mut write) = stream.into_split();
    write.write_all(format!("{}\n", serde_json::to_string(&ToHub::PeersChanged)?).as_bytes()).await?;
    let mut read = BufReader::new(read);
    let answer = tokio::time::timeout(std::time::Duration::from_secs(10), read_line(&mut read, MAX_RECORD)).await;
    let Ok(Ok(Some(line))) = answer else { anyhow::bail!("the hub did not answer") };
    match serde_json::from_str::<HubRecord>(&line)?.body {
        FromHub::PeersChecked { closed } => Ok(Some(closed)),
        _ => anyhow::bail!("the hub answered something else"),
    }
}
