// SPDX-License-Identifier: MIT OR Apache-2.0

use harnx_review::{
    auth::{config::AuthConfig, Auth},
    http::{self, AppState, DenyAccess},
    reviews::{api::ReviewApi, ReviewPolicy, ReviewStore},
    Service,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

const CACHE_SWEEP_SECONDS: u64 = 3600;
pub(super) struct ConfiguredHttp {
    pub router: axum::Router,
    pub reviews: Option<Arc<ReviewStore>>,
}
pub(super) async fn configure(
    path: Option<PathBuf>,
    service: Arc<Service>,
    policy: ReviewPolicy,
) -> anyhow::Result<ConfiguredHttp> {
    match path {
        Some(path) => authenticated(path, service, policy).await,
        None => Ok(ConfiguredHttp {
            router: http::router(AppState::new(service, Arc::new(DenyAccess))),
            reviews: None,
        }),
    }
}
async fn authenticated(
    path: PathBuf,
    service: Arc<Service>,
    policy: ReviewPolicy,
) -> anyhow::Result<ConfiguredHttp> {
    let mut config = AuthConfig::load(&path).await?;
    let js = async_nats::jetstream::new(Auth::storage_connection(&mut config).await?);
    let store = ReviewStore::open(&js, config.nats_replicas, policy).await?;
    let auth = Auth::open(
        config,
        &js,
        service.github.clone(),
        service.cache.config().public_base.clone(),
        Default::default(),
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
