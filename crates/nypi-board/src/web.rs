//! The board's HTTP side: the page (built from `crates/nypi-board-ui` and embedded at compile
//! time), a JSON API, a live stream of server-sent events, and the user's actions. On the local
//! network every request needs the token `nypi board` prints (kept as an HttpOnly cookie after
//! the first visit); through the entry, a browser session the user admitted (public.rs). Actions
//! also need the per-run CSRF value only the board's own page can read.

use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use nypi_board_proto::{Action, ActionResult, ChatTurn, ChatView, LiveEvent, Outcome, Plane};
use std::collections::{HashMap, HashSet};

use nypi_core::attachments;
use nypi_core::board_link::CommittedLog;
use nypi_core::config::Paths;
use nypi_core::ledger::{self, Ledger};
use nypi_core::read_model::audit;
use nypi_hub::board_host::{Place, Said};
use nypi_vault::vault::{Vault, VaultError};
use serde::Serialize;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_util::task::AbortOnDropHandle;

use super::Board;
use super::failure::ReadError;
use super::hub::{Change, Reach};
use super::planes;
use super::public;
use super::records::{self, ActivityFilter};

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
/// How many of the conversation's turns a stream follows; a turn older than these that changes
/// is not sent again.
const CHAT_FOLLOWED: usize = planes::CHAT_TURNS;

/// How long a connection may take to send a request's head: a client that opens a connection
/// and says nothing does not hold a task of the board's for long.
const HEAD_WAIT: Duration = Duration::from_secs(20);
/// Connections that have not shown the token, at most (decision D135). The port is open to the
/// local network: past these, a new one waits until one of them showed it or went, while the
/// browsers the board knows are not counted and go on.
pub(super) const STRANGERS: usize = 64;

/// The server side of one connection, with the head of each request timed.
fn http1() -> hyper::server::conn::http1::Builder {
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(HEAD_WAIT);
    builder
}

/// Serve one browser that came through the entry, which the hub hands over in the process
/// (decisions D94, D127). The local token is never taken there: a request needs a browser
/// session the user admitted, and without one gets only the page that asks.
pub async fn serve_public(board: Arc<Board>, connection: Box<dyn nypi_hub::board_host::Connection>) {
    let service = service_fn(move |request| {
        let board = board.clone();
        async move {
            let key = public::session_key(&request);
            let shared = board.clone();
            let admitted = match key {
                Some(key) => tokio::task::spawn_blocking(move || public::admitted(&shared.paths, &key).then_some(key))
                    .await
                    .unwrap_or(None),
                None => None,
            };
            let response = match admitted {
                Some(key) => routes(board, request, Some(key)).await,
                None => public::admission(&board, &request).await,
            };
            Ok::<_, Infallible>(response)
        }
    });
    let _ = http1().serve_connection(TokioIo::new(connection), service).await;
}

/// The place a connection has among `STRANGERS` until it shows the token.
type StrangersPlace = Mutex<Option<OwnedSemaphorePermit>>;

