//! The board's HTTP side: the page (built from `crates/nypi-board-ui` and embedded at compile
//! time), a JSON API, a live stream of server-sent events, and the user's actions. On the local
//! network every request needs the token `nypi board` prints (kept as an HttpOnly cookie after
//! the first visit); through the entry, a browser session the user admitted (public.rs). Actions
//! also need the per-run CSRF value only the board's own page can read.

use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use nypi_board_proto::{Action, ActionResult, ChatView, LiveEvent};

use nypi_core::audit_log;
use nypi_core::board_link::CommittedLog;
use nypi_core::config::Paths;
use nypi_core::ledger::{self, Ledger};
use nypi_core::read_model::audit;
use serde::Serialize;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};

use super::Board;
use super::hub::{Change, FlightChange, Reach};
use super::planes;
use super::public;
use super::records::{self, ActivityFilter};
use super::talk::{Place, Said};

pub(super) type Body = BoxBody<Bytes, Infallible>;

const COOKIE: &str = "nypi_board";
const CSRF_HEADER: &str = "x-board-csrf";
/// A comment line now and then, so proxies and phones keep the stream open.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// A task's story is rebuilt at most this often while it runs.
const STORY_EVERY: Duration = Duration::from_millis(900);
/// How long a plane's hints gather before a stream reads what they name (decision D122): an
/// activation writes its step and its status within moments.
const HINT_SETTLE: Duration = Duration::from_millis(50);
// A prompt saved from the Settings page is the largest action (decision D106).
const MAX_ACTION: usize = 3 * nypi_core::prompt_book::MAX_PROMPT_BYTES;
/// How often a live stream through the entry checks that its browser is still admitted.
const SESSION_LOOK: Duration = Duration::from_secs(2);

/// Serve the browsers that came through the entry, which the hub hands over on `listener`
/// (`run/board-public.sock`, decision D94). The local token is never taken there: a request
/// needs a browser session the user admitted, and without one gets only the page that asks.
pub async fn serve_public(listener: tokio::net::UnixListener, board: Arc<Board>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let board = board.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let board = board.clone();
                async move {
                    let response = match public::session(&board, &request) {
                        Some(key) => routes(board, request, Some(key)).await,
                        None => public::admission(&board, &request).await,
                    };
                    Ok::<_, Infallible>(response)
                }
            });
            let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}

pub async fn serve(listener: TcpListener, board: Arc<Board>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let board = board.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| handle(board.clone(), request));
            let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}

/// The token in `run/board.token`, made on first use or when `fresh`. Only the owner may read it.
pub fn token(paths: &Paths, fresh: bool) -> anyhow::Result<String> {
    let file = paths.home.join("run").join("board.token");
    if !fresh && let Ok(text) = std::fs::read_to_string(&file) {
        let text = text.trim().to_string();
        if text.len() >= 32 {
            return Ok(text);
        }
    }
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let dir = file.parent().unwrap_or(&paths.home);
    std::fs::create_dir_all(dir)?;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let mut handle = std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&file)?;
    std::io::Write::write_all(&mut handle, token.as_bytes())?;
    Ok(token)
}

/// Where another device can reach this machine: addresses on private networks (Wi-Fi,
/// Ethernet), and on a tailnet (100.64.0.0/10). The default route is not used: a proxy's tunnel
/// often holds it with an address no other device can reach (198.18.0.0/15).
pub fn reachable_addresses() -> Vec<(Ipv4Addr, &'static str)> {
    let mut found: Vec<Ipv4Addr> = Vec::new();
    // SAFETY: getifaddrs hands back a list this function reads and then frees; nothing else holds it.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return Vec::new();
        }
        let mut entry = list;
        while !entry.is_null() {
            let ifa = &*entry;
            if !ifa.ifa_addr.is_null() && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET {
                let address = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                found.push(Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)));
            }
            entry = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    let mut reachable: Vec<(Ipv4Addr, &'static str)> = found
        .into_iter()
        .filter_map(|ip| {
            let [a, b, ..] = ip.octets();
            if ip.is_private() {
                Some((ip, "your phone, on this network"))
            } else if a == 100 && (64..128).contains(&b) {
                Some((ip, "your tailnet"))
            } else {
                None
            }
        })
        .collect();
    reachable.dedup();
    reachable
}

/// A query string's pairs, decoded.
pub fn pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn param(query: &str, key: &str) -> Option<String> {
    pairs(query).into_iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
}

enum Access {
    Granted,
    /// The token came in the link: set the cookie, and drop the token from the address bar.
    FromLink(String),
    Denied,
}

fn authorize(board: &Board, request: &Request<Incoming>) -> Access {
    let cookie = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(&format!("{COOKIE}=")).map(str::to_string))
        .any(|value| same(&value, &board.token));
    if cookie {
        return Access::Granted;
    }
    let query = request.uri().query().unwrap_or_default();
    let mut rest = Vec::new();
    let mut linked = false;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.strip_prefix("token=") {
            Some(value) if same(&decode(value), &board.token) => linked = true,
            Some(_) => {}
            None => rest.push(pair),
        }
    }
    if linked { Access::FromLink(rest.join("&")) } else { Access::Denied }
}

/// Comparison that takes as long whatever the first difference, so timing reveals nothing.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(super) fn secure(response: &mut Response<Body>) {
    let headers = response.headers_mut();
    // The page's own script and module only; it shows the agent's record, which may hold
    // anything a web page or a tool printed.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; style-src-attr 'unsafe-inline'; font-src 'self'; img-src 'self' data:; connect-src 'self'; manifest-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

