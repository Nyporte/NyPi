//! Text embeddings for long-term memory and the vault's index (decisions D33, D112): from the
//! Gemini API, or from any OpenAI-compatible `/embeddings` endpoint. Nothing runs in-process.
//! Sources are tried in order. Errors are returned, not raised: memory still works by keywords when
//! no source does.

mod centering;
mod gemini;
mod remote;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::anyhow;

pub use gemini::{DEFAULT_GEMINI_DIMENSIONS, DEFAULT_GEMINI_MODEL, GEMINI_BASE_URL, GeminiEmbedder};
pub use remote::RemoteEmbedder;

/// How long a source that failed is skipped before it is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// Retrieval embeddings are asymmetric: a query and a stored text are embedded for their own
/// task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedKind {
    Query,
    Document,
}

#[derive(Clone, Debug)]
pub enum Embedder {
    Gemini(GeminiEmbedder),
    Remote(RemoteEmbedder),
}

impl Embedder {
    /// Stored with each vector, so vectors from different models are never compared.
    pub fn reference(&self) -> String {
        match self {
            Embedder::Gemini(gemini) => gemini.reference(),
            Embedder::Remote(remote) => remote.reference(),
        }
    }

    pub async fn embed(&self, inputs: &[String], kind: EmbedKind) -> anyhow::Result<Vec<Vec<f32>>> {
        match self {
            Embedder::Gemini(gemini) => gemini.embed(inputs, kind).await,
            // An endpoint's model has its own query conventions, unknown here; text goes as is.
            Embedder::Remote(remote) => {
                let _ = kind;
                remote.embed(inputs).await
            }
        }
    }
}

/// Embedding sources in order of preference.
pub struct Embeddings {
    sources: Vec<Embedder>,
    failed: Mutex<Vec<Option<Instant>>>,
}

impl Embeddings {
    pub fn new(sources: Vec<Embedder>) -> Option<Self> {
        (!sources.is_empty()).then(|| Embeddings { failed: Mutex::new(vec![None; sources.len()]), sources })
    }

    pub fn sources(&self) -> &[Embedder] {
        &self.sources
    }

    /// The source that would be used now: the first that has not failed recently.
    pub fn active(&self) -> Option<&Embedder> {
        let failed = self.failed.lock().unwrap();
        self.sources.iter().zip(failed.iter()).find(|(_, f)| !recently(f)).map(|(s, _)| s)
    }

    /// Embed with the first source that works; returns its reference with the vectors.
    pub async fn embed(&self, inputs: &[String], kind: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)> {
        let mut errors = Vec::new();
        for (index, source) in self.sources.iter().enumerate() {
            if recently(&self.failed.lock().unwrap()[index]) {
                continue;
            }
            match source.embed(inputs, kind).await {
                Ok(vectors) => return Ok((source.reference(), vectors)),
                Err(error) => {
                    self.failed.lock().unwrap()[index] = Some(Instant::now());
                    errors.push(format!("{}: {error:#}", source.reference()));
                }
            }
        }
        Err(if errors.is_empty() {
            anyhow!("every embedding source failed in the last {} minutes", RETRY_AFTER.as_secs() / 60)
        } else {
            anyhow!("{}", errors.join("; "))
        })
    }

    pub async fn embed_one(&self, input: &str, kind: EmbedKind) -> anyhow::Result<(String, Vec<f32>)> {
        let (reference, mut vectors) = self.embed(&[input.to_string()], kind).await?;
        vectors.pop().map(|v| (reference, v)).ok_or_else(|| anyhow!("no vector returned"))
    }
}

/// The HTTP client an embedder keeps for its life, so its connections (TLS, HTTP/2) are reused
/// between calls: recall on the hot path has 2 s. One per embedder, not one per process, so
/// tests on separate runtimes stay apart.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("nypi/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn recently(failed: &Option<Instant>) -> bool {
    failed.is_some_and(|at| at.elapsed() < RETRY_AFTER)
}
