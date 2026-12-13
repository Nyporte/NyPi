//! `nypi board`: the user's board (decision D56, design in docs/board.md), a crate of its own
//! between the hub and the program (decision D122). It runs inside the hub (decision D127):
//! `nypi hub run` hosts it (`host`) on a Tokio runtime of its own, so heavy reads and many
//! browsers never take the threads the conversation, the channels, and the nodes run on; the
//! hub's runtimes report to it in the process (`board_link::Desk`), the user's words go into the
//! conversation through the hub's `Voice`, and the browsers that came through the entry are
//! handed to it in the process. It joins that with what NyPi stores (ledger, audit log, the
//! planes' logs, schedules) and serves it to the page built from `crates/nypi-board-ui`, live,
//! with the user's actions (approve, deny, stop, message) going back to the runs. With no hub
//! running, `nypi board` serves the same page on its own (`run`): what is kept, the settings, and
//! the prompts, for a look or a repair while the hub is down. What the program that runs it knows
//! (the page's files, the supervisor) it hands in as a `Host`.

mod brain;
mod failure;
mod feed;
#[cfg(test)]
mod fixture;
mod frame;
mod hub;
mod planes;
mod public;
mod records;
mod settings;
mod story;
mod telemetry;
mod traces;
mod web;

use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nypi_board_proto::{Now, Plane};
use nypi_core::board_link::{Desk, Report};
use nypi_core::config::{Paths, Settings};
use nypi_core::ledger::{self, Ledger};
use nypi_hub::board_host::{Connection, HostedBoard, Voice};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use failure::ReadError;
use hub::{Change, Hub};

/// How long changes gather before the home screen is sent again.
const SETTLE: Duration = Duration::from_millis(200);
/// Inbox items the owner took out, remembered across restarts.
const ACKNOWLEDGED_KEPT: usize = 500;
/// How often a live stream, the trace feed, and the home screen look at what they show themselves
/// (decisions D122, D157). Inside the hub, what its planes and stores write reaches them at once by
/// its hint; the look is for what another process wrote (`nypi tasks`, a terminal of its own, a
/// settings file edited by hand) and for what only time changes (a join request expiring). On its
/// own, with no hub, it is the only way the board hears of a change.
const LOOK_HOSTED: Duration = Duration::from_secs(30);
const LOOK_ALONE: Duration = Duration::from_secs(5);
/// The board's own threads inside the hub (decision D127): its server and streams, and its reads
/// of the stores, which wait on files.
const BOARD_THREADS: usize = 2;
const BOARD_READERS: usize = 4;

/// A file as it stood when the board looked, or None while there is none.
type Stamp = Option<nypi_core::read_model::FileStamp>;

/// The stamps of `files`: the one way the board sees that a log changed without reading it, the
/// trace feed and every live stream alike (decision D157). A stamp is the read model's own
/// (`FileStamp`): a file's length, its time, and which file it is, so a log written whole and
/// renamed into place at the same length within the clock's tick shows changed too.
fn stamps(files: &[std::path::PathBuf]) -> Vec<Stamp> {
    files.iter().map(|file| nypi_core::read_model::FileStamp::of(file)).collect()
}

/// What the program running the board knows and the board does not (decision D122): the page's
/// files, embedded into the program at build time (`nypi-cli/build.rs`, from
/// `crates/nypi-cli/assets/board/`).
#[derive(Clone, Copy)]
pub struct Host {
    /// The page's files by name (`index.html`, `board.js`, `board.js.gz`, ...).
    pub assets: &'static [(&'static str, &'static [u8])],
}

impl Host {
    /// No page: the API alone, as a test or a bare program serves it.
    pub fn bare() -> Host {
        Host { assets: &[] }
    }

    /// Whether the page was built into the program.
    pub fn ui_built(&self) -> bool {
        self.assets.iter().any(|(name, _)| *name == "index.html")
    }
}

