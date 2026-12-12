//! A link to the hub's conversation: the connection an interface holds, speaking the RPC
//! protocol over it. It goes to the hub's socket, whichever process holds it (the daemon, or a
//! terminal holding the hub while it is open, `daemon::Hosted`, decision D153), or to the hub
//! this machine is a personal node of, so there is one way of talking to Lucia. It reads the
//! hub's records once, typed, where they arrive (`HubRecord`, decision D128), and says NyPi's
//! own lines as `ToHub`. What an interface draws and how it reads its keys is not here
//! (nypi-cli/src/client.rs). The board the hub hosts speaks for the user in the process, through
//! `board_host::Voice` (decision D127), not over a link.

use std::path::Path;

use anyhow::Context as _;

use nypi_core::config::Paths;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::Runtime;
use nypi_hub_proto::{AmbientFocus, Attachment, Command, Origin, Prompt, Request, ToHub};

use crate::records::{FromHub, Hello, HubRecord};
use nypi_node::lines::Lines;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::daemon::Hosted;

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
    /// The hub this process holds, when it holds it.
    own: Option<Hosted>,
}

impl Link {
    fn over(
        read: impl AsyncRead + Send + Unpin + 'static,
        write: impl AsyncWrite + Send + Unpin + 'static,
        own: Option<Hosted>,
    ) -> Link {
        let read: Box<dyn AsyncRead + Send + Unpin> = Box::new(read);
        Link {
            lines: Lines::new(BufReader::new(read), MAX_RECORD),
            write: Box::new(write),
            hello: Hello::default(),
            own,
        }
    }

    /// Attach to the hub's conversation on this machine, from `cwd` (the hub's own folder without
    /// one). `answers` says whether somebody at this interface can answer an approval. None when
    /// no hub listens.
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

    /// Where this link's work is done, as the hub said when it attached.
    pub fn focus(&self) -> Option<AmbientFocus> {
        self.hello.focus.clone()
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
            "this machine was admitted as exec-only: it carries out calls, and cannot talk to the hub (talk to it \
             from a personal machine or on the board)"
        );
        let settings = crate::mesh::read(paths);
        let reach = nypi_mesh::reach::Reach::local();
        // A node holds no hub of its own (decision D95): the hub it belongs to is the one there is.
        let linked = nypi_mesh::reach::connect(paths, &settings, nypi_mesh::pairing::Purpose::Talk, &reach)
            .await
            .context("this machine is a node of a hub, which cannot be reached now")?;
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

    /// Hold the home's hub in this process on `runtime`, its conversation, and attach to it from
    /// the runtime's folder (decision D153). Somebody here can answer an approval when `answers`;
    /// a hub held for one printed answer runs no rounds. An error when another hub holds the home.
    pub async fn hosted(runtime: Runtime, answers: bool, admin: crate::protocol::Admin) -> anyhow::Result<Link> {
        let (paths, cwd) = (runtime.paths.clone(), runtime.cwd.clone());
        let own = Hosted::start(runtime, answers, admin).await?;
        let focus = AmbientFocus { device: None, cwd };
        let stream = match UnixStream::connect(paths.hub_socket()).await {
            Ok(stream) => stream,
            Err(error) => {
                own.close().await;
                anyhow::bail!("the hub this terminal holds does not answer: {error}");
            }
        };
        let (read, write) = stream.into_split();
        let mut link = Link::over(read, write, Some(own));
        link.say(&ToHub::attach(Some(&focus), answers)).await?;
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

    /// Whether this process holds the hub, which ends when the interface leaves.
    pub fn hosts(&self) -> bool {
        self.own.is_some()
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

    /// A command, written as its line (decision D155).
    pub async fn send(&mut self, request: &Request) -> anyhow::Result<()> {
        self.write_line(&serde_json::to_string(request)?).await
    }

    /// A line about the connection.
    pub async fn say(&mut self, line: &ToHub) -> anyhow::Result<()> {
        self.write_line(&serde_json::to_string(line)?).await
    }

    async fn write_line(&mut self, line: &str) -> anyhow::Result<()> {
        self.write.write_all(format!("{line}\n").as_bytes()).await?;
        Ok(())
    }

    /// Leave the conversation. A hub this process holds is closed: what runs is stopped,
    /// reflections on the last tasks finish, and what they had to say comes back with the
    /// session's file.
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
    /// The hub keeps the conversation.
    Detached,
    /// The hub was this process's, and is closed.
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

/// A message to Lucia, as the user says it: chat answers it, whatever runs (decision D152).
pub fn message(id: &str, text: &str) -> Request {
    message_with(id, text, &[], None)
}

/// `message`, with what the user attached (decision D141): named by their vault paths, never
/// their bytes, and left out when there are none, so the line reads as before.
pub fn message_with(
    id: &str,
    text: &str,
    attachments: &[nypi_core::attachments::UserAttachment],
    reply_to: Option<String>,
) -> Request {
    let attachments = attachments
        .iter()
        .map(|attached| Attachment {
            path: attached.path.clone(),
            name: attached.name.clone(),
            mime_type: attached.mime_type.clone(),
            bytes: attached.bytes,
        })
        .collect();
    Request::new(Some(id.to_string()), Command::Prompt(Prompt { attachments, reply_to, ..Prompt::said(text) }))
}

pub fn new_id() -> String {
    format!("c-{}", uuid::Uuid::now_v7().simple())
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

/// Ask the running hub's Principal for a Global Duty Review now (decision D145), handing in
/// `words` to follow its opening line (none for `nypi review run`). False when no hub listens:
/// there is no Principal then, and no review (decision D149). An error when the hub did not take
/// it (another review is under way).
pub async fn ask_review(paths: &Paths, words: &str, source: &PulseSource, origin: Origin) -> anyhow::Result<bool> {
    let Some(mut link) = Link::hub(paths, None, false).await? else { return Ok(false) };
    let id = new_id();
    let prompt = Prompt { source: Some(serde_json::to_value(source)?), origin: Some(origin), ..Prompt::said(words) };
    link.send(&Request::new(Some(id.clone()), Command::Prompt(prompt))).await?;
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

/// The session the hub's conversation on this machine holds; None when no hub listens.
pub async fn hub_session(paths: &Paths) -> anyhow::Result<Option<String>> {
    Ok(Link::hub(paths, None, false).await?.and_then(|link| link.hello.session))
}
