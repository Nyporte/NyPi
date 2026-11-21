//! `web_fetch`: one GET of a public web page or API, read as text (decision D105). Chat has a
//! quick instance for lookups it answers itself (the weather, a public API, a documentation
//! page); a worker has a slower one with more room.
//!
//! It reaches only the public internet, and only to read. Every rule is held here, not in a
//! prompt: GET only; `https://` only; no user name, password, or `cred://` handle in the URL;
//! the host is looked up first and every address it has must be public unicast (no loopback,
//! private, link-local or cloud metadata, shared, multicast, documentation, or reserved range,
//! and an IPv4-mapped IPv6 address is judged by its IPv4), and the request is then pinned to
//! the addresses that were checked, so a second lookup cannot answer differently (DNS
//! rebinding). Redirects are followed by hand, at most three, each hop checked again in full.
//! No proxy, no cookies, no credentials: only `User-Agent` and `Accept` are sent. A call has a
//! time limit, reads at most 256 KB of body, shows at most so many characters, turns HTML into
//! plain text, and is scrubbed of every stored secret before the model sees it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use nypi_vault::secrets::LiveScrubber;
use regex::Regex;
use reqwest::Url;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use serde_json::{Value, json};

/// Chat's fetch: quick, so the reply is not held up.
pub const CHAT_TIMEOUT: Duration = Duration::from_millis(3500);
pub const CHAT_MAX_CHARS: usize = 6000;
/// A worker's fetch.
pub const WORKER_TIMEOUT: Duration = Duration::from_secs(15);
pub const WORKER_MAX_CHARS: usize = 24_000;
/// The most of a response's body that is read at all.
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_REDIRECTS: usize = 3;
const ACCEPT_VALUE: &str = "text/html,application/xhtml+xml,application/json;q=0.9,text/plain;q=0.8,*/*;q=0.5";

pub struct WebFetchTool {
    timeout: Duration,
    max_chars: usize,
    scrubber: Arc<LiveScrubber>,
    /// Tests only: `http://` and loopback addresses at the origin the call began at, so a test
    /// can serve the pages itself. Nothing outside this file can set it.
    allow_loopback_http: bool,
}

impl WebFetchTool {
    /// Chat's instance (3.5 seconds, 6,000 characters).
    pub fn for_chat(scrubber: Arc<LiveScrubber>) -> WebFetchTool {
        WebFetchTool { timeout: CHAT_TIMEOUT, max_chars: CHAT_MAX_CHARS, scrubber, allow_loopback_http: false }
    }

    /// A worker's instance (15 seconds, 24,000 characters).
    pub fn for_worker(scrubber: Arc<LiveScrubber>) -> WebFetchTool {
        WebFetchTool { timeout: WORKER_TIMEOUT, max_chars: WORKER_MAX_CHARS, scrubber, allow_loopback_http: false }
    }
}

/// What came back from the last hop.
struct Fetched {
    url: Url,
    status: reqwest::StatusCode,
    content_type: String,
    body: Vec<u8>,
    /// The body went on past `MAX_BODY_BYTES`.
    cut: bool,
    redirects: usize,
}

