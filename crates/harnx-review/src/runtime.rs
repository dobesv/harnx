// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one startup pipeline both modes share.
//!
//! [`Runtime::start`] runs the steps in a fixed order: bind the review listener and derive the
//! public base, bind the attachment listener, connect NATS or open the store directory, build the
//! [`AccessMode`], then open the cache, review store and plan source. [`Runtime::router`] mounts
//! the same routes behind the same outer [`Bounds`] layer in both modes; only the access mode
//! differs.
//!
//! Plan attachments get their own listener and origin ([`Runtime::attachment_router`]): local
//! mode binds a second port on the review address, OAuth mode binds `--attachment-addr` for
//! `--attachment-base`, or serves no attachments without one.

use crate::{
    access::AccessMode,
    auth::{config::AuthConfig, Auth, AuthOptions},
    config::ServiceConfig,
    github::{read_token_file, Backend, Endpoints, Github},
    http::{self, AppState},
    listener::Bounds,
    local::LocalAccess,
    plan_source::{FilePlans, PlanRoots, PlanSource},
    reviews::{
        api::{
            plan::{attachment::AttachmentState, PlanAccess, PlanReviewState},
            ReviewState,
        },
        bucket::files::FileStore,
        ReviewPolicy, ReviewStore,
    },
    tools::HttpListener,
    Service,
};
use anyhow::{bail, Context};
use harnx_nats_common::connect::NatsEndpoint;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use url::Url;

mod attachments;
mod backing;
mod cli;
mod standalone;
use attachments::{bind_attachments, check_mode, BoundAttachments};
pub use attachments::{AttachmentServing, AttachmentSettings};
use backing::Backing;
pub use cli::settings_from_cli;

/// How long local mode's startup `GET /user` check may take before routes report a
/// configuration error.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why OAuth mode can't use the file store.
const SINGLE_USER_STORE: &str = "the file store is single-user: remove --auth-config or use --store nats (HARNX_REVIEW_AUTH_CONFIG, HARNX_REVIEW_STORE)";

/// Everything startup needs, parsed and checked before anything is bound or connected.
pub struct RuntimeSettings {
    /// Local mode needs a loopback address; port 0 picks a free port.
    pub addr: SocketAddr,
    /// The browser-facing base URL. Without one, the bound address is the base. Local mode
    /// always derives it.
    pub public_base: Option<Url>,
    /// Its `public_base` is replaced by the resolved base once the listener is bound.
    pub service: ServiceConfig,
    pub store: StoreSettings,
    pub policy: ReviewPolicy,
    pub bounds: Bounds,
    /// Overrides the GitHub API endpoints (tests).
    pub endpoints: Option<Endpoints>,
    pub mode: ModeSettings,
    pub attachments: AttachmentSettings,
}

/// Where reviews and viewed state are kept.
pub enum StoreSettings {
    Nats(NatsEndpoint),
    /// A directory on this host, local mode only.
    Files {
        dir: PathBuf,
        /// The directories plan files may come from.
        plan_roots: PlanRoots,
    },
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
    /// `None` with the file store.
    pub nats: Option<async_nats::Client>,
    /// The directory reviews are kept in, when they are not in NATS.
    pub file_store: Option<Arc<FileStore>>,
    /// JetStream replicas for buckets this instance creates; 1 with the file store.
    pub replicas: usize,
    /// Plan content for plan reviews.
    pub plans: Arc<dyn PlanSource>,
    /// Registers plans held in local files; `None` with the NATS store.
    pub file_plans: Option<Arc<FilePlans>>,
    /// The directories those plans' files may come from.
    pub plan_roots: Option<PlanRoots>,
    /// Plan review tokens and attachment links.
    pub plan_access: Arc<PlanAccess>,
    pub addr: SocketAddr,
    pub bounds: Bounds,
    /// The attachment listener's address and `Host` check, when attachments are served.
    pub attachments: Option<AttachmentServing>,
}

/// The listeners [`Runtime::start`] bound, for [`Runtime::servers`].
pub struct Listeners {
    pub review: TcpListener,
    pub attachments: Option<TcpListener>,
}

impl Runtime {
    /// Binds the listener, connects NATS or opens the store directory, builds the access mode and
    /// opens the stores. In local mode a missing token does not fail startup: routes and tools
    /// report it instead.
    pub async fn start(settings: RuntimeSettings) -> anyhow::Result<(Arc<Self>, Listeners)> {
        let RuntimeSettings {
            addr,
            public_base,
            mut service,
            store,
            policy,
            bounds,
            endpoints,
            mode,
            attachments,
        } = settings;
        let local = matches!(mode, ModeSettings::Local { .. });
        check_mode(local, addr, public_base.is_some(), &attachments)?;
        anyhow::ensure!(
            local || matches!(store, StoreSettings::Nats(_)),
            SINGLE_USER_STORE
        );
        let (listener, addr) = bind(addr, "review").await?;
        service.public_base = resolve_public_base(public_base, addr)?;
        service.validate()?;
        let bound = bind_attachments(local, attachments, addr, &service.public_base).await?;
        let backing = Backing::open(store, &policy).await?;
        let opening = Opening {
            backing: &backing,
            addr,
            endpoints,
            public_base: &service.public_base,
        };
        let (access, github) = open_access(mode, opening).await?;
        let plans = backing.plans(service.limits.max_file_bytes)?;
        let (plan_access, attachments, attachment_listener) = BoundAttachments::split(bound);
        let runtime = Arc::new(Self {
            service: Service::new(service, github).await?,
            store: backing.reviews(policy).await?,
            access,
            nats: backing.client(),
            file_store: backing.files(),
            replicas: backing.replicas(),
            plans: plans.source,
            file_plans: plans.files,
            plan_roots: backing.plan_roots(),
            plan_access: Arc::new(plan_access),
            addr,
            bounds,
            attachments,
        });
        let listeners = Listeners {
            review: listener,
            attachments: attachment_listener,
        };
        Ok((runtime, listeners))
    }