pub(super) fn respond(status: StatusCode, content_type: &str, body: impl Into<Bytes>) -> Response<Body> {
    let mut response = Response::new(Full::new(body.into()).boxed());
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    secure(&mut response);
    response
}

/// A JSON answer, with every secret of the store taken out: what the board shows comes from
/// models and tools, which may have written one.
pub(super) fn json(board: &Board, status: StatusCode, value: &impl Serialize) -> Response<Body> {
    let text = serde_json::to_string(value).unwrap_or_default();
    respond(status, "application/json", board.scrub(&text))
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "json" | "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

/// A file of the page, compressed when the browser takes gzip and a compressed copy exists.
/// `asked` is the request's `If-None-Match`.
fn asset(board: &Board, name: &str, gzip: bool, asked: Option<&str>) -> Option<Response<Body>> {
    let find = |wanted: &str| board.host.assets.iter().find(|(n, _)| *n == wanted).map(|(_, bytes)| *bytes);
    let compressed = gzip.then(|| find(&format!("{name}.gz"))).flatten();
    let bytes = compressed.or_else(|| find(name))?;
    Some(file_response(name, bytes, compressed.is_some(), asked))
}

/// The tag of an embedded file's bytes, worked out once per file: what the browser sends back to
/// learn it still has the file.
fn etag_of(bytes: &'static [u8]) -> String {
    static TAGS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, String>>> =
        std::sync::OnceLock::new();
    let tags = TAGS.get_or_init(Default::default);
    let key = bytes.as_ptr() as usize ^ bytes.len();
    tags.lock()
        .unwrap()
        .entry(key)
        .or_insert_with(|| {
            let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
            let hex: String = digest.as_ref()[..16].iter().map(|b| format!("{b:02x}")).collect();
            format!("\"{hex}\"")
        })
        .clone()
}

/// Whether `If-None-Match` names `tag` (a list, weak tags, or `*`).
fn not_modified(asked: Option<&str>, tag: &str) -> bool {
    asked.is_some_and(|asked| {
        asked.split(',').map(|one| one.trim().trim_start_matches("W/")).any(|one| one == tag || one == "*")
    })
}

/// A file of the page (decision D99): tagged, and kept by the browser, which asks again on each
/// load and gets `304 Not Modified` while it has the file. Data and locked pages stay
/// `no-store`.
pub(super) fn file_response(name: &str, bytes: &'static [u8], gzip: bool, asked: Option<&str>) -> Response<Body> {
    let tag = etag_of(bytes);
    let mut response = if not_modified(asked, &tag) {
        let mut response = respond(StatusCode::NOT_MODIFIED, content_type(name), Bytes::new());
        response.headers_mut().remove(header::CONTENT_TYPE);
        response
    } else {
        respond(StatusCode::OK, content_type(name), Bytes::from_static(bytes))
    };
    let headers = response.headers_mut();
    if gzip && response_is_full(headers) {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        headers.insert(header::ETAG, tag);
    }
    response
}

/// A response with a body (not a 304, which has no type and no encoding).
fn response_is_full(headers: &hyper::HeaderMap) -> bool {
    headers.contains_key(header::CONTENT_TYPE)
}

const LOCKED: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>NyPi board</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>Locked</h1><p>Open the link <code>nypi board</code> printed; it carries the token. On a phone, scan or paste the LAN link.</p>";

const NOT_BUILT: &str = "<!doctype html><meta charset=utf-8><title>NyPi board</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>The page is not built</h1><p>Run <code>scripts/build-board.sh</code>, then rebuild <code>nypi</code>. The API under <code>/api/</code> works meanwhile.</p>";

async fn handle(board: Arc<Board>, request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    let path = request.uri().path().to_string();
    // The page's files hold no data; a locked visitor still needs none of them.
    match authorize(&board, &request) {
        Access::Granted => {}
        Access::FromLink(rest) => {
            let location = if rest.is_empty() { path.clone() } else { format!("{path}?{rest}") };
            let mut response = respond(StatusCode::SEE_OTHER, "text/plain", "");
            let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000", board.token);
            let headers = response.headers_mut();
            headers.insert(header::LOCATION, HeaderValue::from_str(&location).unwrap_or(HeaderValue::from_static("/")));
            headers.insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap_or(HeaderValue::from_static("")));
            return Ok(response);
        }
        Access::Denied if path.starts_with("/api/") => {
            return Ok(json(&board, StatusCode::UNAUTHORIZED, &serde_json::json!({ "error": "locked" })));
        }
        Access::Denied => return Ok(respond(StatusCode::UNAUTHORIZED, "text/html; charset=utf-8", LOCKED)),
    }
    Ok(routes(board, request, None).await)
}