#[async_trait]
impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".into(),
            description: format!(
                "Read one public web page or API by HTTP GET: the weather, a public API, documentation, package \
                 metadata. https:// only, public addresses only, no credentials; up to {MAX_REDIRECTS} redirects are \
                 followed. HTML comes back as plain text, JSON as it is, cut to {} characters; a fetch that takes \
                 over {} seconds is stopped. For a request that needs a credential or another method, a worker has \
                 http_request.",
                self.max_chars,
                self.timeout.as_secs_f64()
            ),
            parameters: json!({
                "type": "object",
                "required": ["url"],
                "properties": {
                    "url": { "type": "string", "description": "The https:// URL to read" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let raw = args["url"].as_str().unwrap_or_default().trim().to_string();
        let fetched = tokio::select! {
            _ = ctx.cancel.cancelled() => return Ok(ToolOutput::error("Operation aborted")),
            fetched = tokio::time::timeout(self.timeout, self.fetch(&raw)) => fetched,
        };
        let fetched = match fetched {
            Err(_) => {
                return Ok(ToolOutput::error(
                    self.scrub(&format!("web_fetch timed out after {} seconds: {raw}", self.timeout.as_secs_f64())),
                ));
            }
            Ok(Err(why)) => return Ok(ToolOutput::error(self.scrub(&why))),
            Ok(Ok(fetched)) => fetched,
        };
        let scrubber = self.scrubber.current();
        let text = self.render(&fetched);
        let mut output = ToolOutput::text(scrubber.scrub(&text)).with_details(json!({
            "url": scrubber.scrub(fetched.url.as_str()),
            "status": fetched.status.as_u16(),
            "bytes": fetched.body.len(),
            "redirects": fetched.redirects,
        }));
        output.is_error = fetched.status.is_client_error() || fetched.status.is_server_error();
        Ok(output)
    }
}

impl WebFetchTool {
    fn scrub(&self, text: &str) -> String {
        self.scrubber.scrub(text)
    }

    /// Fetch `raw`, following redirects by hand; why not, as text the model can act on.
    async fn fetch(&self, raw: &str) -> Result<Fetched, String> {
        let mut url = parse(raw)?;
        let origin = url.origin();
        let mut hop = 0;
        loop {
            let loopback = self.allow_loopback_http && url.origin() == origin;
            if let Some(why) = refused(&url, self.allow_loopback_http) {
                return Err(why);
            }
            let (domain, addresses) = resolve(&url, loopback).await?;
            let mut client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .referer(false)
                .timeout(self.timeout)
                .user_agent(concat!("nypi/", env!("CARGO_PKG_VERSION")));
            if let Some(domain) = &domain {
                client = client.resolve_to_addrs(domain, &addresses);
            }
            let client = client.build().map_err(|error| format!("web_fetch could not start: {error}"))?;
            let response = client
                .get(url.clone())
                .header(ACCEPT, ACCEPT_VALUE)
                .send()
                .await
                .map_err(|error| format!("The fetch of {url} failed: {}", describe(&error)))?;
            let status = response.status();
            let location =
                response.headers().get(LOCATION).map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
            if status.is_redirection()
                && let Some(location) = location
            {
                if hop == MAX_REDIRECTS {
                    return Err(format!(
                        "{url} redirected more than {MAX_REDIRECTS} times; the last went to {location}"
                    ));
                }
                if names_credential(&location) {
                    return Err(format!("{url} redirected to a URL with a cred:// handle in it, which is not fetched"));
                }
                url = url.join(&location).map_err(|_| format!("{url} redirected to {location}, which is not a URL"))?;
                hop += 1;
                continue;
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .map(|value| String::from_utf8_lossy(value.as_bytes()).trim().to_lowercase())
                .unwrap_or_default();
            let (body, cut) = read_body(response).await.map_err(|error| format!("Reading {url} failed: {error}"))?;
            return Ok(Fetched { url, status, content_type, body, cut, redirects: hop });
        }
    }

    /// The text the model is shown: where the page came from, its status and type, and its body
    /// as text, cut to `max_chars`.
    fn render(&self, fetched: &Fetched) -> String {
        let reason = fetched.status.canonical_reason().unwrap_or_default();
        let kind = if fetched.content_type.is_empty() { "no content type" } else { fetched.content_type.as_str() };
        let mut head = format!("{}\nHTTP {} {reason} · {kind}", fetched.url, fetched.status.as_u16());
        if fetched.redirects > 0 {
            head.push_str(&format!(" · after {} redirect{}", fetched.redirects, plural(fetched.redirects)));
        }
        let body = if is_binary(&fetched.content_type, &fetched.body) {
            format!("(a binary body, {} bytes: not shown)", fetched.body.len())
        } else {
            let text = String::from_utf8_lossy(&fetched.body);
            let mut text = if is_html(&fetched.content_type, &text) { html_to_text(&text) } else { text.into_owned() };
            let total = text.chars().count();
            if total > self.max_chars {
                text = text.chars().take(self.max_chars).collect();
                text.push_str(&format!("\n[cut at {} of {total} characters]", self.max_chars));
            }
            if fetched.cut {
                text.push_str(&format!("\n[only the first {} KB of the body was read]", MAX_BODY_BYTES / 1024));
            }
            if text.trim().is_empty() { "(empty body)".to_string() } else { text }
        };
        format!("{head}\n\n{body}")
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// `raw` as a URL that may be asked for, or why not.
fn parse(raw: &str) -> Result<Url, String> {
    if raw.is_empty() {
        return Err("web_fetch needs a `url`".into());
    }
    if names_credential(raw) {
        return Err(
            "web_fetch never sends a credential: a cred:// handle is used only by a worker's http_request".into()
        );
    }
    let url = Url::parse(raw).map_err(|error| format!("{raw} is not a URL ({error}); give a full https:// URL"))?;
    Ok(url)
}

fn names_credential(text: &str) -> bool {
    text.to_ascii_lowercase().contains("cred://")
}

/// Why `url` is not fetched whatever it resolves to, or None: its scheme, a user name or
/// password in it, a handle, no host.
fn refused(url: &Url, allow_http: bool) -> Option<String> {
    match url.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => return Some(format!("web_fetch reads https:// URLs only; try https://{}", url_rest(url))),
        other => return Some(format!("web_fetch reads https:// URLs only, not {other}:")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Some(
            "web_fetch does not fetch a URL with a user name or password in it; a request that needs a credential \
             is a worker's, with http_request"
                .into(),
        );
    }
    if names_credential(url.as_str()) {
        return Some(
            "web_fetch never sends a credential: a cred:// handle is used only by a worker's http_request".into(),
        );
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Some(format!("{url} names no host"));
    }
    None
}

/// The URL past its scheme, to suggest the https:// form.
fn url_rest(url: &Url) -> String {
    url.as_str().split_once("://").map(|(_, rest)| rest.to_string()).unwrap_or_default()
}

/// Every address `url`'s host has, once each is known to be public (or loopback, when
/// `loopback` allows it), with the port the request goes to; and the host's name, when it is a
/// name and not an address, for the request to be pinned to those addresses.
async fn resolve(url: &Url, loopback: bool) -> Result<(Option<String>, Vec<SocketAddr>), String> {
    let port = url.port_or_known_default().unwrap_or(443);
    // The URL parser has already put an address literal in its one canonical form.
    let Some(host) = url.host_str() else { return Err(format!("{url} names no host")) };
    let literal = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let (domain, addresses): (Option<String>, Vec<SocketAddr>) = match literal.parse::<IpAddr>() {
        Ok(ip) => (None, vec![SocketAddr::new(ip, port)]),
        Err(_) => {
            let found = tokio::net::lookup_host((host, port))
                .await
                .map_err(|error| format!("{host} could not be looked up: {error}"))?;
            (Some(host.to_string()), found.collect())
        }
    };
    if addresses.is_empty() {
        return Err(format!("{host} has no address"));
    }
    for address in &addresses {
        let ip = address.ip();
        if loopback && ip.is_loopback() {
            continue;
        }
        if let Some(kind) = non_public(ip) {
            return Err(format!(
                "{host} is at {ip}, a {kind} address; web_fetch reads only the public internet. Something on this \
                 network or device is a worker's to look at."
            ));
        }
    }
    Ok((domain, addresses))
}

/// What kind of address `ip` is when it is not public unicast, or None when it is. This is the
/// one test of where a fetch may go.
pub(crate) fn non_public(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(ip) => non_public_v4(ip),
        IpAddr::V6(ip) => non_public_v6(ip),
    }
}

fn non_public_v4(ip: Ipv4Addr) -> Option<&'static str> {
    let bits = u32::from(ip);
    let within = |network: [u8; 4], prefix: u32| {
        let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
        bits & mask == u32::from(Ipv4Addr::from(network)) & mask
    };
    const RANGES: [([u8; 4], u32, &str); 15] = [
        ([0, 0, 0, 0], 8, "this-network"),
        ([10, 0, 0, 0], 8, "private"),
        ([100, 64, 0, 0], 10, "shared (carrier-grade NAT)"),
        ([127, 0, 0, 0], 8, "loopback"),
        ([169, 254, 0, 0], 16, "link-local (cloud metadata)"),
        ([172, 16, 0, 0], 12, "private"),
        ([192, 0, 0, 0], 24, "protocol-assignment"),
        ([192, 0, 2, 0], 24, "documentation"),
        ([192, 88, 99, 0], 24, "relay (6to4)"),
        ([192, 168, 0, 0], 16, "private"),
        ([198, 18, 0, 0], 15, "benchmarking"),
        ([198, 51, 100, 0], 24, "documentation"),
        ([203, 0, 113, 0], 24, "documentation"),
        ([224, 0, 0, 0], 4, "multicast"),
        // Reserved, with the broadcast address at its end.
        ([240, 0, 0, 0], 4, "reserved"),
    ];
    RANGES.iter().find(|(network, prefix, _)| within(*network, *prefix)).map(|(_, _, kind)| *kind)
}

fn non_public_v6(ip: Ipv6Addr) -> Option<&'static str> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return non_public_v4(v4);
    }
    let bits = u128::from(ip);
    let within = |network: u128, prefix: u32| bits >> (128 - prefix) == network >> (128 - prefix);
    let embedded = |shift: u32| Ipv4Addr::from((bits >> shift) as u32);
    if ip.is_unspecified() {
        return Some("unspecified");
    }
    if ip.is_loopback() {
        return Some("loopback");
    }
    // NAT64 and 6to4 carry an IPv4 address: where they lead is where that one does.
    if within(0x0064_ff9b_0000_0000_0000_0000_0000_0000, 96) {
        return non_public_v4(embedded(0));
    }
    if within(0x2002_0000_0000_0000_0000_0000_0000_0000, 16) {
        return non_public_v4(embedded(80));
    }
    const RANGES: [(u128, u32, &str); 7] = [
        (0xfc00_0000_0000_0000_0000_0000_0000_0000, 7, "unique-local"),
        (0xfe80_0000_0000_0000_0000_0000_0000_0000, 10, "link-local"),
        (0xfec0_0000_0000_0000_0000_0000_0000_0000, 10, "site-local"),
        (0xff00_0000_0000_0000_0000_0000_0000_0000, 8, "multicast"),
        // Teredo, benchmarking, ORCHID, and the other protocol assignments.
        (0x2001_0000_0000_0000_0000_0000_0000_0000, 23, "protocol-assignment"),
        (0x2001_0db8_0000_0000_0000_0000_0000_0000, 32, "documentation"),
        (0x3fff_0000_0000_0000_0000_0000_0000_0000, 20, "documentation"),
    ];
    if let Some((_, _, kind)) = RANGES.iter().find(|(network, prefix, _)| within(*network, *prefix)) {
        return Some(kind);
    }
    // Only global unicast (2000::/3) is the public internet; the rest is unassigned or special.
    if !within(0x2000_0000_0000_0000_0000_0000_0000_0000, 3) {
        return Some("non-global");
    }
    None
}

/// What `error` says, down to its cause ("connection refused", a certificate's fault).
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "it timed out".into();
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(&format!(": {cause_text}"));
        }
        source = cause.source();
    }
    text
}

