// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whatever hosts the calling agent session: who is calling, how a submit reaches them, and
//! whether their session still exists.

use super::caller::Caller;
use crate::{
    error::{Error, Result},
    reviews::registrations::Route,
};
use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use harnx_session_delivery::{capture_route, DeliveryRoute, RouteError};
use harnx_toolset::{ToolInvocationContext, ToolInvokeError};

const MAX_ID_BYTES: usize = 128;

/// What the review tools need from whatever hosts the calling agent session.
#[async_trait]
pub(crate) trait SessionHost: Send + Sync {
    /// The session a call acts for.
    fn caller(
        &self,
        context: &ToolInvocationContext,
    ) -> std::result::Result<Caller, ToolInvokeError>;

    /// The cluster and route a registration row records for `caller`.
    async fn route(&self, caller: &Caller) -> Result<(String, Route)>;

    /// When the session stored under `storage_key` was created, or `None` if it is gone.
    async fn incarnation(&self, storage_key: &str) -> Result<Option<DateTime<Utc>>>;

    /// The machine author name of `caller`'s replies.
    fn principal(&self, caller: &Caller) -> String;
}

/// harnx sessions: the caller the worker attests, routes from worker leases.
pub(crate) struct HarnxHost {
    js: async_nats::jetstream::Context,
    session_cluster: Option<String>,
}

impl HarnxHost {
    /// `session_cluster` is the cluster recorded for sessions held by cluster workers.
    pub(crate) fn new(js: async_nats::jetstream::Context, session_cluster: Option<String>) -> Self {
        Self {
            js,
            // A blank HARNX_REVIEW_SESSION_CLUSTER means unset, not a cluster named "".
            session_cluster: session_cluster.filter(|cluster| !cluster.trim().is_empty()),
        }
    }
}

#[async_trait]
impl SessionHost for HarnxHost {
    /// The session the worker attested for this call.
    fn caller(
        &self,
        context: &ToolInvocationContext,
    ) -> std::result::Result<Caller, ToolInvokeError> {
        let unattested = || {
            ToolInvokeError::Recoverable(
                "session_unattested: reviews tools need the calling harnx session; call them from a harnx agent turn".into(),
            )
        };
        let storage_key = context
            .invoking_session_id
            .clone()
            .filter(|key| {
                !key.is_empty()
                    && key.len() <= MAX_ID_BYTES
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .ok_or_else(unattested)?;
        let session = context.invoking_session.clone().ok_or_else(unattested)?;
        Ok(Caller {
            storage_key,
            session_id: session.session_id,
            agent: session.agent,
        })
    }

    /// Where submit delivery should wake the caller's session, from its worker lease.
    async fn route(&self, caller: &Caller) -> Result<(String, Route)> {
        match capture_route(
            &self.js,
            &caller.storage_key,
            self.session_cluster.as_deref(),
        )
        .await
        {
            Ok(DeliveryRoute::Local { worker_id }) => {
                Ok((LOCAL_CLUSTER_KEY.to_owned(), Route::Local { worker_id }))
            }
            Ok(DeliveryRoute::Cluster { cluster }) => Ok((cluster, Route::Cluster)),
            Err(RouteError::NotLeased) => Err(Error::new(
                StatusCode::CONFLICT,
                "session_not_leased",
                "the calling session holds no worker lease; link from a running harnx session",
            )),
            Err(RouteError::ClusterUnset) => Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_cluster_unset",
                "harnx-review was started without --session-cluster (HARNX_REVIEW_SESSION_CLUSTER), so it can't link sessions held by cluster workers",
            )),
            Err(RouteError::Unavailable(error)) => {
                eprintln!("harnx-review could not look up a session lease: {error:#}");
                Err(crate::reviews::unavailable())
            }
        }
    }

    /// `created_at` of the session stored under `storage_key`, identifying its incarnation.
    async fn incarnation(&self, storage_key: &str) -> Result<Option<DateTime<Utc>>> {
        let metadata = harnx_session_delivery::session_metadata(&self.js, storage_key)
            .await
            .map_err(|error| {
                eprintln!("harnx-review could not read session metadata: {error:#}");
                crate::reviews::unavailable()
            })?;
        Ok(metadata.map(|metadata| metadata.created_at))
    }

    /// `harnx.<agent>.<session id>`
    fn principal(&self, caller: &Caller) -> String {
        let agent = caller.agent.as_deref().unwrap_or("session");
        let raw = format!("harnx.{agent}.{}", caller.session_id);
        machine_principal(&raw)
    }
}

/// `raw` limited to the characters and length machine principals allow.
pub(super) fn machine_principal(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '/' => '.',
            c if c.is_ascii_alphanumeric() || "_.-".contains(c) => c,
            _ => '-',
        })
        .take(MAX_ID_BYTES)
        .collect()
}