pub struct Board {
    paths: Paths,
    host: Host,
    token: String,
    /// Required on every action, so only the board's own page can act.
    csrf: String,
    hub: Hub,
    /// Serialize read-modify-write dismissals, and the admission of addressed replies against
    /// them (`web::say`). The history itself lives in its file. Lock order: `dismissals`, then
    /// `replies`; nothing takes `dismissals` while holding `replies`.
    dismissals: Mutex<()>,
    /// Replies to a decision that went to Chat and that Chat has not settled yet, by target
    /// (`ReplyClaim`): a second reply to the same question while one is on its way is refused,
    /// as one to an answered question is. Changed only under `dismissals`.
    replies: Mutex<std::collections::HashMap<String, ReplyClaim>>,
    now: watch::Sender<Arc<Now>>,
    now_refresh: tokio::sync::Mutex<()>,
    /// The home screen published last, as the frame every stream sends of it (`Board::now_frame`):
    /// made once per home screen and scrubber, not once per stream. Kept by the `Now` it is of,
    /// whose `Arc` it holds, so it is never taken for a later home screen at the same address.
    now_frame: Mutex<Option<(Arc<Now>, Arc<frame::Shared>)>>,
    /// The stamps of what the home screen published last was read from (`now_inputs`), taken
    /// just before it was read: what another process wrote since, with no word to this board,
    /// shows as a stamp that differs (`Board::now_unchanged`).
    now_seen: Mutex<Vec<Stamp>>,
    /// Times the home screen was read, for the tests that count them.
    #[cfg(test)]
    now_reads: std::sync::atomic::AtomicU64,
    /// Bound discovery processes across open settings pages.
    probe_slots: tokio::sync::Semaphore,
    /// Every secret's value, to take out of whatever the board sends (decision D86), current
    /// with the store (decision D87): the home's one, shared with the hub it runs in.
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// The settings as they last read (`settings_kept`).
    settings: Mutex<Arc<Settings>>,
    /// When a draft was last passed to the hub (`typing_due`).
    typing: Mutex<Option<Instant>>,
    /// The hub's way into its conversation (decision D127), once the hub that hosts the board has
    /// its conversation up; never on a board of its own.
    voice: Mutex<Option<Voice>>,
    /// Whether the board runs inside the hub.
    hosted: bool,
    /// Why `principal/status.json` last failed to read, once said on the hub's log: said again
    /// only when the reason changes or after it read again, so a broken file does not write a line
    /// at every refresh of the home screen.
    status_unread: Mutex<Option<String>>,
    /// The traces that changed, for the live streams that follow them (decision D122).
    feed: feed::TraceFeed,
    /// How often streams and the feed look at the logs without a hint.
    look: Duration,
    /// What the read model keeps between the board's reads (decision D121): the audit log's
    /// records, window marks, and model calls, parsed sessions, and the views pages share. The
    /// board's own; it goes with the board.
    reads: Arc<nypi_core::read_model::ReadCache>,
    /// The board stops serving: every live stream ends with it (decision D132), so none keeps a
    /// viewer counted or the board alive after the hub let it go.
    stop: CancellationToken,
}

/// The least time between two drafts passed to the hub: the page sends one on a pause in typing
/// (700 ms), so only a page gone wrong, or a script, sends faster.
const TYPING_GAP: Duration = Duration::from_millis(250);
/// A draft's characters passed to the hub: enough to recall by and to tell a message is coming.
const TYPING_CHARS: usize = 2000;

/// What to pass on of a draft the page says the user is writing (decision D120): its first
/// `TYPING_CHARS` characters, or nothing when it is blank or comes within `TYPING_GAP` of the last.
fn typing_due(last: &Mutex<Option<Instant>>, text: &str, now: Instant) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut last = last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.is_some_and(|at| now.saturating_duration_since(at) < TYPING_GAP) {
        return None;
    }
    *last = Some(now);
    Some(text.chars().take(TYPING_CHARS).collect())
}

impl Board {
    fn new(paths: Paths, host: Host, token: String, desk: Option<Arc<Desk>>) -> Arc<Self> {
        let look = if desk.is_some() { LOOK_HOSTED } else { LOOK_ALONE };
        Board::with_look(paths, host, token, desk, look)
    }

    fn with_look(paths: Paths, host: Host, token: String, desk: Option<Arc<Desk>>, look: Duration) -> Arc<Self> {
        let scrubber = nypi_core::shared::live_scrubber(&paths.home);
        Arc::new(Board {
            paths,
            host,
            token,
            csrf: uuid::Uuid::new_v4().simple().to_string(),
            hosted: desk.is_some(),
            status_unread: Mutex::new(None),
            hub: Hub::new(scrubber.clone(), desk),
            dismissals: Mutex::new(()),
            replies: Mutex::default(),
            now_refresh: Default::default(),
            now_frame: Mutex::new(None),
            now_seen: Mutex::default(),
            #[cfg(test)]
            now_reads: Default::default(),
            now: watch::Sender::new(Arc::new(Now::default())),
            scrubber,
            settings: Mutex::default(),
            typing: Mutex::new(None),
            probe_slots: tokio::sync::Semaphore::new(4),
            voice: Mutex::new(None),
            feed: feed::TraceFeed::new(),
            look,
            reads: Arc::default(),
            stop: CancellationToken::new(),
        })
    }

    /// `value` as JSON text with every secret of the store taken out, as the store reads now: what
    /// every API answer and live event is sent as. Its strings (object keys too) are scrubbed
    /// before it is serialized: once it is JSON text, a secret holding a newline, a quote, a
    /// backslash, or a tab is escaped and no longer matches, and a replacement made inside the
    /// text could break its syntax.
    fn scrub(&self, value: &impl serde::Serialize) -> serde_json::Result<String> {
        self.scrubber.scrub_json(value)
    }

    /// `text` with every secret of the store taken out: for what is not JSON (the entry's HTML
    /// pages), scrubbed before it is escaped for where it goes.
    fn scrub_text(&self, text: &str) -> String {
        self.scrubber.scrub(text)
    }

