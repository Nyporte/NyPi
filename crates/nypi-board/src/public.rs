//! Browsers that come through the entry (decision D94). The hub hands them to the board on
//! `run/board-public.sock`, where the local token is never taken: a request needs a browser
//! session the user admitted. A browser without one that only looks (`GET`, `HEAD`) gets a page
//! with a button and nothing more: no join request, no notice, so monitors, link previews, and
//! crawlers cost nothing (decision D104). The button (`POST /pair`) opens a request, within the
//! same limits as machines', and sets the pending session's cookie (`HttpOnly`, `Secure`,
//! `SameSite=Strict`); the user is asked wherever join requests go, and the browser waits on a
//! page that shows the six-digit code tied to that session. Admitted, the page goes on by itself
//! and the same cookie is the session; the register of peers holds only its hash, as a
//! `personal` browser. `nypi devices remove <name>` ends it at once: every request, and every
//! live stream every two seconds, looks it up again.

use bytes::Bytes;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use nypi_core::config::Paths;
use nypi_hub::pairing::{self, JoinAnswer, NewRequest, Peer, PeerKind, Peers, Trust};

use super::Board;
use super::web::{Body, json, respond};

const SESSION_COOKIE: &str = "nypi_session";
/// Where the gate page's button asks to be admitted.
const PAIR: &str = "/pair";
/// The browser's address, as the relay saw it.
const CLIENT_HEADER: &str = "x-nypi-client";

fn cookie(request: &Request<Incoming>, name: &str) -> Option<String> {
    request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(&format!("{name}=")).map(str::to_string))
        .filter(|value| value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Whether the session whose key is `key` is an admitted browser.
pub fn admitted(paths: &Paths, key: &str) -> bool {
    Peers::open(paths).get(key).is_some_and(|peer| peer.kind == PeerKind::Browser)
}

/// The key of the request's admitted session, or None.
pub fn session(board: &Board, request: &Request<Incoming>) -> Option<String> {
    let key = pairing::session_key(&cookie(request, SESSION_COOKIE)?);
    admitted(&board.paths, &key).then_some(key)
}

fn header_text(request: &Request<Incoming>, name: impl header::AsHeaderName) -> String {
    request.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_string()
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn set_cookie(response: &mut Response<Body>, token: Option<&str>) {
    let value = match token {
        Some(token) => format!("{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=31536000"),
        None => format!("{SESSION_COOKIE}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0"),
    };
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn page(board: &Board, status: StatusCode, title: &str, body: &str, refresh: bool) -> Response<Body> {
    let refresh = if refresh { "<meta http-equiv=refresh content=3>" } else { "" };
    let html = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">{refresh}<title>NyPi board</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>{title}</h1>{body}"
    );
    respond(status, "text/html; charset=utf-8", Bytes::from(board.scrub(&html)))
}

fn waiting_page(board: &Board, code: &str) -> Response<Body> {
    let body = format!(
        "<p>This browser asks to see your NyPi board. On a machine you already trust (the hub, a personal node, \
         Telegram, or the board at home), admit the request that shows this code:</p><p style=\"font-size:2.2em;letter-spacing:.15em\"><b>{}</b></p><p>This page goes on by itself once you admit it. The request lasts {} minutes.</p>",
        nypi_node::identity::spaced(code),
        pairing::REQUEST_MINUTES
    );
    page(board, StatusCode::UNAUTHORIZED, "Admit this browser", &body, true)
}

/// Where a browser goes once it asked or was admitted: a path of the board's own, never one
/// that leaves it (`//host`, `/\host`, a scheme), the API, or the asking itself.
fn safe_next(asked: &str) -> String {
    let own = asked.starts_with('/')
        && !asked.starts_with("//")
        && asked.len() <= 2048
        && asked.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'\\');
    let path = asked.split(['?', '#']).next().unwrap_or_default();
    let ours = !(path == "/api" || path.starts_with("/api/") || path == PAIR);
    if own && ours { asked.to_string() } else { "/".to_string() }
}

/// `text` as a query value: everything but the unreserved characters and `/` percent-encoded,
/// so it is also safe inside an HTML attribute.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn see_other(target: &str) -> Response<Body> {
    let mut response = respond(StatusCode::SEE_OTHER, "text/plain", "");
    let location = HeaderValue::from_str(target).unwrap_or(HeaderValue::from_static("/"));
    response.headers_mut().insert(header::LOCATION, location);
    response
}

/// The page a browser without a session gets first: a button, and nothing asked yet, so a
/// monitor, a link preview, or a crawler that only looks makes no request and tells no one.
fn gate_page(board: &Board, next: &str) -> Response<Body> {
    let link = next.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
    let next = encode(next);
    let body = format!(
        "<p>This is a private NyPi board. To see it from this browser, ask to be admitted; you then admit the \
         request on a machine you already trust.</p><form method=post action=\"{PAIR}?next={next}\"><button \
         type=submit style=\"font:inherit;padding:.5em 1.2em\">Request access</button></form><p><small>Admitted \
         already? <a href=\"{link}\">Open the board</a>.</small></p>"
    );
    page(board, StatusCode::OK, "NyPi board", &body, false)
}

/// The same response without its body, for `HEAD`.
fn bodiless(response: Response<Body>) -> Response<Body> {
    let (parts, _) = response.into_parts();
    Response::from_parts(parts, http_body_util::BodyExt::boxed(http_body_util::Full::new(Bytes::new())))
}

