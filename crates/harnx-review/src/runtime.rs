// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one startup pipeline both modes share.
//!
//! [`Runtime::start`] runs the steps in a fixed order: bind the review listener and derive the
//! public base, connect NATS, build the [`AccessMode`], then open the cache, review store and
//! plan source. [`Runtime::router`] mounts the same routes behind the same outer
//! [`Bounds`] layer in both modes; only the access mode differs.

use crate::{
    access::AccessMode,
    auth::{config::AuthConfig, Auth, AuthOptions},
    config::ServiceConfig,
    github::{read_token_file, Backend, Endpoints, Github},
    http::{self, AppState},
    listener::Bounds,
    local::LocalAccess,
    plan_source::{NatsPlanSource, PlanSource},
    reviews::{
        api::{plan::PlanReviewState, ReviewState},
        ReviewPolicy, ReviewStore,
    },
    Service,
};
use anyhow::{bail, Context};
use harnx_nats_common::connect::NatsEndpoint;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use url::Url;

mod cli;
pub use cli::settings_from_cli;

/// How long local mode's startup `GET /user` check may take before routes report a
/// configuration error.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Everything startup needs, parsed and checked before anything is bound or connected.
pub struct RuntimeSettings {
    /// Local mode needs a loopback address; port 0 picks a free port.
    pub addr: SocketAddr,
    /// The browser-facing base URL. Without one, the bound address is the base. Local mode
    /// always derives it.
    pub public_base: Option<Url>,
    /// Its `public_base` is replaced by the resolved base once the listener is bound.
    pub service: ServiceConfig,
    pub nats: NatsEndpoint,
    pub policy: ReviewPolicy,
    pub bounds: Bounds,
    /// Overrides the GitHub API endpoints (tests).
    pub endpoints: Option<Endpoints>,
    pub mode: ModeSettings,
}

pub enum ModeSettings {
    Local {
        token_file: Option<PathBuf>,
        probe_timeout: Duration,
    },
    OAuth(Box<OAuthSettings>),
}

pub struct OAuthSettings {
    pub config: AuthConfig,
    pub backend: Backend,
    pub options: AuthOptions,
}

/// A running instance's handles, shared by the HTTP routes and the `reviews` tools.
pub struct Runtime {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub access: AccessMode,
    pub nats: async_nats::Client,
    pub replicas: usize,
    /// Plan content for plan reviews, read from the NATS plan stores.
    pub plans: Arc<dyn PlanSource>,
    pub addr: SocketAddr,
    pub bounds: Bounds,
}

impl Runtime {
    /// Binds the listener, connects NATS, builds the access mode and opens the stores. In local
    /// mode a missing token does not fail startup: routes and tools report it instead.
    pub async fn start(settings: RuntimeSettings) -> anyhow::Result<(Arc<Self>, TcpListener)> {
        let RuntimeSettings {
            addr,
            public_base,
            mut service,
            nats,
            policy,
            bounds,
            endpoints,
            mode,
        } = settings;
        check_mode(&mode, addr, public_base.is_some())?;
        let (listener, addr) = bind(addr).await?;
        service.public_base = resolve_public_base(public_base, addr)?;
        service.validate()?;
        let client = crate::nats::connect(&nats).await?;
        let js = async_nats::jetstream::new(client.clone());
        let opening = Opening {
            js: &js,
            replicas: nats.resolved_replicas(),
            addr,
            endpoints,
            public_base: &service.public_base,
        };
        let replicas = opening.replicas;
        let (access, github) = open_access(mode, opening).await?;
        let runtime = Arc::new(Self {
            service: Service::new(service, github).await?,
            store: ReviewStore::open(&js, replicas, policy).await?,
            access,
            nats: client,
            replicas,
            plans: Arc::new(NatsPlanSource::new(js)),
            addr,
            bounds,
        });
        Ok((runtime, listener))
    }

    /// Every route this instance serves, behind the access mode's auth layer and the outer
    /// bounds layer. Plan reviews are mounted in local mode only.
    pub fn router(&self) -> axum::Router {
        router(
            self.service.clone(),
            self.store.clone(),
            self.access.clone(),
            self.active_plans(),
            &self.bounds,
        )
    }

    /// The plan source both the plan HTTP routes and the `reviews` tools use, or `None` when
    /// plan review is off: plan reviews are local-only for now.
    pub fn active_plans(&self) -> Option<Arc<dyn PlanSource>> {
        self.access.local().map(|_| self.plans.clone())
    }
}

/// Local mode listens on loopback only and derives its public base from the bound address.
fn check_mode(mode: &ModeSettings, addr: SocketAddr, public_base: bool) -> anyhow::Result<()> {
    let local = matches!(mode, ModeSettings::Local { .. });
    anyhow::ensure!(
        !local || addr.ip().is_loopback(),
        "local mode only listens on loopback addresses"
    );
    anyhow::ensure!(
        !local || !public_base,
        "local mode derives its public base from the bound address"
    );
    Ok(())
}

async fn bind(addr: SocketAddr) -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind review listener on {addr}"))?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

