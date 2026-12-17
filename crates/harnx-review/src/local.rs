// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local mode: one harnx-review process per harnx session, started as a tool server.
//!
//! The process binds a loopback port first (often `127.0.0.1:0`) and uses the bound address as
//! its public base. The browser acts as the GitHub user who owns the service token, so there is
//! no OAuth; the token is read once at startup and its owner is resolved in the background.
//! Reviews live in the session's NATS (from `HARNX_NATS_*`), so a later instance on another port
//! still finds them. [`LocalRuntime`] keeps the handles tool handlers need.

mod access;
mod routes;
mod settings;

pub use access::{Identity, LocalAccess, RequestGuard};
pub use settings::settings_from_cli;

use crate::{
    config::ServiceConfig,
    github::{read_token_file, Backend, Github},
    http::{self, AppState},
    plan_source::{NatsPlanSource, PlanSource},
    reviews::{
        api::{plan::PlanReviewState, ReviewAccess, ReviewState},
        ReviewPolicy, ReviewStore,
    },
    Service,
};
use anyhow::Context;
use harnx_nats_common::connect::NatsEndpoint;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;

/// How long the startup `GET /user` check may take before routes report a configuration error.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the git cache lives. Either way the root is shared: every local-mode process of this
/// OS user on it reuses the same clones, and a hosted owner of the root excludes them.
#[derive(Clone, Debug)]
pub enum CacheLocation {
    /// An operator-chosen root, used as-is.
    Root(PathBuf),
    /// The user's cache directory, or `--local-cache-base`; the root is `<dir>/harnx-review`.
    Shared(PathBuf),
}

impl CacheLocation {
    /// The OS user cache directory, or a per-user directory under the temp dir without one.
    pub fn default_shared() -> Self {
        Self::Shared(dirs::cache_dir().unwrap_or_else(user_temp_dir))
    }

    /// The cache root below a local-mode cache base.
    pub fn shared_root(base: &Path) -> PathBuf {
        base.join("harnx-review")
    }

    fn root(self) -> PathBuf {
        match self {
            Self::Root(root) => root,
            Self::Shared(base) => Self::shared_root(&base),
        }
    }
}

/// A temp directory only this user uses. On Unix the temp dir is usually shared `/tmp`, where
/// another user's private `harnx-review` would block startup, so the name carries the uid.
/// Windows already gives each user their own temp dir.
// qual:allow(unsafe) — geteuid, which has no preconditions.
fn user_temp_dir() -> PathBuf {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and does not mutate process state.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("harnx-review-{uid}"))
    }
    #[cfg(not(unix))]
    std::env::temp_dir()
}

pub struct LocalSettings {
    /// Must be a loopback address; port 0 picks a free port.
    pub addr: SocketAddr,
    pub token_file: Option<PathBuf>,
    /// `public_base` and `cache_root` are replaced from the bound address and `cache`.
    pub service: ServiceConfig,
    pub cache: CacheLocation,
    pub nats: NatsEndpoint,
    pub policy: ReviewPolicy,
    pub probe_timeout: Duration,
    /// Overrides the GitHub API endpoints (tests).
    pub endpoints: Option<crate::github::Endpoints>,
}

/// Everything a running local instance owns. PR 4's tool handlers reuse these handles.
pub struct LocalRuntime {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub access: Arc<LocalAccess>,
    pub nats: async_nats::Client,
    /// Plan content for plan reviews, read from the session's NATS plan stores.
    pub plans: Arc<dyn PlanSource>,
    pub addr: SocketAddr,
}

