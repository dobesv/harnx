//! All of this crate's integration tests, built as one binary. A separate
//! binary per file links the whole dependency graph again for each, which
//! dominated build time; nextest still runs every test in its own process.

mod common;

mod aggregate_server;
mod cancellation;
mod completion;
mod fencing;
mod filter_integration;
mod filter_unit;
mod journal_bucket;
mod journal_layout;
mod journal_listing;
mod name_unit;
mod nats_server;
mod new_message;
mod output_policy;
mod partial_result;
mod progress;
mod registration_handle;
mod replay;
mod reply_projection;
mod result_limits;
mod stale_replica;
mod tool_input_required;
