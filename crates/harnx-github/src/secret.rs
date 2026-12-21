// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    error::{Error, Result},
    limits,
};

/// A validated bearer token. `Debug` never prints it.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Result<Self> {
        let value = value.trim().to_owned();
        if value.is_empty()
            || value.len() > limits::CREDENTIAL_BYTES
            || value.bytes().any(|c| c.is_ascii_control() || c == b' ')
        {
            return Err(Error::Invalid("invalid credential material"));
        }
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Reads a personal access token file; every failure maps to the same upstream error.
pub async fn read_token_file(path: &std::path::Path) -> Result<Secret> {
    let unreadable = || Error::Upstream("unreadable token file");
    let bytes = tokio::fs::read(path).await.map_err(|_| unreadable())?;
    if bytes.len() > limits::CREDENTIAL_BYTES {
        return Err(unreadable());
    }
    Secret::new(String::from_utf8(bytes).map_err(|_| unreadable())?).map_err(|_| unreadable())
}
