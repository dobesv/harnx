// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser authorization in local mode: the browser acts as the GitHub user who owns the
//! service token, so there is no OAuth session. Requests must still name this instance's exact
//! loopback host, and mutations need its origin and per-process CSRF token.

use crate::{
    auth::{AuthorizedRepository, BrowserActor, BrowserGrant, VerifiedBrowser},
    config::default_github_token_file,
    error::{Error, Result},
    github::{Github, Secret},
    listener::{single_header_is, HostCheck},
    model::{RepoName, Repository},
};
use axum::http::{header, HeaderMap, Method, StatusCode};
use chrono::Utc;
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};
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
    host: HostCheck,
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
                "GitHub did not accept the token from HARNX_REVIEW_GITHUB_TOKEN_FILE, or from harnx-review/github-token in the user config directory if that is not set; replace it and restart harnx-review",
            )),
        }
    }

    /// The local auth layer's check for one request, run once before routing: the
    /// [`RequestGuard`] for every request, then the token owner for `protected` routes.
    pub(crate) fn check_request(
        &self,
        method: &Method,
        api: bool,
        protected: bool,
        headers: &HeaderMap,
    ) -> Result<Option<VerifiedBrowser>> {
        self.guard.check(method, api, headers)?;
        if !protected {
            return Ok(None);
        }
        Ok(Some(VerifiedBrowser::local(self.actor()?)))
    }

    /// The token owner reads `name`: the backend probe is the user's own, so its result is
    /// the request's proof and the service doesn't repeat it.
    pub(crate) async fn repository(
        &self,
        name: &RepoName,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let actor = self.actor()?;
        let repository = self.github.authorize(name, reference).await?;
        Ok(grant(actor, repository, reference))
    }

    /// [`Self::repository`] by immutable id, for retained reviews and event streams.
    pub(crate) async fn repository_id(
        &self,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let actor = self.actor()?;
        let repository = self
            .github
            .authorize_id_with_token(repo_id, reference, None)
            .await?;
        Ok(grant(actor, repository, reference))
    }
}

fn grant(actor: BrowserActor, repository: Repository, reference: Option<&str>) -> BrowserGrant {
    BrowserGrant {
        actor,
        authorized: Some(AuthorizedRepository::new(repository.clone(), reference)),
        repository,
        expires_at: Utc::now() + chrono::Duration::seconds(GRANT_SECONDS),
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
    fn new(addr: std::net::SocketAddr, csrf: String) -> Self {
        Self {
            host: HostCheck::new(addr),
            csrf,
        }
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
        self.host.check(headers)?;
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
    fn check_write(&self, headers: &HeaderMap) -> Result<()> {
        self.host.check(headers)?;
        // Exactly one token header, as OAuth mode requires.
        let mut tokens = headers.get_all("x-csrf-token").iter();
        let token_ok = match (tokens.next(), tokens.next()) {
            (Some(token), None) => token
                .to_str()
                .is_ok_and(|token| constant_eq(token, &self.csrf)),
            _ => false,
        };
        if single_header_is(headers, header::ORIGIN, self.host.origin()) && token_ok {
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

/// The same for the life of the process, since [`Error`] only takes fixed messages.
static TOKEN_UNAVAILABLE: LazyLock<String> = LazyLock::new(|| {
    let default = default_github_token_file()
        .map(|path| {
            format!(
                ", or leave it unset and put the token in {}",
                path.display()
            )
        })
        .unwrap_or_default();
    format!("GitHub token unavailable; point HARNX_REVIEW_GITHUB_TOKEN_FILE at a readable personal access token file{default}, then restart harnx-review")
});

pub(super) fn token_unavailable() -> Error {
    Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "github_token_unavailable",
        &TOKEN_UNAVAILABLE,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_need_this_origin_and_the_csrf_token() {
        let guard = RequestGuard::new("[::1]:8080".parse().unwrap(), "t".into());
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "[::1]:8080".parse().unwrap());
        assert!(guard.check(&Method::GET, true, &headers).is_ok());
        assert_eq!(
            guard.check(&Method::POST, true, &headers).unwrap_err().code,
            "csrf_rejected"
        );
        headers.insert(header::ORIGIN, "http://[::1]:8080".parse().unwrap());
        headers.insert("x-csrf-token", "t".parse().unwrap());
        assert!(guard.check(&Method::POST, true, &headers).is_ok());
        // A second token header is refused even when one of them is right.
        headers.append("x-csrf-token", "t".parse().unwrap());
        assert_eq!(
            guard.check(&Method::POST, true, &headers).unwrap_err().code,
            "csrf_rejected"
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
