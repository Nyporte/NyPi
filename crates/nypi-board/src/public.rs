//! Browsers that come through the entry (decision D94). The hub hands them to the board it hosts
//! in the process (decision D127), where the local token is never taken: a request needs a
//! browser session the user admitted. A browser without one that only looks (`GET`, `HEAD`) gets a page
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
use nypi_mesh::pairing::{self, JoinAnswer, NewRequest, Peer, PeerKind, Peers, Trust};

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

/// The key of the session the request names, admitted or not: the board looks it up off its
/// async threads (`admitted` reads the register of peers).
pub fn session_key(request: &Request<Incoming>) -> Option<String> {
    Some(pairing::session_key(&cookie(request, SESSION_COOKIE)?))
}

fn header_text(request: &Request<Incoming>, name: impl header::AsHeaderName) -> String {
    request.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_string()
}

/// A new session's secret: None when the system's random source failed, since a session made
/// from zeroed bytes would be one any browser could guess (decision D132).
fn new_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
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

/// A page of the entry's own, in the board's language (the page's and NyPi.app's words): no
/// `<style>` and no `<script>`, which the board's Content-Security-Policy refuses, only inline
/// `style` attributes, which it allows (`style-src-attr 'unsafe-inline'`).
fn page(board: &Board, status: StatusCode, title: &str, body: &str, refresh: bool) -> Response<Body> {
    let refresh = if refresh { "<meta http-equiv=refresh content=3>" } else { "" };
    let html = format!(
        "<!doctype html><html lang=zh-CN><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">{refresh}<title>NyPi 看板</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em;line-height:1.6\"><h1>{title}</h1>{body}"
    );
    respond(status, "text/html; charset=utf-8", Bytes::from(board.scrub_text(&html)))
}

/// `text` safe inside HTML, as text or in a quoted attribute.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#39;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A page that tells why (an error, a refusal's reason): `lead` in the board's words, then the
/// reason as the system gave it, a technical line kept in its own words (decision D158). The
/// reason comes from elsewhere, so it is scrubbed while still as written (escaping first would
/// hide a secret holding `&` or `<` from the scrubber) and then escaped, so it can never be markup.
fn reason_page(board: &Board, status: StatusCode, title: &str, lead: &str, reason: &str) -> Response<Body> {
    let reason = escape(&board.scrub_text(reason));
    page(board, status, title, &format!("<p>{lead}</p><p {TECHNICAL}>{reason}</p>"), false)
}

/// How a technical line (a diagnostic in English) is drawn beneath the board's words.
const TECHNICAL: &str = "style=\"font:.9em ui-monospace,monospace;color:#555\"";

fn waiting_page(board: &Board, code: &str) -> Response<Body> {
    let body = format!(
        "<p>这个浏览器请求查看你的 NyPi 看板。请在一台你已信任的设备上（Hub、你的个人 Node、Telegram 或家里的看板），\
         允许显示下面这个验证码的请求：</p><p style=\"font-size:2.2em;letter-spacing:.15em\"><b>{}</b></p><p>允许之后，\
         这个页面会自动继续。请求在 {} 分钟内有效。</p>",
        nypi_node::identity::spaced(code),
        pairing::REQUEST_MINUTES
    );
    page(board, StatusCode::UNAUTHORIZED, "允许这个浏览器访问", &body, true)
}

/// Whether `asked` is a place on this board to send a browser to: a path of its own, never one
/// that leaves it (`//host`, `/\host`, a scheme), and nothing a header could not carry.
pub(super) fn own_target(asked: &str) -> bool {
    asked.starts_with('/')
        && !asked.starts_with("//")
        && asked.len() <= 2048
        && asked.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'\\')
}

/// Where a browser goes once it asked or was admitted: a path of the board's own
/// (`own_target`), not the API or the asking itself.
fn safe_next(asked: &str) -> String {
    let path = asked.split(['?', '#']).next().unwrap_or_default();
    let ours = !(path == "/api" || path.starts_with("/api/") || path == PAIR);
    if own_target(asked) && ours { asked.to_string() } else { "/".to_string() }
}