/// What a browser without an admitted session gets: never the board's data. Looking (`GET`,
/// `HEAD`) asks nothing; only the gate page's button (`POST /pair`) opens a join request and
/// sets the pending session's cookie.
pub async fn admission(board: &Board, request: &Request<Incoming>) -> Response<Body> {
    let path = request.uri().path().to_string();
    if path.starts_with("/api/") {
        return json(board, StatusCode::UNAUTHORIZED, &serde_json::json!({ "error": "this browser is not admitted" }));
    }
    let head = request.method() == Method::HEAD;
    let pair = request.method() == Method::POST && path == PAIR;
    if !(pair || head || request.method() == Method::GET) {
        let mut response = respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "");
        response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let response = admit(board, request, pair).await;
    if head { bodiless(response) } else { response }
}

async fn admit(board: &Board, request: &Request<Incoming>, pair: bool) -> Response<Body> {
    let paths = &board.paths;
    // Where the browser was going, its query too (decision D99); for the button, what it carried.
    let next = if pair {
        safe_next(
            &super::web::pairs(request.uri().query().unwrap_or_default())
                .into_iter()
                .find_map(|(key, value)| (key == "next").then_some(value))
                .unwrap_or_default(),
        )
    } else {
        safe_next(request.uri().path_and_query().map_or("/", |at| at.as_str()))
    };
    if let Some(token) = cookie(request, SESSION_COOKIE) {
        let key = pairing::session_key(&token);
        match pairing::request_of(paths, &key) {
            Some(asked) if asked.answer == Some(JoinAnswer::Admit { trust: Trust::Personal }) => {
                let peers = Peers::open(paths);
                let user_agent = header_text(request, header::USER_AGENT);
                let browser = Peer {
                    name: pairing::browser_name(&peers, &user_agent),
                    trust: Trust::Personal,
                    kind: PeerKind::Browser,
                    system: user_agent.chars().take(120).collect(),
                    ..Default::default()
                };
                pairing::forget_request(paths, &asked.id);
                return match peers.add(&key, browser) {
                    Ok(_) => see_other(&next),
                    Err(error) => page(board, StatusCode::CONFLICT, "Not admitted", &format!("<p>{error}</p>"), false),
                };
            }
            Some(asked) if asked.answer.is_some() => {
                pairing::forget_request(paths, &asked.id);
                let mut response = page(
                    board,
                    StatusCode::FORBIDDEN,
                    "Not admitted",
                    "<p>The request was refused. Reload to ask again.</p>",
                    false,
                );
                set_cookie(&mut response, None);
                return response;
            }
            // Asked already (the button pressed twice): the waiting page, not a second request.
            Some(asked) if pairing::pending(paths).iter().any(|waiting| waiting.id == asked.id) => {
                return if pair { see_other(&next) } else { waiting_page(board, &asked.code) };
            }
            // Expired, or never made.
            _ => {}
        }
    }
    if !pair {
        return gate_page(board, &next);
    }
    // A new request, under a new session.
    let token = new_token();
    let user_agent = header_text(request, header::USER_AGENT);
    let from = header_text(request, CLIENT_HEADER);
    let new = NewRequest {
        kind: PeerKind::Browser,
        name: "browser".into(),
        system: user_agent.chars().take(120).collect(),
        from: if from.is_empty() { "unknown".into() } else { from },
        code: pairing::browser_code(&token),
        key: pairing::session_key(&token),
        instance_id: String::new(),
    };
    // The hub tells the user of it once (`pairing::untold`), where join requests go.
    match pairing::open_request(paths, new) {
        Ok(_) => {
            let mut response = see_other(&next);
            set_cookie(&mut response, Some(&token));
            response
        }
        Err(refusal) => {
            if refusal.tell_user {
                let notice = nypi_hub::notify::Notice {
                    source: "devices",
                    level: nypi_core::inspector::AlertLevel::Warning,
                    text: "Requests to see the board are being refused until tomorrow: more came today than NyPi \
                           takes. If you did not ask for them, someone else is trying the entry.",
                    task: None,
                    shown_in: None,
                };
                nypi_hub::notify::post(paths, None, notice).await;
            }
            page(board, StatusCode::TOO_MANY_REQUESTS, "Not now", &format!("<p>{}.</p>", refusal.reason), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{encode, safe_next};

    #[test]
    fn a_browser_goes_on_only_to_the_boards_own_pages() {
        for kept in ["/", "/chat", "/chat?activation=a-1", "/task/t-1#story"] {
            assert_eq!(safe_next(kept), kept);
        }
        let away = [
            "",
            "chat",
            "//evil.example.com/",
            "/\\evil.example.com",
            "https://evil.example.com/",
            "/api/now",
            "/api",
            "/pair",
            "/pair?next=/",
            "/chat\r\nSet-Cookie: x=1",
            "/chat page",
            "/ünïcode",
        ];
        for away in away {
            assert_eq!(safe_next(away), "/", "{away:?}");
        }
        assert_eq!(safe_next(&format!("/{}", "a".repeat(3000))), "/");
        assert_eq!(encode("/chat?activation=a-1&x=\"<b>\""), "/chat%3Factivation%3Da-1%26x%3D%22%3Cb%3E%22");
    }
}
