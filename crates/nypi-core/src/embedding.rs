//! The providers' embedding sources (`nypi_ai::embeddings`) as the stores use them (decision
//! D126): `nypi-vault` makes no model call and names a source by its `Embed` trait, which this
//! wraps. Memory's sources are centered on the calibration the stores keep
//! (`nypi_vault::embed::CENTERING_TEXTS`), Gemini and OpenAI-compatible endpoints alike. What a
//! source in the settings (`config::EmbeddingSource`) becomes, its key looked up, is worked out
//! here too: the settings hold no client.

use std::sync::Arc;

use async_trait::async_trait;
use nypi_ai::embeddings::{EmbedKind as SourceKind, Embedder, Embeddings};
use nypi_vault::embed::{CENTERING_TEXTS, Embed, EmbedKind};

use crate::config::{EmbeddingSource, MemorySettings, Paths};

/// The sources, as the stores' `Embed`.
pub struct StoreEmbeddings(pub Arc<Embeddings>);

/// The sources, shared, as the stores take them.
pub fn for_stores(embeddings: &Arc<Embeddings>) -> Arc<dyn Embed> {
    Arc::new(StoreEmbeddings(embeddings.clone()))
}

/// `source`, centered as memory's vectors are, so the relevance scale the stores rank by holds.
pub fn centered(source: Embedder) -> Embedder {
    source.centered(CENTERING_TEXTS.iter().copied())
}

fn kind(kind: EmbedKind) -> SourceKind {
    match kind {
        EmbedKind::Query => SourceKind::Query,
        EmbedKind::Document => SourceKind::Document,
    }
}

#[async_trait]
impl Embed for StoreEmbeddings {
    fn active(&self) -> Option<String> {
        self.0.active().map(Embedder::reference)
    }

    async fn embed(&self, inputs: &[String], embed_kind: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)> {
        self.0.embed(inputs, kind(embed_kind)).await
    }
}

impl EmbeddingSource {
    /// The embedder this source names, or why there is none.
    pub fn embedder(&self, paths: &Paths) -> Result<nypi_ai::embeddings::Embedder, String> {
        use nypi_ai::embeddings::{DEFAULT_GEMINI_DIMENSIONS, DEFAULT_GEMINI_MODEL, Embedder, GeminiEmbedder};
        let named_key = || self.api_key_env.as_deref().and_then(nypi_ai::auth::lookup_env);
        match self.provider.as_deref() {
            Some("gemini") => {
                let key = match &self.api_key_env {
                    Some(_) => named_key(),
                    None => nypi_ai::auth::resolve_api_key("google", &paths.auth()),
                };
                let Some(key) = key else {
                    return Err(format!(
                        "no Gemini key ({})",
                        self.api_key_env.as_deref().unwrap_or("GEMINI_API_KEY, or auth.json")
                    ));
                };
                let model = if self.model.is_empty() { DEFAULT_GEMINI_MODEL } else { &self.model };
                let mut gemini =
                    GeminiEmbedder::new(model, self.dimensions.unwrap_or(DEFAULT_GEMINI_DIMENSIONS), Some(key));
                if !self.base_url.is_empty() {
                    gemini.base_url = self.base_url.clone();
                }
                Ok(Embedder::Gemini(gemini))
            }
            Some(other) => Err(format!("unknown embeddings provider {other} (only gemini is built in)")),
            None if self.base_url.is_empty() || self.model.is_empty() => {
                Err("an embeddings source needs provider \"gemini\", or baseUrl and model".into())
            }
            None => Ok(Embedder::Remote(nypi_ai::embeddings::RemoteEmbedder::new(
                self.base_url.clone(),
                self.model.clone(),
                named_key(),
            ))),
        }
    }
}

impl MemorySettings {
    /// The usable sources, in order and centered for memory (decision D126), and a note for
    /// each one skipped.
    pub fn embeddings(&self, paths: &Paths) -> (Option<nypi_ai::embeddings::Embeddings>, Vec<String>) {
        let (mut sources, mut skipped) = (Vec::new(), Vec::new());
        for source in &self.embeddings {
            match source.embedder(paths) {
                Ok(embedder) => sources.push(centered(embedder)),
                Err(note) => skipped.push(note),
            }
        }
        (nypi_ai::embeddings::Embeddings::new(sources), skipped)
    }
}
