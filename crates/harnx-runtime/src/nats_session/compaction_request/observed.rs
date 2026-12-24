use super::{
    announce_compaction, decide_compact_submit, AcceptedCompaction, CompactSubmit,
    CompactionRequest, NatsSession, COMPACTION_APPEND_TIMEOUT, MAX_CAS_ATTEMPTS,
};
use crate::nats_session_log::NatsSessionLog;
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;

impl NatsSession {
    pub(super) async fn request_observed_compaction(
        &self,
        requested_by: Option<String>,
    ) -> Result<CompactSubmit> {
        let plan = Box::pin(self.observer_plan()).await?;
        if let Some(skip) = observed_compact_skip(&plan).await? {
            let tail = plan.raw().last().map_or(0, |row| row.source.sequence());
            self.revive_unowned_compaction(&skip, tail).await?;
            return Ok(skip);
        }
        let request = CompactionRequest {
            session_id: self.storage_key.clone(),
            cluster: self.config.cluster.clone(),
            replicas: self.attachment_replicas,
            compaction_id: uuid::Uuid::new_v4().to_string(),
            requested_by,
        };
        self.admit_prompt(&request.compaction_id, true, None)
            .await?;
        tokio::time::timeout(
            COMPACTION_APPEND_TIMEOUT,
            self.append_observed_compaction(plan, request),
        )
        .await
        .context("timed out appending compaction request; retry")?
    }

    async fn append_observed_compaction(
        &self,
        mut plan: crate::observer_replay::ReplayPlan,
        request: CompactionRequest,
    ) -> Result<CompactSubmit> {
        let log = NatsSessionLog::new_with_replicas(
            self.jetstream.clone(),
            self.storage_key.clone(),
            self.attachment_replicas,
        );
        let entry = SessionLogEntry::compact_request(
            request.compaction_id.clone(),
            request.requested_by.clone(),
        );
        for _ in 0..MAX_CAS_ATTEMPTS {
            if plan.raw().iter().any(|row| matches!(&row.kind, crate::observer_replay::EntryKind::CompactRequest { compaction_id } if compaction_id == &request.compaction_id)) {
                return Ok(CompactSubmit::Submitted { compaction_id: request.compaction_id });
            }
            if let Some(skip) = observed_compact_skip(&plan).await? {
                return Ok(skip);
            }
            plan.cut().validate().await?;
            if let Some(sequence) = plan
                .cut()
                .try_append(
                    &log,
                    &entry,
                    Some(plan.cut().upper_sequence()),
                    &request.compaction_id,
                )
                .await?
            {
                announce_compaction(
                    &self.jetstream,
                    &self.client,
                    &self.config.activation_route,
                    AcceptedCompaction::new(&request, sequence),
                );
                return Ok(CompactSubmit::Submitted {
                    compaction_id: request.compaction_id,
                });
            }
            plan = Box::pin(self.observer_plan()).await?;
        }
        anyhow::bail!("session log tail kept moving; compaction request not appended after {MAX_CAS_ATTEMPTS} attempts")
    }
}

async fn observed_compact_skip(
    plan: &crate::observer_replay::ReplayPlan,
) -> Result<Option<CompactSubmit>> {
    let Some(row) = plan.raw().last() else {
        return Ok(None);
    };
    if !matches!(
        row.kind,
        crate::observer_replay::EntryKind::CompactRequest { .. }
            | crate::observer_replay::EntryKind::CompactResult { .. }
    ) {
        return Ok(None);
    }
    let entry = plan.reader().read_descriptor(row).await?;
    Ok(decide_compact_submit(&[(row.source.sequence(), entry)]))
}

#[cfg(test)]
mod tests;
