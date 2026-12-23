use super::*;
use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv, stream};
use futures_util::StreamExt;
use harnx_nats_common::leader_reads;

mod a2a;
mod a2a_index;
mod activity;
mod creation;
mod extension_validation;
mod extensions;
mod keys;
mod listing;
mod lookup;
mod mutation;
mod read_state;
mod run_limits;

pub use a2a::{a2a_message_key, a2a_session_prefix, a2a_task_key, a2a_tasks_prefix};
pub use a2a_index::{a2a_task_index_key, TaskIndex, TaskIndexEntry, TaskState};
pub(super) use extension_validation::validate_extensions;
pub use extensions::SessionExtensionUpdate;
pub use keys::{
    activity_key, invalidation_subject, invocation_limits_key, metadata_key, read_cursor_key,
    read_invalidation_subject, run_limits_key, session_prefix,
};
pub use listing::{SessionSnapshot, SnapshotEntry};
pub use lookup::metadata_belongs_to_agent;
pub use mutation::is_cas_conflict;
pub(in crate::nats_session_metadata) use mutation::{is_wrong_last_revision, PatchGuard};

/// Whether a bucket failed to open because it doesn't exist.
// qual:allow(coupling, deh) reason: "async-nats keeps the failed stream lookup only as the bucket error's source."
fn bucket_missing(error: &jetstream::context::KeyValueError) -> bool {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<jetstream::context::GetStreamError>())
        .is_some_and(|lookup| crate::nats_admin::stream_missing(&lookup.kind()))
}

#[derive(Clone, Debug)]
pub struct SessionMetadataStore {
    store: kv::Store,
    client: async_nats::Client,
    jetstream: jetstream::Context,
}

