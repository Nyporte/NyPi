//! The board's one connection to the hub for what the user says on it (decision D122): their
//! messages and the drafts they are typing. It is opened when first needed, kept, and opened again
//! when the hub went away (restarted, or stopped and started); a board that cannot reach the hub
//! says so and goes on serving what is kept (decision D86). It attaches as a speaker
//! (`Link::speaker`): nothing of the conversation comes back on it, since the board reads chat's
//! replies from its own stream, and it never counts as somebody reading, so the notices nobody
//! would see are still posted. A message said from a place moves the connection's focus there
//! first, with the protocol's own `focus` line, which the hub checks as it checks any interface's
//! (decision D102).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nypi_core::config::Paths;
use nypi_hub::link::Link;
use nypi_hub_proto::AmbientFocus;
use serde_json::Value;
use tokio::sync::Mutex;

/// How long saying something waits for the hub (connecting, its answer to a place, the write).
const WAIT: Duration = Duration::from_secs(10);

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
    /// No hub listens.
    NoHub,
    /// The hub would not take the place it was said from, for this reason.
    Refused(String),
}

/// The connection, while it is open.
struct Held {
    link: Link,
    /// The hub's own folder, as it said when the connection attached: where a message with no
    /// place goes back to.
    home: Option<AmbientFocus>,
    /// Where the connection's focus is now.
    at: Place,
}

/// What happened to one message on an open connection.
enum Outcome {
    Said,
    Refused(String),
}

impl Held {
    /// Say `command` from `place` (from wherever the connection is, without one). An error when
    /// the connection is gone.
    async fn say(&mut self, place: Option<&Place>, command: &Value) -> anyhow::Result<Outcome> {
        if let Some(place) = place.filter(|place| **place != self.at) {
            let focus = match place {
                Place::Hub => self.home.clone().ok_or_else(|| anyhow::anyhow!("the hub did not say its folder"))?,
                Place::Folder(folder) => AmbientFocus { device: None, cwd: folder.into() },
                Place::Device { device, folder } => AmbientFocus { device: Some(device.clone()), cwd: folder.into() },
            };
            if let Err(why) = self.link.refocus(&focus).await? {
                return Ok(Outcome::Refused(why));
            }
            self.at = place.clone();
        }
        self.link.send(command.clone()).await?;
        Ok(Outcome::Said)
    }
}

pub struct Talk {
    paths: Paths,
    held: Mutex<Option<Held>>,
    /// Connections opened so far.
    opened: AtomicU64,
}

impl Talk {
    pub fn new(paths: Paths) -> Talk {
        Talk { paths, held: Mutex::new(None), opened: AtomicU64::new(0) }
    }

    /// Say `command` (an RPC record: a prompt, a draft) from `place`, or from wherever the
    /// connection is with None (a draft is said from nowhere in particular). Messages go one at
    /// a time, in the order they came.
    pub async fn say(&self, place: Option<&Place>, command: Value) -> anyhow::Result<Said> {
        match tokio::time::timeout(WAIT, self.say_now(place, command)).await {
            Ok(said) => said,
            Err(_) => {
                // Cut short in the middle of a reply it waited for: it is not known where the
                // connection stands, so the next message opens another.
                *self.held.lock().await = None;
                anyhow::bail!("the hub did not answer in time")
            }
        }
    }

    async fn say_now(&self, place: Option<&Place>, command: Value) -> anyhow::Result<Said> {
        let mut held = self.held.lock().await;
        // A connection the hub closed (it restarted) is found when it is written to: it is opened
        // again once, and the message said on the new one.
        for attempt in 0..2 {
            if held.is_none() {
                let Some(link) = Link::speaker(&self.paths).await? else { return Ok(Said::NoHub) };
                self.opened.fetch_add(1, Ordering::Relaxed);
                *held = Some(Held { home: link.focus(), link, at: Place::Hub });
            }
            let Some(open) = held.as_mut() else { continue };
            match open.say(place, &command).await {
                Ok(Outcome::Said) => return Ok(Said::Sent),
                Ok(Outcome::Refused(why)) => return Ok(Said::Refused(why)),
                Err(gone) => {
                    *held = None;
                    if attempt > 0 {
                        return Err(gone);
                    }
                }
            }
        }
        anyhow::bail!("the hub closed the connection")
    }

    /// Connections opened so far, for tests.
    #[cfg(test)]
    pub fn opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::task::JoinSet;

    use super::*;

    /// A hub as the board's connection sees it: it greets, answers a focus line, and keeps every
    /// line it was sent, by the connection it came on. Dropping it is the hub going away.
    struct FakeHub {
        _serving: JoinSet<()>,
    }

    type Heard = Arc<StdMutex<Vec<(usize, Value)>>>;

