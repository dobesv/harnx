use super::super::view::apply_typed_patch;
use super::*;
use anyhow::{bail, Context, Result};
use async_nats::jetstream::kv;
use chrono::Utc;

impl SessionMetadataStore {
    pub async fn apply_patch(
        &self,
        session_id: &str,
        patch: SessionMetadataPatch,
    ) -> Result<MetadataRecord> {
        self.patch(session_id, |metadata| {
            apply_typed_patch(metadata, &patch);
            Ok(())
        })
        .await
    }

    pub async fn apply_patch_for_agent(
        &self,
        session_id: &str,
        agent: &str,
        patch: SessionMetadataPatch,
    ) -> Result<MetadataRecord> {
        self.patch_guarded(
            &harnx_core::session_identity::session_key(Some(agent), session_id),
            PatchGuard::for_agent(agent),
            |metadata| {
                apply_typed_patch(metadata, &patch);
                Ok(())
            },
        )
        .await
    }

    pub async fn apply_override(
        &self,
        session_id: &str,
        update: SessionOverrideUpdate,
    ) -> Result<MetadataRecord> {
        self.patch(session_id, |metadata| {
            update.apply(&mut metadata.overrides);
            Ok(())
        })
        .await
    }
}

#[derive(Clone, Copy, Default)]
pub(in crate::nats_session_metadata) struct PatchGuard<'a> {
    expected_agent: Option<&'a str>,
    worker_fence_token: Option<u64>,
}

impl<'a> PatchGuard<'a> {
    pub(super) fn for_agent(agent: &'a str) -> Self {
        Self {
            expected_agent: Some(agent),
            ..Self::default()
        }
    }

    pub(in crate::nats_session_metadata) fn for_worker(fence_token: u64) -> Self {
        Self {
            worker_fence_token: Some(fence_token),
            ..Self::default()
        }
    }

    fn validate(self, metadata: &SessionMetadata) -> Result<()> {
        if self
            .expected_agent
            .is_some_and(|agent| !metadata_belongs_to_agent(metadata, agent))
        {
            bail!("Not Found")
        }
        if let Some(fence_token) = self.worker_fence_token {
            anyhow::ensure!(
                fence_token >= metadata.worker_fence_token,
                "stale session metadata writer fence {fence_token}; latest committed fence is {}",
                metadata.worker_fence_token
            );
        }
        Ok(())
    }

    fn apply_fence(self, metadata: &mut SessionMetadata) {
        if let Some(fence_token) = self.worker_fence_token {
            metadata.worker_fence_token = fence_token;
        }
    }
}

impl SessionMetadataStore {
    pub async fn patch<F>(&self, session_id: &str, mut patch: F) -> Result<MetadataRecord>
    where
        F: FnMut(&mut SessionMetadata) -> Result<()>,
    {
        self.patch_guarded(session_id, PatchGuard::default(), &mut patch)
            .await
    }

    pub async fn patch_with_fence<F>(
        &self,
        session_id: &str,
        fence_token: u64,
        patch: F,
    ) -> Result<MetadataRecord>
    where
        F: FnMut(&mut SessionMetadata) -> Result<()>,
    {
        self.patch_guarded(session_id, PatchGuard::for_worker(fence_token), patch)
            .await
    }

    /// Patch the session metadata only while the patch consents to the
    /// current record, returning whether anything was written.
    ///
    /// The closure returns `Ok(false)` to leave the current record
    /// untouched. It runs inside the store's compare-and-set loop, so a
    /// closure that re-checks a precondition sees the latest committed
    /// metadata after every revision conflict and a skipped patch never
    /// overwrites a concurrent writer's value. The returned flag reflects
    /// the closure's decision on the record the loop settled on: a lost
    /// revision conflict discards earlier attempts' decisions.
    pub async fn patch_if<F>(&self, session_id: &str, mut patch: F) -> Result<bool>
    where
        F: FnMut(&mut SessionMetadata) -> Result<bool>,
    {
        let mut applied = false;
        self.patch_guarded_if_changed(session_id, PatchGuard::default(), |metadata| {
            let settled = patch(metadata)?;
            applied = settled;
            Ok(settled)
        })
        .await?;
        Ok(applied)
    }

    pub(super) async fn patch_guarded<F>(
        &self,
        session_id: &str,
        guard: PatchGuard<'_>,
        mut patch: F,
    ) -> Result<MetadataRecord>
    where
        F: FnMut(&mut SessionMetadata) -> Result<()>,
    {
        self.patch_guarded_if_changed(session_id, guard, |metadata| {
            patch(metadata)?;
            Ok(true)
        })
        .await
    }

