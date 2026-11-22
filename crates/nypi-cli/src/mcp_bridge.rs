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
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        match post(&address, &token, &line).await {
            Ok(Some(answer)) => {
                stdout.write_all(answer.trim_end().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
            // A notification: taken, with nothing to say.
            Ok(None) => {}
            Err(error) => {
                // A request gets an error it can read; a notification is let go.
                let message: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if let Some(id) = message.get("id").filter(|id| !id.is_null()) {
                    let answer = serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": error } });
                    stdout.write_all(format!("{answer}\n").as_bytes()).await?;
                    stdout.flush().await?;
                }
            }
        }
    }
    Ok(0)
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
}
