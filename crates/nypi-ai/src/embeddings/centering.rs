//! Centering (decision D33, kept by D112): every memory reads "the user's ...", which pulls all
//! similarities up together, so a relevant memory hardly stands out. The mean embedding of fixed
//! generic memories is subtracted from every vector before normalizing; fixed, not the store's own
//! mean, so a store of one memory is centered the same way as a store of a thousand. The mean is
//! asked of the source once per process, and the relevance scale of recall (nypi-vault) assumes it.

use std::sync::Arc;

use tokio::sync::OnceCell;

/// Generic memories whose mean embedding is subtracted from every vector.
pub(crate) const CENTERING_TEXTS: &[&str] = &[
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

/// A source's centroid, computed once and shared by its clones.
#[derive(Clone, Default)]
pub(crate) struct Centroid(Arc<OnceCell<Vec<f32>>>);

impl Centroid {
    /// The centroid, from `embed` of the generic memories the first time.
    pub(crate) async fn get<F, Fut>(&self, embed: F) -> anyhow::Result<&[f32]>
    where
        F: FnOnce(Vec<String>) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<Vec<Vec<f32>>>>,
    {
        let vectors = self
            .0
            .get_or_try_init(|| async {
                let vectors = embed(CENTERING_TEXTS.iter().map(|t| t.to_string()).collect()).await?;
                let mut sum: Vec<f32> = Vec::new();
                for vector in &vectors {
                    sum.resize(vector.len(), 0.0);
                    sum.iter_mut().zip(vector).for_each(|(s, x)| *s += x);
                }
                Ok::<_, anyhow::Error>(sum.into_iter().map(|s| s / vectors.len().max(1) as f32).collect())
            })
            .await?;
        Ok(vectors)
    }
}

/// `vector` less the centroid, at unit length.
pub(crate) fn center(mut vector: Vec<f32>, centroid: &[f32]) -> Vec<f32> {
    if centroid.len() == vector.len() {
        vector.iter_mut().zip(centroid).for_each(|(x, c)| *x -= c);
    }
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    vector.iter_mut().for_each(|x| *x /= norm);
    vector
}