/// Serve the local network's connections until the board stops. Each is held here (decision
/// D135), one a browser keeps open between requests too, so none outlives the board.
pub async fn serve(listener: TcpListener, board: Arc<Board>) {
    let strangers = Arc::new(Semaphore::new(STRANGERS));
    let mut connections = JoinSet::new();
    loop {
        let next = async {
            let place = strangers.clone().acquire_owned().await.ok();
            let (stream, _) = nypi_node::accept::accepted(|| listener.accept()).await;
            (stream, place)
        };
        let (stream, place) = tokio::select! {
            _ = board.stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            next = next => next,
        };
        let board = board.clone();
        connections.spawn(async move {
            let place: Arc<StrangersPlace> = Arc::new(Mutex::new(place));
            let service = service_fn(move |request| handle(board.clone(), request, place.clone()));
            let _ = http1().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}

/// The token in `run/board.token`, made on first use or when `fresh`. Only the owner may read it:
/// a token kept from before is made owner-only again when it is not (decision D132), and a new one
/// is written whole, owner-only from its first byte.
pub fn token(paths: &Paths, fresh: bool) -> anyhow::Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let file = paths.home.join("run").join("board.token");
    if !fresh && let Ok(text) = std::fs::read_to_string(&file) {
        let text = text.trim().to_string();
        if text.len() >= 32 {
            let mode = std::fs::metadata(&file)?.permissions().mode() & 0o777;
            if mode != 0o600 {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
            }
            return Ok(text);
        }
    }
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let dir = file.parent().unwrap_or(&paths.home);
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    nypi_vault::atomic::write_private(&file, token.as_bytes())?;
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

/// A query's or a form's value, decoded: `+` is a space there.
fn decode(text: &str) -> String {
    percent_decode(text, true)
}

/// A segment of a path, decoded: `+` is itself there (a task or trace id may hold one); only a
/// query or a form writes a space as `+`.
fn decode_path(text: &str) -> String {
    percent_decode(text, false)
}

fn percent_decode(text: &str, plus_is_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_is_space => out.push(b' '),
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
    /// The token came in the link: set the cookie, and drop the token from the address bar. A
    /// page's link is dropped of it also when the cookie is there already (decision D133).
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
    let query = request.uri().query().unwrap_or_default();
    let mut rest = Vec::new();
    let (mut linked, mut named) = (false, false);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(key) == "token" {
            named = true;
            linked |= same(&decode(value), &board.token);
        } else {
            rest.push(pair);
        }
    }
    let page = matches!(*request.method(), Method::GET | Method::HEAD) && !request.uri().path().starts_with("/api/");
    match (cookie, linked) {
        // Whatever token a page's address names goes, the current one or not: the cookie alone
        // is what lets the browser in, and it has that one already.
        (true, _) if page && named => Access::FromLink(rest.join("&")),
        (true, _) => Access::Granted,
        (false, true) => Access::FromLink(rest.join("&")),
        (false, false) => Access::Denied,
    }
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

/// A JSON answer, with every secret of the store taken out (`Board::scrub`): what the board
/// shows comes from models and tools, which may have written one.
pub(super) fn json(board: &Board, status: StatusCode, value: &impl Serialize) -> Response<Body> {
    match board.scrub(value) {
        Ok(text) => respond(status, "application/json", text),
        Err(_) => failed(),
    }
}

const FAILED: &str = "the board failed to answer";

/// The answer when the board failed inside (a value it could not write as JSON): a 500, never an
/// empty view a page would show as "nothing there".
fn failed() -> Response<Body> {
    respond(StatusCode::INTERNAL_SERVER_ERROR, "application/json", format!(r#"{{"error":"{FAILED}"}}"#))
}

/// A read or a change done off the async threads that panicked: answered with a 500.
pub(super) struct Failed;

impl From<Failed> for ReadError {
    fn from(_: Failed) -> Self {
        ReadError::Failed(FAILED.into())
    }
}

/// `read`'s value as a JSON answer, or why there is none: a 500, a 400, or a 404 (`ReadError`).
fn answer<E: Into<ReadError>>(board: &Board, read: Result<impl Serialize, E>) -> Response<Body> {
    match read.map_err(Into::into) {
        Ok(value) => json(board, StatusCode::OK, &value),
        Err(error) => json(board, error.status(), &serde_json::json!({ "error": error.to_string() })),
    }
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
    // Keyed by where the file is and how long: a static's bytes never move, and two files whose
    // address and length merely combine (xor) alike never share a tag.
    static TAGS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(usize, usize), String>>> =
        std::sync::OnceLock::new();
    let tags = TAGS.get_or_init(Default::default);
    let key = (bytes.as_ptr() as usize, bytes.len());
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

const LOCKED: &str = "<!doctype html><html lang=zh-CN><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>NyPi 看板</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>看板已锁定</h1><p>请打开 <code>nypi board</code> 打印的链接，它带有访问令牌。在手机上，请扫描或粘贴局域网链接。</p>";

const NOT_BUILT: &str = "<!doctype html><html lang=zh-CN><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>NyPi 看板</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>看板页面尚未构建</h1><p>请运行 <code>scripts/build-board.sh</code>，然后重新构建 <code>nypi</code>。在此期间，<code>/api/</code> 下的接口照常可用。</p>";

async fn handle(
    board: Arc<Board>,
    request: Request<Incoming>,
    place: Arc<StrangersPlace>,
) -> Result<Response<Body>, Infallible> {
    let path = request.uri().path().to_string();
    let access = authorize(&board, &request);
    if !matches!(access, Access::Denied) {
        // Known from here on: its place is another's.
        drop(place.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take());
    }
    // The page's files hold no data; a locked visitor still needs none of them.
    match access {
        Access::Granted => {}
        Access::FromLink(rest) => {
            let location = if rest.is_empty() { path.clone() } else { format!("{path}?{rest}") };
            // The cookie is set as the browser is sent on, so never send it off the board: a
            // link to `//host/?token=…` would set the cookie and then leave for that host.
            let location = if public::own_target(&location) { location } else { "/".to_string() };
            let mut response = respond(StatusCode::SEE_OTHER, "text/plain", "");
            let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000", board.token);
            let headers = response.headers_mut();
            headers.insert(header::LOCATION, HeaderValue::from_str(&location).unwrap_or(HeaderValue::from_static("/")));
            headers.insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap_or(HeaderValue::from_static("")));
            return Ok(response);
        }
        Access::Denied if path.starts_with("/api/") => {
            return Ok(closing(json(&board, StatusCode::UNAUTHORIZED, &serde_json::json!({ "error": "locked" }))));
        }
        Access::Denied => return Ok(closing(respond(StatusCode::UNAUTHORIZED, "text/html; charset=utf-8", LOCKED))),
    }
    Ok(routes(board, request, None).await)
}

/// The last answer of its connection: one without the token does not keep its place by asking
/// again and again.
fn closing(mut response: Response<Body>) -> Response<Body> {
    response.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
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
            let mut now = (*super::now_current(&board).await).clone();
            now.planes.chat.live = board.hub.plane(Plane::Chat);
            now.planes.principal.live = board.hub.plane(Plane::Principal);
            json(&board, StatusCode::OK, &now)
        }
        (&Method::GET, "/api/activity") => activity(&board, &query).await,
        (&Method::GET, "/api/chat") => {
            // As many as the page follows, whatever was asked: the conversation may be years long.
            let limit = param(&query, "limit").and_then(|n| n.parse().ok()).unwrap_or(planes::CHAT_TURNS);
            let limit = limit.clamp(1, planes::CHAT_TURNS);
            // No setting has a say in it (decision D152): it reads while `settings.json` does not.
            let view =
                off_thread(&board, move |board| planes::chat_view_shared(&board.reads, &board.paths, limit)).await;
            answer(
                &board,
                view.map_err(ReadError::from)
                    .and_then(|r| r.map_err(ReadError::from))
                    .map(|view| ChatView { live: board.hub.plane(Plane::Chat), ..view }),
            )
        }
        (&Method::GET, "/api/vault") => match param(&query, "path") {
            Some(path) => {
                let secrets = board.secrets();
                answer(&board, read_planes(&board, move |paths| planes::vault_note(paths, &path, &secrets)).await)
            }
            None => answer(&board, read_planes(&board, planes::vault_view).await),
        },
        (&Method::GET, _) if path.starts_with("/api/activation/") => {
            let id = decode_path(&path["/api/activation/".len()..]);
            let reads = board.reads.clone();
            let detail = read_planes(&board, move |paths| {
                planes::activation_detail(&reads, paths, &id).map_err(ReadError::from)
            })
            .await;
            found(&board, detail, "no such activation")
        }
        (&Method::GET, "/api/traces") => {
            let ask = super::traces::TraceQuery::from_query(&query);
            let live = flights(&board);
            let reads = board.reads.clone();
            let list = read_planes(&board, move |paths| Ok(super::traces::list(&reads, paths, &ask, &live)?));
            answer(&board, list.await)
        }
        (&Method::GET, _) if path.starts_with("/api/trace/") => {
            let id = decode_path(&path["/api/trace/".len()..]);
            let live = flights(&board);
            let secrets = board.secrets();
            let reads = board.reads.clone();
            let detail =
                read_planes(&board, move |paths| Ok(super::traces::detail(&reads, paths, &id, &live, &secrets)?)).await;
            found(&board, detail, "no such trace")
        }
        (&Method::GET, "/api/overview") => answer(&board, read_through(&board, super::settings::overview).await),
        (&Method::GET, "/api/telemetry") => {
            let days = param(&query, "days").and_then(|n| n.parse().ok()).unwrap_or(7u32).clamp(1, 30);
            let dropped = board.hub.dropped();
            let (reads, now) = (board.reads.clone(), chrono::Utc::now());
            let built =
                read_planes(&board, move |paths| Ok(super::telemetry::build(&reads, paths, days, dropped, now)?));
            answer(&board, built.await)
        }
        (&Method::GET, "/api/schedules") => {
            let (reads, now) = (board.reads.clone(), chrono::Utc::now());
            answer(&board, read_planes(&board, move |paths| super::brain::schedules(&reads, paths, now)).await)
        }
        (&Method::GET, _) if path.starts_with("/api/brain/") => {
            brain(&board, &path["/api/brain/".len()..], &query).await
        }
        (&Method::GET, "/api/settings/runners") => {
            // Session discovery starts local processes. Only a same-origin scripted read can ask for it.
            if !public::same_origin(&request)
                || request.headers().get("x-nypi-probe").and_then(|v| v.to_str().ok()) != Some("models")
            {
                return json(&board, StatusCode::FORBIDDEN, &ActionResult::refused(Outcome::NotOwnPage));
            }
            let settings = read_planes(&board, super::settings::load).await;
            match settings {
                Ok(settings) => {
                    use futures::{StreamExt, stream};
                    use nypi_board_proto::{HarnessModels, RunnerCatalog};
                    let probes = stream::iter(settings.tasks.acp_agent_names())
                        .map(|name| {
                            let (board, settings) = (&board, &settings);
                            async move {
                                let _slot = board.probe_slots.acquire().await.expect("board owns its semaphore");
                                let result = nypi_core::acp_worker::probe_models(&board.paths, settings, &name).await;
                                let entry = match result {
                                    Ok(probe) => HarnessModels::Ready {
                                        models: probe.models,
                                        levels: probe.levels,
                                        pinned: probe.pinned,
                                        account: probe.account.map(|account| nypi_board_proto::HarnessAccount {
                                            signed_in: account.signed_in,
                                            unavailable: account.unavailable.map(super::records::unavailable),
                                            primary_used_percent: account.primary_used_percent,
                                            secondary_used_percent: account.secondary_used_percent,
                                        }),
                                    },
                                    Err(error) => HarnessModels::Unavailable {
                                        detail: error.detail,
                                        unavailable: error.unavailable.map(super::records::unavailable),
                                    },
                                };
                                (name, entry)
                            }
                        })
                        .buffer_unordered(4);
                    json(&board, StatusCode::OK, &RunnerCatalog { agents: probes.collect().await })
                }
                Err(error) => answer(&board, Err::<nypi_board_proto::RunnerCatalog, _>(error)),
            }
        }
        (&Method::GET, "/api/settings") => answer(&board, read_planes(&board, super::settings::view).await),
        (&Method::GET, "/api/live") => live(&board, &query, session),
        (&Method::POST, "/api/action") => act(&board, request).await,
        (&Method::POST, "/api/attachments") => upload(&board, request, &query).await,
        (&Method::GET, "/api/attachment") => attachment(&board, &query).await,
        (&Method::GET, _) if path.starts_with("/api/task/") && path.ends_with("/report") => {
            let id = decode_path(path.trim_start_matches("/api/task/").trim_end_matches("/report"));
            let round = param(&query, "round");
            let secrets = board.secrets();
            answer(
                &board,
                read_planes(&board, move |paths| {
                    let ledger = Ledger::new(paths.ledger()).try_snapshot()?;
                    let missing = || ReadError::NotFound("no report for this task round".into());
                    let task = ledger.get(&nypi_core::ledger::TaskId(id)).ok_or_else(missing)?;
                    let round = round
                        .as_deref()
                        .map(str::parse::<u32>)
                        .transpose()
                        .map_err(|_| ReadError::Refused("invalid round".into()))?
                        .unwrap_or(task.round);
                    let vault = nypi_vault::vault::Vault::open_existing(&paths.vault())?;
                    let path = nypi_core::evidence::report_path(&vault, task, round)?.ok_or_else(missing)?;
                    planes::vault_note(paths, &path, &secrets)
                })
                .await,
            )
        }
        (&Method::GET, _) if path.starts_with("/api/task/") => {
            let id = decode_path(&path["/api/task/".len()..]);
            found(&board, story(&board, id).await, "no such task")
        }
        (_, _) if path.starts_with("/api/") => {
            json(&board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "not found" }))
        }
        (&Method::GET, _) => match path.strip_prefix("/assets/") {
            // The page's own address (`/assets/`, its base) is the page.
            Some("") => page(&board, asked.as_deref()),
            Some(name) => asset(&board, name, gzip, asked.as_deref())
                // A file of the page that is not there is missing (decision D132): never the page
                // in its place, which a browser would take for a script that fails to run.
                .unwrap_or_else(|| respond(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "not found")),
            // Any other address is a screen of the page, which routes it.
            None => page(&board, asked.as_deref()),
        },
        _ => respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain", ""),
    }
}

/// The page itself, or a word that it is not built.
fn page(board: &Board, asked: Option<&str>) -> Response<Body> {
    asset(board, "index.html", false, asked)
        .unwrap_or_else(|| respond(StatusCode::OK, "text/html; charset=utf-8", NOT_BUILT))
}

/// What was read, a 404 saying `missing` when there is no such thing, or why the read failed.
fn found<E: Into<ReadError>>(board: &Board, read: Result<Option<impl Serialize>, E>, missing: &str) -> Response<Body> {
    let read = read.map_err(Into::into);
    answer(board, read.and_then(|value| value.ok_or_else(|| ReadError::NotFound(missing.into()))))
}

async fn activity(board: &Arc<Board>, query: &str) -> Response<Body> {
    let hours: i64 = param(query, "hours").and_then(|h| h.parse().ok()).unwrap_or(24).clamp(1, 24 * 90);
    let filter = ActivityFilter::from_query(query);
    let (paths, reads) = (board.paths.clone(), board.reads.clone());
    let rows = read_planes(board, move |_| {
        let oldest = (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
        let tasks = Ledger::new(paths.ledger()).snapshot();
        // Only the sources the rows are made from are parsed: the model calls and tool results
        // that are most of the log's bytes are passed over by their raw `source` (D120).
        let all = reads.load_window(&paths.audit(), (hours / 24 + 2) as usize, &oldest, |line| {
            matches!(audit::raw_source(line), Some("alert" | "approval" | "board" | "reflection" | "pulse"))
                .then(|| audit::parse(line))
                .flatten()
        })?;
        let records: Vec<&Value> = all.iter().collect();
        Ok(records::activity(&tasks, &records, &oldest, &filter, ledger::process_alive, 400))
    })
    .await;
    answer(board, rows)
}

/// What every plane and task's run is writing now, for the traces still in flight.
pub(super) fn flights(board: &Board) -> Vec<nypi_board_proto::PlaneLive> {
    [Plane::Chat, Plane::Principal]
        .into_iter()
        .filter_map(|plane| board.hub.plane(plane))
        .chain(board.hub.worker_flights())
        .collect()
}

/// `/api/brain/<part>`: what Lucia keeps, read-only (decision D107).
async fn brain(board: &Arc<Board>, part: &str, query: &str) -> Response<Body> {
    let now = chrono::Utc::now();
    match part {
        "summary" => answer(
            board,
            read_through(board, move |_, paths, settings| super::brain::summary(paths, settings, now)).await,
        ),
        "vault" => {
            let query = param(query, "q").unwrap_or_default();
            let reads = board.reads.clone();
            answer(board, read_planes(board, move |paths| planes::search_vault(&reads, paths, &query)).await)
        }
        "memories" => {
            let ask = super::brain::MemoryQuery::from_query(query);
            answer(board, read_planes(board, move |paths| super::brain::memories(paths, &ask)).await)
        }
        "portrait" => answer(board, read_planes(board, super::brain::portrait).await),
        "self" => {
            answer(board, read_through(board, |_, paths, settings| super::brain::self_view(paths, settings)).await)
        }
        "review" => answer(
            board,
            read_through(board, move |reads, paths, settings| super::brain::review(reads, paths, settings, now)).await,
        ),
        "assets" => answer(board, read_planes(board, super::brain::assets).await),
        _ => json(board, StatusCode::NOT_FOUND, &serde_json::json!({ "error": "not found" })),
    }
}

/// `work` done off the async threads: it reads or writes files. `Failed` when it panicked.
async fn off_thread<T: Send + 'static>(
    board: &Arc<Board>,
    work: impl FnOnce(&Board) -> T + Send + 'static,
) -> Result<T, Failed> {
    let board = board.clone();
    tokio::task::spawn_blocking(move || work(&board)).await.map_err(|_| Failed)
}

/// Read what the settings have a say in, through the board's read model. Settings that are there
/// and cannot be read are the answer's failure (decision D135): a view made from the defaults
/// would name models nobody chose, or show a Settings page whose Save undoes the user's own.
async fn read_through<T: Send + 'static>(
    board: &Arc<Board>,
    read: impl FnOnce(&nypi_core::read_model::ReadCache, &Paths, &nypi_core::config::Settings) -> Result<T, ReadError>
    + Send
    + 'static,
) -> Result<T, ReadError> {
    off_thread(board, |board| {
        let settings = super::settings::load(&board.paths)?;
        read(&board.reads, &board.paths, &settings)
    })
    .await?
}