/// The body, at most `MAX_BODY_BYTES` of it, and whether there was more.
async fn read_body(mut response: reqwest::Response) -> Result<(Vec<u8>, bool), String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| describe(&error))? {
        let room = MAX_BODY_BYTES - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

fn is_binary(content_type: &str, body: &[u8]) -> bool {
    let binary_type =
        ["image/", "audio/", "video/", "font/", "application/octet-stream", "application/pdf", "application/zip"]
            .iter()
            .any(|kind| content_type.starts_with(kind));
    binary_type || body.iter().take(8192).any(|byte| *byte == 0)
}

fn is_html(content_type: &str, text: &str) -> bool {
    if content_type.contains("html") {
        return true;
    }
    if !content_type.is_empty() {
        return false;
    }
    let start: String = text.trim_start().chars().take(15).collect::<String>().to_lowercase();
    start.starts_with("<!doctype html") || start.starts_with("<html")
}

/// HTML as the text a reader sees: scripts, styles, and comments dropped, blocks on lines of
/// their own, tags removed, entities decoded, and whitespace collapsed.
pub(crate) fn html_to_text(html: &str) -> String {
    struct Patterns {
        hidden: Vec<Regex>,
        comment: Regex,
        block: Regex,
        cell: Regex,
        tag: Regex,
        entity: Regex,
    }
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| Patterns {
        hidden: ["script", "style", "noscript", "template", "svg"]
            .iter()
            .map(|tag| Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).expect("pattern compiles"))
            .collect(),
        comment: Regex::new(r"(?s)<!--.*?-->").expect("pattern compiles"),
        block: Regex::new(
            r"(?i)</?(?:p|div|br|hr|li|tr|h[1-6]|section|article|header|footer|nav|main|aside|table|thead|tbody|ul|ol|dl|dt|dd|pre|blockquote|title|form|figure|figcaption)\b[^>]*>",
        )
        .expect("pattern compiles"),
        cell: Regex::new(r"(?i)</?(?:td|th)\b[^>]*>").expect("pattern compiles"),
        tag: Regex::new(r"</?[a-zA-Z!?][^>]*>").expect("pattern compiles"),
        entity: Regex::new(r"&(#[xX][0-9a-fA-F]{1,6}|#[0-9]{1,7}|[a-zA-Z][a-zA-Z0-9]{1,31});").expect("pattern compiles"),
    });
    let mut text = html.to_string();
    for hidden in &patterns.hidden {
        text = hidden.replace_all(&text, " ").into_owned();
    }
    let text = patterns.comment.replace_all(&text, " ");
    let text = patterns.block.replace_all(&text, "\n");
    let text = patterns.cell.replace_all(&text, " ");
    let text = patterns.tag.replace_all(&text, "");
    // Decoded after the tags are gone, in one pass, so `&lt;b&gt;` stays text and `&amp;lt;`
    // stays `&lt;`.
    let text = patterns.entity.replace_all(&text, |found: &regex::Captures| {
        decode_entity(&found[1]).map(String::from).unwrap_or_else(|| found[0].to_string())
    });
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    lines.join("\n")
}

