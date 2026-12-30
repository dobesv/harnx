// SPDX-License-Identifier: MIT OR Apache-2.0

mod cache_capacity;
#[cfg(unix)]
mod cache_privacy;
mod cache_quota;
mod config;
mod edges;
mod file_store;
mod fixtures;
mod git_provenance;
#[path = "../support/github_objects.rs"]
mod github_objects;
mod head_inference;
mod installations;
mod kv_contract;
mod link;
mod local_config;
mod local_mode;
#[cfg(unix)]
mod permissive_paths;
mod preparing;
mod request_budget;
#[path = "../support/review_agent.rs"]
mod review_agent;
mod review_proof;
mod security_headers;
mod service;
#[cfg(unix)]
mod shared_cache;
#[cfg(unix)]
mod shared_cache_races;

mod nats_auth;
mod nats_reviews;
mod submissions;