/// Read what no setting has a say in: a note, the memories, an activation's log. It is shown also
/// while `settings.json` is broken, which is when a board on its own is opened for a repair.
async fn read_planes<T: Send + 'static>(
    board: &Arc<Board>,
    read: impl FnOnce(&Paths) -> Result<T, ReadError> + Send + 'static,
) -> Result<T, ReadError> {
    off_thread(board, |board| read(&board.paths)).await?
}

/// A task's story, with the connected process that runs it now.
async fn story(board: &Arc<Board>, id: String) -> Result<Option<nypi_board_proto::TaskDetail>, Failed> {
    let (paths, reads) = (board.paths.clone(), board.reads.clone());
    let live = board.hub.running(&id);
    let secrets = board.secrets();
    let kept = tokio::task::spawn_blocking(move || super::story::kept(&reads, &paths, &id, &secrets, None)).await;
    let Some(mut detail) = kept.map_err(|_| Failed)?.map_err(|_| Failed)? else { return Ok(None) };
    // Its reply under way, as far as it was written (decision D101).
    detail.flight = live.as_deref().and_then(|process| board.hub.flight(process));
    detail.live = live;
    Ok(Some(detail))
}

async fn act(board: &Arc<Board>, request: Request<Incoming>) -> Response<Body> {
    // Beside the CSRF value (decision D135): a page elsewhere that came by it still cannot act.
    // NyPi.app's own requests name no origin and pass.
    if !public::same_origin(&request) {
        return json(board, StatusCode::FORBIDDEN, &ActionResult::refused(Outcome::NotOwnPage));
    }
    let csrf = request.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !same(csrf, &board.csrf) {
        return json(board, StatusCode::FORBIDDEN, &ActionResult::refused(Outcome::StaleCsrf));
    }
    let Ok(body) = Limited::new(request.into_body(), MAX_ACTION).collect().await else {
        return json(board, StatusCode::BAD_REQUEST, &ActionResult::refused(Outcome::TooLong));
    };
    let Ok(action) = serde_json::from_slice::<Action>(&body.to_bytes()) else {
        return json(board, StatusCode::BAD_REQUEST, &ActionResult::refused(Outcome::NotAnAction));
    };
    let result = |sent: Reach, done: Outcome, idle: Outcome| match sent {
        Reach::Delivered => ActionResult::done(done),
        Reach::Idle => ActionResult::refused(idle),
        Reach::Gone => ActionResult::refused(Outcome::Gone),
    };
    let outcome = match action {
        // An answer is never idle: an approval that does not wait is gone.
        Action::Approve { id } => result(board.hub.answer(&id, true, None), Outcome::Approved, Outcome::Gone),
        Action::Deny { id, reason } => {
            let reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
            result(board.hub.answer(&id, false, reason), Outcome::Denied, Outcome::Gone)
        }
        Action::CancelBlocked { task, since } => {
            let ledger = nypi_core::ledger::Ledger::new(board.paths.ledger());
            match tokio::task::spawn_blocking(move || ledger.cancel_blocked(nypi_core::ledger::TaskId(task), &since))
                .await
            {
                Ok(Ok(true)) => ActionResult::done(Outcome::Done),
                Ok(Ok(false)) => ActionResult::refused(Outcome::Gone),
                _ => ActionResult::refused(Outcome::NotSaved),
            }
        }
        Action::Stop { process } => result(board.hub.stop(&process), Outcome::Stopping, Outcome::NothingRunning),
        Action::InterruptTool { process } => {
            result(board.hub.interrupt_tool(&process), Outcome::Interrupting, Outcome::NothingRunning)
        }
        Action::Message { process, text } if text.trim().is_empty() => {
            let _ = process;
            ActionResult::refused(Outcome::EmptyMessage)
        }
        Action::Message { process, text } => {
            result(board.hub.message(&process, text), Outcome::Steered, Outcome::NothingToSteer)
        }
        Action::Acknowledge { key } => {
            // It writes the list it keeps: off the async threads (decision D132).
            match off_thread(board, |board| board.acknowledge(key)).await {
                Ok(Ok(())) => ActionResult::done(Outcome::Cleared),
                Ok(Err(error)) => ActionResult::refused(Outcome::DismissalFailed).because(error.kind().to_string()),
                Err(Failed) => return acted(board, Err(Failed)),
            }
        }
        Action::Say { text, attachments, .. } if text.trim().is_empty() && attachments.is_empty() => {
            ActionResult::refused(Outcome::EmptyMessage)
        }
        Action::Say { text, device, folder, attachments, reply_to } => {
            say(board, &text, device.as_deref(), folder.as_deref(), attachments, reply_to).await
        }
        Action::Typing { text } => {
            // Passed on without waiting: the page sends it on a pause in typing, and nothing
            // it shows depends on the hub's answer. A burst is passed on once, a long draft cut.
            let Some(text) = super::typing_due(&board.typing, &text, std::time::Instant::now()) else {
                return json(board, StatusCode::OK, &ActionResult::done(Outcome::Done));
            };
            // Into the hub's conversation in the process (decision D127), from wherever it is.
            if let Some(voice) = board.voice() {
                voice.typing(&text);
            }
            ActionResult::done(Outcome::Done)
        }
        Action::Admit { code, exec_only } => {
            let trust =
                if exec_only { nypi_mesh::pairing::Trust::ExecOnly } else { nypi_mesh::pairing::Trust::Personal };
            return acted(board, join_answer(board, code, nypi_mesh::pairing::JoinAnswer::Admit { trust }).await);
        }
        Action::Refuse { code } => {
            return acted(board, join_answer(board, code, nypi_mesh::pairing::JoinAnswer::Refuse).await);
        }
        Action::SetModel { key, model } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::set_model(&board.paths, &key, model.as_deref())).await,
            );
        }
        Action::SetThinking { key, level } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::set_thinking(&board.paths, &key, &level)).await,
            );
        }
        Action::SetRunnerOrder { role, expected_order, order } => {
            return acted(
                board,
                off_thread(board, move |board| {
                    super::settings::set_runner_order(&board.paths, role, &expected_order, &order)
                })
                .await,
            );
        }
        Action::SetRunnerModel { role, runner, model } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::set_runner_model(&board.paths, role, &runner, model))
                    .await,
            );
        }
        Action::SetRunnerThinking { role, runner, level } => {
            return acted(
                board,
                off_thread(board, move |board| {
                    super::settings::set_runner_thinking(&board.paths, role, &runner, level)
                })
                .await,
            );
        }
        Action::SavePrompt { name, text } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::save_prompt(&board.paths, &name, &text)).await,
            );
        }
        Action::ResetPrompt { name } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::reset_prompt(&board.paths, &name)).await,
            );
        }
        Action::SetGlobalReview { enabled } => {
            return acted(
                board,
                off_thread(board, move |board| super::settings::set_global_review(&board.paths, enabled)).await,
            );
        }
    };
    json(board, StatusCode::OK, &outcome)
}

