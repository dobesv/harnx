use super::LocalObserver;
use crate::{session_actor_types::SessionKey, Config};
use anyhow::Result;
use chrono::{DateTime, Utc};
use harnx_runtime::observer_replay::ReplayPlan;
use harnx_runtime::{
    nats_session_log::{DurableObserver, NatsSessionLog, ObserverCut, ObserverIdentityLost},
    nats_session_metadata::SessionMetadataStore,
    observer_replay::{EntryDescriptor, EntryKind},
};
use std::sync::Arc;

pub(super) struct LocalRead {
    js: harnx_runtime::nats_event_sink::JetstreamContext,
    store: SessionMetadataStore,
    key: SessionKey,
    base: harnx_core::session::Session,
    lease: bool,
}

impl LocalRead {
    pub async fn capture(
        config: &Config,
        key: &SessionKey,
        through: Option<u64>,
        authorized: Option<DateTime<Utc>>,
    ) -> Result<(Self, ObserverCut)> {
        crate::ensure_frontend_nats_owner(key.cluster()).await?;
        let js = crate::serve_nats_jetstream(config, key.cluster()).await?;
        let store = crate::session_access::open_session_metadata_readonly(config, key.cluster())
            .await?
            .ok_or(ObserverIdentityLost::SessionMissing)?;
        let storage_key = key.storage_key();
        let metadata = store
            .get(&storage_key)
            .await?
            .ok_or(ObserverIdentityLost::SessionMissing)?
            .metadata;
        // A cohort cut can read the tail entry. Check the record before
        // capturing it, then DurableObserver pins that same timestamp.
        anyhow::ensure!(
            crate::session_access::AuthorizedIncarnation::admits(
                authorized,
                Some(metadata.created_at)
            ),
            crate::ag_ui_rpc::INCARNATION_CHANGED
        );
        anyhow::ensure!(
            metadata.base_session().agent_name.as_deref() == Some(key.agent()),
            ObserverIdentityLost::SessionChanged
        );
        let lease = crate::worker_lease_sample(&js, &storage_key, key.session()).await?;
        let log = NatsSessionLog::new(js.clone(), storage_key);
        let cut = DurableObserver::new(log, store.clone(), metadata.created_at)
            .capture_cut_through(through.unwrap_or(u64::MAX))
            .await?;
        Ok((
            Self {
                js,
                store,
                key: key.clone(),
                base: metadata.base_session(),
                lease,
            },
            cut,
        ))
    }

    pub async fn finish(self, mut replay: ReplayPlan) -> Result<LocalObserver> {
        repair_attention(&replay, &self.store, &self.key.storage_key()).await;
        let layout_error = Box::pin(replay.resolve_layout()).await.err();
        let worker_active = self.worker_active().await?;
        let admitted_at = self.admission_age(&replay, worker_active).await;
        LocalObserver::from_replay(
            Arc::new(replay),
            self.base,
            worker_active,
            admitted_at,
            layout_error,
        )
        .await
    }

    async fn worker_active(&self) -> Result<bool> {
        if self.lease {
            return Ok(true);
        }
        crate::worker_lease_sample(&self.js, &self.key.storage_key(), self.key.session()).await
    }

    async fn admission_age(
        &self,
        replay: &ReplayPlan,
        worker_active: bool,
    ) -> Option<DateTime<Utc>> {
        if worker_active {
            return None;
        }
        admission_age(
            replay,
            &self.store,
            &self.key.storage_key(),
            replay.pending_prompt_sequence(),
        )
        .await
    }
}

// Repair follows successful raw coverage, even when later canonical replay fails.
// A capped compaction read never repairs attention beyond its receipt.
async fn repair_attention(replay: &ReplayPlan, store: &SessionMetadataStore, key: &str) {
    let attention = replay.metadata().attention_sequence;
    if attention > 0 {
        if let Err(error) = store.bump_attention(key, attention).await {
            log::warn!("failed to reconcile observer attention: storage_key={key} seq={attention} error={error:#}");
        }
    }
}

async fn admission_age(
    replay: &ReplayPlan,
    store: &SessionMetadataStore,
    key: &str,
    prompt: Option<u64>,
) -> Option<DateTime<Utc>> {
    let mut row = replay
        .raw()
        .iter()
        .find(|entry| Some(entry.source.sequence()) == prompt)?;
    for _ in 0..crate::MAX_EDIT_TRACE_DEPTH {
        let EntryKind::EditEntries { from, to } = row.kind else {
            break;
        };
        let in_range = |entry: &&EntryDescriptor| {
            usize::try_from(entry.source.sequence()).is_ok_and(|seq| seq >= from && seq <= to)
        };
        row = replay.raw().iter().rev().filter(in_range).find(|entry| matches!(&entry.kind, EntryKind::Message { id: Some(_), role, .. } if role.is_user()))
            .or_else(|| replay.raw().iter().rev().filter(in_range).find(|entry| matches!(entry.kind, EntryKind::EditEntries { .. })))?;
    }
    if let Some(timestamp) = row.timestamp {
        return Some(timestamp);
    }
    let EntryKind::Message { id: Some(id), .. } = &row.kind else {
        return None;
    };
    match store.prompt_admission(key, id).await {
        Ok(record) => record.map(|record| record.admitted_at),
        Err(error) => {
            log::warn!(
                "observer prompt admission lookup failed for '{key}' prompt '{id}': {error:#}"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests;
