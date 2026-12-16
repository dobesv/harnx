// SPDX-License-Identifier: MIT OR Apache-2.0

//! Appending prompts to existing sessions and checking whether one landed.

use crate::route::DeliveryRoute;
use anyhow::Context;
use async_nats::jetstream;
use chrono::{DateTime, Utc};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{self, SessionMetadata, SessionMetadataStore},
    NatsSession, NatsSessionConfig, SessionInitializer,
};
use serde::{Deserialize, Serialize};

/// One incarnation of a session to prompt, captured while the session was running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryTarget {
    /// The session's storage key (`<cluster>.<session id>`, or the local equivalent).
    pub storage_key: String,
    pub session_id: String,
    pub agent: Option<String>,
    /// `created_at` of the session's metadata record. A session deleted and created again
    /// under the same id gets a new one, so the target no longer matches it.
    pub session_created_at: DateTime<Utc>,
    pub route: DeliveryRoute,
}

/// What became of one delivery.
#[derive(Debug)]
pub enum DeliveryOutcome {
    /// The prompt is in the session's log at `seq`: appended now, or already there from an
    /// earlier delivery with the same admission id. `activation_error` is set when the worker
    /// could not be woken; the prompt then waits until a worker next picks the session up.
    Enqueued {
        seq: u64,
        activation_error: Option<anyhow::Error>,
    },
    /// The session record was gone at lookup.
    Missing,
    /// The session id now names a different incarnation than the target's.
    Recreated,
}

/// Appends prompts to existing harnx sessions.
#[derive(Clone)]
pub struct SessionDelivery {
    client: async_nats::Client,
    js: jetstream::Context,
    replicas: usize,
}

impl SessionDelivery {
    /// `replicas` is the replica count of session buckets in non-local clusters, as for this
    /// process's NATS; the local cluster always uses one.
    pub fn new(client: async_nats::Client, replicas: usize) -> Self {
        Self {
            js: jetstream::new(client.clone()),
            client,
            replicas,
        }
    }

    /// The JetStream context deliveries use, for [`capture_route`](crate::capture_route) and
    /// [`session_metadata`].
    pub fn jetstream(&self) -> &jetstream::Context {
        &self.js
    }

    /// Appends `text` to the target session under `admission_id` and wakes its worker, if the
    /// session the target names still exists. A session already missing at this lookup is
    /// skipped, not created. One deleted between the lookup and the append can be recreated by
    /// the append, the same as when a frontend reopens a session someone just deleted; that race
    /// is accepted.
    ///
    /// While the session runs a turn, the prompt is admitted as steering input for that turn.
    /// A second delivery with the same `admission_id` replays the existing row.
    pub async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        let cluster = target.route.cluster();
        let replicas = session_replicas(cluster, self.replicas);
        let Some(metadata) = session_metadata(&self.js, &target.storage_key).await? else {
            return Ok(DeliveryOutcome::Missing);
        };
        if metadata.created_at != target.session_created_at {
            return Ok(DeliveryOutcome::Recreated);
        }
        // Rebuilt the way frontends reopen an existing session; nothing here is written, since
        // the record already exists.
        let mut initializer =
            SessionInitializer::for_agent(metadata.agent.clone(), metadata.variables.clone());
        initializer.overrides = metadata.overrides.clone();
        initializer.tool_context = nats_session_metadata::tool_context(&metadata)?;
        initializer.parent = metadata.parent.clone();
        let session = NatsSession::new_with_resolved_replicas(
            NatsSessionConfig {
                cluster: cluster.to_owned(),
                initializer,
                session_id: Some(metadata.session_id.clone()),
                activation_route: target.route.activation_route(),
            },
            replicas,
            self.client.clone(),
            self.js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .context("open session")?
        .with_external_admission()
        .with_admission_id(admission_id.to_owned())
        .with_steering_admission();
        let enqueued = session.enqueue_text(text).await?;
        let seq = enqueued.user_msg_seq();
        Ok(DeliveryOutcome::Enqueued {
            seq,
            activation_error: enqueued.into_activation_result().err(),
        })
    }

    /// Whether the target session's log holds a user message with `admission_id`.
    ///
    /// Read-only: a missing session, or one recreated since the target was captured, is
    /// `false`, and neither the metadata bucket nor the session's log stream is created.
    /// Reads the log the same way delivery's replay check does, in either log layout.
    // qual:api
    pub async fn row_exists(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
    ) -> anyhow::Result<bool> {
        let Some(metadata) = session_metadata(&self.js, &target.storage_key).await? else {
            return Ok(false);
        };
        if metadata.created_at != target.session_created_at {
            return Ok(false);
        }
        let entries = NatsSessionLog::new(self.js.clone(), target.storage_key.clone())
            .load_events_latest_async()
            .await
            .context("read session log")?;
        Ok(entries.iter().any(|(_, entry)| {
            matches!(
                entry,
                SessionLogEntry::Message { id: Some(id), role, .. }
                    if role.is_user() && id == admission_id
            )
        }))
    }
}

/// Replicas of `cluster`'s session buckets: the local cluster is always single-replica,
/// whatever this process's NATS uses.
fn session_replicas(cluster: &str, replicas: usize) -> usize {
    if cluster == LOCAL_CLUSTER_KEY {
        1
    } else {
        replicas
    }
}

/// The metadata record of the session stored under `storage_key`, if it exists. Opens the
/// metadata bucket without creating it: an absent bucket means no session has a record yet.
pub async fn session_metadata(
    js: &jetstream::Context,
    storage_key: &str,
) -> anyhow::Result<Option<SessionMetadata>> {
    let store = match js
        .get_key_value(nats_session_metadata::SESSION_METADATA_BUCKET)
        .await
    {
        Ok(store) => SessionMetadataStore::from_store(store, js.client()),
        Err(error) if harnx_runtime::nats_admin::kv_bucket_missing(&error) => return Ok(None),
        Err(error) => return Err(error).context("open session metadata"),
    };
    Ok(store
        .get(storage_key)
        .await
        .context("read session metadata")?
        .map(|record| record.metadata))
}
