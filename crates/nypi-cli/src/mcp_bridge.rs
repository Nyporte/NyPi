//! `nypi mcp-bridge --url <URL>` (decision D110, hidden): for a coding agent set up with
//! `mcpTransport: "stdio"`, the task's Fabric MCP server as a program it starts. It relays each
//! JSON-RPC line from stdin to the endpoint the agent's node serves on the loopback, with the
//! session's token from `NYPI_FABRIC_AUTH`, and writes each answer to stdout. It reaches nothing
//! but `http://127.0.0.1:<port>/mcp`, and never prints the token.

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// The loopback address and port a bridge may reach, or why `url` is not one.
pub fn loopback(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("http://127.0.0.1:").ok_or("the bridge reaches only http://127.0.0.1:<port>/mcp")?;
    let port = rest.strip_suffix("/mcp").ok_or("the bridge reaches only http://127.0.0.1:<port>/mcp")?;
    let port: u16 = port.parse().map_err(|_| "the bridge reaches only http://127.0.0.1:<port>/mcp".to_string())?;
    if port == 0 {
        return Err("the bridge reaches only http://127.0.0.1:<port>/mcp".into());
    }
    Ok(format!("127.0.0.1:{port}"))
}

pub async fn run(url: &str) -> anyhow::Result<i32> {
    let address = loopback(url).map_err(|why| anyhow::anyhow!(why))?;
    let token = std::env::var(nypi_node::fabric_mcp::AUTH_ENV).unwrap_or_default();
    relay(tokio::io::stdin(), tokio::io::stdout(), address, token).await?;
    Ok(0)
}

/// Relay each line of `input` to the endpoint, side by side (decision D111): a call that waits
/// on the user's approval holds up no other, nor a ping. One writer keeps each answer on a line
/// of its own; at the end of `input`, the answers still coming are waited for.
pub async fn relay<R, W>(input: R, output: W, address: String, token: String) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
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
    let (address, token) = (std::sync::Arc::new(address), std::sync::Arc::new(token));
    let mut calls = tokio::task::JoinSet::new();
    let mut lines = BufReader::new(input).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let (answers, address, token) = (answers.clone(), address.clone(), token.clone());
        calls.spawn(async move {
            match post(&address, &token, &line).await {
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

/// One POST to the endpoint: its body, or None for `202 Accepted`.
async fn post(address: &str, token: &str, body: &str) -> Result<Option<String>, String> {
    let mut stream =
        tokio::net::TcpStream::connect(address).await.map_err(|error| format!("the endpoint is gone: {error}"))?;
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.map_err(|error| error.to_string())?;
    stream.write_all(body.as_bytes()).await.map_err(|error| error.to_string())?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.map_err(|error| error.to_string())?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer.split_once("\r\n\r\n").ok_or("the endpoint answered with no HTTP")?;
    let status = head.lines().next().unwrap_or_default();
    if status.contains(" 202 ") {
        return Ok(None);
    }
    if !status.contains(" 200 ") {
        return Err(format!("the endpoint answered {}", status.trim_start_matches("HTTP/1.1 ")));
    }
    Ok(Some(body.to_string()))
}

#[cfg(test)]
mod tests {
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

    /// Two calls at once: the first waits until the second has arrived at the endpoint, and the
    /// second's answer comes back without waiting for the first's.
    #[tokio::test]
    async fn calls_are_relayed_side_by_side() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let second_arrived = std::sync::Arc::new(tokio::sync::Notify::new());
        tokio::spawn({
            let second_arrived = second_arrived.clone();
            async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let second_arrived = second_arrived.clone();
                    tokio::spawn(async move {
                        let mut request = vec![0u8; 4096];
                        let read = stream.read(&mut request).await.unwrap();
                        let request = String::from_utf8_lossy(&request[..read]).to_string();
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
        let (output, mut read_back) = tokio::io::duplex(1 << 16);
        let relaying = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            relay(input.as_bytes(), output, address, "t".into()),
        );
        relaying.await.expect("the first call did not hold up the second").unwrap();
        let mut said = String::new();
        read_back.read_to_string(&mut said).await.unwrap();
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 2, "{said}");
        assert!(lines[0].contains("\"id\":2") && lines[1].contains("\"id\":1"), "the second answered first: {said}");
    }
}
