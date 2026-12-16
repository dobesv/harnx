// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser authorization in local mode: the browser acts as the GitHub user who owns the
//! service token, so there is no OAuth session. Requests must still name this instance's exact
//! loopback host, and mutations need its origin and per-process CSRF token.

use crate::{
    auth::{BrowserActor, BrowserGrant},
    error::{Error, Result},
    github::{Github, Secret},
    http::AccessControl,
    model::RepoName,
    reviews::api::ReviewAccess,
};
use async_trait::async_trait;
use axum::http::{header, HeaderMap, Method, StatusCode};
use chrono::Utc;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// How long a local grant stays valid for event streams before they re-check access.
const GRANT_SECONDS: i64 = 3600;

/// Result of the startup `GET /user` check for the service token.
#[derive(Clone, Debug)]
pub enum Identity {
    Pending,
    Ready(BrowserActor),
    /// The token file was missing, unreadable or not a valid token.
    TokenUnavailable,
    /// GitHub rejected the token or did not answer before the probe timeout.
    Rejected,
}

pub struct LocalAccess {
    github: Arc<Github>,
    identity: watch::Receiver<Identity>,
    /// Host, origin and CSRF checks for this listener.
    pub guard: RequestGuard,
}

/// Request checks that tie the browser to this loopback listener.
pub struct RequestGuard {
    host: String,
    origin: String,
    csrf: String,
}

impl LocalAccess {
    /// Starts the identity probe and returns immediately; routes answer `initializing` until it
    /// settles. `token` is the credential the GitHub backend was built with.
    pub fn start(
        github: Arc<Github>,
        token: Option<Secret>,
        addr: std::net::SocketAddr,
        probe_timeout: Duration,
    ) -> Result<Arc<Self>> {
        let (sender, identity) = watch::channel(Identity::Pending);
        let access = Arc::new(Self {
            github: github.clone(),
            identity,
            guard: RequestGuard::new(addr, super::random_hex()?),
        });
        tokio::spawn(async move {
            let settled = probe(&github, token, probe_timeout).await;
            let _ = sender.send(settled);
        });
        Ok(access)
    }

    pub fn identity(&self) -> Identity {
        current(&self.identity)
    }

    /// Waits until the probe settles (tests and tool handlers that prefer to block).
    pub async fn settled(&self) -> Identity {
        let mut identity = self.identity.clone();
        let settled = identity
            .wait_for(|state| !matches!(state, Identity::Pending))
            .await
            .map(|state| state.clone());
        settled.unwrap_or(Identity::Rejected)
    }

    /// The token owner, or the error every actor route reports while it is not known.
    pub fn actor(&self) -> Result<BrowserActor> {
        match self.identity() {
            Identity::Ready(actor) => Ok(actor),
            Identity::Pending => Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "initializing",
                "checking the GitHub token; retry shortly",
            )),
            Identity::TokenUnavailable => Err(token_unavailable()),
            Identity::Rejected => Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "github_identity_failed",
                "GitHub did not accept the token from HARNX_REVIEW_GITHUB_TOKEN_FILE; replace it and restart harnx-review",
            )),
        }
    }

    async fn grant(&self, repo_id: u64, reference: Option<&str>) -> Result<BrowserGrant> {
        let actor = self.actor()?;
        let repository = self
            .github
            .authorize_id_with_token(repo_id, reference, None)
            .await?;
        Ok(BrowserGrant {
            actor,
            repository,
            expires_at: Utc::now() + chrono::Duration::seconds(GRANT_SECONDS),
            authorized: None,
        })
    }
}

/// The probe result so far. A probe task that ended without reporting (it panicked) counts as a
/// failed check, so routes don't answer `initializing` forever.
///
/// Closure is checked before the value is read: the probe publishes its result and then drops
/// the sender, so a value read after seeing the channel closed is final. Reading first could see
/// `Pending`, miss the publish, then see the closure and report a valid token as rejected.
fn current(identity: &watch::Receiver<Identity>) -> Identity {
    current_with(identity, || ())
}

/// [`current`] with a hook between the closure check and the read, where the probe can publish.
fn current_with(identity: &watch::Receiver<Identity>, between: impl FnOnce()) -> Identity {
    let closed = identity.has_changed().is_err();
    between();
    match identity.borrow().clone() {
        Identity::Pending if closed => Identity::Rejected,
        state => state,
    }
}

impl RequestGuard {
    /// Expected values follow the serialized origin, as browsers send it: port 80 is the
    /// default for `http` and is left out of `Host` and `Origin`.
    fn new(addr: std::net::SocketAddr, csrf: String) -> Self {
        let origin = match url::Url::parse(&format!("http://{addr}")) {
            Ok(url) => url.origin().ascii_serialization(),
            Err(_) => format!("http://{addr}"),
        };
        let host = origin.trim_start_matches("http://").to_owned();
        Self { host, origin, csrf }
    }

    pub fn csrf_token(&self) -> &str {
        &self.csrf
    }

