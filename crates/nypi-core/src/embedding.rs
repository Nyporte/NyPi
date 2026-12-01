//! The providers' embedding sources (`nypi_ai::embeddings`) as the stores use them (decision
//! D126): `nypi-vault` makes no model call and names a source by its `Embed` trait, which this
//! wraps. Memory's sources are centered on the calibration the stores keep
//! (`nypi_vault::embed::CENTERING_TEXTS`), Gemini and OpenAI-compatible endpoints alike.

use std::sync::Arc;

use async_trait::async_trait;
use nypi_ai::embeddings::{EmbedKind as SourceKind, Embedder, Embeddings};
use nypi_vault::embed::{CENTERING_TEXTS, Embed, EmbedKind};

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
