//! Library surface of `harnx-mcp-remote`.
//!
//! By default the binary registers the remote server's tools directly on NATS
//! with one process-wide credential ([`shared_nats`]). `--mcp-stdio` selects
//! the stdio→Streamable-HTTP proxy (`server`, `transport`), and
//! `--credentials-key-file` selects native per-user NATS mode (`native`).
//! Passing `--oauth-token-url` enables OAuth 2.0
//! `client_credentials` authentication via [`client_credentials`]. `native`
//! hosts a [`harnx_toolset::Toolset`] with per-user encrypted credential
//! stores, connect pages, and per-user upstream clients and tool
//! registrations, and shares HTTP auth, TLS, and redaction helpers with
//! client-credentials mode.

mod challenge;
pub mod cli;
pub mod client_credentials;
pub mod client_handler;
#[cfg(test)]
mod fake_mrtr_upstream;
pub mod message_patches;
pub mod native;
pub mod server;
mod session_loss;
pub mod shared_nats;
pub mod transport;

pub(crate) use native::{authenticated_http, secret_redaction, upstream_auth::UpstreamAuth};