/// What the board answers a request it let in; `session` is the browser session's key when the
/// request came through the entry (decision D94), so a live stream ends when it is removed.
async fn routes(board: Arc<Board>, request: Request<Incoming>, session: Option<String>) -> Response<Body> {
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let gzip = request
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|e| e.trim().starts_with("gzip")));
    let asked = request.headers().get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).map(str::to_string);
    match (request.method(), path.as_str()) {
        (&Method::GET, "/api/hello") => json(&board, StatusCode::OK, &serde_json::json!({ "csrf": board.csrf })),
        // The snapshot with the planes' flights whole: what a page reads again after it lost a
        // piece of one (the snapshot itself names them only, D120).
        (&Method::GET, "/api/now") => {
            let mut now = (**board.now.borrow()).clone();
            now.planes.chat.live = board.hub.plane("chat");
            now.planes.principal.live = board.hub.plane("principal");
            json(&board, StatusCode::OK, &now)
        }
        (&Method::GET, "/api/activity") => activity(&board, &query).await,
        (&Method::GET, "/api/topology" | "/api/system") => topology(&board).await,
        (&Method::GET, "/api/chat") => {
            let limit = param(&query, "limit").and_then(|n| n.parse().ok()).unwrap_or(planes::CHAT_TURNS);
            let mut view = read_through(&board, move |reads, paths, settings| {
                planes::chat_view_shared(reads, paths, settings, limit)
            })
            .await;
            view.live = board.hub.plane("chat");
            json(&board, StatusCode::OK, &view)
        }
        (&Method::GET, "/api/principal") => {
            let mut view =
                read_planes(&board, |paths, settings| planes::principal_view(paths, settings, chrono::Utc::now()))
                    .await;
            view.card.live = board.hub.plane("principal");
            json(&board, StatusCode::OK, &view)
        }
        (&Method::GET, "/api/vault") => match param(&query, "path") {
            Some(path) => {
                let secrets = board.secrets();
                let note = read_planes(&board, move |paths, _| planes::vault_note(paths, &path, &secrets)).await;
                match note {
                    Some(note) => json(&board, StatusCode::OK, &note),
                    None => json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "no such note" })),
                }
            }
            None => json(
                &board,
                StatusCode::OK,
                &read_planes(&board, |paths, _| planes::vault_view(paths, &Ledger::new(paths.ledger()).load())).await,
            ),
        },
        (&Method::GET, _) if path.starts_with("/api/activation/") => {
            let id = decode(&path["/api/activation/".len()..]);
            match read_planes(&board, move |paths, _| planes::activation_detail(paths, &id)).await {
                Some(detail) => json(&board, StatusCode::OK, &detail),
                None => json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "no such activation" })),
            }
        }
        (&Method::GET, "/api/traces") => {
            let ask = super::traces::TraceQuery::from_query(&query);
            let live = flights(&board);
            json(
                &board,
                StatusCode::OK,
                &read_through(&board, move |reads, paths, settings| {
                    super::traces::list(reads, paths, settings, &ask, &live)
                })
                .await,
            )
        }
        (&Method::GET, _) if path.starts_with("/api/trace/") => {
            let id = decode(&path["/api/trace/".len()..]);
            let live = flights(&board);
            match read_through(&board, move |reads, paths, settings| {
                super::traces::detail(reads, paths, settings, &id, &live)
            })
            .await
            {
                Some(detail) => json(&board, StatusCode::OK, &detail),
                None => json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "no such trace" })),
            }
        }
        (&Method::GET, "/api/telemetry") => {
            let days = param(&query, "days").and_then(|n| n.parse().ok()).unwrap_or(7u32).clamp(1, 30);
            let dropped: u64 = board.hub.processes().iter().map(|process| process.dropped).sum();
            json(
                &board,
                StatusCode::OK,
                &read_through(&board, move |reads, paths, settings| {
                    super::telemetry::build(reads, paths, settings, days, dropped, chrono::Utc::now())
                })
                .await,
            )
        }
        (&Method::GET, "/api/schedules") => json(
            &board,
            StatusCode::OK,
            &read_planes(&board, |paths, _| super::brain::schedules(paths, chrono::Utc::now())).await,
        ),
        (&Method::GET, _) if path.starts_with("/api/brain/") => {
            brain(&board, &path["/api/brain/".len()..], &query).await
        }
        (&Method::GET, "/api/settings") => {
            json(&board, StatusCode::OK, &read_planes(&board, |paths, _| super::settings::view(paths)).await)
        }
        (&Method::GET, "/api/live") => live(&board, &query, session),
        (&Method::POST, "/api/action") => act(&board, request).await,
        (&Method::GET, _) if path.starts_with("/api/task/") => {
            let id = decode(&path["/api/task/".len()..]);
            match story(&board, id).await {
                Some(detail) => json(&board, StatusCode::OK, &detail),
                None => json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "no such task" })),
            }
        }
        (_, _) if path.starts_with("/api/") => {
            json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "not found" }))
        }
        (&Method::GET, _) => {
            match path.strip_prefix("/assets/").and_then(|name| asset(&board, name, gzip, asked.as_deref())) {
                Some(response) => response,
                // Any other address is a screen of the page, which routes it.
                None => asset(&board, "index.html", false, asked.as_deref())
                    .unwrap_or_else(|| respond(StatusCode::OK, "text/html; charset=utf-8", NOT_BUILT)),
            }
        }
        _ => respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain", ""),
    }
}