    /// Checks a request before routing: every request must name this listener's exact host
    /// (which blocks DNS rebinding) and writes must also pass [`Self::check_write`]. API reads
    /// (`api`) must not come from another site: `GET /api/compare` opens the review document in
    /// NATS, and a page elsewhere could otherwise trigger that through an image or link.
    pub fn check(&self, method: &Method, api: bool, headers: &HeaderMap) -> Result<()> {
        if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            return self.check_write(headers);
        }
        if !single_header_is(headers, header::HOST, &self.host) {
            return Err(host_rejected());
        }
        if api && !fetched_by_this_origin(headers) {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "cross_site_rejected",
                "API requests from other sites are rejected",
            ));
        }
        Ok(())
    }

    /// Host, the exact loopback `Origin` and the session CSRF token, which keeps other local web
    /// pages from writing through this port.
    pub fn check_write(&self, headers: &HeaderMap) -> Result<()> {
        if !single_header_is(headers, header::HOST, &self.host) {
            return Err(host_rejected());
        }
        let token_ok = headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|token| constant_eq(token, &self.csrf));
        if single_header_is(headers, header::ORIGIN, &self.origin) && token_ok {
            Ok(())
        } else {
            Err(Error::new(
                StatusCode::FORBIDDEN,
                "csrf_rejected",
                "request origin or CSRF token rejected",
            ))
        }
    }
}

/// Browsers send `Sec-Fetch-Site` on every request; `same-site` still covers other loopback
/// ports, so only this origin (or the user typing the URL, `none`) passes. Clients that send no
/// fetch metadata are not browsers acting for some page, and pass.
fn fetched_by_this_origin(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("sec-fetch-site").iter();
    match (values.next(), values.next()) {
        (None, _) => true,
        (Some(value), None) => matches!(value.as_bytes(), b"same-origin" | b"none"),
        (Some(_), Some(_)) => false,
    }
}

fn single_header_is(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    matches!(
        (values.next(), values.next()),
        (Some(value), None) if value.as_bytes() == expected.as_bytes()
    )
}

fn host_rejected() -> Error {
    Error::new(
        StatusCode::FORBIDDEN,
        "host_rejected",
        "request host does not match this local review instance",
    )
}

pub(super) fn token_unavailable() -> Error {
    Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "github_token_unavailable",
        "GitHub token unavailable; point HARNX_REVIEW_GITHUB_TOKEN_FILE at a readable personal access token file and restart harnx-review",
    )
}

async fn probe(github: &Github, token: Option<Secret>, timeout: Duration) -> Identity {
    let Some(token) = token else {
        return Identity::TokenUnavailable;
    };
    match tokio::time::timeout(timeout, github.browser_user(&token)).await {
        Ok(Ok(actor)) => Identity::Ready(actor),
        Ok(Err(error)) => {
            eprintln!(
                "harnx-review local mode: GitHub token check failed: {} {}: {}",
                error.status.as_u16(),
                error.code,
                error.message
            );
            Identity::Rejected
        }
        Err(_) => {
            eprintln!(
                "harnx-review local mode: GitHub token check timed out after {}s",
                timeout.as_secs()
            );
            Identity::Rejected
        }
    }
}

fn constant_eq(actual: &str, expected: &str) -> bool {
    use ring::hmac;
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"harnx-review-local-csrf-v1");
    let tag = hmac::sign(&key, expected.as_bytes());
    hmac::verify(&key, actual.as_bytes(), tag.as_ref()).is_ok()
}

#[async_trait]
impl AccessControl for LocalAccess {
    async fn browser_repository(
        &self,
        _: &HeaderMap,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<u64> {
        self.actor()?;
        Ok(self.github.authorize(repo, requested_ref).await?.id)
    }
}

#[async_trait]
impl ReviewAccess for LocalAccess {
    async fn browser_repository_id(
        &self,
        _: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        self.grant(repo_id, reference).await
    }
    async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        self.guard.check_write(headers)?;
        self.grant(repo_id, reference).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_is_left_out_of_the_expected_host_and_origin() {
        let guard = RequestGuard::new("127.0.0.1:80".parse().unwrap(), "t".into());
        assert_eq!(
            (guard.host.as_str(), guard.origin.as_str()),
            ("127.0.0.1", "http://127.0.0.1")
        );
        let guard = RequestGuard::new("[::1]:80".parse().unwrap(), "t".into());
        assert_eq!(
            (guard.host.as_str(), guard.origin.as_str()),
            ("[::1]", "http://[::1]")
        );
        let guard = RequestGuard::new("[::1]:8080".parse().unwrap(), "t".into());
        assert_eq!(
            (guard.host.as_str(), guard.origin.as_str()),
            ("[::1]:8080", "http://[::1]:8080")
        );
    }

    #[test]
    fn a_probe_that_never_reports_is_a_failed_check() {
        let (sender, identity) = watch::channel(Identity::Pending);
        assert!(matches!(current(&identity), Identity::Pending));
        drop(sender);
        assert!(matches!(current(&identity), Identity::Rejected));
    }

    /// The probe publishes and drops its sender between the two reads `current` makes. The
    /// published result must win over the closure.
    #[test]
    fn a_result_published_as_the_probe_exits_is_not_read_as_a_failure() {
        let (sender, identity) = watch::channel(Identity::Pending);
        let state = current_with(&identity, move || {
            sender.send_replace(Identity::Ready(BrowserActor {
                github_user_id: 1,
                login: "owner".into(),
            }));
        });
        assert!(matches!(state, Identity::Ready(_)));
        assert!(matches!(current(&identity), Identity::Ready(_)));
    }
}
