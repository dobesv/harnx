// SPDX-License-Identifier: MIT OR Apache-2.0

//! The watcher's GitHub reads (REST only, never `/graphql`): every request is a
//! conditional `GET` through the configured API base, with redirects refused.

mod cache;
mod fetch;
mod lists;
mod model;
mod read;

pub use cache::Tick;
pub use fetch::{head_filter, FetchOutcome, Fetched, Fetcher, LookupOutcome, OpenPull, RepoName};
pub use model::*;
pub use read::LIST_BODY_CAP_BYTES;

use super::ratelimit::RateLimitPolicy;
use harnx_github::{ApiBase, ClientOptions};
use std::sync::Arc;

const USER_AGENT: &str = concat!("harnx-github-pr-tools/", env!("CARGO_PKG_VERSION"));

/// Client options for the watcher: `api` as the base for every request (including App
/// installation lookups and token mints), redirects refused, and `policy` pacing every
/// request.
pub fn watch_client_options(api: ApiBase, policy: Arc<RateLimitPolicy>) -> ClientOptions {
    ClientOptions {
        api,
        user_agent: USER_AGENT.to_owned(),
        follow_redirects: false,
        policy,
        ..ClientOptions::default()
    }
}
