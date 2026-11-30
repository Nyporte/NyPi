//! `nypi board`: the owner's board (decision D56, design in docs/board.md). A long-lived
//! service: every NyPi runtime links to it over `~/.nypi/run/board.sock` and reports what it
//! does; the board joins that with what NyPi stores (ledger, audit log, schedules) and serves it
//! to a page compiled from Rust to WebAssembly (`crates/nypi-board-ui`), live, with the owner's
//! actions (approve, deny, stop, message) going back the same way.

mod audit_cache;
mod brain;
mod hub;
mod kept;
mod planes;
mod public;
mod records;
mod settings;
mod telemetry;
mod topology;
mod traces;
mod web;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nypi_board_proto::Now;
use nypi_core::audit_log::{self, AuditTail};
use nypi_core::board_link::{LinkDown, LinkUp};
use nypi_core::config::Paths;
use nypi_core::ledger::{self, Ledger};
use nypi_core::schedule::ScheduleStore;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};

use hub::{Change, Hub};

/// How long changes gather before the home screen is sent again.
const SETTLE: Duration = Duration::from_millis(200);
/// How often the board looks at the audit log when nothing is linked.
const LOOK: Duration = Duration::from_secs(2);
/// Inbox items the owner took out, remembered across restarts.
const ACKNOWLEDGED_KEPT: usize = 500;

pub struct Board {
    paths: Paths,
    token: String,
    /// Required on every action, so only the board's own page can act.
    csrf: String,
    hub: Hub,
    day: Mutex<Day>,
    acknowledged: Mutex<VecDeque<String>>,
    now: watch::Sender<Arc<Now>>,
    /// Store counts for the System screen, and when they were read.
    slow: Mutex<Option<(Instant, topology::Slow)>>,
    /// Every secret's value, to take out of whatever the board sends (decision D86), current
    /// with the store (decision D87).
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// When a draft was last passed to the hub (`typing_due`).
    typing: Mutex<Option<Instant>>,
}

/// The least time between two drafts passed to the hub: the page sends one on a pause in typing
/// (700 ms), so only a page gone wrong, or a script, sends faster, and each opens a link to the hub.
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

/// The last 24 hours of audit records, kept current by following the log.
struct Day {
    records: VecDeque<Value>,
    keys: HashSet<String>,
    tail: Option<AuditTail>,
    /// The model cost of the seven days before, and when it was counted.
    week_cost: f64,
    week_at: Option<Instant>,
}

/// A day's record as far as the home snapshot reads it (today's counts, the inbox's alerts, the
/// map's counts): its tool outputs and file bodies were held in memory for a day (D120).
fn day_slim(record: Value) -> Value {
    let payload = &record["payload"];
    let kept = match record["source"].as_str().unwrap_or_default() {
        "agent" if payload["type"] == "message_end" => {
            let message = &payload["message"];
            serde_json::json!({ "type": "message_end", "message": { "role": message["role"], "usage": message["usage"], "stopReason": message["stopReason"] } })
        }
        "agent" => serde_json::json!({ "type": payload["type"] }),
        "harness" => {
            let mut kept = serde_json::Map::new();
            for field in ["retry", "compaction"] {
                if let Some(value) = payload.get(field) {
                    kept.insert(field.into(), value.clone());
                }
            }
            Value::Object(kept)
        }
        "pulse" => {
            let inner = &payload["payload"];
            serde_json::json!({ "id": payload["id"], "causation": payload["causation"], "source": payload["source"],
                "payload": { "kind": inner["kind"], "isError": inner["isError"], "status": { "kind": inner["status"]["kind"] }, "alert": inner["alert"] } })
        }
        "alert" => payload.clone(),
        _ => Value::Null,
    };
    serde_json::json!({ "ts": record["ts"], "session": record["session"], "seq": record["seq"], "cause": record["cause"],
        "source": record["source"], "payload": kept })
}

