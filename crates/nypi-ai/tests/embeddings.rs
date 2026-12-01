//! Embedding sources in order, against local mock servers: a failing endpoint falls through to the
//! next source and is skipped for a while, so a gateway without embeddings costs one request; and
//! the Gemini API's request shape (decision D112).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nypi_ai::embeddings::{EmbedKind, Embedder, Embeddings, RemoteEmbedder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer every request with `status` and `body`; returns the base URL and a request counter.
async fn server(status: &'static str, body: &'static str) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                buffer.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0usize);
                    if rest.len() >= length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (format!("http://{address}/v1"), count)
}

fn remote(base_url: String) -> Embedder {
    Embedder::Remote(RemoteEmbedder::new(base_url, "embed-1", None))
}

#[tokio::test]
async fn a_failing_source_falls_through_and_is_skipped() {
    let (gateway, gateway_calls) =
        server("404 Not Found", r#"{"error":{"message":"Embeddings API is not supported for this platform"}}"#).await;
    let (fallback, fallback_calls) = server("200 OK", r#"{"data":[{"index":0,"embedding":[0.6,0.8]}]}"#).await;
    let embeddings = Embeddings::new(vec![remote(gateway.clone()), remote(fallback.clone())]).unwrap();
    assert_eq!(embeddings.active().unwrap().reference(), format!("embed-1@{gateway}"));

    let (reference, vector) = embeddings.embed_one("hello", EmbedKind::Query).await.unwrap();
    assert_eq!(reference, format!("embed-1@{fallback}"));
    assert!(vector.iter().zip([0.6, 0.8]).all(|(x, y)| (x - y).abs() < 1e-6), "{vector:?}");
    assert_eq!(embeddings.active().unwrap().reference(), format!("embed-1@{fallback}"), "the failed one steps aside");

    embeddings.embed_one("again", EmbedKind::Document).await.unwrap();
    assert_eq!(gateway_calls.load(Ordering::SeqCst), 1, "a failed source is not retried at once");
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);

    let only_failing = Embeddings::new(vec![remote(gateway)]).unwrap();
    let error = only_failing.embed_one("x", EmbedKind::Query).await.unwrap_err();
    assert!(format!("{error:#}").contains("not supported for this platform"), "{error:#}");
    assert!(Embeddings::new(Vec::new()).is_none());
}

/// Answer every request with one Gemini vector per text, keeping connections open; returns what
/// was asked and how many connections were made.
async fn gemini_server() -> (String, Arc<std::sync::Mutex<Vec<String>>>, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let connections = Arc::new(AtomicUsize::new(0));
    let (kept, counted) = (seen.clone(), connections.clone());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(serve_gemini(socket, kept.clone()));
        }
    });
    (format!("http://{address}/v1beta"), seen, connections)
}

