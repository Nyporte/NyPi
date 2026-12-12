//! Tencent iLink requests. Tickets and upstream response bodies never enter diagnostics.
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, RequestBuilder, Url};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) const ORIGIN: &str = "https://ilinkai.weixin.qq.com";
// Tencent requires the implementation generation first and the host product version as its suffix.
const VERSION: &str = concat!("3.0.1/nypi-", env!("CARGO_PKG_VERSION"));

/// The provider may redirect a binding to a regional WeChat API host.
pub(super) fn origin(raw: &str) -> Result<String> {
    let u = Url::parse(raw).map_err(|_| anyhow!("invalid WeChat origin"))?;
    ensure!(
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| h.ends_with(".weixin.qq.com"))
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path() == "/",
        "invalid WeChat origin"
    );
    Ok(u.origin().ascii_serialization())
}

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(40))
        .build()?)
}

/// No request URL, header, or response value is included in an error.
pub(super) async fn bytes(request: RequestBuilder, limit: usize) -> Result<Vec<u8>> {
    let response = request.send().await.map_err(|_| anyhow!("WeChat fetch failed"))?;
    if !response.status().is_success() {
        anyhow::bail!(nypi_ai::retry::http_failure(response.status().as_u16(), None, "WeChat request failed"));
    }
    let (bytes, over) = nypi_core::tools::body::read_limited(response, limit)
        .await
        .map_err(|_| anyhow!("WeChat fetch failed while reading the response"))?;
    ensure!(!over, "WeChat response exceeds the size limit");
    Ok(bytes)
}

pub(super) async fn json_response(request: RequestBuilder) -> Result<Value> {
    serde_json::from_slice(&bytes(request, 2 << 20).await?).map_err(|_| anyhow!("invalid WeChat response"))
}

pub(super) fn headers(request: RequestBuilder) -> RequestBuilder {
    request.header("iLink-App-Id", "bot").header("iLink-App-ClientVersion", 0x030001_u32)
}

pub(super) fn post(client: &Client, url: String) -> RequestBuilder {
    let random = uuid::Uuid::new_v4().as_u128() as u32;
    headers(client.post(url))
        .header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", STANDARD.encode(random.to_string()))
}

pub(super) fn call(client: &Client, base: &str, token: &str, method: &str, mut body: Value) -> RequestBuilder {
    body["base_info"] = json!({"channel_version":VERSION,"bot_agent":"NyPi"});
    post(client, format!("{base}/ilink/bot/{method}")).bearer_auth(token).json(&body)
}

/// The reply context is part of the authenticated body only. Each send has its own client id.
pub(super) fn message(owner: &str, context: &str, text: &str) -> Value {
    json!({"msg":{
        "from_user_id":"", "to_user_id":owner, "client_id":uuid::Uuid::now_v7().to_string(),
        "message_type":2, "message_state":2, "context_token":context,
        "item_list":[{"type":1, "text_item":{"text":text}}]
    }})
}

/// The official client accepts a JSON object with an omitted zero return code. An empty body,
/// malformed response or explicit business error still declines the send.
pub(super) fn accepted(answer: &Value) -> bool {
    answer.is_object()
        && ["ret", "errcode"].iter().all(|key| answer.get(key).is_none_or(|code| code.as_i64() == Some(0)))
}

/// Protobuf JSON may omit default zero codes or an empty message array on a successful poll.
pub(super) fn valid_updates(answer: &Value) -> bool {
    answer.is_object()
        && ["ret", "errcode"].iter().all(|k| answer.get(k).is_none_or(|code| code.as_i64() == Some(0)))
        && answer.get("msgs").is_none_or(Value::is_array)
        && (answer["ret"] == 0 || answer["msgs"].is_array() || answer["get_updates_buf"].is_string())
}

pub(super) fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name].as_str().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("WeChat omitted {name}"))
}