async fn activity(board: &Arc<Board>, query: &str) -> Response<Body> {
    let hours: i64 = param(query, "hours").and_then(|h| h.parse().ok()).unwrap_or(24).clamp(1, 24 * 90);
    let filter = ActivityFilter::from_query(query);
    let (paths, reads) = (board.paths.clone(), board.reads.clone());
    let rows = tokio::task::spawn_blocking(move || {
        let oldest = (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
        let tasks = Ledger::new(paths.ledger()).load();
        // Only the sources the rows are made from are parsed: the model calls and tool results
        // that are most of the log's bytes are passed over by their raw `source` (D120).
        let all = reads.load_window(&paths.audit(), (hours / 24 + 2) as usize, &oldest, |line| {
            matches!(audit::raw_source(line), Some("alert" | "approval" | "board" | "reflection" | "pulse"))
                .then(|| audit::parse(line))
                .flatten()
        });
        let records: Vec<&Value> = all.iter().collect();
        records::activity(&tasks, &records, &oldest, &filter, ledger::process_alive, 400)
    })
    .await
    .unwrap_or_default();
    json(board, StatusCode::OK, &rows)
}

/// What every plane and task's run is writing now, for the traces still in flight.
pub(super) fn flights(board: &Board) -> Vec<nypi_board_proto::PlaneLive> {
    ["chat", "principal"]
        .into_iter()
        .filter_map(|plane| board.hub.plane(plane))
        .chain(board.hub.worker_flights())
        .collect()
}

/// `/api/brain/<part>`: what Lucia keeps, read-only (decision D107).
async fn brain(board: &Arc<Board>, part: &str, query: &str) -> Response<Body> {
    let now = chrono::Utc::now();
    match part {
        "summary" => json(
            board,
            StatusCode::OK,
            &read_planes(board, move |paths, settings| super::brain::summary(paths, settings, now)).await,
        ),
        "memories" => {
            let ask = super::brain::MemoryQuery::from_query(query);
            json(board, StatusCode::OK, &read_planes(board, move |paths, _| super::brain::memories(paths, &ask)).await)
        }
        "portrait" => json(board, StatusCode::OK, &read_planes(board, |paths, _| super::brain::portrait(paths)).await),
        "self" => json(board, StatusCode::OK, &read_planes(board, super::brain::self_view).await),
        "dmn" => json(
            board,
            StatusCode::OK,
            &read_planes(board, move |paths, settings| super::brain::dmn(paths, settings, now)).await,
        ),
        "assets" => json(board, StatusCode::OK, &read_planes(board, |paths, _| super::brain::assets(paths)).await),
        _ => json(board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "not found" })),
    }
}

/// Read what the planes keep through the board's read model, off the async threads.
async fn read_through<T: Default + Send + 'static>(
    board: &Arc<Board>,
    read: impl FnOnce(&nypi_core::read_model::ReadCache, &Paths, &nypi_core::config::Settings) -> T + Send + 'static,
) -> T {
    let (paths, reads) = (board.paths.clone(), board.reads.clone());
    tokio::task::spawn_blocking(move || {
        let settings = nypi_core::config::Settings::load(&paths, &paths.home).unwrap_or_default();
        read(&reads, &paths, &settings)
    })
    .await
    .unwrap_or_default()
}

/// Read what the planes keep, off the async threads: it is files on disk.
async fn read_planes<T: Default + Send + 'static>(
    board: &Arc<Board>,
    read: impl FnOnce(&Paths, &nypi_core::config::Settings) -> T + Send + 'static,
) -> T {
    let paths = board.paths.clone();
    tokio::task::spawn_blocking(move || {
        let settings = nypi_core::config::Settings::load(&paths, &paths.home).unwrap_or_default();
        read(&paths, &settings)
    })
    .await
    .unwrap_or_default()
}

/// The program as a map, with every module's state as of now.
async fn topology(board: &Arc<Board>) -> Response<Body> {
    let shared = board.clone();
    let map = tokio::task::spawn_blocking(move || {
        super::topology::build(&super::topology::gather(&shared, chrono::Utc::now()))
    })
    .await
    .unwrap_or_default();
    json(board, StatusCode::OK, &map)
}

/// A task's story, with the connected process that runs it now.
async fn story(board: &Arc<Board>, id: String) -> Option<nypi_board_proto::TaskDetail> {
    let (paths, reads) = (board.paths.clone(), board.reads.clone());
    let live = board.hub.running(&id);
    let secrets = board.secrets();
    let mut detail = tokio::task::spawn_blocking(move || kept_story(&reads, &paths, &id, &secrets)).await.ok()??;
    // Its reply under way, as far as it was written (decision D101).
    detail.flight = live.as_deref().and_then(|process| board.hub.flight(process));
    detail.live = live;
    Some(detail)
}

/// A task's story, built once for each state of what it is read from and shared by every page
/// that shows it (decision D120), kept in the board's `ReadCache` (decision D121): each viewer
/// rebuilt it about once a second. A settled task does not depend on the audit log growing; one
/// still under way does, and on whether its process lives, which is looked at again every ten
/// seconds.
fn kept_story(
    reads: &nypi_core::read_model::ReadCache,
    paths: &Paths,
    id: &str,
    secrets: &nypi_vault::secrets::SecretScrubber,
) -> Option<nypi_board_proto::TaskDetail> {
    let running = !Ledger::new(paths.ledger()).get(&ledger::TaskId(id.to_string()))?.state.is_terminal();
    let salt = if running {
        let tick = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 10);
        format!("running@{tick}")
    } else {
        String::new()
    };
    reads.view(&paths.home, &format!("story:{id}"), &salt, |inputs| {
        build_story(reads, paths, id, running, secrets, inputs)
    })
}

