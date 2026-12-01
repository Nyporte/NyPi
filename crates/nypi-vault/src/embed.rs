//! What the stores need of an embedding source, and nothing more (decision D126): this crate
//! makes no model call of its own, so it names the source by a trait the runtime implements
//! (`nypi_core::embedding`, over the providers' sources). Vectors come back with the reference of
//! the source that made them, which is stored with each vector, so vectors of different models,
//! sizes, or centerings are never compared.
//!
//! The calibration that centers memory's vectors (`CENTERING_TEXTS`) belongs here, with the
//! relevance scale (`ranking::Blend`) that assumes it.

use async_trait::async_trait;

/// Retrieval embeddings are asymmetric: a query and a stored text are embedded for their own
/// task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedKind {
    Query,
    Document,
}

/// Embedding sources as the stores use them: the one that would answer now, and vectors from
/// the first that works.
#[async_trait]
pub trait Embed: Send + Sync {
    /// The reference of the source that would be used now, or None while none can be.
    fn active(&self) -> Option<String>;

    /// Unit vectors, one per input, with the reference of the source that made them.
    async fn embed(&self, inputs: &[String], kind: EmbedKind) -> anyhow::Result<(String, Vec<Vec<f32>>)>;

    async fn embed_one(&self, input: &str, kind: EmbedKind) -> anyhow::Result<(String, Vec<f32>)> {
        let (reference, mut vectors) = self.embed(&[input.to_string()], kind).await?;
        vectors.pop().map(|vector| (reference, vector)).ok_or_else(|| anyhow::anyhow!("no vector returned"))
    }
}

/// Generic memories whose mean embedding is subtracted from every vector (decision D33): every
/// memory reads "the user's ...", which pulls all similarities up together, so a relevant memory
/// hardly stands out without it. `ranking::Blend::default` is calibrated on vectors centered so.
pub const CENTERING_TEXTS: &[&str] = &[
    "The user's brother works as a nurse in Berlin.",
    "The user prefers dark mode in every editor.",
    "The user decided to move the team meeting to Thursdays.",
    "The user has a doctor's appointment next week.",
    "The user's daughter starts school in September.",
    "The user is allergic to cats.",
    "The user likes jazz and old films.",
    "The user's car is a blue Volvo estate.",
    "The user wants to learn Spanish this year.",
    "The user's password manager is Bitwarden.",
    "The user's mother lives in Lisbon.",
    "The user drinks coffee without sugar.",
    "The user promised to send the report by Friday.",
    "The user went hiking in the Alps last summer.",
    "The user's company uses Kubernetes in production.",
    "The user is vegetarian.",
    "用户每天早上跑步。",
    "用户的老板叫王经理。",
    "用户喜欢吃辣的川菜。",
    "用户下个月要去上海出差。",
    "用户在学习钢琴。",
    "用户的生日是五月三日。",
    "The user's favourite book is Dune.",
    "The user lost their job in March and is looking for work.",
];