impl LocalRuntime {
    /// Binds the listener, opens the cache and review store, and starts the identity probe.
    /// A missing token does not fail startup: routes report it instead.
    pub async fn start(settings: LocalSettings) -> anyhow::Result<(Arc<Self>, TcpListener)> {
        anyhow::ensure!(
            settings.addr.ip().is_loopback(),
            "local mode only listens on loopback addresses"
        );
        let listener = TcpListener::bind(settings.addr)
            .await
            .context("bind review listener")?;
        let addr = listener.local_addr()?;
        let token = match &settings.token_file {
            Some(path) => read_token_file(path).await.ok(),
            None => None,
        };
        let backend = Backend::Pat(token.clone());
        let github = match settings.endpoints {
            Some(endpoints) => Github::with_endpoints(backend, endpoints)?,
            None => Github::new(backend)?,
        };
        let mut config = settings.service;
        config.public_base = format!("http://{addr}/").parse()?;
        let service = open_service(config, settings.cache, github.clone()).await?;
        let nats = settings
            .nats
            .connect()
            .await
            .map_err(|_| nats_connect_error())?;
        let js = async_nats::jetstream::new(nats.clone());
        let store =
            ReviewStore::open(&js, settings.nats.resolved_replicas(), settings.policy).await?;
        let access = LocalAccess::start(github, token, addr, settings.probe_timeout)?;
        let plans = Arc::new(NatsPlanSource::new(js));
        let runtime = Arc::new(Self {
            service,
            store,
            access,
            nats,
            plans,
            addr,
        });
        Ok((runtime, listener))
    }

    /// Content, review and session routes. OAuth and machine routes are not mounted.
    pub fn router(&self) -> axum::Router {
        let state = AppState::new(self.service.clone(), self.access.clone())
            .with_reviews(self.store.clone())
            .local();
        let reviews = ReviewState::from(self);
        let prefix = self.service.cache.config().prefix().to_owned();
        let plans = PlanReviewState::from(self);
        let app = http::router(state)
            .merge(reviews.router())
            .merge(plans.router());
        routes::protect(self.access.clone(), &prefix, app)
    }
}

/// Local browser routes: the token owner's access, with URLs rebased to this port.
impl From<&LocalRuntime> for ReviewState {
    fn from(runtime: &LocalRuntime) -> Self {
        Self {
            service: Arc::clone(&runtime.service),
            store: Arc::clone(&runtime.store),
            access: Arc::clone(&runtime.access) as Arc<dyn ReviewAccess>,
        }
    }
}

/// Local plan review routes: the same store and access as code reviews, plus the plan store.
impl From<&LocalRuntime> for PlanReviewState {
    fn from(runtime: &LocalRuntime) -> Self {
        Self {
            service: Arc::clone(&runtime.service),
            store: Arc::clone(&runtime.store),
            access: Arc::clone(&runtime.access),
            plans: Arc::clone(&runtime.plans),
        }
    }
}

async fn open_service(
    mut config: ServiceConfig,
    cache: CacheLocation,
    github: Arc<Github>,
) -> anyhow::Result<Arc<Service>> {
    config.cache_root = cache.root();
    Service::new_shared(config, github).await
}

/// `main` prints startup errors, and both the shared connect error and the client's own error
/// text can repeat `HARNX_NATS_URL`, whose userinfo may hold credentials. So the printed error
/// is fixed text naming the variables to check, never the URL or the underlying cause.
fn nats_connect_error() -> anyhow::Error {
    anyhow::anyhow!(
        "could not connect to NATS from HARNX_NATS_URL; check HARNX_NATS_URL, HARNX_NATS_TOKEN and HARNX_NATS_TLS_* and that the server is reachable"
    )
}

fn random_hex() -> crate::error::Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| crate::error::Error::internal())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn temp_fallback_is_per_user() {
        use std::os::unix::fs::MetadataExt;
        // A file this process creates is owned by its effective uid.
        let file = tempfile::NamedTempFile::new().unwrap();
        let uid = file.as_file().metadata().unwrap().uid();
        let dir = user_temp_dir();
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(
            dir.file_name().unwrap(),
            format!("harnx-review-{uid}").as_str()
        );
    }

    #[test]
    fn nats_connect_errors_name_the_variable_without_the_url() {
        let printed = format!("{:#}", nats_connect_error());
        assert!(printed.contains("HARNX_NATS_URL"), "{printed}");
        assert!(!printed.contains("://"), "{printed}");
    }
}