/// Whether a `POST` came from the board's own page: a press of the gate page's button
/// (`POST /pair`), or an action (`POST /api/action`, decision D135). Another site's page could
/// post to `/pair` from every browser that opens it and use up the day's join requests, so that
/// the user's own browser is refused (and the user told of a flood). A browser says where a
/// request comes from, and a page cannot make it say otherwise: `Sec-Fetch-Site` (every current
/// browser) must be `same-origin` (or `none`, typed or bookmarked by the user); it is enough
/// alone, since a reverse proxy in front of the relay may rewrite `Host`. A browser that does not
/// send it (one too old, or any on the local network's plain HTTP, where browsers leave it out)
/// sends `Origin`, which must then be this board's host. A request with neither is let through:
/// browsers send `Origin` on every cross-origin `POST`, so only a program sends neither (NyPi.app's
/// own actions do), and a program can ask without any browser's help; what holds it is the day's
/// limit (`pairing::open_request`), and for an action the session and the CSRF value.
pub(super) fn same_origin(request: &Request<Incoming>) -> bool {
    let site = header_text(request, "sec-fetch-site");
    if !site.is_empty() {
        return matches!(site.to_ascii_lowercase().as_str(), "same-origin" | "none");
    }
    let origin = header_text(request, header::ORIGIN);
    if origin.is_empty() {
        return true;
    }
    let host = header_text(request, header::HOST);
    let from = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://"));
    // `null` (a sandboxed frame, a data: page) names no host, so it is no page of the board's.
    from.is_some_and(|from| !host.is_empty() && from.eq_ignore_ascii_case(&host))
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
    let link = escape(next);
    let next = encode(next);
    let body = format!(
        "<p>这是一个私人的 NyPi 看板。要在这个浏览器上查看，请先申请访问，再到一台你已信任的设备上允许这个请求。</p>\
         <form method=post action=\"{PAIR}?next={next}\"><button type=submit style=\"font:inherit;padding:.5em 1.2em\">\
         申请访问</button></form><p><small>已经获准？<a href=\"{link}\">打开看板</a>。</small></p>"
    );
    page(board, StatusCode::OK, "NyPi 看板", &body, false)
}

/// The same response without its body, for `HEAD`.
fn bodiless(response: Response<Body>) -> Response<Body> {
    let (parts, _) = response.into_parts();
    Response::from_parts(parts, http_body_util::BodyExt::boxed(http_body_util::Full::new(Bytes::new())))
}