    pub(in crate::nats_session_metadata) async fn patch_guarded_if_changed<F>(
        &self,
        session_id: &str,
        guard: PatchGuard<'_>,
        mut patch: F,
    ) -> Result<MetadataRecord>
    where
        F: FnMut(&mut SessionMetadata) -> Result<bool>,
    {
        self.patch_guarded_if_changed_checked(session_id, guard, &mut patch, || async { Ok(()) })
            .await
    }

    /// Recheck external write authority immediately before every publish: each
    /// CAS attempt and each same-revision transport resend inside `cas::update`.
    /// This is separate from the metadata fence and is not a cross-bucket transaction.
    pub(in crate::nats_session_metadata) async fn patch_guarded_if_changed_checked<F, C, Fut>(
        &self,
        session_id: &str,
        guard: PatchGuard<'_>,
        mut patch: F,
        mut check: C,
    ) -> Result<MetadataRecord>
    where
        F: FnMut(&mut SessionMetadata) -> Result<bool>,
        C: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let mut attempt = 0;
        loop {
            let mut record = self.record_for_patch(session_id, guard).await?;
            let immutable = immutable_identity(&record.metadata);
            let changed = patch(&mut record.metadata)?;
            let fence_advanced = guard
                .worker_fence_token
                .is_some_and(|token| token > record.metadata.worker_fence_token);
            if !changed && !fence_advanced {
                return Ok(record);
            }
            anyhow::ensure!(
                immutable == immutable_identity(&record.metadata),
                "session identity, agent source, schema version, and creation time are immutable"
            );
            guard.apply_fence(&mut record.metadata);
            record.metadata.validate_storage_key(session_id)?;
            match self
                .update_metadata_checked(&record.metadata, record.revision, &mut check)
                .await
            {
                Ok(revision) => {
                    self.publish_invalidation(session_id, revision).await;
                    return Ok(MetadataRecord {
                        metadata: record.metadata,
                        revision,
                    });
                }
                Err(error) if is_wrong_last_revision(&error) && attempt + 1 < CAS_RETRY_LIMIT => {
                    attempt += 1;
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(in crate::nats_session_metadata) async fn record_for_patch(
        &self,
        session_id: &str,
        guard: PatchGuard<'_>,
    ) -> Result<MetadataRecord> {
        let record = self.get(session_id).await?;
        let record = match (record, guard.expected_agent) {
            (Some(record), _) => record,
            (None, Some(_)) => bail!("Not Found"),
            (None, None) => bail!("session metadata '{session_id}' not found"),
        };
        guard.validate(&record.metadata)?;
        Ok(record)
    }

    pub(in crate::nats_session_metadata) async fn update_metadata(
        &self,
        metadata: &SessionMetadata,
        revision: u64,
    ) -> Result<u64> {
        self.update_metadata_checked(metadata, revision, || async { Ok(()) })
            .await
    }

    /// [`Self::update_metadata`] with `check` run before every publish,
    /// including a resend after an ambiguous acknowledgement read back an
    /// unchanged revision. A check failure is returned unchanged.
    async fn update_metadata_checked<C, Fut>(
        &self,
        metadata: &SessionMetadata,
        revision: u64,
        check: C,
    ) -> Result<u64>
    where
        C: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let key = metadata_key(&metadata.storage_key());
        let payload = serde_json::to_vec(metadata).with_context(|| {
            format!(
                "Failed to serialize session metadata '{}'",
                metadata.session_id
            )
        })?;
        harnx_nats_common::cas::update_checked(
            &self.store,
            key.clone(),
            payload.into(),
            revision,
            check,
        )
        .await
        .map_err(|error| match error {
            harnx_nats_common::cas::CheckedUpdateError::Check(error) => error,
            harnx_nats_common::cas::CheckedUpdateError::Update(error) => anyhow::Error::from(error)
                .context(format!(
                    "Failed to CAS-update session metadata '{key}' at revision {revision}"
                )),
        })
    }

    pub(in crate::nats_session_metadata) async fn publish_invalidation(
        &self,
        session_id: &str,
        revision: u64,
    ) {
        let subject = invalidation_subject(session_id);
        let payload = serde_json::json!({
            "session_id": session_id,
            "revision": revision,
        });
        if let Err(error) = self
            .client
            .publish(subject, payload.to_string().into())
            .await
        {
            log::warn!(
                "failed to publish session metadata invalidation: session_id={session_id} error={error:#}"
            );
        }
    }
}

fn immutable_identity(
    metadata: &SessionMetadata,
) -> (u32, String, chrono::DateTime<Utc>, SessionAgentSource) {
    (
        metadata.schema_version,
        metadata.session_id.clone(),
        metadata.created_at,
        metadata.agent.clone(),
    )
}

/// Returns true if the error is a revision mismatch error from KV update.
pub(in crate::nats_session_metadata) fn is_wrong_last_revision(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<kv::UpdateError>())
        .is_some_and(|error| error.kind() == kv::UpdateErrorKind::WrongLastRevision)
}

/// Returns true if the error is a CAS conflict from concurrent write.
///
/// Covers both:
/// - `UpdateError::WrongLastRevision` (revision mismatch on update)
/// - `CreateError::AlreadyExists` (losing race to create new entry)
pub fn is_cas_conflict(error: &anyhow::Error) -> bool {
    is_wrong_last_revision(error)
        || error
            .chain()
            .find_map(|cause| cause.downcast_ref::<kv::CreateError>())
            .is_some_and(|error| error.kind() == kv::CreateErrorKind::AlreadyExists)
}

#[cfg(test)]
mod experiment_ownership_tests {
    use super::*;
    use crate::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
    use crate::nats_session_metadata::{experiment_state, ExperimentState, SessionInitializer};
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn nats_experiment_cas_retry_rechecks_live_lease_after_conflict() {
        harnx_core::require_nextest();
        let (url, _server, _dir) = crate::nats_worker::tests::spawn_test_nats()
            .await
            .expect("experiment ownership regression requires nats-server");
        let js = async_nats::jetstream::new(async_nats::connect(url).await.unwrap());
        let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
        let metadata = SessionMetadata::new(
            "retry-ownership",
            SessionInitializer::named("agent", Default::default()),
        );
        let key = metadata.storage_key();
        store.create(&metadata).await.unwrap().unwrap();
        let cfg = NatsLeaseConfig {
            ttl: std::time::Duration::from_secs(600),
            renew_interval: std::time::Duration::from_secs(200),
            ..Default::default()
        };
        let bucket = crate::nats_lease::ensure_lease_bucket(&js, &cfg)
            .await
            .unwrap();
        let lease_key = cfg.key_for_session(&key);
        let mut watch = bucket.watch(&lease_key).await.unwrap();
        let lease = NatsSessionLease::acquire(NatsLeaseAcquireParams {
            jetstream: js.clone(),
            session_id: &key,
            worker_id: "old".into(),
            generation: 1,
            config: cfg.clone(),
            session_metadata: None,
        })
        .await
        .unwrap()
        .unwrap();
        let acquisition = watch.next().await.unwrap().unwrap().revision;
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while lease.fence_token() <= acquisition {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let attempts = AtomicUsize::new(0);
        let error = store
            .patch_guarded_if_changed_checked(
                &key,
                PatchGuard::for_worker(lease.fence_token()),
                |metadata| {
                    metadata
                        .extensions
                        .get_mut(crate::nats_session_metadata::SESSION_PROPERTIES_NAMESPACE)
                        .unwrap()[crate::nats_session_metadata::EXPERIMENT_PROPERTY] =
                        serde_json::json!({"value":{"state":"none"},"inherit":false});
                    Ok(true)
                },
                || async {
                    anyhow::ensure!(
                        lease.revalidate_ownership().await?,
                        "lease lost before retry"
                    );
                    if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        // Force an actual metadata revision conflict after this attempt's
                        // ownership check, then revoke ownership before the retry.
                        store
                            .patch(&key, |metadata| {
                                metadata.title.value = Some("concurrent edit".into());
                                Ok(())
                            })
                            .await?;
                        let revision = bucket.entry(&lease_key).await?.unwrap().revision;
                        bucket
                            .purge_expect_revision_with_ttl(&lease_key, revision, cfg.tombstone_ttl)
                            .await?;
                    }
                    Ok(())
                },
            )
            .await
            .expect_err("retry must fail closed after lease loss");
        assert!(
            format!("{error:#}").contains("lease lost before retry"),
            "{error:#}"
        );
        assert!(!lease.is_held());
        let record = store.get(&key).await.unwrap().unwrap();
        assert_eq!(
            record.metadata.title.value.as_deref(),
            Some("concurrent edit")
        );
        assert_eq!(
            experiment_state(&record.metadata).unwrap(),
            Some(ExperimentState::Pending)
        );
        assert_eq!(record.metadata.worker_fence_token, 0);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
}
