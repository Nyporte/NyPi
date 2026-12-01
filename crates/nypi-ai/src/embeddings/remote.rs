//! Embeddings from an OpenAI-compatible `/embeddings` endpoint (OpenAI, a gateway, Ollama).

use anyhow::{anyhow, bail};
use serde_json::{Value, json};

use super::normalized;

#[derive(Clone)]
pub struct RemoteEmbedder {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    client: reqwest::Client,
}

/// Written out by hand so the key never reaches a log or an error message.
impl std::fmt::Debug for RemoteEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteEmbedder")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl RemoteEmbedder {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>, api_key: Option<String>) -> Self {
        RemoteEmbedder { base_url: base_url.into(), model: model.into(), api_key, client: super::http_client() }
    }

    pub fn reference(&self) -> String {
        format!("{}@{}", self.model, self.base_url.trim_end_matches('/'))
    }

    /// Unit vectors, one per input: an endpoint's model need not return them normalized, and a
    /// centering mean is only meaningful over vectors of one length.
    pub async fn embed(&self, inputs: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let mut request = self
            .client
            .post(format!("{}/embeddings", self.base_url.trim_end_matches('/')))
            .json(&json!({ "model": self.model, "input": inputs }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let message = body["error"]["message"].as_str().unwrap_or("no message");
            bail!("embeddings request failed (HTTP {status}): {message}");
        }
        let mut data: Vec<(u64, Vec<f32>)> = body["data"]
            .as_array()
            .ok_or_else(|| anyhow!("embeddings response has no data"))?
            .iter()
            .map(|item| {
                let vector = item["embedding"]
                    .as_array()
                    .map(|v| v.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect());
                (item["index"].as_u64().unwrap_or(0), vector.unwrap_or_default())
            })
            .collect();
        data.sort_by_key(|(index, _)| *index);
        if data.len() != inputs.len() || data.iter().any(|(_, v)| v.is_empty()) {
            bail!("embeddings response has {} vectors for {} inputs", data.len(), inputs.len());
        }
        Ok(data.into_iter().map(|(_, v)| normalized(v)).collect())
    }
}