/// A task's story as its records, the ledger, and its workspace tell it, recording every file read.
fn build_story(
    reads: &nypi_core::read_model::ReadCache,
    paths: &Paths,
    id: &str,
    running: bool,
    secrets: &nypi_vault::secrets::SecretScrubber,
    inputs: &mut nypi_core::read_model::Inputs,
) -> Option<nypi_board_proto::TaskDetail> {
    inputs.read(paths.ledger());
    let tasks = Ledger::new(paths.ledger()).load();
    let task = tasks.get(&ledger::TaskId(id.to_string()))?;
    if running && let Some(newest) = audit_log::audit_files(&paths.audit(), 1).into_iter().next() {
        inputs.read(newest);
    }
    let created = chrono::DateTime::parse_from_rfc3339(&task.created).ok();
    let days =
        created.map_or(2, |t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_days().max(0) as usize + 2);
    let from = created.map(|t| (t - chrono::Duration::minutes(5)).to_rfc3339()).unwrap_or_default();
    // Only the records of the task's own chain of pulses are parsed (records::task_detail
    // follows the same chain): a few hundred lines, not every day since it began.
    let mut scope: std::collections::HashSet<String> = task.pulse.iter().map(|pulse| pulse.0.clone()).collect();
    let records = reads.load_window(&paths.audit(), days, &from, |line| {
        if let Some(cause) = audit::raw_cause(line) {
            return scope.contains(cause).then(|| audit::parse(line)).flatten();
        }
        if !audit::raw_is_pulse(line) {
            return None;
        }
        let record = audit::parse(line)?;
        let id = record["payload"]["id"].as_str().unwrap_or_default().to_string();
        let inside =
            scope.contains(&id) || record["payload"]["causation"].as_str().is_some_and(|cause| scope.contains(cause));
        inside.then(|| {
            scope.insert(id);
            record
        })
    });
    let mut detail = records::task_detail(&tasks, id, &records, ledger::process_alive)?;
    planes::task_extras(reads, paths, task, &mut detail, secrets, inputs);
    Some(detail)
}

async fn act(board: &Arc<Board>, request: Request<Incoming>) -> Response<Body> {
    let csrf = request.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !same(csrf, &board.csrf) {
        return json(
            board,
            StatusCode::FORBIDDEN,
            &ActionResult { ok: false, message: "Reload the board and try again.".into() },
        );
    }
    let Ok(body) = Limited::new(request.into_body(), MAX_ACTION).collect().await else {
        return json(board, StatusCode::BAD_REQUEST, &ActionResult { ok: false, message: "Too long.".into() });
    };
    let Ok(action) = serde_json::from_slice::<Action>(&body.to_bytes()) else {
        return json(board, StatusCode::BAD_REQUEST, &ActionResult { ok: false, message: "Not an action.".into() });
    };
    let result = |sent: Reach, done: &str, idle: &str| match sent {
        Reach::Delivered => ActionResult { ok: true, message: done.into() },
        Reach::Idle => ActionResult { ok: false, message: idle.into() },
        Reach::Gone => {
            ActionResult { ok: false, message: "That is no longer waiting: the process moved on or ended.".into() }
        }
    };
    let outcome = match action {
        Action::Approve { id } => result(board.hub.answer(&id, true, None), "Approved.", ""),
        Action::Deny { id, reason } => {
            let reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
            result(board.hub.answer(&id, false, reason), "Denied.", "")
        }
        Action::Stop { process } => result(board.hub.stop(&process), "Stopping.", "Nothing is running there."),
        Action::InterruptTool { process } => result(
            board.hub.interrupt_tool(&process),
            "Interrupting the tool call; the run goes on.",
            "Nothing is running there.",
        ),
        Action::Message { process, text } if text.trim().is_empty() => {
            let _ = process;
            ActionResult { ok: false, message: "Write a message first.".into() }
        }
        Action::Message { process, text } => result(
            board.hub.message(&process, text),
            "Sent. Lucia reads it before her next step.",
            "Nothing is running there; reply where the conversation is.",
        ),
        Action::Acknowledge { key } => {
            board.acknowledge(key);
            ActionResult { ok: true, message: "Cleared.".into() }
        }
        Action::Say { text, .. } if text.trim().is_empty() => {
            ActionResult { ok: false, message: "Write a message first.".into() }
        }
        Action::Say { text, device, folder } => say(board, &text, device.as_deref(), folder.as_deref()).await,
        Action::Typing { text } => {
            // Passed on without waiting: the page sends it on a pause in typing, and nothing
            // it shows depends on the hub's answer. A burst is passed on once, a long draft cut.
            let Some(text) = super::typing_due(&board.typing, &text, std::time::Instant::now()) else {
                return json(board, StatusCode::OK, &ActionResult { ok: true, message: String::new() });
            };
            let board = board.clone();
            tokio::spawn(async move {
                // Over the board's one connection (decision D122), from wherever it is.
                let _ = board.talk.say(None, serde_json::json!({ "type": "typing", "text": text })).await;
            });
            ActionResult { ok: true, message: String::new() }
        }
        Action::Admit { code, exec_only } => {
            let trust = if exec_only { nypi_hub::pairing::Trust::ExecOnly } else { nypi_hub::pairing::Trust::Personal };
            join_answer(board, &code, nypi_hub::pairing::JoinAnswer::Admit { trust })
        }
        Action::Refuse { code } => join_answer(board, &code, nypi_hub::pairing::JoinAnswer::Refuse),
        Action::SetModel { key, model } => {
            read_planes(board, move |paths, _| super::settings::set_model(paths, &key, model.as_deref())).await
        }
        Action::SetThinking { key, level } => {
            read_planes(board, move |paths, _| super::settings::set_thinking(paths, &key, &level)).await
        }
        Action::SavePrompt { name, text } => {
            read_planes(board, move |paths, _| super::settings::save_prompt(paths, &name, &text)).await
        }
        Action::ResetPrompt { name } => {
            read_planes(board, move |paths, _| super::settings::reset_prompt(paths, &name)).await
        }
    };
    json(board, StatusCode::OK, &outcome)
}

