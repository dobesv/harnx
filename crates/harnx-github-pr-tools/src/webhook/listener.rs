// SPDX-License-Identifier: MIT OR Apache-2.0

//! Starting the receiver: check its settings, bind its address, then serve until
//! shutdown. Every replica runs one, leader or not; all of them write to the shared
//! watch bucket.

use super::http::{router, WebhookState};
use crate::{
    config::{webhook_settle, ENV_WEBHOOK_ADDR, ENV_WEBHOOK_SECRET},
    watch::Clock,
};
use anyhow::{bail, Context, Result};
use chrono::Duration;
use harnx_blob_store::pr_watches::PrWatches;
use std::{net::SocketAddr, sync::Arc};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// The receiver's secret and settle delay.
pub struct WebhookSettings {
    pub secret: Vec<u8>,
    pub settle: Duration,
}

impl WebhookSettings {
    /// Read them with `env`. Refuses to run a receiver without a secret, or without
    /// GitHub credentials, since no poller would act on its marks.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>, has_credentials: bool) -> Result<Self> {
        let Some(secret) = env(ENV_WEBHOOK_SECRET).filter(|secret| !secret.trim().is_empty())
        else {
            bail!(
                "--webhook-addr / {ENV_WEBHOOK_ADDR} is set but {ENV_WEBHOOK_SECRET} is empty or \
                 unset; the webhook receiver never runs without a secret"
            );
        };
        if !has_credentials {
            bail!(
                "--webhook-addr / {ENV_WEBHOOK_ADDR} is set but no GitHub credentials are \
                 configured; webhooks only wake the poller, which needs them"
            );
        }
        Ok(Self {
            secret: secret.into_bytes(),
            settle: webhook_settle(env)?,
        })
    }
}

/// A receiver whose address is bound.
pub struct BoundWebhook {
    listener: TcpListener,
    settings: WebhookSettings,
}

impl BoundWebhook {
    /// Bind `addr`, a full `HOST:PORT`.
    pub async fn bind(addr: &str, settings: WebhookSettings) -> Result<Self> {
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("bind the GitHub webhook receiver to {addr}"))?;
        Ok(Self { listener, settings })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Serve on a detached task until `shutdown`. Requests still running when the
    /// process exits may be cut off; GitHub records the failed delivery and polling
    /// covers it.
    pub fn spawn(self, watches: PrWatches, clock: Arc<dyn Clock>, shutdown: CancellationToken) {
        let WebhookSettings { secret, settle } = self.settings;
        let app = router(WebhookState {
            watches,
            clock,
            secret,
            settle,
        });
        tokio::spawn(serve(self.listener, app, shutdown));
    }
}

async fn serve(listener: TcpListener, app: axum::Router, shutdown: CancellationToken) {
    let served = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await;
    if let Err(error) = served {
        log::error!("github_pr: webhook receiver stopped: {error}");
    }
}
