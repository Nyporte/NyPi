//! Proof of the hub's epoch (decision D133). A hub stops for a higher epoch and sets its state
//! aside (decision D95), so a claim of one is never enough: the claim must come from the hub's own
//! key. Two things show that. An `EpochProof` is the epoch signed by that key: a hub gives it to
//! the machines linked to it and to the relay, and they show it to a hub that was replaced. Or
//! the hub at the higher epoch answers itself, on a link whose TLS is pinned to the key. Both end
//! in a `ProvenEpoch`, which nothing else makes and which stepping down asks for.

use std::time::Duration;

use base64::Engine;
use nypi_node::identity::{self, Identity};
pub use nypi_node::proto::EpochProof;
use nypi_vault::home::Paths;

use crate::pairing::{self, Way};

/// How long a hub that is asked for its epoch may take.
const ASK_WAIT: Duration = Duration::from_secs(5);

/// An epoch some hub with this hub's key holds, shown by the key itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvenEpoch(u64);

impl ProvenEpoch {
    pub fn get(self) -> u64 {
        self.0
    }
}

/// What the key signs. The first line keeps the signature apart from everything else the hub key
/// signs (the relay's registration, TLS).
fn signed(fingerprint: &str, epoch: u64) -> Vec<u8> {
    format!("nypi hub epoch v1\n{}\n{epoch}", fingerprint.to_ascii_lowercase()).into_bytes()
}

/// `epoch`, signed by the hub key `key`.
pub fn prove(key: &Identity, epoch: u64) -> EpochProof {
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    EpochProof {
        epoch,
        public_key: encode(&key.public_key()),
        signature: encode(&key.sign(&signed(&key.fingerprint(), epoch))),
    }
}

/// `epoch`, signed by this home's hub key; None where there is none, and none is made.
pub fn prove_here(paths: &Paths, epoch: u64) -> Option<EpochProof> {
    let file = paths.hub_key();
    file.is_file().then(|| Identity::load_or_create(&file).ok()).flatten().map(|key| prove(&key, epoch))
}

/// The epoch `proof` shows for the hub whose key is `fingerprint`; None when the key did not sign it.
pub fn check(fingerprint: &str, proof: &EpochProof) -> Option<ProvenEpoch> {
    let decode = |text: &str| base64::engine::general_purpose::STANDARD.decode(text).ok();
    let (key, signature) = (decode(&proof.public_key)?, decode(&proof.signature)?);
    identity::verify(&fingerprint.to_ascii_lowercase(), &key, &signed(fingerprint, proof.epoch), &signature)
        .then_some(ProvenEpoch(proof.epoch))
}

/// Ask whatever hub is at `way` for its epoch. Only the holder of the key `fingerprint` can finish
/// the handshake, so what it answers is proven.
pub async fn ask(paths: &Paths, way: &Way, fingerprint: &str, known: u64) -> Option<ProvenEpoch> {
    // An empty pin would mean any key (`probe` without one).
    if fingerprint.is_empty() {
        return None;
    }
    let asked = tokio::time::timeout(ASK_WAIT, pairing::probe(paths, way, Some(fingerprint), known)).await;
    asked.ok()?.ok().map(|(_, epoch)| ProvenEpoch(epoch))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the hub's own key shows its epoch, and only the epoch it signed; a signature of
    /// something else by the same key (the relay's registration) shows none.
    #[test]
    fn an_epoch_is_proven_by_the_hubs_own_key_only() {
        let (hub, stranger) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let proof = prove(&hub, 7);
        assert_eq!(check(&hub.fingerprint(), &proof).map(ProvenEpoch::get), Some(7));
        assert_eq!(check(&hub.fingerprint().to_uppercase(), &proof).map(ProvenEpoch::get), Some(7));
        assert_eq!(check(&hub.fingerprint(), &EpochProof { epoch: u64::MAX, ..proof.clone() }), None, "another epoch");
        assert_eq!(check(&hub.fingerprint(), &prove(&stranger, u64::MAX)), None, "another key");
        assert_eq!(check("", &proof), None);
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let registered = hub.sign(&crate::relay::registration("nonce", 9, "i"));
        let other = EpochProof { epoch: 9, public_key: encode(&hub.public_key()), signature: encode(&registered) };
        assert_eq!(check(&hub.fingerprint(), &other), None, "a registration is not a proof");
        assert_eq!(check(&hub.fingerprint(), &EpochProof { signature: "?".into(), ..proof }), None);
    }

    /// A home with no hub key proves nothing, and gets no key by being asked.
    #[test]
    fn a_home_without_the_hub_key_proves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        assert_eq!(prove_here(&paths, 3), None);
        assert!(!paths.hub_key().exists());
    }
}
