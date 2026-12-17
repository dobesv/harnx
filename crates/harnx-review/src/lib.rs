// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod auth;
pub mod cache;
pub mod config;
mod delivery;
pub mod diff;
pub mod error;
pub mod git;
pub mod github;
pub mod http;
pub mod local;
pub mod model;
pub mod reviews;
pub mod tools;

use std::sync::Arc;

use cache::Cache;
use config::ServiceConfig;
use git::Git;
use github::Github;
mod kv;
mod policy;

pub struct Service {
    pub github: Arc<Github>,
    pub git: Arc<Git>,
    pub cache: Arc<Cache>,
    /// Bounded memo of verified managed committed comparisons; see `service::memo`.
    committed: service::memo::CommittedMemo,
}

impl Service {
    pub async fn new(config: ServiceConfig, github: Arc<Github>) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, None).await
    }

    /// Like [`Self::new`] for the root of a live local-mode instance claim, which may be a managed
    /// instance directory. `config.cache_root` must be `claim.root()`; any other root gets the
    /// same checks as [`Self::new`]. The claim must stay alive until this returns.
    pub async fn new_claimed(
        config: ServiceConfig,
        github: Arc<Github>,
        claim: &cache::instances::InstanceClaim,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, Some(claim)).await
    }

    async fn open(
        config: ServiceConfig,
        github: Arc<Github>,
        claim: Option<&cache::instances::InstanceClaim>,
    ) -> anyhow::Result<Arc<Self>> {
        let git = Git::new(
            config.limits.clone(),
            config.askpass.clone(),
            github.is_fixture(),
        );
        let cache = Cache::open(config, github.clone(), git.clone(), claim).await?;
        Ok(Arc::new(Self {
            github,
            git,
            cache,
            committed: Default::default(),
        }))
    }
}

mod service {
    mod access;
    mod comparison;
    pub(crate) mod memo;
    mod refs;
    mod snapshot;
}