    /// Every review route this instance serves, behind the access mode's auth layer and the
    /// outer bounds layer.
    pub fn router(&self) -> axum::Router {
        router(
            self.service.clone(),
            self.store.clone(),
            self.access.clone(),
            PlanRoutes {
                source: self.plans.clone(),
                access: self.plan_access.clone(),
            },
            &self.bounds,
        )
    }

    /// The attachment listener's routes, when attachments are served.
    pub fn attachment_router(&self) -> Option<axum::Router> {
        let serving = self.attachments.as_ref()?;
        serving.router(AttachmentState {
            store: self.store.clone(),
            plans: self.plans.clone(),
            base_path: self.plan_access.attachment_base_path()?,
        })
    }

    /// Each bound listener with the routes it serves, for
    /// [`crate::tools::serve_with_http`].
    pub fn servers(&self, listeners: Listeners) -> Vec<HttpListener> {
        let mut servers = vec![HttpListener {
            name: "review",
            listener: listeners.review,
            router: self.router(),
        }];
        if let (Some(listener), Some(router)) = (listeners.attachments, self.attachment_router()) {
            servers.push(HttpListener {
                name: "attachment",
                listener,
                router,
            });
        }
        servers
    }
}

async fn bind(addr: SocketAddr, what: &str) -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {what} listener on {addr}"))?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

/// Checks once, in the background, that this service can read the plan stores, and warns when
/// it can't. A missing store is normal before the first plan; startup never waits for this and
/// never creates a store.
async fn probe_plan_stores(js: async_nats::jetstream::Context) {
    let plans = harnx_blob_store::optional_plans_bucket(&js)
        .await
        .err()
        .map(|error| format!("{error:#}"));
    let attachments = harnx_blob_store::optional_attachments_bucket(&js)
        .await
        .err()
        .map(|error| format!("{error:#}"));
    if let Some(warning) = plan_store_warning(plans, attachments) {
        eprintln!("{warning}");
    }
}

/// The warning for plan stores this service couldn't read, naming each with the error NATS
/// returned. The cause matters: a permission error, a timeout and a JetStream outage need
/// different fixes. NATS errors name the bucket and the failure, never the server or its
/// credentials.
fn plan_store_warning(plans: Option<String>, attachments: Option<String>) -> Option<String> {
    let unreadable = [("harnx_plans", plans), ("harnx_attachments", attachments)]
        .into_iter()
        .filter_map(|(name, error)| error.map(|error| format!("{name} ({error})")))
        .collect::<Vec<_>>();
    (!unreadable.is_empty()).then(|| {
        format!(
            "harnx-review can't read the {} NATS store{}: plan reviews will fail until it can",
            unreadable.join(" and "),
            if unreadable.len() > 1 { "s" } else { "" }
        )
    })
}

/// What either access mode needs while it opens.
struct Opening<'a> {
    backing: &'a Backing,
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
    // `Runtime::start` refuses this pair before it opens anything.
    let Backing::Nats { js, replicas, .. } = opening.backing else {
        bail!(SINGLE_USER_STORE);
    };
    let github = opening.github(backend)?;
    let options = AuthOptions {
        replicas: *replicas,
        ..options
    };
    let public_base = opening.public_base.clone();
    let auth = Auth::open(config, js, github.clone(), public_base, options).await?;
    Ok((AccessMode::OAuth(auth), github))
}

/// What the plan review routes read: plan content and the token and attachment-link rules.
pub struct PlanRoutes {
    pub source: Arc<dyn PlanSource>,
    pub access: Arc<PlanAccess>,
}

/// The routes one instance serves: content, reviews and plan reviews, behind `access`'s auth
/// layer and the outer `bounds` layer.
pub fn router(
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    access: AccessMode,
    plans: PlanRoutes,
    bounds: &Bounds,
) -> axum::Router {
    let prefix = service.cache.config().prefix().to_owned();
    let state =
        AppState::new(service.clone(), Arc::new(access.clone())).with_reviews(store.clone());
    let reviews = ReviewState::new(service.clone(), store.clone(), access.clone());
    let plans = PlanReviewState {
        service,
        store,
        plans: plans.source,
        access: plans.access,
    }
    .router();
    let app = http::router(state).merge(reviews.router()).merge(plans);
    bounds.wrap(access.protect(&prefix, app))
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
    fn plan_store_warning_names_each_unreadable_store() {
        assert_eq!(plan_store_warning(None, None), None);
        let one = plan_store_warning(Some("permissions violation".into()), None).unwrap();
        assert!(
            one.contains("harnx_plans (permissions violation) NATS store:"),
            "{one}"
        );
        let both =
            plan_store_warning(Some("timed out".into()), Some("no responders".into())).unwrap();
        assert!(
            both.contains(
                "harnx_plans (timed out) and harnx_attachments (no responders) NATS stores"
            ),
            "{both}"
        );
    }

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
