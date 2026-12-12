//! The board the hub hosts in its own process (decision D127). `nypi-board` sits above the hub,
//! so the hub names what it needs of a board as a trait (`HostedBoard`), which the program
//! (`nypi-cli`) hands in when it runs the hub with a board: the browsers that came through the
//! entry are given to it in the process, with no socket between, and it is stopped with the hub's
//! work on a move. The board says what the user says on it through the `Voice` the hub gives it:
//! straight into the one conversation, its place checked as any interface's, and never counted as
//! somebody reading, so the notices nobody would see are still posted.

use std::path::Path;
use std::sync::{Arc, Weak};

use nypi_hub_proto::{AmbientFocus, Command, Request};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::daemon::PrimaryStream;

/// A connection that reads and writes, as the relay hands a browser over.
pub trait Connection: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Connection for T {}

/// What the hub asks of the board it hosts.
pub trait HostedBoard: Send + Sync {
    /// The hub's conversation is up: what the user says on the board goes through `voice`.
    fn attach(&self, voice: Voice);
    /// A browser that came through the entry (decision D94): served as the board serves the
    /// entry's browsers, on a session the user admitted, never on the local token.
    fn serve_public(&self, connection: Box<dyn Connection>);
    /// The hub's work stopped for a move (decision D95): the board stops, since what it would
    /// show is the new hub's now.
    fn stop(&self);
}

/// Where a message is said from (decision D102).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// The hub's own folder: a message said with no place.
    Hub,
    /// A folder on the hub.
    Folder(String),
    /// A folder on a device whose node is connected (`~` when none is named).
    Device { device: String, folder: String },
}

impl Place {
    /// The place the page names: a device and a folder there, a folder, or neither.
    pub fn of(device: Option<&str>, folder: Option<&str>) -> Place {
        let folder = folder.map(str::trim).filter(|folder| !folder.is_empty());
        match device.map(str::trim).filter(|device| !device.is_empty()) {
            Some(device) => Place::Device { device: device.into(), folder: folder.unwrap_or("~").into() },
            None => folder.map_or(Place::Hub, |folder| Place::Folder(folder.into())),
        }
    }
}

/// What came of saying something.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    Sent,
    /// The hub's conversation is closed (it is stopping).
    NoHub,
    /// The hub would not take the place it was said from, for this reason.
    Refused(String),
}

/// The board's way into the hub's one conversation. Weak: a board that outlives the hub's work
/// says nothing into a conversation that is gone.
#[derive(Clone)]
pub struct Voice {
    primary: Weak<PrimaryStream>,
}

impl Voice {
    pub(crate) fn new(primary: &Arc<PrimaryStream>) -> Voice {
        Voice { primary: Arc::downgrade(primary) }
    }

    /// Say `text` as the user from `place` (decision D86): as from any interface, its place
    /// checked as an interface's focus is (decision D102). `attachments` were checked by the board
    /// against the vault (decision D141); the hub checks them again as it does any interface's.
    pub fn say(
        &self,
        place: &Place,
        text: &str,
        attachments: &[nypi_core::attachments::UserAttachment],
        reply_to: Option<String>,
    ) -> Said {
        let Some(primary) = self.primary.upgrade() else { return Said::NoHub };
        let focus: anyhow::Result<AmbientFocus> = match place {
            Place::Hub => primary.focus(None, None),
            Place::Folder(folder) => primary.focus(Some(Path::new(folder)), None),
            Place::Device { device, folder } => primary.focus(Some(Path::new(folder)), Some(device)),
        };
        let focus = match focus {
            Ok(focus) => focus,
            Err(why) => return Said::Refused(format!("{why:#}")),
        };
        match primary.say(crate::link::message_with(&crate::link::new_id(), text, attachments, reply_to), Some(&focus))
        {
            true => Said::Sent,
            false => Said::NoHub,
        }
    }

    /// The draft the user is writing (decision D120), for the hub to get ready on.
    pub fn typing(&self, text: &str) {
        if let Some(primary) = self.primary.upgrade() {
            primary.say(Request::new(None, Command::Typing { text: text.to_string() }), None);
        }
    }
}