/// The model calls' costs in an audit file, with when each was made: read once for each length of
/// the file (a past day's never changes), from the lines that can hold one, for the week's cost
/// that was a parse of nine whole files every hour (D120).
fn model_costs(file: &std::path::Path) -> Arc<Vec<(String, f64)>> {
    type Kept = HashMap<std::path::PathBuf, (u64, Arc<Vec<(String, f64)>>)>;
    static COSTS: std::sync::LazyLock<Mutex<Kept>> = std::sync::LazyLock::new(Default::default);
    let length = std::fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
    if let Some((kept, costs)) = COSTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(file)
        && *kept == length
    {
        return costs.clone();
    }
    let text = std::fs::read(file).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
    let costs: Vec<(String, f64)> = text
        .lines()
        .filter(|line| line.contains("\"message_end\"") && line.contains("\"assistant\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|r| r["payload"]["type"] == "message_end" && r["payload"]["message"]["role"] == "assistant")
        .filter_map(|r| {
            Some((r["ts"].as_str()?.to_string(), r["payload"]["message"]["usage"]["cost"]["total"].as_f64()?))
        })
        .collect();
    let costs = Arc::new(costs);
    let mut kept = COSTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    kept.retain(|path, _| path.exists());
    kept.insert(file.to_path_buf(), (length, costs.clone()));
    costs
}

/// The model cost of the calls in `files` made from `start` to before `end`, read from each file's
/// kept costs where they are, not from a copy of them.
fn week_cost(files: &[std::path::PathBuf], start: &str, end: &str) -> f64 {
    files
        .iter()
        .map(|file| {
            let costs = model_costs(file);
            costs.iter().filter(|(ts, _)| ts.as_str() >= start && ts.as_str() < end).map(|(_, cost)| cost).sum::<f64>()
        })
        .sum()
}

fn key(record: &Value) -> String {
    format!("{}:{}", record["session"].as_str().unwrap_or_default(), record["seq"])
}

impl Day {
    fn new() -> Self {
        Day { records: VecDeque::new(), keys: HashSet::new(), tail: None, week_cost: 0.0, week_at: None }
    }

    fn refresh(&mut self, dir: &std::path::Path) {
        let fresh = match self.tail.as_mut() {
            Some(tail) => tail.poll(),
            None => {
                // Marked before reading, so a record written meanwhile is read twice, not missed.
                let mark = AuditTail::mark(dir);
                let records = audit_log::load(dir, 2);
                self.tail = Some(match mark.and_then(|(file, offset)| AuditTail::at(dir, &file, offset)) {
                    Some(tail) => tail,
                    None => AuditTail::from_now(dir),
                });
                records
            }
        };
        for record in fresh {
            if self.keys.insert(key(&record)) {
                self.records.push_back(day_slim(record));
            }
        }
        let oldest = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        while self.records.front().is_some_and(|r| r["ts"].as_str().is_none_or(|ts| ts < oldest.as_str())) {
            if let Some(record) = self.records.pop_front() {
                self.keys.remove(&key(&record));
            }
        }
        if self.week_at.is_none_or(|at| at.elapsed() > Duration::from_secs(3600)) {
            let now = chrono::Utc::now();
            let start = (now - chrono::Duration::days(8)).to_rfc3339();
            let end = (now - chrono::Duration::days(1)).to_rfc3339();
            self.week_cost = week_cost(&audit_log::audit_files(dir, 9), &start, &end);
            self.week_at = Some(Instant::now());
        }
    }
}

impl Board {
    fn new(paths: Paths, token: String) -> Arc<Self> {
        let acknowledged = std::fs::read_to_string(acknowledged_file(&paths))
            .ok()
            .and_then(|text| serde_json::from_str::<VecDeque<String>>(&text).ok())
            .unwrap_or_default();
        let scrubber = Arc::new(nypi_vault::secrets::LiveScrubber::new(&paths.home));
        Arc::new(Board {
            paths,
            token,
            csrf: uuid::Uuid::new_v4().simple().to_string(),
            hub: Hub::new(scrubber.clone()),
            day: Mutex::new(Day::new()),
            acknowledged: Mutex::new(acknowledged),
            now: watch::Sender::new(Arc::new(Now::default())),
            slow: Mutex::new(None),
            scrubber,
            typing: Mutex::new(None),
        })
    }

    /// `text` with every secret of the store taken out, as the store reads now.
    fn scrub(&self, text: &str) -> String {
        self.scrubber.scrub(text)
    }

    /// The secrets as the store reads now, for work done off the board's thread.
    fn secrets(&self) -> Arc<nypi_vault::secrets::SecretScrubber> {
        self.scrubber.current()
    }

    /// The home screen as it is now.
    fn compute_now(&self) -> Now {
        let tasks = Ledger::new(self.paths.ledger()).load();
        let mut day = self.day.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        day.refresh(&self.paths.audit());
        let records: Vec<&Value> = day.records.iter().collect();
        let acknowledged: HashSet<String> =
            self.acknowledged.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().cloned().collect();
        let mut processes = self.hub.processes();
        processes.sort_by(|a, b| b.run_started.is_some().cmp(&a.run_started.is_some()).then(a.id.cmp(&b.id)));
        let schedules = ScheduleStore::new(self.paths.schedules()).active();
        let now = chrono::Utc::now();
        let settings = nypi_core::config::Settings::load(&self.paths, &self.paths.home).unwrap_or_default();
        let graph = records::graph(&tasks, now, ledger::process_alive, |task| self.hub.running(task));
        Now {
            inbox: {
                let mut inbox =
                    records::inbox(&self.hub.approvals(), &tasks, &records, &acknowledged, ledger::process_alive);
                // Join requests first: someone is waiting at a screen for them (decision D93).
                let joins = nypi_hub::pairing::pending(&self.paths).into_iter().map(|request| {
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
                joins.chain(inbox.drain(..)).collect()
            },
            processes,
            today: records::today_across(&self.paths, &records, day.week_cost, now),
            upcoming: records::upcoming(&schedules, now, 3),
            // The whole hub at a look (decision D80): the tree of tasks, the devices, and
            // what last changed in the vault, read from where the hub keeps them.
            campaigns: planes::campaigns(&self.paths, &graph, &tasks),
            planes: {
                let mut planes = planes::planes(&self.paths, &settings, now);
                // Which flight runs and at what step, not what it wrote (decision D120): the
                // words go out as the flight's own events, and a snapshot that carried them
                // changed at every word, so it was sent again (whole) every 200 ms.
                planes.chat.live = self.hub.plane("chat").map(flight_in_brief);
                planes.principal.live = self.hub.plane("principal").map(flight_in_brief);
                planes
            },
            graph,
            devices: records::devices(
                &nypi_hub::nodes::read_register(&self.paths),
                &nypi_hub::pairing::Peers::open(&self.paths).list(),
                nypi_hub::daemon::alive(&self.paths, now),
            ),
            vault: records::vault_activity(&self.paths.vault(), 6),
        }
    }

    fn acknowledge(&self, key: String) {
        let mut acknowledged = self.acknowledged.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !acknowledged.contains(&key) {
            acknowledged.push_back(key);
        }
        while acknowledged.len() > ACKNOWLEDGED_KEPT {
            acknowledged.pop_front();
        }
        if let Ok(text) = serde_json::to_string(&*acknowledged) {
            let _ = std::fs::write(acknowledged_file(&self.paths), text);
        }
        self.hub.nudge();
    }
}

fn acknowledged_file(paths: &Paths) -> std::path::PathBuf {
    paths.home.join("run").join("board-acknowledged.json")
}

/// Serve until interrupted. `local` keeps the page on this machine.
pub async fn run(paths: &Paths, local: bool, port: u16, new_token: bool) -> anyhow::Result<i32> {
    let host: IpAddr = if local { [127, 0, 0, 1].into() } else { [0, 0, 0, 0].into() };
    // The port first: a board that cannot serve must not take the socket runtimes link to.
    let listener = TcpListener::bind(SocketAddr::new(host, port)).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            anyhow::anyhow!("port {port} is in use (another board, or an old `nypi observe`?); stop it or pass --port")
        } else {
            error.into()
        }
    })?;
    let links = crate::bridge::bind_owner_socket(&paths.board_socket(), "board")?;
    // Browsers that came through the entry, handed over by the hub (decision D94).
    let public = crate::bridge::bind_owner_socket(&paths.board_public_socket(), "board for browsers")?;
    // Only a board that will run may replace the token.
    let token = web::token(paths, new_token)?;
    let port = listener.local_addr()?.port();
    println!("NyPi board for {}. Open:", paths.home.display());
    println!("  http://127.0.0.1:{port}/?token={token}");
    if !local {
        for (address, what) in web::reachable_addresses() {
            println!("  http://{address}:{port}/?token={token}   ({what})");
        }
        println!("The board can approve and stop work. Plain HTTP: use it on networks you trust.");
    }
    if !web::ui_built() {
        println!("The page is not built yet: run scripts/build-board.sh, then rebuild nypi.");
    }
    let board = Board::new(paths.clone(), token);
    // Where this board serves, for `nypi board --link` and the supervisor's status.
    let serving = Serving { pid: std::process::id(), port, local };
    let _ = std::fs::write(serving_file(paths), serde_json::to_vec(&serving).unwrap_or_default());
    tokio::spawn(web::serve_public(public, board.clone()));
    let served = start(board.clone(), links, listener);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = served => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    let _ = std::fs::remove_file(paths.board_socket());
    let _ = std::fs::remove_file(paths.board_public_socket());
    let _ = std::fs::remove_file(serving_file(paths));
    Ok(0)
}

/// Where a running board serves.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Serving {
    pub pid: u32,
    pub port: u16,
    pub local: bool,
}

