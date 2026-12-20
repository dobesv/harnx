// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Context;
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    auth::{config::AuthConfig, Auth, AuthOptions},
    http::{self, AppState, DenyAccess},
    reviews::{api::ReviewApi, ReviewPolicy, ReviewStore},
    tools::{ReviewTools, ToolDeps},
    Service,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

const CACHE_SWEEP_SECONDS: u64 = 3600;
pub(super) struct ConfiguredHttp {
    pub router: axum::Router,
    pub reviews: Option<Arc<ReviewStore>>,
    pub tools: Option<(Arc<ReviewTools>, NatsConnection)>,
}
/// `--harnx-tools` and `--session-cluster` for a hosted deployment.
pub(super) struct ToolOptions {
    pub enabled: bool,
    pub session_cluster: Option<String>,
}
// qual:allow(iosp) reason: "only picks the authenticated, rejected or deny-all setup; each branch is one call"
pub(super) async fn configure(
    path: Option<PathBuf>,
    service: Arc<Service>,
    policy: ReviewPolicy,
    tools: ToolOptions,
) -> anyhow::Result<ConfiguredHttp> {
    match path {
        Some(path) => authenticated(path, service, policy, tools).await,
        None if tools.enabled => anyhow::bail!(
            "--harnx-tools (HARNX_REVIEW_HARNX_TOOLS) needs --auth-config, which serves them from the NATS server named by HARNX_NATS_*"
        ),
        None => Ok(ConfiguredHttp {
            router: http::router(AppState::new(service, Arc::new(DenyAccess))),
            reviews: None,
            tools: None,
        }),
    }
}
async fn authenticated(
    path: PathBuf,
    service: Arc<Service>,
    policy: ReviewPolicy,
    options: ToolOptions,
) -> anyhow::Result<ConfiguredHttp> {
    // The auth config first, so a config with the removed NATS keys gets its targeted error
    // even when `HARNX_NATS_URL` isn't set yet.
    let config = AuthConfig::load(&path).await?;
    let nats = harnx_review::nats::endpoint_from_env()
        .context("hosted mode (--auth-config) takes its NATS server from HARNX_NATS_*")?;
    let replicas = nats.resolved_replicas();
    let client = harnx_review::nats::connect(&nats).await?;
    let js = async_nats::jetstream::new(client.clone());
    let retention = policy.retention;
    let store = ReviewStore::open(&js, replicas, policy).await?;
    let tools = match options.enabled {
        true => {
            let tools = ReviewTools::open(ToolDeps {
                service: service.clone(),
                store: store.clone(),
                nats: client.clone(),
                replicas,
                retention,
                local: None,
                session_cluster: options.session_cluster,
                plans: None,
            })
            .await?;
            let connection = NatsConnection { client, replicas };
            Some((tools, connection))
        }
        false => None,
    };
    let auth = Auth::open(
        config,
        &js,
        service.github.clone(),
        service.cache.config().public_base.clone(),
        AuthOptions {
            replicas,
            ..Default::default()
        },
    )
    .await?;
    let api = ReviewApi {
        service,
        auth,
        store: store.clone(),
    };
    Ok(ConfiguredHttp {
        router: api.protected_router(),
        reviews: Some(store),
        tools,
    })
}
pub(super) fn maintenance(
    service: Arc<Service>,
    reviews: Option<Arc<ReviewStore>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(CACHE_SWEEP_SECONDS));
        loop {
            interval.tick().await;
            if service.cache.sweep().await.is_err() {
                eprintln!("harnx-review cache cleanup failed");
            }
            if let Some(store) = &reviews {
                if store.sweep().await.is_err() {
                    eprintln!("harnx-review annotation cleanup failed");
                }
            }
        }
    })
}