    /// The secrets as the store reads now, for work done off the board's thread.
    fn secrets(&self) -> Arc<nypi_vault::secrets::SecretScrubber> {
        self.scrubber.current()
    }

    /// The home screen read now, with the stamps of what it was read from, taken first.
    fn read_now(&self) -> (Now, Vec<Stamp>) {
        let seen = stamps(&now_inputs(&self.paths));
        (self.compute_now(), seen)
    }

    /// Whether what the home screen is read from is as it was when the one published was read.
    /// A dozen looks at files, where a read of the home screen reads the logs. Looks at files:
    /// called off the async threads.
    fn now_unchanged(&self) -> bool {
        let now = stamps(&now_inputs(&self.paths));
        *self.now_seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) == now
    }

    /// The frame of home screen `now` every live stream sends: one made per home screen, shared.
    fn now_frame(&self, now: &Arc<Now>) -> Arc<frame::Shared> {
        let mut kept = self.now_frame.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((of, shared)) = kept.as_ref()
            && Arc::ptr_eq(of, now)
        {
            return shared.clone();
        }
        let shared = frame::Shared::new(nypi_board_proto::LiveEvent::Now { now: (**now).clone() });
        *kept = Some((now.clone(), shared.clone()));
        shared
    }

    /// The hub's way into its conversation, once it has one (decision D127).
    fn voice(&self) -> Option<Voice> {
        self.voice.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The settings for what must go on whatever the file says (decision D135), the home screen
    /// and the live streams: as they read now, else as they last did, with why they do not read.
    /// So a file being edited never shows a home with no model. Reads a file: called off the async
    /// threads.
    fn settings_kept(&self) -> (Arc<Settings>, Option<ReadError>) {
        let read = settings::load(&self.paths);
        let mut kept = self.settings.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let error = match read {
            Ok(settings) => {
                *kept = Arc::new(settings);
                None
            }
            Err(error) => Some(error),
        };
        (kept.clone(), error)
    }

    /// The home screen as it is now. It is made again at every hint and every look while a stream
    /// follows it, so it reads only what a client draws (decision D147).
    fn compute_now(&self) -> Now {
        #[cfg(test)]
        self.now_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let ledger = Ledger::new(self.paths.ledger());
        let now = chrono::Utc::now();
        // The day's alerts as the board's `ReadCache` keeps them: each was taken from the audit
        // log as its line was read, so a look that finds nothing appended reads none of it again.
        let now_ms = now.timestamp_millis();
        let alerts = self.reads.alerts(&self.paths.audit(), now_ms, now_ms - 86_400_000);
        let (alerts, audit_error) = match alerts {
            Ok(alerts) => (alerts, None),
            Err(error) => (
                Vec::new(),
                Some(nypi_board_proto::InboxItem::Alert {
                    record: "audit-read".into(),
                    level: "error".into(),
                    message: ReadError::io("The audit log", &error).to_string(),
                    since: String::new(),
                }),
            ),
        };
        let (acknowledged, dismissal_error) = match acknowledged_keys(&self.reads, &self.paths) {
            Ok(keys) => (keys, None),
            Err(error) => (
                Arc::default(),
                Some(nypi_board_proto::InboxItem::Alert {
                    record: "acknowledgements-read".into(),
                    level: "error".into(),
                    message: ReadError::io("The inbox dismissal history", &error).to_string(),
                    since: String::new(),
                }),
            ),
        };
        let mut processes = self.hub.processes();
        processes.sort_by(|a, b| b.run_started.is_some().cmp(&a.run_started.is_some()).then(a.id.cmp(&b.id)));
        let (settings, unread) = self.settings_kept();
        // The Principal's card shows it idle when its status does not read; the inbox says why.
        let (mut planes, status_error) = planes::planes(&self.reads, &self.paths, &settings, now);
        let status_error = self.status_read(status_error.as_ref());
        let unread = unread
            .map(|error| settings_alert(&self.paths, &error))
            .filter(|alert| dismissal_error.is_none() && !acknowledged.contains(&alert.key()));
        let pending = nypi_core::read_model::activations::awaiting_review(&self.reads, &self.paths);
        let tasks = ledger.open_and_recent(
            (now - chrono::Duration::minutes(records::GRAPH_RECENT_MINUTES)).timestamp_millis(),
            &pending,
        );
        let graph = records::graph(&tasks, now, &pending, ledger::process_alive, |task| self.hub.running(task));
        Now {
            inbox: {
                let decisions =
                    nypi_core::chat::turn_log(&self.paths).read(records::open_decisions).unwrap_or_else(|error| {
                        vec![nypi_board_proto::InboxItem::Alert {
                            record: "chat-read".into(),
                            level: "error".into(),
                            message: ReadError::io("The chat log", &error).to_string(),
                            since: String::new(),
                        }]
                    });
                // Approvals and join requests have their own authorities. A damaged history makes
                // the remaining cards' dismissal state unknown until the file is repaired.
                let waiting = records::Waiting {
                    approvals: &self.hub.approvals(),
                    alerts: if dismissal_error.is_none() { &alerts } else { &[] },
                    decisions: if dismissal_error.is_none() { &decisions } else { &[] },
                };
                let mut inbox = records::inbox(&waiting, &acknowledged);
                // Join requests first: someone is waiting at a screen for them (decision D93).
                let joins = nypi_mesh::pairing::pending(&self.paths).into_iter().map(|request| {
                    nypi_board_proto::InboxItem::Join {
                        asker: serde_json::to_value(request.kind)
                            .ok()
                            .and_then(|kind| kind.as_str().map(str::to_string))
                            .unwrap_or_default(),
                        id: request.id,
                        name: request.name,
                        system: request.system,
                        from: request.from,
                        code: request.code,
                        expires: request.expires,
                    }
                });
                joins
                    .chain(unread)
                    .chain(audit_error)
                    .chain(status_error)
                    .chain(dismissal_error)
                    .chain(inbox.drain(..))
                    .collect()
            },
            processes,
            // The whole hub at a look (decision D80): the tree of tasks and the devices, read
            // from where the hub keeps them.
            campaigns: planes::campaigns(&self.paths, &graph, &ledger),
            planes: {
                // Which flight runs and at what step, not what it wrote (decision D120): the
                // words go out as the flight's own events, and a snapshot that carried them
                // changed at every word, so it was sent again (whole) every 200 ms.
                planes.chat.live = self.hub.plane(Plane::Chat).map(|live| live.in_brief());
                planes.principal.live = self.hub.plane(Plane::Principal).map(|live| live.in_brief());
                planes
            },
            graph,
            devices: records::fleet(&self.paths, now),
        }
    }

    /// What the home screen says of the Principal's status read (decision D201): nothing when it
    /// read, else an alert of the inbox, with the error's kind alone (its text may name a path,
    /// and nothing of the file's content is shown). The card beside it shows the Principal idle,
    /// which is all the board can say then, and the hub's log is told once per reason.
    fn status_read(&self, error: Option<&std::io::Error>) -> Option<nypi_board_proto::InboxItem> {
        let mut said = self.status_unread.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(error) = error else {
            *said = None;
            return None;
        };
        let message = ReadError::io("The Principal's status", error).to_string();
        if said.as_deref() != Some(message.as_str()) {
            eprintln!("warning: board: {message}; the Principal is shown idle until it reads again");
            *said = Some(message.clone());
        }
        Some(nypi_board_proto::InboxItem::Alert {
            record: "principal-status-read".into(),
            level: "error".into(),
            message,
            since: String::new(),
        })
    }

    /// Whether a reply to decision `target` may go to Chat now: the question is open (neither
    /// answered in the conversation nor dismissed on the board, as the inbox reads them at the
    /// time of submission) and no reply to it is on its way. Called with
    /// `dismissals` held, with `claim_reply` after a reply is sent under the same hold, so two
    /// replies racing (two tabs, a double press) admit one.
    ///
    /// A claim never outlives what it waits for (decision D174), as `ReplyClaim::settled` says.
    ///
    /// Admitted, it is the claim to hold once the reply went (`claim_reply`), with where the
    /// conversation stood before it was sent: a turn Chat records at once is after it.
    fn reply_admitted(&self, target: &str) -> std::io::Result<Option<ReplyClaim>> {
        self.reply_admitted_at(target, Instant::now())
    }

    /// `reply_admitted` at instant `at`, which the tests move on rather than wait.
    fn reply_admitted_at(&self, target: &str, at: Instant) -> std::io::Result<Option<ReplyClaim>> {
        if acknowledged_keys(&self.reads, &self.paths)?.contains(&format!("decision:{target}")) {
            return Ok(None);
        }
        // One read of the conversation for both: the claims are judged against the turns the
        // question's state was read with.
        let (log, open) =
            nypi_core::chat::turn_log(&self.paths).read(|log| (log.snapshot(), log.decision_open(target)))?;
        let turns = self.hub.user_turns();
        {
            let mut replies = self.replies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            replies.retain(|_, claim| !claim.settled(&log, &turns, at));
            if replies.contains_key(target) {
                return Ok(None);
            }
        }
        let claim = ReplyClaim { target: target.to_string(), turns: log.len(), user_turns: turns.begun, at };
        Ok(open.then_some(claim))
    }

    /// A reply went to Chat as `reply_admitted` let it, under the same hold of `dismissals`.
    fn claim_reply(&self, claim: ReplyClaim) {
        let mut replies = self.replies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        replies.insert(claim.target.clone(), claim);
    }

    /// Persist a dismissal before publishing the changed inbox. Concurrent dismissals share
    /// the same lock so each successful action survives restart.
    fn acknowledge(&self, key: String) -> std::io::Result<()> {
        let writer = self.dismissals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let dismissed = key.strip_prefix("decision:").map(str::to_string);
        // Read under the same lock as the rename. A damaged or restored file must never
        // be replaced with a previous in-memory copy.
        let mut kept = read_acknowledged(&self.paths)?;
        if !kept.contains(&key) {
            kept.push_back(key);
        }
        // An unresolved decision has no expiry. Only acknowledgements of transient items age out.
        let mut transient = 0;
        kept = kept
            .into_iter()
            .rev()
            .filter(|key| {
                if key.starts_with("decision:") {
                    return true;
                }
                transient += 1;
                transient <= ACKNOWLEDGED_KEPT
            })
            .collect();
        kept.make_contiguous().reverse();
        let bytes = serde_json::to_vec(&kept)?;
        nypi_vault::atomic::write_private(&acknowledged_file(&self.paths), &bytes)?;
        // A dismissed question is closed for good: a reply's claim on it holds nothing any more.
        if let Some(target) = dismissed {
            self.replies.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&target);
        }
        drop(writer);
        self.hub.nudge();
        Ok(())
    }
}