/// An action's answer; when the change failed inside, a 500 that says so, never a silent "done".
fn acted(board: &Board, outcome: Result<ActionResult, Failed>) -> Response<Body> {
    match outcome {
        Ok(outcome) => json(board, StatusCode::OK, &outcome),
        Err(Failed) => json(board, StatusCode::INTERNAL_SERVER_ERROR, &ActionResult::refused(Outcome::Failed)),
    }
}

/// Say `text` to Lucia as the user, in the hub's conversation (decision D86): the board is
/// one more interface, so chat answers it as it answers any. Said from a place (decision D102),
/// a folder on the hub or on a device, the hub checks it as it checks any interface's focus.
/// Inside the hub it goes straight into the conversation (decision D127); a board on its own,
/// with no hub, says so. What the page attached (decision D141) is checked against the vault
/// first, whatever the page said of it: a path outside `attachments/`, or one not there, says
/// nothing at all; the type and size said are those read from the disk.
async fn say(
    board: &Arc<Board>,
    text: &str,
    device: Option<&str>,
    folder: Option<&str>,
    attachments: Vec<nypi_board_proto::UserAttachment>,
    reply_to: Option<String>,
) -> ActionResult {
    let checked = match checked_attachments(board, attachments).await {
        Ok(checked) => checked,
        Err(refused) => return refused,
    };
    let Some(voice) = board.voice() else {
        return ActionResult::refused(if board.hosted { Outcome::HubStarting } else { Outcome::HubNotRunning });
    };
    let place = Place::of(device, folder);
    let text = text.to_string();
    off_thread(board, move |board| {
        // Order addressed submissions against dismissals and against each other: the check, the
        // send, and the claim happen under one hold, so of two replies racing to one question
        // one goes to Chat and the other is told it is closed. An ordinary message needs neither
        // the lock nor either receipt file. Check the place and the receipts off the async threads.
        let _admission = reply_to.as_ref().map(|_| board.dismissals.lock().unwrap_or_else(|e| e.into_inner()));
        let claim = match &reply_to {
            Some(target) => match board.reply_admitted(target) {
                Ok(Some(claim)) => Some(claim),
                Ok(None) => return ActionResult::refused(Outcome::DecisionClosed),
                Err(error) => return ActionResult::refused(Outcome::Failed).because(error.to_string()),
            },
            None => None,
        };
        match voice.say(&place, &text, &checked, reply_to) {
            Said::Sent => {
                // Only a reply Chat took is held: one refused or with no hub leaves the question
                // answerable at once.
                if let Some(claim) = claim {
                    board.claim_reply(claim);
                }
                ActionResult::done(Outcome::Sent)
            }
            Said::NoHub => ActionResult::refused(Outcome::HubStopping),
            Said::Refused(why) => ActionResult::refused(Outcome::PlaceRefused).because(why),
        }
    })
    .await
    .unwrap_or_else(|Failed| ActionResult::refused(Outcome::Failed))
}

