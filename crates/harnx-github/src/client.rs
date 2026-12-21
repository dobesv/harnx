// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    base::ApiBase,
    credentials::Backend,
    installations::{InstallationBindings, TokenSlots},
    limits,
    policy::{NoopPolicy, RequestPolicy},
};
use std::{sync::Arc, time::Duration};
use url::Url;

/// Client-level options. They apply to every request the client makes, including its own
/// installation lookups and token mints.
#[derive(Clone)]
pub struct ClientOptions {
    /// Defaults to `https://api.github.com/`.
    pub api: ApiBase,
    pub user_agent: String,
    /// Whether GET redirects (renamed or transferred repositories) are followed within the
    /// API origin. Defaults to `true`. When `false`, any redirect is `Error::Redirect`
    /// unless a request overrides it.
    pub follow_redirects: bool,
    /// Response body cap unless a request overrides it; 1 MiB by default.
    pub max_body_bytes: usize,
    pub policy: Arc<dyn RequestPolicy>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            api: ApiBase::default(),
            user_agent: "harnx-github".into(),
            follow_redirects: true,
            max_body_bytes: limits::DEFAULT_MAX_BODY_BYTES,
            policy: Arc::new(NoopPolicy),
            connect_timeout: Duration::from_secs(limits::CONNECT_SECONDS),
            request_timeout: Duration::from_secs(limits::REQUEST_SECONDS),
        }
    }
}

/// GitHub REST client with backend credentials (PAT or App). Share it behind an `Arc`;
/// the installation token cache and repository bindings live inside it.
pub struct Github {
    pub(crate) client: reqwest::Client,
    pub(crate) backend: Backend,
    pub(crate) api: ApiBase,
    pub(crate) follow_redirects: bool,
    pub(crate) max_body_bytes: usize,
    pub(crate) policy: Arc<dyn RequestPolicy>,
    pub(crate) installation_tokens: TokenSlots,
    pub(crate) installations: InstallationBindings,
}

impl Github {
    pub fn new(backend: Backend, options: ClientOptions) -> anyhow::Result<Self> {
        // Redirects are followed by hand so credentials never leave the API origin, and
        // proxies from the environment are ignored: the API base is the only route.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(options.connect_timeout)
            .timeout(options.request_timeout)
            .user_agent(options.user_agent)
            .no_proxy()
            .build()?;
        Ok(Self {
            client,
            backend,
            api: options.api,
            follow_redirects: options.follow_redirects,
            max_body_bytes: options.max_body_bytes,
            policy: options.policy,
            installation_tokens: TokenSlots::default(),
            installations: InstallationBindings::default(),
        })
    }

    pub fn api_base(&self) -> &ApiBase {
        &self.api
    }

    /// `segments` under the API base, each percent-encoded as one path segment.
    pub fn api_url(&self, segments: &[&str]) -> Url {
        self.api.endpoint(segments)
    }
}