/// The longest a reply to a decision is held as on its way to Chat (`Board::reply_admitted`): a
/// turn that ends with no record and no flight the board saw (the hub stopping as it took it)
/// leaves the question answerable again after it.
const REPLY_LONGEST: Duration = Duration::from_secs(10 * 60);

/// How long after a turn for the user ended its record may still be on its way: Chat ends the
/// turn's flight before it appends the turn to `chat/turns.jsonl`, and the board hears the end
/// through the desk's queue. A turn ended this long ago with no record was cut off before it.
const REPLY_GRACE: Duration = Duration::from_secs(2);

/// A reply to a decision that went to Chat: where the conversation stood then.
struct ReplyClaim {
    target: String,
    /// Turns in `chat/turns.jsonl` when it was sent: a turn after these answers for it.
    turns: usize,
    /// Chat's turns for the user begun when it was sent (`hub::UserTurns::begun`): a turn whose
    /// number is above it began after it, and may be the one that took it.
    user_turns: u64,
    at: Instant,
}

impl ReplyClaim {
    /// Whether Chat is done with the reply at instant `at`: a turn addressed to its target was
    /// recorded after it (answered, or `pending` after an interrupted turn, a promised lookup, a
    /// failed model or handoff, when the question stays open for a retry, decision D174); a turn
    /// that took it was cut off before its record (`cut_off`); or it waited `REPLY_LONGEST`.
    fn settled(&self, log: &[nypi_core::chat::TurnRecord], now: &hub::UserTurns, at: Instant) -> bool {
        let recorded = log
            .iter()
            .skip(self.turns)
            .any(|turn| turn.input.as_ref().and_then(|input| input.reply_to.as_deref()) == Some(self.target.as_str()));
        recorded || at.saturating_duration_since(self.at) >= REPLY_LONGEST || self.cut_off(log, now, at)
    }

