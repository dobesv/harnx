//! All of this crate's integration tests, built as one binary. A separate
//! binary per file links the whole dependency graph again for each, which
//! dominated build time; nextest still runs every test in its own process.

mod bridge_roundtrip;
mod direct_call;
mod message_patches;
mod sigterm_shutdown;
mod warnings;

mod result_limits;
mod server_result_limits;
