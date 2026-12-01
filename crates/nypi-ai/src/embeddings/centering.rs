//! Centering (decision D33, kept by D112, made a wrapper of any source by D126): texts of one
//! domain resemble each other ("the user's ..."), which pulls all similarities up together, so a
//! relevant text hardly stands out. `Centered` subtracts the mean embedding of fixed calibration
//! texts from every vector its source returns, then normalizes; fixed, not a store's own mean, so
//! a store of one text is centered the same way as a store of a thousand. The mean is asked of
//! the source once per process. Which texts calibrate is the caller's (the memory's are
//! `nypi_vault::embed::CENTERING_TEXTS`); this crate knows only how.

use std::sync::Arc;

use tokio::sync::OnceCell;

use super::{EmbedKind, Embedder};

/// A source whose vectors are centered on the mean of `calibration`'s and set to unit length.
/// Its reference is the source's with `/centered` after it, so a centered vector is never
/// compared with one that is not.
#[derive(Clone)]
pub struct Centered {
    inner: Box<Embedder>,
    calibration: Arc<[String]>,
    /// Computed once and shared by the clones.
    centroid: Arc<OnceCell<Vec<f32>>>,
}

impl std::fmt::Debug for Centered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Centered").field("inner", &self.inner).field("calibration", &self.calibration.len()).finish()
    }
}

impl Centered {
    pub fn new(inner: Embedder, calibration: Arc<[String]>) -> Self {
        Centered { inner: Box::new(inner), calibration, centroid: Arc::default() }
    }

    pub fn inner(&self) -> &Embedder {
        &self.inner
    }

    pub fn reference(&self) -> String {
        format!("{}/centered", self.inner.reference())
    }

    pub async fn embed(&self, inputs: &[String], kind: EmbedKind) -> anyhow::Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let centroid = self
            .centroid
            .get_or_try_init(|| async {
                let vectors = Box::pin(self.inner.embed(&self.calibration, EmbedKind::Document)).await?;
                Ok::<_, anyhow::Error>(mean(&vectors))
            })
            .await?;
        let vectors = Box::pin(self.inner.embed(inputs, kind)).await?;
        Ok(vectors.into_iter().map(|vector| center(vector, centroid)).collect())
    }
}

fn mean(vectors: &[Vec<f32>]) -> Vec<f32> {
    let mut sum: Vec<f32> = Vec::new();
    for vector in vectors {
        sum.resize(sum.len().max(vector.len()), 0.0);
        sum.iter_mut().zip(vector).for_each(|(s, x)| *s += x);
    }
    sum.into_iter().map(|s| s / vectors.len().max(1) as f32).collect()
}

/// `vector` less the centroid, at unit length.
fn center(mut vector: Vec<f32>, centroid: &[f32]) -> Vec<f32> {
    if centroid.len() == vector.len() {
        vector.iter_mut().zip(centroid).for_each(|(x, c)| *x -= c);
    }
    super::normalized(vector)
}