/// The character an entity's name (without `&` and `;`) stands for; None for one not known.
fn decode_entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code).filter(|c| *c != '\0');
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "middot" => '·',
        "bull" => '•',
        "deg" => '°',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "times" => '×',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use nypi_vault::secrets::{Handle, SecretScrubber, SecretStore};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// A tool against a server this test runs, on loopback.
    fn local(scrubber: Arc<LiveScrubber>, timeout: Duration) -> WebFetchTool {
        WebFetchTool { timeout, max_chars: WORKER_MAX_CHARS, scrubber, allow_loopback_http: true }
    }

    fn unscrubbed() -> Arc<LiveScrubber> {
        Arc::new(LiveScrubber::fixed(SecretScrubber::default()))
    }

    fn ctx() -> ToolContext {
        let (sink, _) = tokio::sync::mpsc::unbounded_channel();
        ToolContext::new("c1".into(), "web_fetch".into(), CancellationToken::new(), sink)
    }

    async fn fetch(tool: &WebFetchTool, url: &str) -> (String, bool) {
        let output = tool.execute(json!({ "url": url }), ctx()).await.unwrap();
        (nypi_ai::text_of(&output.content), output.is_error)
    }

    /// One response from the server: the status line and headers, then the body.
    #[derive(Clone)]
    struct Reply {
        head: String,
        body: String,
        /// Waits this long before answering.
        delay: Duration,
    }

    fn ok(content_type: &str, body: &str) -> Reply {
        Reply {
            head: format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}"),
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    fn redirect(to: &str) -> Reply {
        Reply { head: format!("HTTP/1.1 302 Found\r\nLocation: {to}"), body: String::new(), delay: Duration::ZERO }
    }

    /// A server on 127.0.0.1 that answers each path with `route`'s reply, recording what it was asked.
    async fn serve(
        route: impl Fn(&str) -> Reply + Send + Sync + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let route = Arc::new(route);
        let seen = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (route, seen) = (route.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !String::from_utf8_lossy(&buffer).contains("\r\n\r\n") {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..n]);
                    }
                    let request = String::from_utf8_lossy(&buffer).into_owned();
                    seen.lock().unwrap().push(request.clone());
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let reply = route(&path);
                    tokio::time::sleep(reply.delay).await;
                    let response = format!(
                        "{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.head,
                        reply.body.len(),
                        reply.body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://127.0.0.1:{}", address.port()), asked)
    }

    #[test]
    fn only_public_unicast_addresses_pass() {
        let refused = [
            "127.0.0.1",
            "127.8.9.10",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.100",
            "0.0.0.0",
            "0.1.2.3",
            "192.0.0.8",
            "192.0.2.10",
            "198.18.0.1",
            "198.19.255.1",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.1.2.3",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:0001::1",
            "2001:db8::1",
            "2001::1",
            "3fff::1",
            "::127.0.0.1",
            "100::1",
        ];
        for address in refused {
            let ip: IpAddr = address.parse().unwrap();
            assert!(non_public(ip).is_some(), "{address} should be refused");
        }
        // Public addresses (well-known resolvers and a global IPv6 block), and the IPv4 ones
        // mapped, through NAT64, and through 6to4: judged by the IPv4 address they carry.
        let public = [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
            "64:ff9b::808:808",
            "2002:0808:0808::1",
        ];
        for address in public {
            let ip: IpAddr = address.parse().unwrap();
            assert_eq!(non_public(ip), None, "{address} is public");
        }
        assert_eq!(non_public("169.254.169.254".parse().unwrap()), Some("link-local (cloud metadata)"));
    }

    #[tokio::test]
    async fn urls_that_are_not_public_https_are_refused_before_any_request() {
        let tool = WebFetchTool::for_worker(unscrubbed());
        let cases = [
            ("http://api.example.com/", "https:// URLs only"),
            ("file:///etc/passwd", "https:// URLs only"),
            ("ftp://api.example.com/", "https:// URLs only"),
            ("https://user:pass@api.example.com/", "user name or password"),
            ("https://api.example.com/?key=cred://shop/token", "cred://"),
            ("https://127.0.0.1/", "loopback"),
            ("https://10.0.0.1/", "private"),
            ("https://169.254.169.254/latest/meta-data/", "link-local"),
            ("https://100.100.100.100/", "shared"),
            ("https://[::1]/", "loopback"),
            ("https://[fe80::1]/", "link-local"),
            ("https://[fc00::1]/", "unique-local"),
            ("https://[::ffff:127.0.0.1]/", "loopback"),
            ("https://localhost/", "loopback"),
            ("not a url", "not a URL"),
            ("", "needs a `url`"),
        ];
        for (url, why) in cases {
            let started = Instant::now();
            let (text, failed) = fetch(&tool, url).await;
            assert!(failed && text.contains(why), "{url}: {text}");
            assert!(started.elapsed() < Duration::from_secs(2), "{url} was refused at once");
        }
    }

    #[tokio::test]
    async fn chat_and_worker_instances_have_their_own_limits() {
        let chat = WebFetchTool::for_chat(unscrubbed());
        let worker = WebFetchTool::for_worker(unscrubbed());
        assert_eq!((chat.timeout, chat.max_chars), (Duration::from_millis(3500), 6000));
        assert_eq!((worker.timeout, worker.max_chars), (Duration::from_secs(15), 24_000));
        assert!(!chat.allow_loopback_http && !worker.allow_loopback_http);
        assert!(chat.definition().description.contains("3.5 seconds"));
        // Even with `http://` and the test's loopback allowed, a test server is out of reach of
        // a production instance.
        let (base, asked) = serve(|_| ok("text/plain", "hello")).await;
        let (text, failed) = fetch(&worker, &format!("{base}/")).await;
        assert!(failed && text.contains("https:// URLs only"), "{text}");
        assert!(asked.lock().unwrap().is_empty(), "nothing was asked of the server");
    }

    #[tokio::test]
    async fn json_comes_through_as_it_is_with_only_user_agent_and_accept() {
        let (base, asked) = serve(|_| ok("application/json", r#"{"temperature": 21.5, "unit": "C"}"#)).await;
        let tool = local(unscrubbed(), Duration::from_secs(5));
        let (text, failed) = fetch(&tool, &format!("{base}/forecast?city=example")).await;
        assert!(!failed, "{text}");
        assert!(text.contains(r#"{"temperature": 21.5, "unit": "C"}"#), "{text}");
        assert!(text.contains("HTTP 200 OK · application/json"), "{text}");
        let request = asked.lock().unwrap()[0].to_lowercase();
        assert!(request.starts_with("get /forecast?city=example "), "{request}");
        assert!(request.contains("user-agent: nypi/") && request.contains("accept: text/html"), "{request}");
        assert!(!request.contains("cookie") && !request.contains("authorization"), "{request}");
    }

    #[tokio::test]
    async fn html_becomes_readable_text() {
        let page = r#"<!DOCTYPE html><html><head><title>Forecast</title>
            <style>body { color: red; }</style><script>var secret = "track()";</script></head>
            <body><!-- hidden note --><h1>Tomorrow</h1><p>Sunny,&nbsp;24&deg;C &amp; light   wind.</p>
            <ul><li>Rain: 5%</li><li>Wind: 10 km/h</li></ul><p>Code: &lt;b&gt; &#39;x&#39; &#x263A; &amp;lt;</p></body></html>"#;
        let (base, _) = serve(move |_| ok("text/html; charset=utf-8", page)).await;
        let tool = local(unscrubbed(), Duration::from_secs(5));
        let (text, failed) = fetch(&tool, &format!("{base}/")).await;
        assert!(!failed, "{text}");
        let body = text.split_once("\n\n").unwrap().1;
        assert_eq!(
            body,
            "Forecast\nTomorrow\nSunny, 24°C & light wind.\nRain: 5%\nWind: 10 km/h\nCode: <b> 'x' \u{263A} &lt;"
        );
        assert!(!text.contains("track()") && !text.contains("color: red") && !text.contains("hidden note"));
    }

    #[tokio::test]
    async fn redirects_are_followed_and_each_hop_is_checked_again() {
        let (base, asked) = serve(|path| match path {
            "/start" => redirect("/middle"),
            "/middle" => redirect("/end"),
            "/end" => ok("text/plain", "arrived"),
            "/loop" => redirect("/loop"),
            "/to-loopback" => redirect("http://127.0.0.1/admin"),
            "/to-metadata" => redirect("http://169.254.169.254/latest/meta-data/"),
            "/to-handle" => redirect("https://api.example.com/?t=cred://a/b"),
            _ => ok("text/plain", "other"),
        })
        .await;
        let tool = local(unscrubbed(), Duration::from_secs(5));
        let (text, failed) = fetch(&tool, &format!("{base}/start")).await;
        assert!(!failed && text.contains("arrived") && text.contains("after 2 redirects"), "{text}");

        let (text, failed) = fetch(&tool, &format!("{base}/loop")).await;
        assert!(failed && text.contains("more than 3 times"), "{text}");
        let loops = asked.lock().unwrap().iter().filter(|request| request.starts_with("GET /loop ")).count();
        assert_eq!(loops, 4, "the first request and three redirects");

        // Loopback is allowed only at the test server's own origin; anywhere else, the rules hold.
        let (text, failed) = fetch(&tool, &format!("{base}/to-loopback")).await;
        assert!(failed && text.contains("127.0.0.1, a loopback address"), "{text}");
        let (text, failed) = fetch(&tool, &format!("{base}/to-metadata")).await;
        assert!(failed && text.contains("169.254.169.254, a link-local (cloud metadata) address"), "{text}");
        let (text, failed) = fetch(&tool, &format!("{base}/to-handle")).await;
        assert!(failed && text.contains("cred://"), "{text}");
    }

    #[tokio::test]
    async fn a_slow_server_is_given_up_on_at_the_time_limit() {
        let (base, _) = serve(|_| Reply { delay: Duration::from_secs(30), ..ok("text/plain", "late") }).await;
        let tool = local(unscrubbed(), Duration::from_millis(400));
        let started = Instant::now();
        let (text, failed) = fetch(&tool, &format!("{base}/slow")).await;
        let took = started.elapsed();
        assert!(failed && text.contains("timed out"), "{text}");
        assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(3), "{took:?}");
    }

    #[tokio::test]
    async fn a_stored_secret_is_scrubbed_from_what_comes_back() {
        let home = tempfile::tempdir().unwrap();
        let scrubber = Arc::new(LiveScrubber::new(home.path()));
        let store = SecretStore::open(home.path()).unwrap();
        store.set(&Handle::parse("cred://shop/token").unwrap(), "tok_live_9f8e7d6c5b4a").unwrap();
        let (base, _) = serve(|path| {
            if path.starts_with("/echo") {
                ok("application/json", r#"{"echo": "tok_live_9f8e7d6c5b4a"}"#)
            } else {
                Reply { head: "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain".into(), ..ok("", "no such page") }
            }
        })
        .await;
        let tool = local(scrubber, Duration::from_secs(5));
        let (text, failed) = fetch(&tool, &format!("{base}/echo")).await;
        assert!(!failed, "{text}");
        assert!(!text.contains("tok_live_9f8e7d6c5b4a"), "{text}");
        assert!(text.contains("[REDACTED:cred://shop/token]"), "{text}");
        // A page that is not there is a result the model reads, marked failed.
        let (text, failed) = fetch(&tool, &format!("{base}/missing")).await;
        assert!(failed && text.contains("HTTP 404 Not Found") && text.contains("no such page"), "{text}");
    }

    #[tokio::test]
    async fn a_long_page_is_cut_to_the_instance_limit() {
        let long = "word ".repeat(5000);
        let (base, _) = serve(move |_| ok("text/plain", &long)).await;
        let tool = WebFetchTool { max_chars: 100, ..local(unscrubbed(), Duration::from_secs(5)) };
        let (text, failed) = fetch(&tool, &format!("{base}/")).await;
        assert!(!failed && text.contains("[cut at 100 of 25000 characters]"), "{text}");
        assert!(text.chars().count() < 300, "{}", text.chars().count());
    }

    #[test]
    fn entities_decode_once_and_unknown_ones_stay() {
        assert_eq!(html_to_text("a &amp;amp; b &unknown; &#0; c"), "a &amp; b &unknown; &#0; c");
        assert_eq!(html_to_text("x < y and y > z"), "x < y and y > z", "a bare < is text, not a tag");
        assert_eq!(html_to_text("<td>1</td><td>2</td>"), "1 2");
    }
}
