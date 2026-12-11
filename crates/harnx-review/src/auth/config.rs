// SPDX-License-Identifier: MIT OR Apache-2.0

use super::machine::MachineGrant;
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
pub const AUTH_RECHECK_SECONDS: u64 = 30;

pub const SAFE_RETURN_BYTES: usize = 8192;
pub const OAUTH_CODE_BYTES: usize = 4096;
pub const OAUTH_CLIENT_ID_BYTES: usize = 256;
pub const OAUTH_CONNECT_SECONDS: u64 = 5;
pub const OPAQUE_RANDOM_BYTES: usize = 32;
pub const OPAQUE_ENCODED_BYTES: usize = 43;
pub const MACHINE_KEY_MIN_BYTES: usize = 32;
pub const MACHINE_KEY_MAX_BYTES: usize = 256;
pub const REFRESH_POLL_MILLIS: u64 = 200;
pub const REFRESH_WAIT_SLACK_SECONDS: u64 = 5;
pub const AUTH_CAS_ATTEMPTS: usize = 8;
const NATS_REPLICA_COUNTS: &[usize] = &[1, 3, 5];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum OAuthProvider {
    GithubApp,
    #[serde(rename = "oauth-app")]
    OAuthApp,
}

/// Secret fields are paths; machine keys are provisioned as SHA-256 digests only.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub nats_url: String,
    pub nats_credentials_file: Option<PathBuf>,
    pub nats_tls: Option<bool>,
    pub nats_ignore_discovered_servers: Option<bool>,
    pub nats_tls_ca: Option<String>,
    pub nats_tls_cert: Option<String>,
    pub nats_tls_key: Option<String>,
    #[serde(default = "one_replica")]
    pub nats_replicas: usize,
    pub keyring_file: PathBuf,
    pub provider: OAuthProvider,
    pub client_id: String,
    pub client_secret_file: PathBuf,
    #[serde(default)]
    pub machines: Vec<MachineGrant>,
}
fn one_replica() -> usize {
    1
}

impl AuthConfig {
    pub async fn load(path: &Path) -> anyhow::Result<Self> {
        let bytes = tokio::fs::read(path)
            .await
            .context("read review auth configuration")?;
        if bytes.len() > AUTH_CONFIG_BYTES {
            bail!("review auth configuration too large");
        }
        let config: Self =
            serde_json::from_slice(&bytes).context("invalid review auth configuration")?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        if !NATS_REPLICA_COUNTS.contains(&self.nats_replicas)
            || self.client_id.is_empty()
            || self.client_id.len() > OAUTH_CLIENT_ID_BYTES
        {
            bail!("invalid OAuth client id or NATS replica count");
        }
        super::machine::validate_grants(&self.machines)
    }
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
    #[test]
    fn default_replica_count_is_one() {
        assert_eq!(super::one_replica(), 1);
    }
}
