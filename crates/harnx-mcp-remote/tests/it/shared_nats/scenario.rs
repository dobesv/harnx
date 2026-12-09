//! The two standard setups most shared-mode tests start from: a broker, an
//! upstream, and the binary registered against them, either with no
//! credentials or in client-credentials mode.

use anyhow::Result;
use harnx_toolset::Registration;

use super::fixture::{Broker, Launch, Remote};
use super::upstream::MockUpstream;
use crate::client_credentials::fixture::{
    oauth_args, write_client_secret_file, ClientCredentialsUpstream,
};

/// URL-only launch against [`MockUpstream`].
pub struct PlainRun {
    pub broker: Broker,
    pub upstream: MockUpstream,
    pub remote: Remote,
    pub registration: Registration,
}

impl PlainRun {
    /// `None` when `nats-server` isn't installed.
    pub async fn start(name: &str) -> Result<Option<Self>> {
        Self::start_with(name, &[]).await
    }

    /// [`Self::start`] with `extra` flags after `--url`.
    pub async fn start_with(name: &str, extra: &[&str]) -> Result<Option<Self>> {
        let Some(broker) = Broker::start().await? else {
            return Ok(None);
        };
        let upstream = MockUpstream::spawn().await?;
        let mut args = vec!["--url", upstream.url.as_str()];
        args.extend_from_slice(extra);
        let (remote, registration) = Launch::new(name, &args).start(&broker).await?;
        Ok(Some(Self {
            broker,
            upstream,
            remote,
            registration,
        }))
    }
}

/// Client-credentials launch against [`ClientCredentialsUpstream`]. Holds
/// the client-secret file's directory for the life of the run.
pub struct OauthRun {
    pub broker: Broker,
    pub upstream: ClientCredentialsUpstream,
    pub remote: Remote,
    pub registration: Registration,
    _secret_dir: tempfile::TempDir,
}

impl OauthRun {
    /// `None` when `nats-server` isn't installed.
    pub async fn start(name: &str) -> Result<Option<Self>> {
        let Some(broker) = Broker::start().await? else {
            return Ok(None);
        };
        let upstream = ClientCredentialsUpstream::spawn().await;
        let (secret_dir, secret) = write_client_secret_file();
        let (remote, registration) = Launch::new(name, &oauth_args(&upstream, &secret, &[]))
            .start(&broker)
            .await?;
        Ok(Some(Self {
            broker,
            upstream,
            remote,
            registration,
            _secret_dir: secret_dir,
        }))
    }
}
