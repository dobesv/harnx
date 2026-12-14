// SPDX-License-Identifier: MIT OR Apache-2.0

//! Private child-environment transport for `harnx-sandbox-exec --env-stdin`.
//!
//! Loader/runtime controls belong to the contained command, never to the
//! unsandboxed helper's startup environment. Callers pass this payload through
//! an anonymous stdin file, not arguments or a named credential file.

use anyhow::{bail, Context, Result};
use std::io::Read;

pub const MAX_CHILD_ENV_BYTES: usize = 1024 * 1024;

fn validate(env: &[(String, String)]) -> Result<()> {
    for (name, value) in env {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            bail!("invalid child environment entry");
        }
    }
    Ok(())
}

pub fn encode(env: &[(String, String)]) -> Result<Vec<u8>> {
    validate(env)?;
    let bytes = serde_json::to_vec(env).context("encode child environment")?;
    if bytes.len() > MAX_CHILD_ENV_BYTES {
        bail!("child environment exceeds transport limit");
    }
    Ok(bytes)
}

pub fn read(reader: impl Read) -> Result<Vec<(String, String)>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_CHILD_ENV_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read child environment")?;
    if bytes.len() > MAX_CHILD_ENV_BYTES {
        bail!("child environment exceeds transport limit");
    }
    // Do not include parser input or values in diagnostics: this payload can
    // contain credentials. The transport is intentionally UTF-8, like --env.
    let env: Vec<(String, String)> = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid child environment payload"))?;
    validate(&env)?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::{encode, read, MAX_CHILD_ENV_BYTES};

    #[test]
    fn round_trip_preserves_literal_values_and_loader_controls() {
        let env = vec![
            ("LD_PRELOAD".into(), "/path/only-for-child.so".into()),
            ("EMPTY".into(), "".into()),
            ("LITERAL".into(), "a=b\nquote\" unicode λ".into()),
        ];
        assert_eq!(read(encode(&env).unwrap().as_slice()).unwrap(), env);
    }

    #[test]
    fn malformed_or_oversized_payloads_fail_without_echoing_values() {
        for bytes in [
            b"fixture-secret".to_vec(),
            br#"[["", "fixture-secret"]]"#.to_vec(),
            br#"[["A=B", "fixture-secret"]]"#.to_vec(),
            br#"[["A", "fixture-secret\u0000"]]"#.to_vec(),
            vec![b'x'; MAX_CHILD_ENV_BYTES + 1],
        ] {
            let error = read(bytes.as_slice()).unwrap_err().to_string();
            assert!(!error.contains("fixture-secret"), "{error}");
        }
        assert!(encode(&[("A".into(), "x".repeat(MAX_CHILD_ENV_BYTES))]).is_err());
        assert!(encode(&[("BAD=KEY".into(), "value".into())]).is_err());
    }
}
