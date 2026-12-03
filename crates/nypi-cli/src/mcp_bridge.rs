//! `nypi mcp-bridge --url <URL>` (decision D110, hidden): for a coding agent set up with
//! `mcpTransport: "stdio"`, the task's Fabric MCP server as a program it starts. It relays each
//! JSON-RPC line from stdin to the endpoint the agent's node serves on the loopback, with the
//! session's token from `NYPI_FABRIC_AUTH`, and writes each answer to stdout. It reaches nothing
//! but `http://127.0.0.1:<port>/mcp` (no proxy, no redirect), and never prints the token.

use nypi_node::lines::Lines;
use tokio::io::{AsyncWriteExt, BufReader};

/// The longest line taken from the agent: far past what the endpoint takes (`MAX_FABRIC_BODY`), so a
/// call that is only too large is answered as that, and only a runaway ends the bridge.
const MAX_LINE: usize = nypi_node::link::MAX_LINE;
const ONLY: &str = "the bridge reaches only http://127.0.0.1:<port>/mcp";

/// The loopback address and port a bridge may reach, or why `url` is not one.
pub fn loopback(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or(ONLY)?;
    let port = rest.strip_suffix("/mcp").ok_or(ONLY)?;
    let port: u16 = port.parse().map_err(|_| ONLY.to_string())?;
    if port == 0 {
        return Err(ONLY.into());
    }
    Ok(format!("127.0.0.1:{port}"))
}

pub async fn run(url: &str) -> anyhow::Result<i32> {
    let token = std::env::var(nypi_node::fabric_mcp::AUTH_ENV).unwrap_or_default();
    relay(tokio::io::stdin(), tokio::io::stdout(), url, token).await?;
    Ok(0)
}

/// Relay each line of `input` to the endpoint at `url` (which must pass `loopback`), side by
/// side (decision D111): a call that waits on the user's approval holds up no other, nor a
/// ping. One writer keeps each answer on a line of its own; at the end of `input`, the answers
/// still coming are waited for.
pub async fn relay<R, W>(input: R, output: W, url: &str, token: String) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let address = loopback(url).map_err(|why| std::io::Error::new(std::io::ErrorKind::InvalidInput, why))?;
    let endpoint = std::sync::Arc::new(Endpoint::new(&address, token)?);
    let (answers, mut written) = tokio::sync::mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(answer) = written.recv().await {
            if output.write_all(answer.trim_end().as_bytes()).await.is_err()
                || output.write_all(b"\n").await.is_err()
                || output.flush().await.is_err()
            {
                break;
            }
        }
    });
    let mut calls = tokio::task::JoinSet::new();
    let mut lines = Lines::new(BufReader::new(input), MAX_LINE);
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let (answers, endpoint) = (answers.clone(), endpoint.clone());
        calls.spawn(async move {
            match endpoint.post(&line).await {
                Ok(Some(answer)) => {
                    let _ = answers.send(answer);
                }
                // A notification: taken, with nothing to say.
                Ok(None) => {}
                Err(error) => {
                    // A request gets an error it can read; a notification is let go.
                    let message: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                    if let Some(id) = message.get("id").filter(|id| !id.is_null()) {
                        let answer = serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": error } });
                        let _ = answers.send(answer.to_string());
                    }
                }
            }
        });
    }
    while calls.join_next().await.is_some() {}
    drop(answers);
    let _ = writer.await;
    Ok(())
}

/// The one endpoint a bridge speaks to, over HTTP/1.1.
struct Endpoint {
    client: reqwest::Client,
    url: String,
    token: String,
}

