// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::error::Result;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};

pub(super) fn random_secret() -> Result<String> {
    let mut bytes = [0; super::config::OPAQUE_RANDOM_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| super::unavailable())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
pub(super) fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(super) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}
pub(super) fn constant_eq(actual: &str, expected: &str) -> bool {
    // HMAC verification supplies constant-time equality without a second crypto implementation.
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"harnx-review-equality-v1");
    let tag = hmac::sign(&key, expected.as_bytes());
    hmac::verify(&key, actual.as_bytes(), tag.as_ref()).is_ok()
}
pub(super) fn opaque(value: &str) -> bool {
    value.len() == super::config::OPAQUE_ENCODED_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