impl SessionMetadataStore {
    pub async fn ensure(jetstream: &jetstream::Context, replicas: usize) -> Result<Self> {
        let create = jetstream
            .create_key_value(kv::Config {
                bucket: SESSION_METADATA_BUCKET.to_string(),
                history: 1,
                num_replicas: replicas,
                storage: stream::StorageType::File,
                // Lets deletions leave markers that expire.
                limit_markers: Some(harnx_nats_common::markers::EXPIRY_MARKER_TTL),
                ..Default::default()
            })
            .await;
        let store = match create {
            Ok(store) => store,
            Err(create_error) => {
                if let Err(error) = harnx_nats_common::registry::reconcile_bucket(
                    jetstream,
                    SESSION_METADATA_BUCKET,
                    replicas,
                    harnx_nats_common::markers::allow_expiring_markers,
                )
                .await
                {
                    log::warn!(
                        "could not reconcile config for bucket '{SESSION_METADATA_BUCKET}': {error:#}"
                    );
                }
                match jetstream.get_key_value(SESSION_METADATA_BUCKET).await {
                    Ok(store) => store,
                    // That it is missing only says that creating it failed.
                    Err(error) if bucket_missing(&error) => {
                        return Err(create_error).with_context(|| {
                            format!(
                                "Failed to create session metadata bucket '{SESSION_METADATA_BUCKET}'"
                            )
                        })
                    }
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!(
                                "Failed to open session metadata bucket '{SESSION_METADATA_BUCKET}'"
                            )
                        })
                    }
                }
            }
        };
        Ok(Self {
            store,
            client: jetstream.client().clone(),
            jetstream: jetstream.clone(),
        })
    }

    pub fn from_store(store: kv::Store, client: async_nats::Client) -> Self {
        Self {
            store,
            jetstream: jetstream::new(client.clone()),
            client,
        }
    }

    /// Broker context used by scoped coordination; preserve its API prefix/domain.
    pub fn jetstream(&self) -> &jetstream::Context {
        &self.jetstream
    }

    pub fn replicas(&self) -> usize {
        self.store.stream.cached_info().config.num_replicas
    }

    /// Current broker payload ceiling for callers storing coordination documents.
    pub fn max_payload(&self) -> usize {
        self.client.server_info().max_payload
    }

    pub fn kv_store(&self) -> &kv::Store {
        &self.store
    }

    /// `key`'s latest revision as the stream leader has it, which may be a
    /// delete or purge marker. `kv_store().entry` can be answered by a follower
    /// that hasn't applied a write made a moment ago, by this process or by the
    /// one that handed it the session, such as a frontend that admitted a
    /// prompt just before a worker picks it up.
    ///
    /// The read waits out a leader election rather than failing at once.
    /// Workers count a failed read before a turn toward the activation's
    /// failure budget, and a few seconds of election would otherwise spend it.
    pub(crate) async fn leader_entry(&self, key: &str) -> Result<Option<kv::Entry>> {
        leader_reads::retry_transient(|| leader_reads::entry(&self.store, key)).await
    }

    /// `key`'s value as the stream leader has it, or `None` once it has been
    /// deleted or purged. See [`Self::leader_entry`].
    pub(crate) async fn leader_value(&self, key: &str) -> Result<Option<bytes::Bytes>> {
        leader_reads::retry_transient(|| leader_reads::get(&self.store, key)).await
    }

    pub async fn create(&self, metadata: &SessionMetadata) -> Result<Option<u64>> {
        metadata.validate(&metadata.session_id)?;
        let key = metadata_key(&metadata.storage_key());
        let payload = serde_json::to_vec(metadata).with_context(|| {
            format!(
                "Failed to serialize session metadata '{}'",
                metadata.session_id
            )
        })?;
        match self.store.create(&key, payload.into()).await {
            Ok(revision) => {
                if let Err(error) = self.ensure_reserved_activity(&metadata.storage_key()).await {
                    // Metadata + activity span two KV keys. Roll back only the
                    // exact revision we created so a concurrent winner or patch
                    // can never be deleted by this failed reservation.
                    if let Err(rollback_error) =
                        harnx_nats_common::markers::purge(&self.store, &key, Some(revision)).await
                    {
                        log::warn!(
                            "failed to roll back incomplete session metadata: key={key} revision={revision} error={rollback_error:#}"
                        );
                    }
                    return Err(error);
                }
                Ok(Some(revision))
            }
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(anyhow::Error::from(error))
                .with_context(|| format!("Failed to create session metadata key '{key}'")),
        }
    }

    /// Read by agent-scoped storage key. Use `get_for_agent` at a public boundary.
    pub async fn get(&self, session_id: &str) -> Result<Option<MetadataRecord>> {
        let key = metadata_key(session_id);
        match self.leader_entry(&key).await {
            Ok(Some(entry)) if matches!(entry.operation, kv::Operation::Put) => {
                let metadata: SessionMetadata = serde_json::from_slice(&entry.value)
                    .with_context(|| format!("Failed to deserialize session metadata '{key}'"))?;
                metadata.validate_storage_key(session_id)?;
                Ok(Some(MetadataRecord {
                    metadata,
                    revision: entry.revision,
                }))
            }
            Ok(Some(_)) | Ok(None) => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("Failed to read session metadata key '{key}'"))
            }
        }
    }

    /// List all sessions in the bucket with their activity and read state.
    ///
    /// Uses a single-pass ordered consumer (LastPerSubject) over the KV stream,
    /// replacing N×3 serial point lookups. Falls back to `list_by_keys` on
    /// transport or consumer creation failure, preserving the legacy behavior.
    pub async fn list(&self) -> Result<Vec<ListedSession>> {
        match self.bulk_entries().await {
            Ok(entries) => listing::join_entries(entries),
            Err(error) => {
                log::warn!("could not bulk read session metadata; falling back to key lookups: bucket={} error={error:#}", SESSION_METADATA_BUCKET);
                self.list_by_keys().await
            }
        }
    }

    async fn list_by_keys(&self) -> Result<Vec<ListedSession>> {
        let mut keys = self.store.keys().await.map_err(anyhow::Error::from)?;
        let mut sessions = Vec::new();
        while let Some(key) = keys.next().await {
            let key = key.map_err(anyhow::Error::from)?;
            let Some(session_id) = key
                .strip_prefix("sessions/")
                .and_then(|key| key.strip_suffix("/meta"))
            else {
                continue;
            };
            if let Some(record) = self.get(session_id).await? {
                let listed =
                    enrich_session_with_activity_and_read_state(session_id, record, self).await;
                sessions.push(listed);
            }
        }
        sort_sessions_by_activity(&mut sessions);
        Ok(sessions)
    }
}

