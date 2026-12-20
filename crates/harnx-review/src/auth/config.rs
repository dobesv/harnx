// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::{bail, Context};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub const FLOW_SECONDS: u64 = 600;
pub const SESSION_SECONDS: u64 = 7 * 24 * 60 * 60;
pub const REFRESH_LEASE_SECONDS: u64 = 60;
pub const OAUTH_REQUEST_SECONDS: u64 = 15;
pub const AUTH_RECORD_BYTES: usize = 32 * 1024;
pub const AUTH_BUCKET_BYTES: i64 = 64 * 1024 * 1024;
pub const AUTH_CONFIG_BYTES: usize = 64 * 1024;

pub const SAFE_RETURN_BYTES: usize = 8192;
pub const OAUTH_CODE_BYTES: usize = 4096;
pub const OAUTH_CLIENT_ID_BYTES: usize = 256;
pub const OAUTH_CONNECT_SECONDS: u64 = 5;
pub const OPAQUE_RANDOM_BYTES: usize = 32;
pub const OPAQUE_ENCODED_BYTES: usize = 43;
pub const REFRESH_POLL_MILLIS: u64 = 200;
pub const REFRESH_WAIT_SLACK_SECONDS: u64 = 5;
pub const AUTH_CAS_ATTEMPTS: usize = 8;
/// NATS settings the auth config used to carry. They now come from `HARNX_NATS_*`, like every
/// other harnx NATS client, and a config that still sets one fails with [`LEGACY_NATS_KEYS_ERROR`].
const LEGACY_NATS_KEYS: &[&str] = &[
    "nats_url",
    "nats_credentials_file",
    "nats_tls",
    "nats_tls_ca",
    "nats_tls_cert",
    "nats_tls_key",
    "nats_replicas",
    "nats_ignore_discovered_servers",
];
const LEGACY_NATS_KEYS_ERROR: &str =
    "NATS settings moved to HARNX_NATS_* environment variables; remove nats_* from the auth config";
/// Bearer-token grants for the removed machine HTTP API. Agents use the review tools.
const LEGACY_MACHINES_KEY: &str = "machines";
const LEGACY_MACHINES_ERROR: &str =
    "the machine API was removed; remove machines from the auth config";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum OAuthProvider {
    GithubApp,
    #[serde(rename = "oauth-app")]
    OAuthApp,
}

/// Secret fields are paths. The NATS connection is configured from `HARNX_NATS_*`, not here.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub keyring_file: PathBuf,
    pub provider: OAuthProvider,
    pub client_id: String,
    pub client_secret_file: PathBuf,
}
impl AuthConfig {
    pub async fn load(path: &Path) -> anyhow::Result<Self> {
        let bytes = tokio::fs::read(path)
            .await
            .context("read review auth configuration")?;
        if bytes.len() > AUTH_CONFIG_BYTES {
            bail!("review auth configuration too large");
        }
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).context("invalid review auth configuration")?;
        reject_legacy_keys(&value)?;
        // Parsed again from the bytes: the typed parse rejects duplicate keys, which the
        // `Value` above would silently resolve last-wins.
        let config: Self =
            serde_json::from_slice(&bytes).context("invalid review auth configuration")?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.client_id.is_empty() || self.client_id.len() > OAUTH_CLIENT_ID_BYTES {
            bail!("invalid OAuth client id");
        }
        Ok(())
    }
}

/// Keys removed from the auth config get a targeted error instead of the generic
/// unknown-field one, so an old deployment learns where its settings went.
fn reject_legacy_keys(value: &serde_json::Value) -> anyhow::Result<()> {
    let Some(fields) = value.as_object() else {
        return Ok(());
    };
    if LEGACY_NATS_KEYS.iter().any(|key| fields.contains_key(*key)) {
        bail!(LEGACY_NATS_KEYS_ERROR);
    }
    if fields.contains_key(LEGACY_MACHINES_KEY) {
        bail!(LEGACY_MACHINES_ERROR);
    }
    Ok(())
}

#[derive(Clone)]
pub struct AuthPolicy {
    pub flow_ttl: Duration,
    pub session_ttl: Duration,
}
impl Default for AuthPolicy {
    fn default() -> Self {
        Self {
            flow_ttl: Duration::from_secs(FLOW_SECONDS),
            session_ttl: Duration::from_secs(SESSION_SECONDS),
        }
    }
}
impl AuthPolicy {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.flow_ttl.as_secs() == 0
            || self.flow_ttl.as_secs() > FLOW_SECONDS
            || self.session_ttl.as_secs() == 0
            || self.session_ttl.as_secs() > SESSION_SECONDS
        {
            bail!("auth lifetimes must be positive and no longer than policy maxima");
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct OAuthEndpoints {
    pub(super) authorize: Url,
    pub(super) token: Url,
}
impl Default for OAuthEndpoints {
    fn default() -> Self {
        Self {
            authorize: Url::parse("https://github.com/login/oauth/authorize").expect("fixed URL"),
            token: Url::parse("https://github.com/login/oauth/access_token").expect("fixed URL"),
        }
    }
}
impl OAuthEndpoints {
    // qual:test_helper — only offline tests can select an alternate OAuth origin.
    pub fn loopback_fixture(origin: Url) -> anyhow::Result<Self> {
        if origin.scheme() != "http"
            || !matches!(origin.host_str(), Some("127.0.0.1" | "[::1]"))
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            bail!("OAuth fixture must be loopback HTTP origin");
        }
        Ok(Self {
            authorize: origin.join("login/oauth/authorize")?,
            token: origin.join("login/oauth/access_token")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_legacy_nats_key_gets_the_targeted_error() {
        for key in LEGACY_NATS_KEYS {
            let value = serde_json::json!({ *key: "x", "client_id": "id" });
            let error = reject_legacy_keys(&value).unwrap_err();
            assert_eq!(error.to_string(), LEGACY_NATS_KEYS_ERROR, "{key}");
        }
        assert!(reject_legacy_keys(&serde_json::json!({ "client_id": "id" })).is_ok());
    }

    fn auth_json(extra: &str) -> String {
        format!(
            r#"{{"keyring_file":"k","provider":"oauth-app","client_id":"id","client_secret_file":"s"{extra}}}"#
        )
    }

    async fn load(json: &str) -> anyhow::Result<AuthConfig> {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("auth.json");
        std::fs::write(&path, json).unwrap();
        AuthConfig::load(&path).await
    }

    #[tokio::test]
    async fn a_legacy_key_gets_the_targeted_error_from_load() {
        let error = load(&auth_json(r#","nats_url":"nats://x""#))
            .await
            .err()
            .unwrap();
        assert_eq!(error.to_string(), LEGACY_NATS_KEYS_ERROR);
    }

    #[tokio::test]
    async fn machine_grants_get_the_targeted_error_from_load() {
        for machines in [r#","machines":[]"#, r#","machines":[{"principal":"bot"}]"#] {
            let error = load(&auth_json(machines)).await.err().unwrap();
            assert_eq!(error.to_string(), LEGACY_MACHINES_ERROR, "{machines}");
        }
    }

    #[tokio::test]
    async fn duplicate_keys_are_still_rejected() {
        assert!(load(&auth_json("")).await.is_ok());
        let error = load(&auth_json(r#","client_id":"other""#))
            .await
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains("duplicate field"),
            "{error:#}"
        );
    }
}