/// The attachments a message names, as the vault has them (`attachments::check`), off the async
/// threads; why not, as the answer to the message.
async fn checked_attachments(
    board: &Arc<Board>,
    given: Vec<nypi_board_proto::UserAttachment>,
) -> Result<Vec<attachments::UserAttachment>, ActionResult> {
    if given.is_empty() {
        return Ok(Vec::new());
    }
    let given: Vec<attachments::UserAttachment> = given
        .into_iter()
        .map(|a| attachments::UserAttachment { path: a.path, name: a.name, mime_type: a.mime_type, bytes: a.bytes })
        .collect();
    let checked = off_thread(board, move |board| {
        let Ok(vault) = Vault::open_existing(&board.paths.vault()) else {
            return Err(ActionResult::refused(Outcome::AttachmentsMissing));
        };
        attachments::check(&vault, &given)
            .map_err(|why| ActionResult::refused(Outcome::AttachmentsRefused).because(why))
    })
    .await;
    checked.unwrap_or_else(|Failed| Err(ActionResult::refused(Outcome::Failed)))
}

/// The page's attachment as the wire carries it.
fn wire_attachment(attachment: attachments::UserAttachment) -> nypi_board_proto::UserAttachment {
    nypi_board_proto::UserAttachment {
        path: attachment.path,
        name: attachment.name,
        mime_type: attachment.mime_type,
        bytes: attachment.bytes,
    }
}

/// `POST /api/attachments?name=`: a file the user attached, kept in the vault's `attachments/`
/// (decision D141) before the message that names it is sent. Held as an action is: only the
/// board's own page, with its CSRF value; the body bounded as it is read; the type read from the
/// bytes, never from the browser's `Content-Type` or the name.
async fn upload(board: &Arc<Board>, request: Request<Incoming>, query: &str) -> Response<Body> {
    let refused = |status: StatusCode, outcome: Outcome| json(board, status, &ActionResult::refused(outcome));
    if !public::same_origin(&request) {
        return refused(StatusCode::FORBIDDEN, Outcome::NotOwnPage);
    }
    let csrf = request.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !same(csrf, &board.csrf) {
        return refused(StatusCode::FORBIDDEN, Outcome::StaleCsrf);
    }
    let too_large = || Outcome::TooLarge { limit: attachments::MAX_UPLOAD_BYTES };
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|length| length > attachments::MAX_UPLOAD_BYTES) {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, too_large());
    }
    let body = match Limited::new(request.into_body(), attachments::MAX_UPLOAD_BYTES as usize).collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) if error.downcast_ref::<http_body_util::LengthLimitError>().is_some() => {
            return refused(StatusCode::PAYLOAD_TOO_LARGE, too_large());
        }
        Err(_) => return refused(StatusCode::BAD_REQUEST, Outcome::Incomplete),
    };
    if body.is_empty() {
        return refused(StatusCode::BAD_REQUEST, Outcome::EmptyFile);
    }
    let name = param(query, "name").unwrap_or_else(|| "attachment".into());
    // The harness writes the vault in process: the board is the hub's, or the user's own board.
    let stored = off_thread(board, move |board| {
        let vault = Vault::open(&board.paths.vault())?;
        attachments::store(&vault, &name, &body)
    })
    .await;
    match stored {
        Ok(Ok(stored)) => json(board, StatusCode::OK, &wire_attachment(stored)),
        Ok(Err(VaultError::Refused(why))) => {
            json(board, StatusCode::BAD_REQUEST, &ActionResult::refused(Outcome::FileRefused).because(why))
        }
        Ok(Err(_)) | Err(Failed) => refused(StatusCode::INTERNAL_SERVER_ERROR, Outcome::NotKept),
    }
}

/// `GET /api/attachment?path=`: an attachment's bytes (decision D141), read only from the vault's
/// `attachments/` (`Vault::read_attachment`). A raster image is shown in the page; every other
/// file (SVG, HTML, a script, a PDF, text) is only ever downloaded, as an opaque type, so nothing
/// the user attached runs on the board's origin. The bytes are the user's own file, not a value
/// of the board's, so `Board::scrub` (which scrubs what the board writes as JSON) does not apply.
async fn attachment(board: &Arc<Board>, query: &str) -> Response<Body> {
    let error = |status: StatusCode, message: String| json(board, status, &serde_json::json!({ "error": message }));
    let Some(path) = param(query, "path") else {
        return error(StatusCode::BAD_REQUEST, "which attachment? (path=attachments/<name>)".into());
    };
    let wanted = path.clone();
    let read = off_thread(board, move |board| {
        let vault = Vault::open_existing(&board.paths.vault())?;
        vault.read_attachment(&wanted, nypi_vault::vault::MAX_ATTACHMENT_BYTES)
    })
    .await;
    let bytes = match read {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(VaultError::NotFound(_))) => return error(StatusCode::NOT_FOUND, format!("no attachment at {path}")),
        Ok(Err(VaultError::Refused(why))) => return error(StatusCode::BAD_REQUEST, why),
        Ok(Err(VaultError::Io(_))) | Err(Failed) => return failed(),
    };
    let name = path.rsplit('/').next().unwrap_or("attachment").to_string();
    let mime = attachments::sniff(&bytes, &name, true);
    if attachments::is_raster_image(mime) {
        let mut response = respond(StatusCode::OK, mime, bytes);
        // The path names one file for good: `attach` never writes over one.
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable"));
        return response;
    }
    let mut response = respond(StatusCode::OK, "application/octet-stream", bytes);
    let disposition = format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", ascii_name(&name), utf8_name(&name));
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).unwrap_or(HeaderValue::from_static("attachment")),
    );
    response
}

/// A file name as a header's plain `filename` may carry it: printable ASCII, no quote or backslash.
fn ascii_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect()
}

