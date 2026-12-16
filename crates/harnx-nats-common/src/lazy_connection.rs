//! A NATS connection a tool server opens on its first call and then shares.
//!
//! Connecting is expensive: [`NatsEndpoint::connect`] builds a rustls config,
//! which loads the platform's root certificates even for a plaintext
//! `nats://` broker (see `apply_tls_options`). On macOS that reads the
//! keychain, so a toolset that connected on every call spent most of each
//! call there: the plans review-scale test took 7x longer on macOS than on
//! Linux, against about 3x for other tests.
//!
//! In NATS mode a tool server seeds this with its hosting client
//! ([`LazyNatsConnection::connected`]), so it never opens a second
//! connection. In `--mcp-stdio`/`--mcp-http` mode there's no hosting client,
//! and the first call connects from `HARNX_NATS_*`. Either way the client
//! then lives as long as the process: async-nats reconnects it after an
//! outage, but rotated TLS files or a changed token take effect only after a
//! restart. (Before this, MCP mode re-read them on every call.) Until a
//! connect succeeds, each attempt reads the environment afresh.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use tokio::sync::Mutex;

use crate::connect::{NatsConnection, NatsEndpoint};

/// A [`NatsConnection`] opened by the first [`Self::get`] and reused by every
/// later one. Clones share the connection.
///
/// One connect runs at a time. Callers that queued behind an attempt that
/// failed get its error instead of each starting their own: a connect from
/// the environment retries for up to 15 seconds, and running those one after
/// another would keep the last caller waiting for minutes. A failure isn't
/// remembered past that, so the next call tries again.
#[derive(Clone, Default)]
pub struct LazyNatsConnection {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    url: Option<String>,
    connection: OnceLock<NatsConnection>,
    /// Held while a connect runs; holds the latest failed attempt's error.
    attempt: Mutex<Option<FailedAttempt>>,
    /// Attempts that have finished, success or failure. The attempt holder
    /// bumps it after recording the outcome, so a caller that read the old
    /// count is sure to find the failure once it gets the lock.
    finished_attempts: AtomicU64,
}

struct FailedAttempt {
    number: u64,
    /// Shared with every caller that waited on this attempt. std implements
    /// `Error` for `Arc`, so each gets the original message and chain.
    error: Arc<dyn std::error::Error + Send + Sync>,
}

impl LazyNatsConnection {
    /// Connect with [`NatsEndpoint::from_env`], the way a standalone tool
    /// server receives its broker settings.
    pub fn from_env() -> Self {
        Self::default()
    }

    /// Connect to `url` with async-nats' default options and one replica,
    /// ignoring `HARNX_NATS_*`. Tests use this to point a toolset at their
    /// own broker.
    pub fn with_url(url: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Inner {
                url: Some(url.into()),
                ..Inner::default()
            }),
        }
    }

    /// Use a connection that is already open, such as the tool server's
    /// hosting client.
    pub fn connected(connection: NatsConnection) -> Self {
        Self {
            inner: Arc::new(Inner {
                connection: OnceLock::from(connection),
                ..Inner::default()
            }),
        }
    }

    /// The shared connection, connecting first if no call has yet.
    // The checks and the connect run under one lock hold, or a caller could
    // miss the attempt it waited on and start another.
    pub async fn get(&self) -> Result<&NatsConnection> {
        let inner = &*self.inner;
        if let Some(connection) = inner.connection.get() {
            return Ok(connection);
        }
        let finished_before = inner.finished_attempts.load(Ordering::SeqCst);
        // A cancelled holder releases the lock without recording anything,
        // and the next caller starts a fresh attempt.
        let mut failure = inner.attempt.lock().await;
        if let Some(connection) = inner.connection.get() {
            return Ok(connection);
        }
        if let Some(failed) = failure.as_ref().filter(|f| f.number > finished_before) {
            return Err(anyhow::Error::new(failed.error.clone()));
        }
        let outcome = inner.connect().await;
        let number = inner.finished_attempts.load(Ordering::SeqCst) + 1;
        let result = match outcome {
            Ok(connection) => {
                *failure = None;
                Ok(inner.connection.get_or_init(|| connection))
            }
            Err(error) => {
                let error: Arc<dyn std::error::Error + Send + Sync> =
                    Box::<dyn std::error::Error + Send + Sync>::from(error).into();
                *failure = Some(FailedAttempt {
                    number,
                    error: error.clone(),
                });
                Err(anyhow::Error::new(error))
            }
        };
        inner.finished_attempts.store(number, Ordering::SeqCst);
        result
    }
}

impl Inner {
    async fn connect(&self) -> Result<NatsConnection> {
        match &self.url {
            Some(url) => Ok(NatsConnection {
                client: async_nats::connect(url)
                    .await
                    .context("connect to NATS server")?,
                replicas: 1,
            }),
            None => {
                let endpoint = NatsEndpoint::from_env()?;
                Ok(NatsConnection {
                    client: endpoint.connect().await?,
                    replicas: endpoint.resolved_replicas(),
                })
            }
        }
    }
}