/// Say `text` to Lucia as the user, in the hub's conversation (decision D86): the board is
/// one more interface, so chat answers it as it answers any. Said from a place (decision D102),
/// a folder on the hub or on a device, the board's connection moves its focus there first, and
/// the hub checks it as it checks any interface's. One connection carries every message
/// (decision D122).
async fn say(board: &Board, text: &str, device: Option<&str>, folder: Option<&str>) -> ActionResult {
    let place = Place::of(device, folder);
    let message = nypi_hub::link::message(&nypi_hub::link::new_id(), text);
    match board.talk.say(Some(&place), message).await {
        Ok(Said::Sent) => ActionResult { ok: true, message: "Sent.".into() },
        Ok(Said::NoHub) => {
            ActionResult { ok: false, message: "The hub is not running: start it with nypi hub up.".into() }
        }
        Ok(Said::Refused(why)) => {
            ActionResult { ok: false, message: format!("Not sent: the hub refused that place: {why}") }
        }
        Err(error) => ActionResult { ok: false, message: format!("Not sent: {error:#}") },
    }
}

/// A file's length and time of change, to see that it grew without reading it.
fn fingerprint(path: &std::path::Path) -> Option<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Undoes a viewer's watch when its stream ends.
struct Watching {
    board: Arc<Board>,
    process: Option<String>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.board.hub.watch(self.process.as_deref(), false);
    }
}

fn event(board: &Board, event: &LiveEvent) -> Bytes {
    let name = match event {
        LiveEvent::Now { .. } => "now",
        LiveEvent::Task { .. } => "task",
        LiveEvent::Delta { .. } => "delta",
        LiveEvent::Chat { .. } => "chat",
        LiveEvent::Activation { .. } => "activation",
        LiveEvent::Plane { .. } => "plane",
        LiveEvent::PlaneDelta { .. } => "planeDelta",
        LiveEvent::PlaneTool { .. } => "planeTool",
        LiveEvent::PlaneEnd { .. } => "planeEnd",
        LiveEvent::Traces { .. } => "traces",
    };
    let data = board.scrub(&serde_json::to_string(event).unwrap_or_default());
    Bytes::from(format!("event: {name}\ndata: {data}\n\n"))
}

/// The user's answer to a join request, given on the board (decision D93).
fn join_answer(board: &Board, code: &str, answer: nypi_hub::pairing::JoinAnswer) -> ActionResult {
    let outcome = match nypi_hub::pairing::answer(&board.paths, code, answer) {
        Ok(request) => match answer {
            nypi_hub::pairing::JoinAnswer::Admit { trust } => {
                ActionResult { ok: true, message: format!("Admitted {} as {}.", request.name, trust.label()) }
            }
            nypi_hub::pairing::JoinAnswer::Refuse => {
                ActionResult { ok: true, message: format!("Refused {}.", request.name) }
            }
        },
        Err(why) => ActionResult { ok: false, message: why },
    };
    board.hub.nudge();
    outcome
}

