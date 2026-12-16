// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a session's worker listens for activation, read from its worker lease.

use anyhow::Context;
use async_nats::jetstream::{self, context::GetStreamErrorKind};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    SessionActivationRoute,
};
use serde::{Deserialize, Serialize};

/// Worker ids with this prefix belong to local (single-user) workers, which take activations
/// on their own worker-targeted subject in the local cluster.
pub const LOCAL_WORKER_PREFIX: &str = "local-";

/// How to wake a session's worker after appending a prompt to its log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryRoute {
    /// A local worker, woken on its worker-targeted subject in the local cluster.
    Local { worker_id: String },
    /// A cluster worker, woken on the cluster's shared activation subject.
    Cluster { cluster: String },
}

impl DeliveryRoute {
    /// The cluster whose session buckets hold the session.
    pub fn cluster(&self) -> &str {
        match self {
            Self::Local { .. } => LOCAL_CLUSTER_KEY,
            Self::Cluster { cluster } => cluster,
        }
    }

    /// The activation route a session opened for delivery uses.
    pub fn activation_route(&self) -> SessionActivationRoute {
        match self {
            Self::Local { worker_id } => SessionActivationRoute::WorkerTargeted {
                session_scope: LOCAL_CLUSTER_KEY.to_owned(),
                worker_id: worker_id.clone(),
            },
            Self::Cluster { .. } => SessionActivationRoute::ClusterShared,
        }
    }
}

/// Why [`capture_route`] found no route.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    /// The session holds no worker lease, or no worker has ever leased a session on this NATS.
    #[error("the session holds no worker lease")]
    NotLeased,
    /// A cluster worker holds the session, but the caller has no session cluster configured.
    #[error("the session is held by a cluster worker and no session cluster is configured")]
    ClusterUnset,
    /// The lease could not be read (permissions, broker failure, unreadable record).
    #[error(transparent)]
    Unavailable(anyhow::Error),
}

/// Reads the worker lease of the session stored under `storage_key` and returns how to wake it.
///
/// A worker id starting with [`LOCAL_WORKER_PREFIX`] gives a [`DeliveryRoute::Local`] route.
/// Any other worker is a cluster worker, routed through `session_cluster`, which the caller
/// configures because a lease doesn't record its cluster; a missing or blank one is
/// [`RouteError::ClusterUnset`]. Nothing is created: a missing lease bucket means no worker
/// has leased a session yet, reported as [`RouteError::NotLeased`].
pub async fn capture_route(
    js: &jetstream::Context,
    storage_key: &str,
    session_cluster: Option<&str>,
) -> Result<DeliveryRoute, RouteError> {
    let config = NatsLeaseConfig::default();
    // No bucket means no worker has ever leased a session on this NATS; any other failure
    // (permissions, broker) is unavailable, not a missing lease.
    if let Err(error) = js.get_stream(format!("KV_{}", config.bucket)).await {
        return Err(match error.kind() {
            GetStreamErrorKind::JetStream(api)
                if api.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND =>
            {
                RouteError::NotLeased
            }
            _ => RouteError::Unavailable(anyhow::Error::new(error).context(format!(
                "open KV bucket {} to look up a lease",
                config.bucket
            ))),
        });
    }
    let leases = js
        .get_key_value(&config.bucket)
        .await
        .with_context(|| format!("open KV bucket {} to look up a lease", config.bucket))
        .map_err(RouteError::Unavailable)?;
    let value = leases
        .get(config.key_for_session(storage_key))
        .await
        .context("read a session lease")
        .map_err(RouteError::Unavailable)?
        .ok_or(RouteError::NotLeased)?;
    let lease: LeaseRecord = serde_json::from_slice(&value)
        .context("decode a session lease")
        .map_err(RouteError::Unavailable)?;
    if lease.worker_id.starts_with(LOCAL_WORKER_PREFIX) {
        return Ok(DeliveryRoute::Local {
            worker_id: lease.worker_id,
        });
    }
    let cluster = session_cluster
        .filter(|cluster| !cluster.trim().is_empty())
        .ok_or(RouteError::ClusterUnset)?;
    Ok(DeliveryRoute::Cluster {
        cluster: cluster.to_owned(),
    })
}