/// What either access mode needs while it opens.
struct Opening<'a> {
    js: &'a async_nats::jetstream::Context,
    replicas: usize,
    addr: SocketAddr,
    endpoints: Option<Endpoints>,
    public_base: &'a Url,
}

impl Opening<'_> {
    fn github(&self, backend: Backend) -> anyhow::Result<Arc<Github>> {
        Github::with_endpoints(backend, self.endpoints.clone().unwrap_or_default())
    }
}

async fn open_access(
    mode: ModeSettings,
    opening: Opening<'_>,
) -> anyhow::Result<(AccessMode, Arc<Github>)> {
    match mode {
        ModeSettings::Local {
            token_file,
            probe_timeout,
        } => open_local(token_file, probe_timeout, opening).await,
        ModeSettings::OAuth(settings) => open_oauth(*settings, opening).await,
    }
}

async fn open_local(
    token_file: Option<PathBuf>,
    probe_timeout: Duration,
    opening: Opening<'_>,
) -> anyhow::Result<(AccessMode, Arc<Github>)> {
    let token = read_optional_token(token_file).await;
    let github = opening.github(Backend::Pat(token.clone()))?;
    let access = LocalAccess::start(github.clone(), token, opening.addr, probe_timeout)?;
    Ok((AccessMode::Local(access), github))
}

async fn read_optional_token(path: Option<PathBuf>) -> Option<crate::github::Secret> {
    read_token_file(&path?).await.ok()
}

async fn open_oauth(
    settings: OAuthSettings,
    opening: Opening<'_>,
) -> anyhow::Result<(AccessMode, Arc<Github>)> {
    let OAuthSettings {
        config,
        backend,
        options,
    } = settings;
    let github = opening.github(backend)?;
    let options = AuthOptions {
        replicas: opening.replicas,
        ..options
    };
    let public_base = opening.public_base.clone();
    let auth = Auth::open(config, opening.js, github.clone(), public_base, options).await?;
    Ok((AccessMode::OAuth(auth), github))
}

/// The routes one instance serves: content, reviews and (when `plans` is given) plan reviews,
/// behind `access`'s auth layer and the outer `bounds` layer.
pub fn router(
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    access: AccessMode,
    plans: Option<Arc<dyn PlanSource>>,
    bounds: &Bounds,
) -> axum::Router {
    let prefix = service.cache.config().prefix().to_owned();
    let state = AppState::new(service.clone(), Arc::new(access.clone()))
        .with_reviews(store.clone())
        .local_if(!access.auth_required());
    let reviews = ReviewState::new(service.clone(), store.clone(), access.clone());
    let plans = plan_routes(service, store, plans);
    let app = http::router(state).merge(reviews.router()).merge(plans);
    bounds.wrap(access.protect(&prefix, app))
}

/// Plan review routes, or none without a plan source.
fn plan_routes(
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    plans: Option<Arc<dyn PlanSource>>,
) -> axum::Router {
    plans.map_or_else(axum::Router::new, |plans| {
        PlanReviewState {
            service,
            store,
            plans,
        }
        .router()
    })
}

/// `--public-base` when given, else the bound address. A wildcard or non-loopback bind has no
/// usable browser URL of its own, so it needs `--public-base`.
fn resolve_public_base(configured: Option<Url>, addr: SocketAddr) -> anyhow::Result<Url> {
    if let Some(base) = configured {
        return Ok(base);
    }
    if !addr.ip().is_loopback() {
        bail!(
            "listening on {addr} needs --public-base (HARNX_REVIEW_PUBLIC_BASE): the bound address is not a browser URL"
        );
    }
    Ok(format!("http://{addr}/").parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_base_defaults_to_a_loopback_bind_only() {
        let loopback: SocketAddr = "127.0.0.1:4100".parse().unwrap();
        assert_eq!(
            resolve_public_base(None, loopback).unwrap().as_str(),
            "http://127.0.0.1:4100/"
        );
        let wildcard: SocketAddr = "0.0.0.0:8086".parse().unwrap();
        let error = resolve_public_base(None, wildcard).unwrap_err();
        assert!(error.to_string().contains("--public-base"), "{error}");
        let base: Url = "https://review.example/r/".parse().unwrap();
        assert_eq!(
            resolve_public_base(Some(base.clone()), wildcard).unwrap(),
            base
        );
    }

    #[test]
    fn every_derived_loopback_base_is_a_valid_public_base() {
        for addr in [
            "127.0.0.1:4100",
            "127.0.0.2:4100",
            "127.255.0.9:80",
            "[::1]:4100",
        ] {
            let base = resolve_public_base(None, addr.parse().unwrap()).unwrap();
            crate::config::validate_public_base(&base)
                .unwrap_or_else(|error| panic!("{base} derived from {addr}: {error}"));
        }
        for plain in [
            "http://128.0.0.1/",
            "http://localhost.example/",
            "http://[::2]/",
        ] {
            assert!(crate::config::validate_public_base(&plain.parse().unwrap()).is_err());
        }
    }
}