    /// Whether a turn for the user that began after the reply went ended, with chat idle,
    /// `REPLY_GRACE` ago or more, and has no record of its own in the conversation. Each turn is
    /// matched to its own record by its turn id, so the turns of messages queued before the reply
    /// (an ordinary message, a reply to another question) that ended and were recorded are never
    /// taken for the reply's while it still waits in Chat's queue; nor is a turn whose record is
    /// still on its way.
    fn cut_off(&self, log: &[nypi_core::chat::TurnRecord], now: &hub::UserTurns, at: Instant) -> bool {
        !now.chat_flying
            && now.ended.iter().filter(|ended| ended.seq > self.user_turns).any(|ended| {
                at.saturating_duration_since(ended.at) >= REPLY_GRACE
                    && ended.turn_id.as_deref().is_some_and(|id| !log.iter().rev().any(|turn| turn.turn_id == id))
            })
    }
}

/// What the home screen is read from on disk that another process may write with no word to this
/// board, as far as a stamp tells a change (decision D157): the logs and records it shows, the
/// settings, and the registers of devices and join requests (a folder's stamp tells a file added
/// or taken away). Not the audit log, which every call of every plane grows (the alerts it holds
/// come with the hub's hint, `Change::Stored`), nor the hub's heartbeat, which the hub writes
/// every 15 s: what they change is read again at the next look (`publish_now`).
fn now_inputs(paths: &Paths) -> Vec<std::path::PathBuf> {
    vec![
        paths.ledger(),
        paths.chat_turns(),
        acknowledged_file(paths),
        paths.settings(),
        paths.activations_index(),
        paths.decisions(),
        paths.principal_status(),
        paths.join_requests(),
        paths.peers(),
        paths.devices(),
        paths.links(),
        paths.goals(),
    ]
}

/// What the inbox says of a `settings.json` that does not read. Known by the file's time of
/// change: acknowledged, it is back once the file changed and still does not read.
fn settings_alert(paths: &Paths, error: &ReadError) -> nypi_board_proto::InboxItem {
    let changed = std::fs::metadata(paths.settings()).and_then(|meta| meta.modified()).ok();
    let since = changed.map(|at| chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339()).unwrap_or_default();
    nypi_board_proto::InboxItem::Alert {
        record: format!("settings@{since}"),
        level: "error".into(),
        message: format!(
            "{error}. Until it is mended, the home screen goes by the settings it last read, or by the defaults if it never could."
        ),
        since,
    }
}