/// What a browser without an admitted session gets: never the board's data. Looking (`GET`,
/// `HEAD`) asks nothing; only the gate page's button (`POST /pair`) opens a join request and
/// sets the pending session's cookie.
pub async fn admission(board: &std::sync::Arc<Board>, request: &Request<Incoming>) -> Response<Body> {
    let path = request.uri().path().to_string();
    if path.starts_with("/api/") {
        return json(board, StatusCode::UNAUTHORIZED, &serde_json::json!({ "error": "this browser is not admitted" }));
    }
    let head = request.method() == Method::HEAD;
    let pair = request.method() == Method::POST && path == PAIR;
    if pair && !same_origin(request) {
        return page(
            board,
            StatusCode::FORBIDDEN,
            "请求不是来自本页面",
            "<p>请在看板自己的页面上申请：打开看板，按下其中的按钮。</p>",
            false,
        );
    }
    if !(pair || head || request.method() == Method::GET) {
        let mut response = respond(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "");
        response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let response = admit(board, request, pair).await;
    if head { bodiless(response) } else { response }
}

/// What `admit` takes of a request, so its reads and writes of the register run off the board's
/// async threads (decision D132).
struct Asking {
    next: String,
    token: Option<String>,
    user_agent: String,
    from: String,
}

async fn admit(board: &std::sync::Arc<Board>, request: &Request<Incoming>, pair: bool) -> Response<Body> {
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
    let asking = Asking {
        next,
        token: cookie(request, SESSION_COOKIE),
        user_agent: header_text(request, header::USER_AGENT),
        from: header_text(request, CLIENT_HEADER),
    };
    let deciding = board.clone();
    let decided = tokio::task::spawn_blocking(move || {
        let (response, tell_user) = decide(&deciding, asking, pair);
        if tell_user {
            // Into the outbox only, a file: whatever has a channel sends it from there.
            let notice = nypi_hub::notify::Notice {
                source: "devices",
                level: nypi_core::inspector::AlertLevel::Warning,
                text: "Requests to see the board are being refused until tomorrow: more came today than NyPi \
                       takes. If you did not ask for them, someone else is trying the entry.",
                task: None,
                shown_in: None,
            };
            nypi_hub::notify::queue(&deciding.paths, notice);
        }
        response
    });
    decided.await.unwrap_or_else(|_| {
        page(board, StatusCode::INTERNAL_SERVER_ERROR, "暂时无法处理", "<p>看板出错了，请重试。</p>", false)
    })
}

/// The register's answer to a browser asking (`admit`), and whether the user is told that the
/// day's requests are used up. Reads and writes files: called off the async threads.
fn decide(board: &Board, asking: Asking, pair: bool) -> (Response<Body>, bool) {
    let paths = &board.paths;
    let Asking { next, token, user_agent, from } = asking;
    if let Some(token) = token {
        let key = pairing::session_key(&token);
        match pairing::request_of(paths, &key) {
            Some(asked) if asked.answer == Some(JoinAnswer::Admit { trust: Trust::Personal }) => {
                let peers = Peers::open(paths);
                let browser = Peer {
                    name: pairing::browser_name(&peers, &user_agent),
                    trust: Trust::Personal,
                    kind: PeerKind::Browser,
                    system: user_agent.chars().take(120).collect(),
                    ..Default::default()
                };
                pairing::forget_request(paths, &asked.id);
                return match peers.add(&key, browser) {
                    Ok(_) => (see_other(&next), false),
                    Err(error) => {
                        let lead = "请求已获允许，但这个浏览器没能登记为已授权浏览器：";
                        (reason_page(board, StatusCode::CONFLICT, "未能获准访问", lead, &error.to_string()), false)
                    }
                };
            }
            Some(asked) if asked.answer.is_some() => {
                pairing::forget_request(paths, &asked.id);
                let mut response = page(
                    board,
                    StatusCode::FORBIDDEN,
                    "未获准访问",
                    "<p>这个请求已被拒绝。刷新页面可以再次申请。</p>",
                    false,
                );
                set_cookie(&mut response, None);
                return (response, false);
            }
            // Asked already (the button pressed twice): the waiting page, not a second request.
            Some(asked) if pairing::pending(paths).iter().any(|waiting| waiting.id == asked.id) => {
                return (if pair { see_other(&next) } else { waiting_page(board, &asked.code) }, false);
            }
            // Expired, or never made.
            _ => {}
        }
    }
    if !pair {
        return (gate_page(board, &next), false);
    }
    // A new request, under a new session.
    let Some(token) = new_token() else {
        let response = page(
            board,
            StatusCode::SERVICE_UNAVAILABLE,
            "暂时无法申请",
            "<p>这台机器没能生成安全的会话，请重试。</p>",
            false,
        );
        return (response, false);
    };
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
            (response, false)
        }
        Err(refusal) => (
            reason_page(
                board,
                StatusCode::TOO_MANY_REQUESTS,
                "暂时无法申请",
                "访问请求暂时不被接受：",
                &refusal.reason,
            ),
            refusal.tell_user,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{Paths, StatusCode, encode, escape, reason_page, safe_next};

    /// A reason given on a page (an error, a refusal) is text, never markup, and a secret in it
    /// is taken out before it is escaped.
    #[tokio::test]
    async fn a_reason_on_a_page_is_scrubbed_then_escaped() {
        use http_body_util::BodyExt;
        const SECRET: &str = "sk-<gate>&secret-77";
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
        store.set(&nypi_vault::secrets::Handle::parse("cred://gate/key").unwrap(), SECRET).unwrap();
        let board = crate::Board::new(paths, crate::Host::bare(), "0123456789abcdef0123456789abcdef".into(), None);
        let reason = format!("<script>alert('x')</script> & {SECRET}");
        let response = reason_page(&board, StatusCode::CONFLICT, "未能获准访问", "原因：", &reason);
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.starts_with("<!doctype html><html lang=zh-CN>") && body.contains("<h1>未能获准访问</h1>"),
            "{body}"
        );
        assert!(
            body.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; [REDACTED:cred://gate/key]</p>"),
            "{body}"
        );
        assert!(!body.contains("<script>") && !body.contains("sk-") && !body.contains("&lt;gate&gt;"), "{body}");
        assert_eq!(escape("\"<a href='x'>&\""), "&quot;&lt;a href=&#39;x&#39;&gt;&amp;&quot;");
    }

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