fn serving_file(paths: &Paths) -> std::path::PathBuf {
    paths.home.join("run").join("board.json")
}

/// The board that is running now, if one is.
pub fn running(paths: &Paths) -> Option<Serving> {
    let serving: Serving = serde_json::from_str(&std::fs::read_to_string(serving_file(paths)).ok()?).ok()?;
    ledger::process_alive(serving.pid).then_some(serving)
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

/// Where NyPi.app is installed, on a Mac.
fn installed_app() -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    [Some(std::path::PathBuf::from("/Applications/NyPi.app")), home.map(|home| home.join("Applications/NyPi.app"))]
        .into_iter()
        .flatten()
        .find(|app| app.join("Contents/MacOS/NyPi").exists())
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
        println!("No board is running. The supervisor starts one on the hub (nypi hub up), or run: nypi board");
        return Ok(1);
    };
    let token = web::token(paths, false)?;
    println!("NyPi board (pid {}). Open:", serving.pid);
    println!("  http://127.0.0.1:{}/?token={token}", serving.port);
    if serving.local {
        println!(
            "It serves this machine only. For your phone, set \"board\": {{ \"local\": false }} in settings.json."
        );
    } else {
        for (address, what) in web::reachable_addresses() {
            println!("  http://{address}:{}/?token={token}   ({what})", serving.port);
        }
        println!("The board can approve and stop work. Plain HTTP: use it on networks you trust.");
    }
    Ok(0)
}