/// A missing acknowledgement file is an empty history.
fn read_acknowledged(paths: &Paths) -> std::io::Result<VecDeque<String>> {
    match std::fs::read(acknowledged_file(paths)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(VecDeque::new()),
        Err(error) => Err(error),
    }
}

/// Both the inbox and conversation use the same parsed dismissal set, refreshed by the file stamp.
fn acknowledged_keys(reads: &nypi_core::read_model::ReadCache, paths: &Paths) -> std::io::Result<Arc<HashSet<String>>> {
    let keys = reads.try_file(&acknowledged_file(paths), "dismissals", |_| {
        let keys: HashSet<_> = read_acknowledged(paths)?.into_iter().collect();
        let weight = keys.iter().map(|key| (key.len() + std::mem::size_of::<String>()) as u64).sum();
        Ok(Some((keys, weight)))
    })?;
    Ok(keys.unwrap_or_default())
}

fn acknowledged_file(paths: &Paths) -> std::path::PathBuf {
    paths.home.join("run").join("board-acknowledged.json")
}

/// Serve on its own until interrupted (decision D127): the board of a home whose hub is not
/// running, for a look at what is kept, the settings, and the prompts. Nothing reports to it, so
/// it shows no run, and what the user says on it is not sent. `local` keeps the page on this
/// machine.
pub async fn run(paths: &Paths, host: Host, local: bool, port: u16, new_token: bool) -> anyhow::Result<i32> {
    let listener = TcpListener::from_std(bind(local, port)?)?;
    // Only a board that will run may replace the token.
    let token = web::token(paths, new_token)?;
    let port = listener.local_addr()?.port();
    println!("NyPi board for {} (on its own: the hub is not running). Open:", paths.home.display());
    print_addresses(port, &token, local);
    if !host.ui_built() {
        println!("The page is not built yet: run scripts/build-board.sh, then rebuild nypi.");
    }
    let board = Board::new(paths.clone(), host, token, None);
    // Where this board serves, for `nypi board --link` and the supervisor's status.
    let serving = Serving {
        pid: std::process::id(),
        started: nypi_core::process_status::now_stamp(),
        port,
        local,
        hosted: false,
    };
    let _ = status_file(paths).write(&serving);
    let stop = board.stop.clone();
    let served = start(board, listener, None, stop.clone());
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = served => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    stop.cancel();
    status_file(paths).remove_own();
    Ok(0)
}

/// The port the board listens on, on this machine only when `local`.
fn bind(local: bool, port: u16) -> anyhow::Result<std::net::TcpListener> {
    let address: IpAddr = if local { [127, 0, 0, 1].into() } else { [0, 0, 0, 0].into() };
    let listener = std::net::TcpListener::bind(SocketAddr::new(address, port)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            anyhow::anyhow!("port {port} is in use (another board, or an old `nypi observe`?); stop it or pass --port")
        } else {
            error.into()
        }
    })?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn print_addresses(port: u16, token: &str, local: bool) {
    println!("  http://127.0.0.1:{port}/?token={token}");
    if !local {
        for (address, what) in web::reachable_addresses() {
            println!("  http://{address}:{port}/?token={token}   ({what})");
        }
        println!("The board can approve and stop work. Plain HTTP: use it on networks you trust.");
    }
}

/// The board inside the hub (decision D127), on a Tokio runtime of its own: what the hub's
/// `Network` names as its `HostedBoard`.
pub struct Hosted {
    board: Arc<Board>,
    /// The board's own runtime, so a crowd of browsers or a heavy read never takes the threads
    /// the hub's conversation, channels, and nodes run on. Shut down without waiting when the
    /// hosted board goes.
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    /// The connections that came through the entry, held so they end with the board (D135).
    public: Mutex<JoinSet<()>>,
    stop: CancellationToken,
}

