//! Embeddings from the Gemini API's `batchEmbedContents` (decision D112). Retrieval is
//! asymmetric: `gemini-embedding-2` takes the task in the text (a query prefix and a document
//! prefix), the older text models take it as `taskType`. The key goes in a header, never the URL.

use anyhow::{anyhow, bail};
use serde_json::{Value, json};

use super::{EmbedKind, normalized};

pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-embedding-2";
/// Smaller than the model's 3072, as Google recommends for retrieval: a quarter of the storage
/// for nearly the same quality.
pub const DEFAULT_GEMINI_DIMENSIONS: u32 = 768;
/// The most texts one `batchEmbedContents` request takes.
const BATCH: usize = 100;

#[derive(Clone)]
pub struct GeminiEmbedder {
    /// `GEMINI_BASE_URL` but in tests.
    pub base_url: String,
    pub model: String,
    pub dimensions: u32,
    pub api_key: Option<String>,
    client: reqwest::Client,
}

/// Written out by hand so the key never reaches a log or an error message.
impl std::fmt::Debug for GeminiEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiEmbedder")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl GeminiEmbedder {
    pub fn new(model: &str, dimensions: u32, api_key: Option<String>) -> Self {
        GeminiEmbedder {
            base_url: GEMINI_BASE_URL.into(),
            model: model.into(),
            dimensions,
            api_key,
            client: super::http_client(),
        }
    }

    /// The model and the size: vectors of one model cut to another size are not comparable.
    pub fn reference(&self) -> String {
        format!("gemini/{}/{}", self.model, self.dimensions)
    }

    /// The models before `gemini-embedding-2` take the retrieval task as a field.
    fn takes_task_type(&self) -> bool {
        self.model.starts_with("gemini-embedding-001") || self.model.starts_with("text-embedding")
    }

    fn request(&self, text: &str, kind: EmbedKind) -> Value {
        let mut request = json!({
            "model": format!("models/{}", self.model),
            "outputDimensionality": self.dimensions,
        });
        if self.takes_task_type() {
            request["content"] = json!({ "parts": [{ "text": text }] });
            request["taskType"] = json!(match kind {
                EmbedKind::Query => "RETRIEVAL_QUERY",
                EmbedKind::Document => "RETRIEVAL_DOCUMENT",
            });
        } else {
            let text = match kind {
                EmbedKind::Query => format!("task: search result | query: {text}"),
                EmbedKind::Document => format!("title: none | text: {text}"),
            };
            request["content"] = json!({ "parts": [{ "text": text }] });
        }
        request
    }

    /// Unit vectors, one per input.
    pub async fn embed(&self, inputs: &[String], kind: EmbedKind) -> anyhow::Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let Some(key) = &self.api_key else { bail!("no Gemini key (GEMINI_API_KEY)") };
        let url = format!("{}/models/{}:batchEmbedContents", self.base_url.trim_end_matches('/'), self.model);
        let mut vectors = Vec::with_capacity(inputs.len());
        for batch in inputs.chunks(BATCH) {
            let requests: Vec<Value> = batch.iter().map(|text| self.request(text, kind)).collect();
            let response = self
                .client
                .post(&url)
                .header("x-goog-api-key", key)
                .json(&json!({ "requests": requests }))
                .send()
                .await?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            if !status.is_success() {
                let message = body["error"]["message"].as_str().unwrap_or("no message");
                bail!("Gemini embeddings request failed (HTTP {status}): {message}");
            }
            let got: Vec<Vec<f32>> = body["embeddings"]
                .as_array()
                .ok_or_else(|| anyhow!("Gemini embeddings response has no embeddings"))?
                .iter()
                .map(|item| {
                    item["values"]
                        .as_array()
                        .map(|v| v.iter().filter_map(Value::as_f64).map(|x| x as f32).collect())
                        .unwrap_or_default()
                })
                .collect();
            if got.len() != batch.len() || got.iter().any(Vec::is_empty) {
                bail!("Gemini embeddings response has {} vectors for {} inputs", got.len(), batch.len());
            }
            vectors.extend(got.into_iter().map(normalized));
        }
        Ok(vectors)
    }
}