/// Enrich a session metadata record with activity and read state.
async fn enrich_session_with_activity_and_read_state(
    session_id: &str,
    record: MetadataRecord,
    store: &SessionMetadataStore,
) -> ListedSession {
    let (activity_result, read_state_result) = tokio::join!(
        store.get_activity(session_id),
        store.get_read_state(session_id)
    );

    let activity = activity_result.unwrap_or_else(|error| {
        log::warn!(
            "could not read session activity; using metadata timestamp: bucket={} key={} error={error:#}",
            SESSION_METADATA_BUCKET,
            activity_key(session_id)
        );
        None
    });

    let read_state = read_state_result.unwrap_or_else(|error| {
        log::warn!(
            "could not read session read-state; defaulting to read: bucket={} session_id={} error={error:#}",
            SESSION_METADATA_BUCKET,
            session_id
        );
        Default::default()
    });

    ListedSession {
        activity,
        metadata: record.metadata,
        metadata_revision: record.revision,
        unread: read_state.is_unread(),
    }
}

/// Sort sessions by activity timestamp (most recent first), with session_id as tiebreaker.
fn sort_sessions_by_activity(sessions: &mut [ListedSession]) {
    sessions.sort_by(|left, right| {
        let left_activity = left
            .activity
            .as_ref()
            .map(|activity| activity.last_activity_at)
            .unwrap_or(left.metadata.created_at);
        let right_activity = right
            .activity
            .as_ref()
            .map(|activity| activity.last_activity_at)
            .unwrap_or(right.metadata.created_at);
        right_activity
            .cmp(&left_activity)
            .then_with(|| right.metadata.session_id.cmp(&left.metadata.session_id))
    });
}

impl SessionMetadataStore {
    /// Purge every key under the session's prefix. Most keys get a marker
    /// that expires. A2A records keep a permanent one: they are created with
    /// a strict create (`update(key, value, 0)`) so a deleted document can't
    /// be revived, which only a marker that stays prevents.
    // qual:api — full-prefix purge for callers outside the deletion cascade.
    pub async fn purge_session_prefix(&self, session_id: &str) -> Result<usize> {
        self.purge_session_prefix_except(session_id, None).await
    }

    /// The deletion cascade keeps the owner record until all other state is gone.
    pub(crate) async fn purge_session_prefix_except_metadata(
        &self,
        session_id: &str,
    ) -> Result<usize> {
        self.purge_session_prefix_except(session_id, Some(&metadata_key(session_id)))
            .await
    }

    async fn purge_session_prefix_except(
        &self,
        session_id: &str,
        excluded_key: Option<&str>,
    ) -> Result<usize> {
        let prefix = session_prefix(session_id);
        let descendants = format!("{prefix}/");
        let a2a_prefix = format!("{prefix}/a2a/");
        let mut keys = self.store.keys().await.map_err(anyhow::Error::from)?;
        let mut deleted = 0;
        while let Some(key) = keys.next().await {
            let key = key.map_err(anyhow::Error::from)?;
            if excluded_key == Some(key.as_str())
                || (key != prefix && !key.starts_with(&descendants))
            {
                continue;
            }
            let purged = if key.starts_with(&a2a_prefix) {
                self.store.purge(&key).await
            } else {
                harnx_nats_common::markers::purge(&self.store, &key, None).await
            };
            purged.with_context(|| format!("Failed to purge session metadata key '{key}'"))?;
            deleted += 1;
        }
        Ok(deleted)
    }
}
