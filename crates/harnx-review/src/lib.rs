// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod access;
pub mod auth;
pub mod cache;
pub mod config;
mod delivery;
pub mod diff;
pub mod error;
pub mod git;
pub mod github;
pub mod http;
pub mod listener;
pub mod local;
pub mod model;
pub mod nats;
pub mod plan_source;
pub mod reviews;
pub mod runtime;
pub mod tools;
pub mod wait;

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
    /// Opens the clone cache at `config.cache_root`. Processes may share a root: repositories
    /// are coordinated by the per-repository locks in `cache/locks.rs`.
    pub async fn new(config: ServiceConfig, github: Arc<Github>) -> anyhow::Result<Arc<Self>> {
        let git = Git::new(
            config.limits.clone(),
            config.askpass.clone(),
            github.is_fixture(),
        );
        let cache = Cache::open(config, github.clone(), git.clone()).await?;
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