    impl FakeHub {
        /// Listen at `paths`' hub socket; connections are numbered from `first`.
        fn start(paths: &Paths, heard: Heard, first: usize) -> FakeHub {
            let _ = std::fs::remove_file(paths.hub_socket());
            std::fs::create_dir_all(paths.hub_socket().parent().unwrap()).unwrap();
            let listener = UnixListener::bind(paths.hub_socket()).unwrap();
            let mut serving = JoinSet::new();
            serving.spawn(async move {
                let mut connections = JoinSet::new();
                let mut next = first;
                while let Ok((stream, _)) = listener.accept().await {
                    let (heard, number) = (heard.clone(), next);
                    next += 1;
                    connections.spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut lines = BufReader::new(read).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let record: Value = serde_json::from_str(&line).unwrap();
                            heard.lock().unwrap().push((number, record.clone()));
                            let answer = match record["type"].as_str() {
                                Some("attach") => json!({ "type": "daemon_hello", "focus": { "cwd": "/hub" } }),
                                Some("focus") if record["cwd"] == "/nowhere" => {
                                    json!({ "type": "hub_refused", "reason": "/nowhere is not a folder on this machine" })
                                }
                                Some("focus") => json!({ "type": "focused", "focus": { "cwd": record["cwd"] } }),
                                _ => continue,
                            };
                            if write.write_all(format!("{answer}\n").as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            FakeHub { _serving: serving }
        }
    }

    fn typing(text: &str) -> Value {
        json!({ "type": "typing", "text": text })
    }

    fn prompt(text: &str) -> Value {
        json!({ "type": "prompt", "message": text })
    }

    /// Decision D122: drafts and messages go over one connection the board keeps, attached as a
    /// speaker; a place moves its focus first and a message with none moves it back; and when the
    /// hub restarts, the next message opens a new connection by itself.
    #[tokio::test]
    async fn one_connection_carries_every_message_and_follows_a_restarted_hub() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let talk = Talk::new(paths.clone());
        assert_eq!(talk.say(None, typing("hel")).await.unwrap(), Said::NoHub, "no hub, nothing opened");

        let heard: Heard = Arc::default();
        let hub = FakeHub::start(&paths, heard.clone(), 1);
        assert_eq!(talk.say(None, typing("hello")).await.unwrap(), Said::Sent);
        assert_eq!(talk.say(None, typing("hello th")).await.unwrap(), Said::Sent);
        assert_eq!(talk.say(Some(&Place::Hub), prompt("hello there")).await.unwrap(), Said::Sent);
        let site = Place::of(None, Some(" /srv/site "));
        assert_eq!(talk.say(Some(&site), prompt("from the site")).await.unwrap(), Said::Sent);
        assert_eq!(talk.say(Some(&site), prompt("still there")).await.unwrap(), Said::Sent);
        let refused = talk.say(Some(&Place::Folder("/nowhere".into())), prompt("lost")).await.unwrap();
        assert_eq!(refused, Said::Refused("/nowhere is not a folder on this machine".into()));
        assert_eq!(talk.say(Some(&Place::Hub), prompt("back home")).await.unwrap(), Said::Sent);
        assert_eq!(talk.opened(), 1, "one connection for all of it");

        let lines = |heard: &Heard| -> Vec<(usize, String)> {
            heard
                .lock()
                .unwrap()
                .iter()
                .map(|(connection, record)| {
                    let what = match record["type"].as_str().unwrap() {
                        "attach" => format!("attach follows={}", record["follows"]),
                        "focus" => format!("focus {}", record["cwd"].as_str().unwrap()),
                        "typing" => format!("typing {}", record["text"].as_str().unwrap()),
                        _ => format!("prompt {}", record["message"].as_str().unwrap()),
                    };
                    (*connection, what)
                })
                .collect()
        };
        let expected: Vec<(usize, String)> = [
            "attach follows=false",
            "typing hello",
            "typing hello th",
            "prompt hello there",
            "focus /srv/site",
            "prompt from the site",
            "prompt still there",
            "focus /nowhere",
            "focus /hub",
            "prompt back home",
        ]
        .into_iter()
        .map(|line| (1, line.to_string()))
        .collect();
        // The fake hub keeps lines as it reads them: wait for the last.
        for _ in 0..100 {
            if lines(&heard).len() >= expected.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lines(&heard), expected);

        // The hub restarts: its connections close, and a new one listens on the same socket.
        drop(hub);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _hub = FakeHub::start(&paths, heard.clone(), 2);
        assert_eq!(talk.say(Some(&Place::Hub), prompt("are you back?")).await.unwrap(), Said::Sent);
        assert_eq!(talk.say(None, typing("good")).await.unwrap(), Said::Sent);
        for _ in 0..100 {
            if lines(&heard).iter().filter(|(connection, _)| *connection == 2).count() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let after: Vec<String> =
            lines(&heard).into_iter().filter(|(connection, _)| *connection == 2).map(|(_, line)| line).collect();
        assert_eq!(after, ["attach follows=false", "prompt are you back?", "typing good"]);
        assert_eq!(talk.opened(), 2, "opened again once, by itself");
    }
}
