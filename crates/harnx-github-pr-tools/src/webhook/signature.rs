// SPDX-License-Identifier: MIT OR Apache-2.0

//! `X-Hub-Signature-256`: `sha256=<hex HMAC-SHA256 of the raw body>`.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

const PREFIX: &str = "sha256=";

/// Whether `header` (the `X-Hub-Signature-256` value, if any) is the HMAC-SHA256 of
/// `body` under `secret`. The comparison runs in constant time.
pub fn verify_signature(secret: &[u8], header: Option<&str>, body: &[u8]) -> bool {
    let Some(expected) = header.and_then(decode) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&expected).is_ok()
}

fn decode(header: &str) -> Option<Vec<u8>> {
    hex::decode(header.trim().strip_prefix(PREFIX)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"It's a Secret to Everybody";
    const BODY: &[u8] = b"Hello, World!";
    /// GitHub's documented example for `SECRET` and `BODY`.
    const SIGNATURE: &str =
        "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn githubs_example_signature_passes() {
        assert!(verify_signature(SECRET, Some(SIGNATURE), BODY));
        assert!(verify_signature(
            SECRET,
            Some(&SIGNATURE.to_uppercase().replace("SHA256=", "sha256=")),
            BODY
        ));
    }

    #[test]
    fn wrong_secret_or_tampered_body_fails() {
        assert!(!verify_signature(b"another secret", Some(SIGNATURE), BODY));
        assert!(!verify_signature(SECRET, Some(SIGNATURE), b"Hello, World?"));
    }

    #[test]
    fn missing_or_malformed_headers_fail() {
        assert!(!verify_signature(SECRET, None, BODY));
        assert!(!verify_signature(SECRET, Some(""), BODY));
        let digest = SIGNATURE.strip_prefix(PREFIX).unwrap();
        assert!(!verify_signature(SECRET, Some(digest), BODY));
        assert!(!verify_signature(
            SECRET,
            Some(&format!("sha1={digest}")),
            BODY
        ));
        assert!(!verify_signature(SECRET, Some("sha256=not-hex"), BODY));
        assert!(!verify_signature(
            SECRET,
            Some(&SIGNATURE[..SIGNATURE.len() - 2]),
            BODY
        ));
        assert!(!verify_signature(
            SECRET,
            Some(&format!("{SIGNATURE}0")),
            BODY
        ));
    }
}
