//! All of this crate's integration tests, built as one binary. A separate
//! binary per file links the whole dependency graph again for each, which
//! dominated build time; nextest still runs every test in its own process.

mod connect_options;
mod lazy_connection;
mod nats_leader_reads;
mod nats_login;
mod nats_websocket;
mod registry_ttl;