/// One connection's requests, one after another, until the client closes it.
async fn serve_gemini(mut socket: tokio::net::TcpStream, kept: Arc<std::sync::Mutex<Vec<String>>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let (head, body) = loop {
            let text = String::from_utf8_lossy(&buffer).to_string();
            if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                    .unwrap_or(0usize);
                if rest.len() >= length {
                    let (head, body) = (head.to_string(), rest[..length].to_string());
                    buffer.drain(..head.len() + 4 + length);
                    break (head, body);
                }
            }
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..n]);
        };
        let request: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        kept.lock().unwrap().push(format!("{head}\r\n\r\n{body}"));
        // A vector from the text, so the centroid differs from what is asked.
        let embeddings: Vec<_> = request["requests"]
            .as_array()
            .map(|requests| {
                requests
                    .iter()
                    .map(|r| {
                        let text = r["content"]["parts"][0]["text"].as_str().unwrap_or_default();
                        let sum = text.bytes().map(u64::from).sum::<u64>() % 13;
                        serde_json::json!({ "values": [text.len() as f64, sum as f64 + 1.0, 1.0] })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let body = serde_json::json!({ "embeddings": embeddings }).to_string();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if socket.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Gemini (decision D112): one `batchEmbedContents` per batch, the key in a header and never the
/// URL, the retrieval task as a prefix for `gemini-embedding-2` and as `taskType` for the older
/// model, the size asked for, the calibration texts asked once for the centroid when centered
/// (decision D126), one connection per embedder for all its calls, and unit vectors back.
#[tokio::test]
async fn gemini_embeds_queries_and_documents_for_retrieval() {
    use nypi_ai::embeddings::GeminiEmbedder;
    let (base_url, seen, connections) = gemini_server().await;
    let gemini = |model: &str| {
        let mut embedder = GeminiEmbedder::new(model, 768, Some("test-gemini-key".into()));
        embedder.base_url = base_url.clone();
        Embedder::Gemini(embedder)
    };
    let calibration = ["The user likes jazz.", "The user is vegetarian.", "用户在学习钢琴。"];
    let current = Embeddings::new(vec![gemini("gemini-embedding-2").centered(calibration)]).unwrap();
    let (reference, vector) = current.embed_one("where do I keep receipts", EmbedKind::Query).await.unwrap();
    assert_eq!(reference, "gemini/gemini-embedding-2/768/centered");
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-4, "unit length: {norm}");
    let (_, vectors) = current.embed(&["a".into(), "b".into()], EmbedKind::Document).await.unwrap();
    assert_eq!(vectors.len(), 2);

    let older = Embeddings::new(vec![gemini("gemini-embedding-001").centered(calibration)]).unwrap();
    older.embed_one("receipts", EmbedKind::Query).await.unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 5, "the centroid once per source, then each call");
    assert_eq!(connections.load(Ordering::SeqCst), 2, "each embedder keeps its connection between calls");
    let centering: serde_json::Value = serde_json::from_str(seen[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(centering["requests"].as_array().unwrap().len(), calibration.len());
    assert!(
        centering["requests"][0]["content"]["parts"][0]["text"].as_str().unwrap().starts_with("title: none | text: ")
    );
    let (head, body) = seen[1].split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("POST /v1beta/models/gemini-embedding-2:batchEmbedContents HTTP/1.1"), "{head}");
    assert!(head.to_lowercase().contains("x-goog-api-key: test-gemini-key"), "{head}");
    assert!(!head.lines().next().unwrap().contains("test-gemini-key"), "never in the URL");
    let query: serde_json::Value = serde_json::from_str(body).unwrap();
    let first = &query["requests"][0];
    assert_eq!(first["model"], "models/gemini-embedding-2");
    assert_eq!(first["outputDimensionality"], 768);
    assert_eq!(first["content"]["parts"][0]["text"], "task: search result | query: where do I keep receipts");
    assert!(first.get("taskType").is_none(), "gemini-embedding-2 takes no taskType");
    let documents: serde_json::Value = serde_json::from_str(seen[2].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(documents["requests"][1]["content"]["parts"][0]["text"], "title: none | text: b");
    let older: serde_json::Value = serde_json::from_str(seen[4].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(older["requests"][0]["taskType"], "RETRIEVAL_QUERY");
    assert_eq!(older["requests"][0]["content"]["parts"][0]["text"], "receipts");

    assert_eq!(gemini("gemini-embedding-2").reference(), "gemini/gemini-embedding-2/768", "uncentered is told apart");

    let keyless = GeminiEmbedder::new("gemini-embedding-2", 768, None);
    assert!(!format!("{:?}", gemini("gemini-embedding-2")).contains("test-gemini-key"), "Debug hides the key");
    let error = Embeddings::new(vec![Embedder::Gemini(keyless)]).unwrap().embed_one("x", EmbedKind::Query).await;
    assert!(format!("{:#}", error.unwrap_err()).contains("no Gemini key"));
}

/// An OpenAI-compatible endpoint is centered like Gemini when wrapped (decision D126): its
/// vectors come back at unit length, its reference says it is centered, and the calibration is
/// asked of it once.
#[tokio::test]
async fn a_remote_source_is_centered_and_normalized_like_gemini() {
    let (base_url, calls) = server("200 OK", r#"{"data":[{"index":0,"embedding":[3.0,4.0]}]}"#).await;
    let plain = remote(base_url.clone());
    let (_, vector) = Embeddings::new(vec![plain.clone()]).unwrap().embed_one("x", EmbedKind::Query).await.unwrap();
    assert!((vector[0] - 0.6).abs() < 1e-6 && (vector[1] - 0.8).abs() < 1e-6, "normalized: {vector:?}");

    // The mock answers one vector whatever is asked, so a one-text calibration is that vector.
    let centered = Embeddings::new(vec![plain.centered(["The user likes jazz."])]).unwrap();
    let (reference, _) = centered.embed_one("x", EmbedKind::Query).await.unwrap();
    assert_eq!(reference, format!("embed-1@{base_url}/centered"));
    centered.embed_one("y", EmbedKind::Query).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1 + 1 + 2, "the calibration once, then each call");
}