impl Endpoint {
    /// `address` is what `loopback` gave: the client takes no proxy from the environment and
    /// follows no redirect, so nothing it is told can lead it off the loopback.
    fn new(address: &str, token: String) -> std::io::Result<Endpoint> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .build()
            .map_err(std::io::Error::other)?;
        Ok(Endpoint { client, url: format!("http://{address}/mcp"), token })
    }

    /// One POST: the answer's body, or None for `202 Accepted`.
    async fn post(&self, body: &str) -> Result<Option<String>, String> {
        let response = self
            .client
            .post(&self.url)
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| format!("the endpoint is gone: {error}"))?;
        match response.status() {
            reqwest::StatusCode::ACCEPTED => Ok(None),
            reqwest::StatusCode::OK => {
                response.text().await.map(Some).map_err(|error| format!("the endpoint's answer broke off: {error}"))
            }
            status => Err(format!("the endpoint answered {status}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[test]
    fn the_bridge_reaches_only_the_loopback_endpoint() {
        assert_eq!(loopback("http://127.0.0.1:4100/mcp").unwrap(), "127.0.0.1:4100");
        for refused in [
            "http://localhost:4100/mcp",
            "http://127.0.0.2:4100/mcp",
            "https://127.0.0.1:4100/mcp",
            "http://127.0.0.1:4100/other",
            "http://127.0.0.1:0/mcp",
            "http://127.0.0.1:4100@api.example.com/mcp",
            "http://api.example.com/mcp",
        ] {
            assert!(loopback(refused).is_err(), "{refused}");
        }
    }

    #[tokio::test]
    async fn relaying_to_anything_but_the_loopback_endpoint_is_refused() {
        let (output, _read_back) = tokio::io::duplex(1 << 10);
        let refused = relay(&b"{}\n"[..], output, "http://api.example.com/mcp", "t".into()).await.unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// One whole HTTP/1.1 request off `stream`: its head and its body, by its `Content-Length`.
    async fn read_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            assert!(read > 0, "the request ended early");
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request).to_string();
            let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
            let length = head
                .lines()
                .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(str::to_string))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return text;
            }
        }
    }

    /// An endpoint on the loopback that answers every request with `answer(request)`, written
    /// as raw bytes; its URL.
    async fn endpoint(answer: impl Fn(&str) -> String + Send + Sync + 'static) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let answer = std::sync::Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let request = read_request(&mut stream).await;
                    stream.write_all(answer(&request).as_bytes()).await.unwrap();
                    let _ = stream.shutdown().await;
                });
            }
        });
        url
    }

    async fn relayed(url: &str, input: &str) -> Vec<serde_json::Value> {
        let (output, mut read_back) = tokio::io::duplex(1 << 16);
        let relaying = relay(input.as_bytes(), output, url, "s3cret".into());
        tokio::time::timeout(std::time::Duration::from_secs(10), relaying).await.unwrap().unwrap();
        let mut said = String::new();
        read_back.read_to_string(&mut said).await.unwrap();
        said.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// Two calls at once: the first waits until the second has arrived at the endpoint, and the
    /// second's answer comes back without waiting for the first's.
    #[tokio::test]
    async fn calls_are_relayed_side_by_side() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let second_arrived = std::sync::Arc::new(tokio::sync::Notify::new());
        tokio::spawn({
            let second_arrived = second_arrived.clone();
            async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let second_arrived = second_arrived.clone();
                    tokio::spawn(async move {
                        let request = read_request(&mut stream).await;
                        assert!(request.to_ascii_lowercase().contains("authorization: bearer s3cret"), "{request}");
                        let id = if request.contains("\"id\":1") { 1 } else { 2 };
                        let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{}}}}");
                        let answer = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        // The first call is answered only after the second has been, so the order
                        // the answers come back in says the first did not hold up the second.
                        if id == 1 {
                            second_arrived.notified().await;
                            stream.write_all(answer.as_bytes()).await.unwrap();
                        } else {
                            stream.write_all(answer.as_bytes()).await.unwrap();
                            stream.shutdown().await.unwrap();
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            second_arrived.notify_one();
                        }
                    });
                }
            }
        });
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let answers = relayed(&url, input).await;
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert_eq!((answers[0]["id"].as_i64(), answers[1]["id"].as_i64()), (Some(2), Some(1)), "the second first");
    }

    /// An answer sent in chunks (`Transfer-Encoding: chunked`) is put back together, and a
    /// notification's `202 Accepted` says nothing.
    #[tokio::test]
    async fn a_chunked_answer_is_put_back_together() {
        let url = endpoint(|request| {
            if !request.contains("\"id\"") {
                return "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".into();
            }
            let body = r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[{"name":"nypi_read"}]}}"#;
            let (a, b) = body.split_at(17);
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{a}\r\n{:x};note=1\r\n{b}\r\n0\r\n\r\n",
                a.len(),
                b.len()
            )
        })
        .await;
        let input = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\"}\n";
        let answers = relayed(&url, input).await;
        assert_eq!(
            answers,
            [serde_json::json!({ "jsonrpc": "2.0", "id": 7, "result": { "tools": [{ "name": "nypi_read" }] } })]
        );
    }

    /// A status other than 200 is an error the agent can read, by the status's number: a reason
    /// phrase that happens to hold " 200 " is not taken for success.
    #[tokio::test]
    async fn an_answer_that_is_not_200_is_an_error_the_agent_can_read() {
        let url = endpoint(|_| "HTTP/1.1 503 Busy for 200 ms\r\nContent-Length: 2\r\n\r\n{}".into()).await;
        let answers = relayed(&url, "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\"}\n").await;
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["id"], 3);
        assert_eq!(answers[0]["error"]["code"], -32000);
        let message = answers[0]["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("the endpoint answered 503"), "{message}");
        assert!(!message.contains("s3cret"), "the token is never said");
    }
}