/// A file name as RFC 5987's `filename*` carries it: UTF-8, everything but the unreserved
/// characters percent-encoded.
fn utf8_name(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The stamps of `files` (`super::stamps`), looked at off the async threads.
async fn fingerprints(files: Arc<Vec<std::path::PathBuf>>) -> Vec<super::Stamp> {
    tokio::task::spawn_blocking(move || super::stamps(&files)).await.unwrap_or_default()
}

/// One server-sent event, scrubbed whole with the secrets as they are now (`frame::render`); None
/// when it cannot be written as JSON, so a broken event is left out rather than sent empty. What
/// every stream sends alike goes as a shared frame instead (`frame::Shared`).
fn event(board: &Board, event: &LiveEvent) -> Option<Bytes> {
    super::frame::render(&board.secrets(), event)
}

/// The user's answer to a join request, given on the board (decision D93). The register is files:
/// answered off the async threads (decision D132).
async fn join_answer(
    board: &Arc<Board>,
    code: String,
    answer: nypi_mesh::pairing::JoinAnswer,
) -> Result<ActionResult, Failed> {
    let paths = board.paths.clone();
    let answered = tokio::task::spawn_blocking(move || nypi_mesh::pairing::answer(&paths, &code, answer))
        .await
        .map_err(|_| Failed)?;
    let outcome = match answered {
        Ok(request) => match answer {
            nypi_mesh::pairing::JoinAnswer::Admit { trust } => ActionResult::done(Outcome::Admitted {
                name: request.name,
                exec_only: trust == nypi_mesh::pairing::Trust::ExecOnly,
            }),
            nypi_mesh::pairing::JoinAnswer::Refuse => ActionResult::done(Outcome::TurnedAway { name: request.name }),
        },
        Err(why) => ActionResult::refused(Outcome::JoinFailed).because(why),
    };
    board.hub.nudge();
    Ok(outcome)
}

/// What one live stream asked to follow.
struct Following {
    passive: bool,
    /// Every run (`watch=*`), or one run's card (`watch=<card>`).
    everyone: bool,
    process: Option<String>,
    task: Option<String>,
    chat: bool,
    activation: Option<String>,
    traces: bool,
    /// Whether it is sent what flights write (`flights=0` says no): a reader of the home screen
    /// alone (NyPi.app's menu-bar stream) needs none of it.
    flights: bool,
}

impl Following {
    fn of(query: &str) -> Following {
        let watch = param(query, "watch");
        Following {
            passive: param(query, "passive").is_some_and(|value| value != "0"),
            everyone: watch.as_deref() == Some("*"),
            process: watch.filter(|watch| watch != "*"),
            task: param(query, "task"),
            chat: param(query, "chat").is_some(),
            activation: param(query, "activation"),
            traces: param(query, "traces").is_some(),
            flights: param(query, "flights").is_none_or(|value| value != "0"),
        }
    }

    /// A stream a page opened for one task or activation only (decision D127): it gets what that
    /// page shows, not the home screen.
    fn page_only(&self) -> bool {
        (self.task.is_some() || self.activation.is_some())
            && !self.chat
            && !self.traces
            && !self.everyone
            && self.process.is_none()
    }

    /// Whether any flight may be one this stream shows: a stream of the home screen alone, or one
    /// that said `flights=0`, does not follow the flight channel at all.
    fn wants_flights(&self) -> bool {
        self.flights
            && (self.everyone
                || self.process.is_some()
                || self.chat
                || self.activation.is_some()
                || self.task.is_some())
    }

    /// Whether the flight `id` of `plane` is one this stream shows; `runs` are the cards whose run
    /// is of the stream's task.
    fn shows_flight(&self, plane: Plane, id: &str, runs: &HashSet<String>) -> bool {
        let watching = self.everyone || self.process.is_some();
        match plane {
            Plane::Chat => watching || self.chat,
            Plane::Principal => watching || self.activation.as_deref() == Some(id),
            // A task's run; the harness has no flight.
            Plane::Worker | Plane::Harness => self.everyone || self.process.as_deref() == Some(id) || runs.contains(id),
        }
    }
}

/// Every flight in the air that `ask` shows, whole, as frames: what a stream is sent as it opens,
/// so a page opened mid-turn misses nothing, and again after it fell behind on the flight channel.
/// The pieces that follow carry a `seq` that says whether they are in it (decision D101). Notes in
/// `runs` the cards whose run is of the stream's task.
fn whole_flights(board: &Board, ask: &Following, runs: &mut HashSet<String>) -> Vec<Bytes> {
    let flying = [Plane::Chat, Plane::Principal]
        .into_iter()
        .filter_map(|plane| board.hub.plane(plane))
        .chain(board.hub.worker_flights());
    let mut frames = Vec::new();
    for live in flying {
        if ask.task.is_some() && live.task_id == ask.task {
            runs.insert(live.id.clone());
        }
        if ask.shows_flight(live.plane, &live.id, runs) {
            frames.extend(event(board, &LiveEvent::Plane { live }));
        }
    }
    frames
}

/// The next of `receiver`'s, or never when there is none.
async fn next_of<T: Clone>(receiver: &mut Option<broadcast::Receiver<T>>) -> Result<T, broadcast::error::RecvError> {
    match receiver.as_mut() {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// The live stream: the home screen whenever it changes (unless the stream is a page's own for
/// one task or activation); with `watch=*` every flight, chat's, the Principal's, and every
/// task's run, as they are written, and with `watch=<card>` that run's; with `task=<id>` that
/// task's story as it grows and its runs' flights; with `chat=1` the conversation, whole as the
/// stream opens and then the turns added or changed (decision D127), and chat's flights; with
/// `activation=<id>` that activation's story as it grows, with the Principal's stack, and its
/// flight (decision D86); with `traces=1` the traces that changed (decision D122); with
/// `flights=0` no flight at all, whatever else it follows. What a plane writes reaches it at once,
/// by its hint (`Change::Committed`); a look at the logs every `Board::look` finds what was written
/// without one. While it is open, it is one of the board's viewers (decision D104), unless it says
/// `passive=1`: then it brings the same events and counts as no one reading, so the hub still sends
/// its notices (Telegram, the outbox) while the only pages open are out of sight (a hidden tab,
/// NyPi.app's menu-bar item or closed window).
///
/// It hears the hub on two channels (`hub`): the control channel, whose every change it acts on,
/// and the flight channel, only when it shows flights. Falling behind on one is handled apart from
/// the other: pieces missed are made good by the flights whole again, and never cost a read of the
/// conversation whole. What every stream sends alike (the home screen, the traces that changed, a
/// flight's piece) is a frame made once for all of them (`frame::Shared`).
fn live(board: &Arc<Board>, query: &str, session: Option<String>) -> Response<Body> {
    let ask = Following::of(query);
    let (tx, rx) = mpsc::channel::<Bytes>(256);
    let board = board.clone();
    // Held by the answer's body: the stream ends with its connection, and so with the board.
    let following = AbortOnDropHandle::new(tokio::spawn(async move {
        // Counted until the page closes, so the hub sends no notice of what is read here (D104).
        let _viewer = (!ask.passive).then(|| board.hub.viewer());
        // Followed before anything is sent, so a trace that changes while the page reads the
        // list is told too.
        let (mut traces, _following) = match ask.traces {
            true => {
                let (updates, following) = board.feed.follow();
                (Some(updates), Some(following))
            }
            false => (None, None),
        };
        let mut changes = board.hub.subscribe();
        // Subscribed before the flights in the air are read, so no piece written between the two
        // is missed (one in both is told apart by its `seq`).
        let mut flights = ask.wants_flights().then(|| board.hub.subscribe_flights());
        // A page's own stream for one task or activation does not follow the home screen, so it
        // keeps no one reading it (decision D132). The first view is current: read again when no
        // stream followed it (nothing kept it current then), when a change it shows waits to be
        // read, or when a file it is read from changed with no word to this board (another
        // process, or a machine that slept while a stream kept the old one); else the one
        // published is what a read would find, and every stream shares it.
        let page_only = ask.page_only();
        let mut now = match page_only {
            true => None,
            false => {
                let followed = board.now.receiver_count() > 0;
                let receiver = board.now.subscribe();
                let fresh = followed
                    && board.hub.now_is_current()
                    && off_thread(&board, |board| board.now_unchanged()).await.unwrap_or(false);
                if !fresh {
                    super::refresh_now(&board).await;
                }
                Some(receiver)
            }
        };
        if let Some(now) = now.as_mut() {
            let current = now.borrow_and_update().clone();
            if let Some(first) = board.now_frame(&current).frame(&board.secrets())
                && tx.send(first).await.is_err()
            {
                return;
            }
        }
        // The cards whose run is of the stream's task, as their flights say (decision D127).
        let mut runs: HashSet<String> = HashSet::new();
        if flights.is_some() {
            for flight in whole_flights(&board, &ask, &mut runs) {
                if tx.send(flight).await.is_err() {
                    return;
                }
            }
        }
        let mut story_due = ask.task.as_ref().map(|_| tokio::time::Instant::now());
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        // The planes' logs are read when a hint names them (`planes_due`), and looked at now and
        // then for what came without one.
        let mut planes_look = tokio::time::interval(board.look);
        let mut planes_due: Option<tokio::time::Instant> = None;
        let watched: Arc<Vec<std::path::PathBuf>> = Arc::new({
            let paths = &board.paths;
            let mut files = Vec::new();
            if ask.chat {
                files.extend([paths.chat_turns(), super::acknowledged_file(paths)]);
            }
            if let Some(id) = &ask.activation {
                files.extend([paths.activation_log(id), paths.principal_status()]);
            }
            files
        });
        // None until the first look, which always sends what the stream shows: a home with no
        // `chat/turns.jsonl` yet has the same fingerprint as "not looked at" (None), and a page
        // never sent chat's empty view waits on it for good.
        let mut seen: Option<Vec<super::Stamp>> = None;
        // The turns this stream sent, to send only what changed after (decision D127); None until
        // the whole conversation went out, and again after the stream fell behind on the control
        // channel (never for pieces of flights missed).
        let mut sent_turns: Option<HashMap<String, ChatTurn>> = None;
        // Whether a plane's record is one this stream shows.
        let shows = |log: CommittedLog, ids: &[String]| match log {
            CommittedLog::ChatTurn => ask.chat,
            CommittedLog::Activation | CommittedLog::Activations => {
                ask.activation.as_ref().is_some_and(|id| ids.contains(id))
            }
            CommittedLog::PrincipalStatus => ask.activation.is_some(),
            CommittedLog::Decision
            | CommittedLog::Ledger
            | CommittedLog::Alert
            | CommittedLog::Goals
            | CommittedLog::VaultNote
            | CommittedLog::Devices => false,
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
            let home = async {
                match now.as_mut() {
                    Some(now) => match now.changed().await {
                        Ok(()) => Some(now.borrow_and_update().clone()),
                        Err(_) => None,
                    },
                    None => std::future::pending().await,
                }
            };
            let message = tokio::select! {
                // The board stops, or the page went away while nothing was being sent to it: end
                // now, not at the next keepalive, so the viewer it counts goes at once (D132).
                _ = board.stop.cancelled() => break,
                _ = tx.closed() => break,
                changed = home => match changed {
                    Some(now) => board.now_frame(&now).frame(&board.secrets()),
                    None => break,
                },
                change = changes.recv() => {
                    match change {
                        Ok(Change::Story { process: from }) if ask.task.is_some() && story_due.is_none() => {
                            let runs = ask.task.as_deref().and_then(|t| board.hub.running(t));
                            if runs.as_deref() == Some(from.as_str()) {
                                story_due = Some(tokio::time::Instant::now() + STORY_EVERY);
                            }
                            None
                        }
                        Ok(Change::Stored) => {
                            if ask.task.is_some() && story_due.is_none() {
                                story_due = Some(tokio::time::Instant::now() + STORY_EVERY);
                            }
                            if ask.chat {
                                planes_due = soon(planes_due);
                            }
                            None
                        }
                        // A record this stream shows was written (decision D122): read it now.
                        Ok(Change::Committed { log, ids }) => {
                            if shows(log, &ids) && !watched.is_empty() {
                                planes_due = soon(planes_due);
                            }
                            if log == CommittedLog::Ledger && ask.task.as_ref().is_some_and(|id| ids.contains(id)) {
                                story_due = soon(story_due);
                            }
                            None
                        }
                        Ok(Change::Now | Change::Story { .. } | Change::ChatMoved) => None,
                        // Hints may be among what was missed: look at the logs, send the
                        // conversation whole again, and read the task's story again (a stream of
                        // one task watches no log, and would otherwise wait for its next hint).
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if !watched.is_empty() {
                                sent_turns = None;
                                planes_due = soon(planes_due);
                            }
                            if ask.task.is_some() {
                                story_due = soon(story_due);
                            }
                            None
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                flight = next_of(&mut flights) => match flight {
                    Ok(shared) => {
                        // A flight begun or told whole names its task: a stream of that task
                        // follows that run from now on, and an ended run is followed no more.
                        if let LiveEvent::Plane { live } = shared.event()
                            && ask.task.is_some()
                            && live.task_id == ask.task
                        {
                            runs.insert(live.id.clone());
                        }
                        match super::hub::flight_of(shared.event()) {
                            Some((plane, id)) if ask.shows_flight(plane, id, &runs) => {
                                if let LiveEvent::PlaneEnd { id, .. } = shared.event() {
                                    runs.remove(id);
                                }
                                shared.frame(&board.secrets())
                            }
                            _ => None,
                        }
                    }
                    // Pieces went by unsent: the flights in the air whole again, which the page
                    // takes in place of what it holds (their `seq` says which pieces follow).
                    // Nothing else is read again: the control channel missed nothing. The task's
                    // runs are noted again from the flights in the air, since an end that went by
                    // unsent would leave its run followed.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        runs.clear();
                        let frames = whole_flights(&board, &ask, &mut runs);
                        (!frames.is_empty()).then(|| Bytes::from(frames.concat()))
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        flights = None;
                        None
                    }
                },
                update = next_of(&mut traces) => match update {
                    Ok(shared) => shared.frame(&board.secrets()),
                    // Some went by unsent: the page reads the list again.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        event(&board, &LiveEvent::Traces { traces: Vec::new(), removed: Vec::new(), resync: true })
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        traces = None;
                        None
                    }
                },
                _ = story_wait => {
                    story_due = None;
                    match ask.task.clone() {
                        Some(id) => match story(&board, id).await {
                            Ok(Some(task)) => event(&board, &LiveEvent::Task { task: Box::new(task) }),
                            Ok(None) | Err(Failed) => None,
                        },
                        None => None,
                    }
                }
                _ = planes_wait => {
                    planes_due = None;
                    let now = fingerprints(watched.clone()).await;
                    if seen.as_ref() == Some(&now) {
                        None
                    } else {
                        // A read that failed is tried again at the next look.
                        let read = planes_event(&board, ask.chat, ask.activation.clone(), &mut sent_turns).await;
                        seen = read.is_ok().then_some(now);
                        read.unwrap_or_default()
                    }
                }
                // Its first tick comes at once: the stream's first view of what it shows.
                _ = planes_look.tick(), if !watched.is_empty() => {
                    let now = fingerprints(watched.clone()).await;
                    if seen.as_ref() == Some(&now) {
                        None
                    } else {
                        let read = planes_event(&board, ask.chat, ask.activation.clone(), &mut sent_turns).await;
                        seen = read.is_ok().then_some(now);
                        read.unwrap_or_default()
                    }
                }
                _ = keepalive.tick() => Some(Bytes::from_static(b": still here\n\n")),
                // A browser session removed with `nypi devices remove` sees no more. The register
                // is a file: read off the async threads.
                _ = session_look.tick(), if session.is_some() => {
                    let (paths, key) = (board.paths.clone(), session.clone().unwrap_or_default());
                    let admitted = tokio::task::spawn_blocking(move || public::admitted(&paths, &key)).await;
                    if !admitted.unwrap_or(false) {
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
    }));
    let stream = futures::stream::unfold((rx, following), |(mut rx, following)| async move {
        rx.recv().await.map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), (rx, following)))
    });
    let mut response = Response::new(BodyExt::boxed(StreamBody::new(stream)));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    secure(&mut response);
    response
}

/// What changed in the planes a stream follows, as its events: the conversation whole the first
/// time (`sent` None) and then only the turns added or changed since (decision D127), and the
/// activation's story. On settings that do not read now it goes on with those that last did, as
/// the home screen does (`Board::settings_kept`): the stream lives, and its inbox says why.
async fn planes_event(
    board: &Arc<Board>,
    chat: bool,
    activation: Option<String>,
    sent: &mut Option<HashMap<String, ChatTurn>>,
) -> Result<Option<Bytes>, Failed> {
    let live = board.hub.plane(Plane::Principal);
    let chat_live = board.hub.plane(Plane::Chat);
    let read = off_thread(board, move |board| {
        let (paths, settings) = (&board.paths, board.settings_kept().0);
        let view = chat.then(|| planes::chat_view_shared(&board.reads, paths, CHAT_FOLLOWED)).transpose();
        let detail =
            activation.map(|id| planes::activation_detail(&board.reads, paths, &id)).transpose()?.flatten().map(
                |detail| {
                    let mut principal = planes::principal_card(&board.reads, paths, &settings, chrono::Utc::now());
                    principal.live = live.clone();
                    (detail, principal)
                },
            );
        Ok::<_, std::io::Error>((view, detail))
    })
    .await;
    let (view, detail) = read?.map_err(|_| Failed)?;
    let mut events = Vec::new();
    if let Some(view) = view.map_err(|_| Failed)? {
        match sent.as_mut() {
            Some(known) => {
                let changed: Vec<ChatTurn> =
                    view.turns.iter().filter(|turn| known.get(&turn.turn_id) != Some(*turn)).cloned().collect();
                for turn in &changed {
                    known.insert(turn.turn_id.clone(), turn.clone());
                }
                // The service owns the window, including pending questions older than its tail.
                // An answer or dismissal can remove a turn without adding any visible turn.
                let followed: HashSet<_> = view.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
                let mut removed = Vec::new();
                known.retain(|id, _| {
                    if followed.contains(id.as_str()) {
                        true
                    } else {
                        removed.push(id.clone());
                        false
                    }
                });
                if !changed.is_empty() || !removed.is_empty() {
                    events.push(LiveEvent::ChatTurns { turns: changed, removed });
                }
            }
            None => {
                *sent = Some(view.turns.iter().map(|turn| (turn.turn_id.clone(), turn.clone())).collect());
                events.push(LiveEvent::Chat { chat: Box::new(ChatView { live: chat_live, ..view }) });
            }
        }
    }
    if let Some((detail, principal)) = detail {
        events.push(LiveEvent::Activation { activation: Box::new(detail), principal: Box::new(principal) });
    }
    let bytes: Vec<Bytes> = events.iter().filter_map(|live| event(board, live)).collect();
    Ok((!bytes.is_empty()).then(|| Bytes::from(bytes.concat())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::fixture::Home;
    use super::super::story::kept;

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
        let first = kept(&reads, &one.paths, "t-1", &secrets, None).unwrap().unwrap();
        assert_eq!((first.goal.as_str(), first.report.as_deref()), ("Write the report", None));
        let shared = kept(&reads, &one.paths, "t-1", &secrets, None).unwrap().unwrap();
        assert_eq!(shared, first);
        assert_eq!((reads.stats().views_built, reads.stats().views_shared), (1, 1), "the second page shares it");
        let theirs = kept(&reads, &two.paths, "t-1", &secrets, None).unwrap().unwrap();
        assert_eq!(theirs.goal, "Another home's task");
        std::fs::create_dir_all(one.paths.vault().join("10-workspaces/t")).unwrap();
        std::fs::write(one.paths.vault().join("10-workspaces/t/report.md"), "It is written.\n").unwrap();
        let again = kept(&reads, &one.paths, "t-1", &secrets, None).unwrap().unwrap();
        assert_eq!(again.report.as_deref(), Some("It is written.\n"));
        assert_eq!(kept(&reads, &two.paths, "t-1", &secrets, None).unwrap().unwrap().report, None);
        assert_eq!(reads.stats().views_built, 3, "built again only when its workspace changed");
    }

    /// `+` is a space in a query or a form only: in a path it is itself, so `/api/task/t+1` asks
    /// for task `t+1`.
    #[test]
    fn a_plus_is_a_space_in_a_query_only() {
        assert_eq!(super::decode_path("t+1%20x"), "t+1 x");
        assert_eq!(super::decode("a+b%2Bc"), "a b+c");
        assert_eq!(
            super::pairs("q=two+words&id=t%2B1"),
            [("q".into(), "two words".into()), ("id".into(), "t+1".into())]
        );
    }

    /// A board on a fresh home, for what its answers look like.
    fn bare_board() -> (tempfile::TempDir, std::sync::Arc<super::Board>) {
        let home = tempfile::tempdir().unwrap();
        let paths = nypi_core::config::Paths { home: home.path().to_path_buf() };
        let board =
            super::Board::new(paths, super::super::Host::bare(), "0123456789abcdef0123456789abcdef".into(), None);
        (home, board)
    }

    async fn body_of(response: hyper::Response<super::Body>) -> String {
        use http_body_util::BodyExt;
        String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
    }

    /// The board failing inside (a read that panicked, a value it cannot write as JSON) answers a
    /// 500, never a 200 with an empty view the page would show as "nothing there".
    #[tokio::test]
    async fn a_failure_inside_is_a_500_not_an_empty_answer() {
        use hyper::StatusCode;
        let (_home, board) = bare_board();
        // A map keyed by something other than text cannot be JSON.
        let unwritable: std::collections::HashMap<(u8, u8), u8> = [((1, 2), 3)].into();
        let response = super::json(&board, StatusCode::OK, &unwritable);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let panicked = super::read_planes(&board, |_| -> Result<Vec<String>, _> { panic!("a read went wrong") }).await;
        let response = super::answer(&board, panicked);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body_of(response).await.contains("failed"));
        let response = super::acted(&board, Err(super::Failed));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let result: nypi_board_proto::ActionResult = serde_json::from_str(&body_of(response).await).unwrap();
        assert!(!result.ok, "a change that failed is never reported done");
        let fine = super::answer(&board, super::read_planes(&board, |_| Ok(vec!["kept"])).await);
        assert_eq!((fine.status(), body_of(fine).await.as_str()), (StatusCode::OK, r#"["kept"]"#));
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