/// The live stream: the home screen whenever it changes; with `watch=<process>` (or `*`, every
/// process) the reply text as it is written; with `task=<id>` that task's story as it grows;
/// with `chat=1` the conversation's turns when one is added; with `activation=<id>` that
/// activation's story as it grows, with the Principal's stack (decision D86); with `traces=1`
/// the traces that changed (decision D122). What a plane writes reaches it at once, by the hint
/// its process sends (`Change::Committed`); a look at the logs every `Board::look` finds what
/// was written without one. While it is open, it is one of the board's viewers (decision D104).
fn live(board: &Arc<Board>, query: &str, session: Option<String>) -> Response<Body> {
    let watch = param(query, "watch");
    let task = param(query, "task");
    let chat = param(query, "chat").is_some();
    let activation = param(query, "activation");
    let follows_traces = param(query, "traces").is_some();
    let (tx, rx) = mpsc::channel::<Bytes>(256);
    let board = board.clone();
    tokio::spawn(async move {
        // Counted until the page closes, so the hub sends no notice of what is read here (D104).
        let _viewer = board.hub.viewer();
        let everyone = watch.as_deref() == Some("*");
        let process = watch.filter(|w| w != "*");
        let _watching = (process.is_some() || everyone).then(|| {
            board.hub.watch(process.as_deref(), true);
            Watching { board: board.clone(), process: process.clone() }
        });
        // Followed before anything is sent, so a trace that changes while the page reads the
        // list is told too.
        let (mut traces, _following) = match follows_traces {
            true => {
                let (updates, following) = board.feed.follow();
                (Some(updates), Some(following))
            }
            false => (None, None),
        };
        let mut now = board.now.subscribe();
        let mut changes = board.hub.subscribe();
        let current = LiveEvent::Now { now: (**now.borrow_and_update()).clone() };
        if tx.send(event(&board, &current)).await.is_err() {
            return;
        }
        // What is being written now, whole, so a page opened mid-turn misses nothing; the
        // pieces that follow carry a `seq` that says whether they are in it (decision D101).
        // Watching everything, every task's run in flight too (decision D107).
        let workers = if everyone {
            board.hub.worker_flights()
        } else {
            process.as_deref().and_then(|process| board.hub.flight(process)).into_iter().collect()
        };
        let flying = ["chat", "principal"].into_iter().filter_map(|plane| board.hub.plane(plane)).chain(workers);
        for live in flying {
            if tx.send(event(&board, &LiveEvent::Plane { live })).await.is_err() {
                return;
            }
        }
        let mut story_due: Option<tokio::time::Instant> = None;
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        // The planes' logs are files another process writes: read when its hint names them
        // (`planes_due`), and looked at now and then for what came without one.
        let mut planes_look = tokio::time::interval(board.look);
        let mut planes_due: Option<tokio::time::Instant> = None;
        let watched: Vec<std::path::PathBuf> = {
            let paths = &board.paths;
            let mut files = Vec::new();
            if chat {
                files.push(paths.chat_turns());
            }
            if let Some(id) = &activation {
                files.extend([paths.activation_log(id), paths.principal_status()]);
            }
            files
        };
        let mut seen: Vec<Option<(u64, std::time::SystemTime)>> = vec![None; watched.len()];
        let follows = |plane: &str, id: &str| plane != "worker" || everyone || process.as_deref() == Some(id);
        // Whether a plane's record is one this stream shows.
        let shows = |log: CommittedLog, ids: &[String]| match log {
            CommittedLog::ChatTurn => chat,
            CommittedLog::Activation | CommittedLog::Activations => {
                activation.as_ref().is_some_and(|id| ids.contains(id))
            }
            CommittedLog::PrincipalStatus => activation.is_some(),
            CommittedLog::Decision | CommittedLog::Ledger => false,
        };
        let soon = |due: Option<tokio::time::Instant>| {
            let at = tokio::time::Instant::now() + HINT_SETTLE;
            Some(due.map_or(at, |due| due.min(at)))
        };
        let mut session_look = tokio::time::interval(SESSION_LOOK);
        loop {
            let story_wait = async {
                match story_due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let planes_wait = async {
                match planes_due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let traced = async {
                match traces.as_mut() {
                    Some(updates) => updates.recv().await,
                    None => std::future::pending().await,
                }
            };
            let message = tokio::select! {
                changed = now.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let now = (**now.borrow_and_update()).clone();
                    Some(event(&board, &LiveEvent::Now { now }))
                }
                change = changes.recv() => {
                    match change {
                        Ok(Change::Delta { process: from, text }) if process.as_deref() == Some(from.as_str()) => {
                            Some(event(&board, &LiveEvent::Delta { process: from, text }))
                        }
                        Ok(Change::Story { process: from }) if task.is_some() && story_due.is_none() => {
                            let runs = task.as_deref().and_then(|t| board.hub.running(t));
                            if runs.as_deref() == Some(from.as_str()) {
                                story_due = Some(tokio::time::Instant::now() + STORY_EVERY);
                            }
                            None
                        }
                        Ok(Change::Stored) if task.is_some() && story_due.is_none() => {
                            story_due = Some(tokio::time::Instant::now() + STORY_EVERY);
                            None
                        }
                        // A record this stream shows was written (decision D122): read it now.
                        Ok(Change::Committed { log, ids }) => {
                            if shows(log, &ids) && !watched.is_empty() {
                                planes_due = soon(planes_due);
                            }
                            if log == CommittedLog::Ledger && task.as_ref().is_some_and(|id| ids.contains(id)) {
                                story_due = soon(story_due);
                            }
                            None
                        }
                        // What a plane is doing goes to every viewer: the home screen's cards,
                        // the chat page, and the activation being written (decision D88); a
                        // task's run only to a stream that watches its process (decision D101).
                        Ok(Change::Plane(live)) if follows(&live.plane, &live.id) => {
                            Some(event(&board, &LiveEvent::Plane { live }))
                        }
                        Ok(Change::Flight(change)) if follows(change.of().0, change.of().1) => {
                            Some(event(&board, &flight_event(change)))
                        }
                        // Hints may be among what was missed: look at the logs.
                        Err(broadcast::error::RecvError::Lagged(_)) if !watched.is_empty() => {
                            planes_due = soon(planes_due);
                            None
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => None,
                    }
                }
                update = traced => match update {
                    Ok(update) => Some(event(&board, &LiveEvent::Traces {
                        traces: update.traces.clone(),
                        removed: update.removed.clone(),
                        resync: false,
                    })),
                    // Some went by unsent: the page reads the list again.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        Some(event(&board, &LiveEvent::Traces { traces: Vec::new(), removed: Vec::new(), resync: true }))
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        traces = None;
                        None
                    }
                },
                _ = story_wait => {
                    story_due = None;
                    match task.clone() {
                        Some(id) => story(&board, id).await.map(|task| event(&board, &LiveEvent::Task { task: Box::new(task) })),
                        None => None,
                    }
                }
                _ = planes_wait => {
                    planes_due = None;
                    let now: Vec<_> = watched.iter().map(|file| fingerprint(file)).collect();
                    if now == seen {
                        None
                    } else {
                        seen = now;
                        planes_event(&board, chat, activation.clone()).await
                    }
                }
                _ = planes_look.tick(), if !watched.is_empty() => {
                    let now: Vec<_> = watched.iter().map(|file| fingerprint(file)).collect();
                    if now == seen {
                        None
                    } else {
                        seen = now;
                        planes_event(&board, chat, activation.clone()).await
                    }
                }
                _ = keepalive.tick() => Some(Bytes::from_static(b": still here\n\n")),
                // A browser session removed with `nypi devices remove` sees no more.
                _ = session_look.tick(), if session.is_some() => {
                    if !session.as_deref().is_some_and(|key| public::admitted(&board.paths, key)) {
                        break;
                    }
                    None
                }
            };
            // The page closed: stop.
            if let Some(message) = message
                && tx.send(message).await.is_err()
            {
                break;
            }
        }
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), rx))
    });
    let mut response = Response::new(BodyExt::boxed(StreamBody::new(stream)));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    secure(&mut response);
    response
}