/// Take links, keep the home screen current, and serve the page.
async fn start(board: Arc<Board>, links: UnixListener, listener: TcpListener) {
    let first = board.clone();
    if let Ok(now) = tokio::task::spawn_blocking(move || first.compute_now()).await {
        board.now.send_replace(Arc::new(now));
    }
    tokio::spawn(accept_links(board.clone(), links));
    tokio::spawn(publish_now(board.clone()));
    web::serve(listener, board).await;
}

async fn accept_links(board: Arc<Board>, listener: UnixListener) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(link(board.clone(), stream));
    }
}

/// One process's link, from its first hello until it goes away. Every runtime of the process
/// reports on a channel of its own (decision D80), and each channel is a card on the board.
async fn link(board: Arc<Board>, stream: UnixStream) {
    use nypi_core::board_link::Framed;
    let (read, mut write) = stream.into_split();
    let (down, mut commands) = mpsc::unbounded_channel::<Framed<LinkDown>>();
    // Channel to the board's name for the runtime on it.
    let mut channels: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut lines = BufReader::new(read).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break };
                let Ok(framed) = serde_json::from_str::<Framed<LinkUp>>(&line) else { continue };
                if matches!(framed.message, LinkUp::Bye) {
                    if let Some(id) = channels.remove(&framed.ch) {
                        board.hub.disconnect(&id);
                    }
                    continue;
                }
                let id = channels.entry(framed.ch.clone()).or_insert_with(|| {
                    // What the owner does to this card goes back on its channel.
                    let (to_channel, mut from_board) = mpsc::unbounded_channel::<LinkDown>();
                    let (down, ch) = (down.clone(), framed.ch.clone());
                    tokio::spawn(async move {
                        while let Some(message) = from_board.recv().await {
                            if down.send(Framed { ch: ch.clone(), message }).is_err() {
                                break;
                            }
                        }
                    });
                    board.hub.connect(to_channel)
                });
                board.hub.apply(id, framed.message);
            }
            command = commands.recv() => {
                let Some(command) = command else { break };
                let Ok(mut line) = serde_json::to_vec(&command) else { continue };
                line.push(b'\n');
                if write.write_all(&line).await.is_err() {
                    break;
                }
            }
        }
    }
    for id in channels.values() {
        board.hub.disconnect(id);
    }
}

/// A flight as the home snapshot names it: its identity and step, without its words, tools, or
/// sequence (`/api/now` fills the whole flights back in for a page that lost some, D120).
pub(super) fn flight_in_brief(live: nypi_board_proto::PlaneLive) -> nypi_board_proto::PlaneLive {
    nypi_board_proto::PlaneLive {
        tail: String::new(),
        at: String::new(),
        thinking: String::new(),
        text: String::new(),
        tools: Vec::new(),
        seq: 0,
        ..live
    }
}

/// Send the home screen again when something on it changed, a moment after the change so a
/// burst of events costs one update.
async fn publish_now(board: Arc<Board>) {
    let mut changes = board.hub.subscribe();
    loop {
        let wait = tokio::time::sleep(LOOK);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    Ok(Change::Now | Change::Stored) | Err(broadcast::error::RecvError::Lagged(_)) => break,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                _ = &mut wait => break,
            }
        }
        tokio::time::sleep(SETTLE).await;
        while changes.try_recv().is_ok() {}
        let worker = board.clone();
        let Ok(now) = tokio::task::spawn_blocking(move || worker.compute_now()).await else { continue };
        board.now.send_if_modified(|current| {
            if **current == now {
                return false;
            }
            *current = Arc::new(now);
            true
        });
    }
}

#[cfg(test)]
mod tests;