/// Start the board inside the hub that runs in this process (decision D127): bind its port, open
/// the home's desk before the hub's runtimes start (so each reports to it from its first event),
/// write `run/board.json` with this process's pid, and serve on a runtime of the board's own.
/// Call before the hub's conversation starts, and hand the result to the hub's `Network`.
pub fn host(paths: &Paths, host: Host, local: bool, port: u16) -> anyhow::Result<Arc<Hosted>> {
    let listener = bind(local, port)?;
    let port = listener.local_addr()?.port();
    let token = web::token(paths, false)?;
    let Some((desk, reports)) = Desk::open(&paths.home) else {
        anyhow::bail!("a board already runs in this process for {}", paths.home.display());
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(BOARD_THREADS)
        .max_blocking_threads(BOARD_READERS)
        .thread_name("nypi-board")
        .enable_all()
        .build()?;
    let board = Board::new(paths.clone(), host, token, Some(desk));
    let stop = board.stop.clone();
    let listener = {
        let _inside = runtime.enter();
        TcpListener::from_std(listener)
    };
    let listener = match listener {
        Ok(listener) => listener,
        Err(error) => {
            // Called from the hub's async code, where a runtime may not be dropped in place.
            runtime.shutdown_background();
            return Err(error.into());
        }
    };
    runtime.spawn(start(board.clone(), listener, Some(reports), stop.clone()));
    // Marked as the hub's own, so a second `nypi hub run` starting beside it never takes this
    // process for a board of its own to stop (decision D132).
    let serving =
        Serving { pid: std::process::id(), started: nypi_core::process_status::now_stamp(), port, local, hosted: true };
    let _ = status_file(paths).write(&serving);
    Ok(Arc::new(Hosted { board, runtime: Mutex::new(Some(runtime)), public: Mutex::default(), stop }))
}

impl Hosted {
    /// Where the board serves.
    pub fn port(&self) -> Option<u16> {
        status_file(&self.board.paths).running().map(|serving| serving.port)
    }
}

impl HostedBoard for Hosted {
    fn attach(&self, voice: Voice) {
        *self.board.voice.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(voice);
    }

    fn serve_public(&self, connection: Box<dyn Connection>) {
        let runtime = self.runtime.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut public = self.public.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Asked under the lock `stop` takes, so none is added behind it.
        if self.stop.is_cancelled() {
            return;
        }
        while public.try_join_next().is_some() {}
        if let Some(runtime) = runtime.as_ref() {
            public.spawn_on(web::serve_public(self.board.clone(), connection), runtime.handle());
        }
    }

    fn stop(&self) {
        self.stop.cancel();
        self.public.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).abort_all();
        status_file(&self.board.paths).remove_own();
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.stop.cancel();
        status_file(&self.board.paths).remove_own();
        // Dropped from the hub's async code: the board's threads are told to stop and not waited on.
        if let Some(runtime) = self.runtime.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            runtime.shutdown_background();
        }
    }
}

/// Where a running board serves (`run/board.json`, decision D126).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Serving {
    pub pid: u32,
    /// Empty in a file written before decision D126.
    #[serde(default)]
    pub started: String,
    pub port: u16,
    pub local: bool,
    /// Served inside a hub's process (decision D127): that process is the hub, never stopped as
    /// a board of its own. False in a file written before decision D132.
    #[serde(default)]
    pub hosted: bool,
}

impl nypi_core::process_status::ProcessRecord for Serving {
    fn pid(&self) -> u32 {
        self.pid
    }
}

/// The board's status file (`ProcessStatus`, decision D126).
fn status_file(paths: &Paths) -> nypi_core::process_status::ProcessStatus<Serving> {
    nypi_core::process_status::ProcessStatus::at(paths.home.join("run").join("board.json"))
}

/// The board that is running now, if one is.
pub fn running(paths: &Paths) -> Option<Serving> {
    status_file(paths).running()
}

/// The port a board serves on unless told otherwise.
pub const DEFAULT_PORT: u16 = 7878;

/// `nypi board` while a board runs (decision D102): open it where the user is, NyPi.app on a
/// Mac that has it, else the default browser at the link with the token, and print the link.
pub fn open_running(paths: &Paths, serving: &Serving) -> anyhow::Result<i32> {
    let token = web::token(paths, false)?;
    let link = format!("http://127.0.0.1:{}/?token={token}", serving.port);
    println!("The board is already running (pid {}): {link}", serving.pid);
    let opened = match opener(&link, installed_app().as_deref()) {
        Some((program, arguments)) => {
            std::process::Command::new(program).args(&arguments).status().is_ok_and(|status| status.success())
        }
        None => false,
    };
    if !opened {
        println!("Open that link in a browser.");
    }
    Ok(0)
}

/// NyPi.app's executable inside its bundle: `NyPiApp`, since a case-insensitive disk cannot hold
/// `NyPi` beside `nypi` (scripts/build-macos-app.sh).
const APP_EXECUTABLE: &str = "Contents/MacOS/NyPiApp";

/// Where NyPi.app is installed, on a Mac.
fn installed_app() -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    app_among(
        [Some(std::path::PathBuf::from("/Applications/NyPi.app")), home.map(|home| home.join("Applications/NyPi.app"))]
            .into_iter()
            .flatten(),
    )
}

/// The first of `bundles` that holds NyPi.app's executable.
fn app_among(bundles: impl IntoIterator<Item = std::path::PathBuf>) -> Option<std::path::PathBuf> {
    bundles.into_iter().find(|app| app.join(APP_EXECUTABLE).exists())
}

/// The program that opens the board: NyPi.app, the Mac's `open`, or `xdg-open` where Linux has a
/// display. None where nothing can be shown.
fn opener(link: &str, app: Option<&std::path::Path>) -> Option<(&'static str, Vec<String>)> {
    if cfg!(target_os = "macos") {
        return Some(match app {
            Some(app) => ("open", vec!["-a".into(), app.display().to_string()]),
            None => ("open", vec![link.to_string()]),
        });
    }
    let display =
        ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    display.then(|| ("xdg-open", vec![link.to_string()]))
}

