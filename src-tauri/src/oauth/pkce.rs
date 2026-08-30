use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

pub fn generate_pkce() -> PkcePair {
    let verifier = random_url_token(64);
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());
    let state = random_url_token(32);
    PkcePair {
        verifier,
        challenge,
        state,
    }
}

pub fn random_url_token(nbytes: usize) -> String {
    let mut buf = vec![0u8; nbytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_shape() {
        let pair = generate_pkce();
        assert!(pair.verifier.len() >= 43);
        assert_eq!(pair.challenge.len(), 43);
        assert!(!pair.state.is_empty());
        let again = generate_pkce();
        assert_ne!(pair.verifier, again.verifier);
    }
}