fn flight_event(change: FlightChange) -> LiveEvent {
    match change {
        FlightChange::Delta { plane, id, seq, thinking, text } => {
            LiveEvent::PlaneDelta { plane, id, seq, thinking, text }
        }
        FlightChange::Tool { plane, id, seq, tool } => LiveEvent::PlaneTool { plane, id, seq, tool },
        FlightChange::End { plane, id, cancelled } => LiveEvent::PlaneEnd { plane, id, cancelled },
    }
}

/// What changed in the planes a viewer follows, as stream events.
async fn planes_event(board: &Arc<Board>, chat: bool, activation: Option<String>) -> Option<Bytes> {
    let live = board.hub.plane("principal");
    let chat_live = board.hub.plane("chat");
    let events = read_through(board, move |reads, paths, settings| {
        let mut events = Vec::new();
        if chat {
            let view =
                ChatView { live: chat_live, ..planes::chat_view_shared(reads, paths, settings, planes::CHAT_TURNS) };
            events.push(LiveEvent::Chat { chat: Box::new(view) });
        }
        if let Some(detail) = activation.and_then(|id| planes::activation_detail(paths, &id)) {
            let principal = planes::principal_view(paths, settings, chrono::Utc::now()).card;
            let principal = nypi_board_proto::PrincipalCard { live: live.clone(), ..principal };
            events.push(LiveEvent::Activation { activation: Box::new(detail), principal: Box::new(principal) });
        }
        events
    })
    .await;
    let bytes: Vec<Bytes> = events.iter().map(|live| event(board, live)).collect();
    (!bytes.is_empty()).then(|| Bytes::from(bytes.concat()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::traces::fixture::Home;

    /// A settled task with a workspace, in `home`'s ledger.
    fn settled_task(home: &Home, goal: &str) {
        for event in [
            json!({ "event": "created", "task": "t-1", "at": home.ago(100), "goal": goal, "prompt": goal,
                "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1", "sessionPath": null,
                "cwd": "/work", "pid": 0, "pulse": "p-1" }),
            json!({ "event": "workspace", "task": "t-1", "at": home.ago(90), "workspace": "10-workspaces/t" }),
            json!({ "event": "state", "task": "t-1", "at": home.ago(50), "state": "done", "note": "" }),
        ] {
            home.append(&home.paths.ledger(), &event.to_string());
        }
    }

    /// A story kept for its task is its own home's (two homes with a task of the same id each see
    /// their own), and a `report.md` the worker writes straight to its workspace, which no index
    /// of the vault hears of, is in the story the next time it is asked for (decision D120).
    #[test]
    fn a_kept_story_is_its_homes_own_and_follows_its_workspace() {
        let (one, two) = (Home::new(), Home::new());
        settled_task(&one, "Write the report");
        settled_task(&two, "Another home's task");
        let secrets = nypi_vault::secrets::SecretScrubber::default();
        // One cache, as a board holds one for every page.
        let reads = nypi_core::read_model::ReadCache::new();
        let first = super::kept_story(&reads, &one.paths, "t-1", &secrets).unwrap();
        assert_eq!((first.goal.as_str(), first.report.as_deref()), ("Write the report", None));
        let shared = super::kept_story(&reads, &one.paths, "t-1", &secrets).unwrap();
        assert_eq!(shared, first);
        assert_eq!((reads.stats().views_built, reads.stats().views_shared), (1, 1), "the second page shares it");
        let theirs = super::kept_story(&reads, &two.paths, "t-1", &secrets).unwrap();
        assert_eq!(theirs.goal, "Another home's task");
        std::fs::create_dir_all(one.paths.vault().join("10-workspaces/t")).unwrap();
        std::fs::write(one.paths.vault().join("10-workspaces/t/report.md"), "It is written.\n").unwrap();
        let again = super::kept_story(&reads, &one.paths, "t-1", &secrets).unwrap();
        assert_eq!(again.report.as_deref(), Some("It is written.\n"));
        assert_eq!(super::kept_story(&reads, &two.paths, "t-1", &secrets).unwrap().report, None);
        assert_eq!(reads.stats().views_built, 3, "built again only when its workspace changed");
    }

    #[test]
    fn reachable_addresses_skip_loopback_and_proxy_tunnels() {
        let addresses = super::reachable_addresses();
        println!("{addresses:?}");
        for (address, _) in addresses {
            let [a, b, ..] = address.octets();
            let tunnel = a == 198 && (18..20).contains(&b);
            assert!(!address.is_loopback() && !tunnel, "{address}");
        }
    }
}