/// `nypi board --link`: the addresses of the board that is running, with its token.
pub fn print_link(paths: &Paths) -> anyhow::Result<i32> {
    let Some(serving) = running(paths) else {
        println!("No board is running. The hub serves one (nypi hub up), or, with no hub, run: nypi board");
        return Ok(1);
    };
    let token = web::token(paths, false)?;
    println!("NyPi board (pid {}). Open:", serving.pid);
    print_addresses(serving.port, &token, serving.local);
    if serving.local {
        println!(
            "It serves this machine only. For your phone, set \"board\": {{ \"local\": false }} in settings.json."
        );
    }
    Ok(0)
}

/// The home screen as a reader should see it: read again first when no stream followed it, since
/// nothing keeps it current then (`publish_now`, decision D132).
async fn now_current(board: &Arc<Board>) -> Arc<Now> {
    if board.now.receiver_count() == 0 {
        refresh_now(board).await;
    }
    board.now.borrow().clone()
}

/// Serialize baseline builds and publications so an older read cannot replace a newer one.
async fn refresh_now(board: &Arc<Board>) {
    let _guard = board.now_refresh.lock().await;
    // The changes said before it is read: it is current only once published, and a change said
    // while it is read leaves it not current, for the next round of `publish_now` and the next
    // stream that opens.
    let read = board.hub.now_reading();
    let worker = board.clone();
    let Ok((now, seen)) = tokio::task::spawn_blocking(move || worker.read_now()).await else {
        return;
    };
    *board.now_seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = seen;
    board.now.send_if_modified(|current| {
        if **current == now {
            return false;
        }
        *current = Arc::new(now);
        true
    });
    board.hub.now_published(read);
}

/// Keep the home screen current, take what the hub's runtimes report (inside the hub), and
/// serve the page, until `stop`.
async fn start(
    board: Arc<Board>,
    listener: TcpListener,
    reports: Option<mpsc::Receiver<Report>>,
    stop: CancellationToken,
) {
    // The board holds the desk whose sender feeds `reports`, and this task holds the board: the
    // channel never closes by itself, so the task is ended with the board (decision D132).
    let taking = reports.map(|mut reports| {
        let taking = board.clone();
        tokio::spawn(async move {
            while let Some(report) = reports.recv().await {
                taking.hub.apply(report);
            }
        })
    });
    let first = board.clone();
    let read = board.hub.now_reading();
    if let Ok((now, seen)) = tokio::task::spawn_blocking(move || first.read_now()).await {
        *board.now_seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = seen;
        board.now.send_replace(Arc::new(now));
        board.hub.now_published(read);
    }
    let publishing = tokio::spawn(publish_now(board.clone()));
    let feeding = tokio::spawn(feed::follow(board.clone()));
    tokio::select! {
        _ = web::serve(listener, board) => {}
        _ = stop.cancelled() => {}
    }
    publishing.abort();
    feeding.abort();
    if let Some(taking) = taking {
        taking.abort();
    }
}

/// Send the home screen again when something on it changed, a moment after the change so a
/// burst of events costs one update. What NyPi writes in this process that the home screen shows
/// says so (decision D157): the runtimes' reports and the planes' hints (`Change`), among them the
/// ledger, an alert, the goals, a vault note, and the register of devices; the devices folder's own
/// signal (a join request asked or answered, a machine admitted or removed); and the settings'.
/// What another process wrote (`nypi tasks`, a settings file edited by hand) is found by the look
/// every `board.look`, the streams' own. Nothing is read while no stream follows it (decision
/// D132): an idle hub with no board open looks at no file; the first reader reads it
/// (`now_current`). It hears only the hub's control channel, so what flights write never wakes it
/// or makes it fall behind.
async fn publish_now(board: Arc<Board>) {
    let mut changes = board.hub.subscribe();
    let devices = nypi_mesh::pairing::Devices::of(&board.paths);
    let settings = nypi_core::shared::settings_changed(&board.paths.home);
    let settings_change = || {
        let mut changed = Box::pin(settings.notified());
        changed.as_mut().enable();
        changed
    };
    // Each signal is listened for again before the home screen is read, so one given while it is
    // read wakes the next round: the two signals keep nothing for a listener that came later.
    let mut devices_changed = devices.next_change();
    let mut settings_changed = settings_change();
    loop {
        let wait = tokio::time::sleep(board.look);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    Ok(Change::Now | Change::Stored | Change::Committed { .. })
                    | Err(broadcast::error::RecvError::Lagged(_)) => break,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                _ = &mut devices_changed => break,
                _ = &mut settings_changed => break,
                _ = &mut wait => break,
            }
        }
        devices_changed = devices.next_change();
        settings_changed = settings_change();
        // A signal, a look, or a change the hub said (which marked it already): either way it is
        // to be read again, and a stream that opens meanwhile does not take the published one.
        board.hub.now_changed();
        if board.now.receiver_count() == 0 {
            continue;
        }
        tokio::time::sleep(SETTLE).await;
        while changes.try_recv().is_ok() {}
        refresh_now(&board).await;
    }
}

#[cfg(test)]
mod tests;
