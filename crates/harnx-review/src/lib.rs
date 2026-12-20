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
pub mod nats;
pub mod plan_source;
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
    /// Hosted mode: this process owns the cache root alone.
    pub async fn new(config: ServiceConfig, github: Arc<Github>) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, cache::Ownership::Exclusive).await
    }

    /// Local mode: the cache root is shared with this user's other local-mode processes.
    pub async fn new_shared(
        config: ServiceConfig,
        github: Arc<Github>,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open(config, github, cache::Ownership::Shared).await
    }

    pub async fn open(
        config: ServiceConfig,
        github: Arc<Github>,
        ownership: cache::Ownership,
    ) -> anyhow::Result<Arc<Self>> {
        let git = Git::new(
            config.limits.clone(),
            config.askpass.clone(),
            github.is_fixture(),
        );
        let cache = Cache::open(config, github.clone(), git.clone(), ownership).await?;
        Ok(Self::assemble(github, git, cache))
    }

    fn assemble(github: Arc<Github>, git: Arc<Git>, cache: Arc<Cache>) -> Arc<Self> {
        Arc::new(Self {
            github,
            git,
            cache,
            committed: Default::default(),
        })
    }
}

mod service {
    mod access;
    mod comparison;
    mod link;
    pub(crate) mod memo;
    mod refs;
    mod snapshot;
}
