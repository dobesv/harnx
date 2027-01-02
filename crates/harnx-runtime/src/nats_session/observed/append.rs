const OBSERVER_CAS_ATTEMPTS: usize = 16;

use crate::nats_session::{AppendedPrompt, NatsSession};
use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::AdmissionView;
use crate::observer_replay::{advanced, log_advance_fallback, EntryKind, ReplayPlan};
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;

pub(in crate::nats_session) enum AdmissionRead {
    Materialized(Vec<(u64, SessionLogEntry)>),
    Observer(Box<ReplayPlan>),
}

impl AdmissionRead {
    pub fn view(&self) -> AdmissionView<'_> {
        match self {
            Self::Materialized(entries) => AdmissionView::Materialized(entries),
            Self::Observer(plan) => AdmissionView::Observer(plan),
        }
    }
}

impl NatsSession {
    pub(in crate::nats_session) async fn observer_plan(&self) -> Result<ReplayPlan> {
        use crate::nats_session_log::DurableObserver;
        if let Some(observer) = &self.observer_admission {
            let cut = observer.lock().await.capture_cut().await?;
            let plan = Box::pin(ReplayPlan::discover(cut)).await;
            return plan;
        }
        let metadata = self
            .metadata_store
            .get(&self.storage_key)
            .await?
            .context("session metadata missing")?
            .metadata;
        let log = NatsSessionLog::new(self.jetstream.clone(), self.storage_key.clone());
        let cut = DurableObserver::new(log, self.metadata_store.clone(), metadata.created_at)
            .capture_cut()
            .await?;
        ReplayPlan::discover(cut).await
    }

    /// [`Self::observer_plan`] through a cut captured now, read from
    /// `previous` on where it can be advanced: only the entries after its
    /// cut, unless the log no longer matches it.
    pub(in crate::nats_session) async fn observer_plan_after(
        &self,
        previous: &ReplayPlan,
    ) -> Result<ReplayPlan> {
        let observer = self
            .observer_admission
            .as_ref()
            .context("observer reads not enabled")?;
        let cut = observer.lock().await.capture_cut().await?;
        match advanced(previous, cut.clone()).await {
            Ok(plan) => Ok(plan),
            Err(error) => {
                log_advance_fallback("activation recovery", &error);
                Box::pin(ReplayPlan::discover(cut)).await
            }
        }
    }

    pub(in crate::nats_session) async fn advance_observer_plan(
        &self,
        plan: &mut ReplayPlan,
    ) -> Result<()> {
        let reader = self
            .observer_admission
            .as_ref()
            .context("observer reads not enabled")?;
        let cut = reader.lock().await.capture_cut().await?;
        Box::pin(plan.advance(cut)).await
    }

    pub(in crate::nats_session) async fn load_admission_read(&self) -> Result<AdmissionRead> {
        if self.observer_admission.is_some() {
            Ok(AdmissionRead::Observer(Box::new(
                Box::pin(self.observer_plan()).await?,
            )))
        } else {
            Ok(AdmissionRead::Materialized(
                self.load_durable_entries().await?,
            ))
        }
    }

    pub(in crate::nats_session) async fn existing_observer_prompt(
        &self,
        id: &str,
    ) -> Result<Option<AppendedPrompt>> {
        let plan = Box::pin(self.observer_plan()).await?;
        let Some(user_msg_seq) = user_row(&plan, id) else {
            return Ok(None);
        };
        let execution_id = self
            .metadata_store
            .prompt_admission(&self.storage_key, id)
            .await?
            .map(|a| a.invocation_id.as_str().to_owned());
        Ok(Some(AppendedPrompt {
            user_msg_id: id.into(),
            user_msg_seq,
            execution_id,
            events: None,
            live: None,
            lease_baseline: Default::default(),
        }))
    }
}

impl NatsSession {
    pub(in crate::nats_session) async fn append_observer_prompt(
        &self,
        log: &NatsSessionLog,
        entry: &SessionLogEntry,
        message_id: &str,
        steered: bool,
    ) -> Result<u64> {
        let mut plan = Box::pin(self.observer_plan()).await?;
        for _ in 0..OBSERVER_CAS_ATTEMPTS {
            // A competing delivery can have added the row since the caller
            // looked. The tail fence only refuses rows this plan doesn't have.
            if let Some(sequence) = user_row(&plan, message_id) {
                return Ok(sequence);
            }
            let tail = plan.cut().upper_sequence();
            let view = AdmissionView::Observer(&plan);
            let admission = self
                .metadata_store
                .prompt_admission(&self.storage_key, message_id)
                .await?
                .context("prompt has no admission")?;
            anyhow::ensure!(
                steered || admission.fixed_ticket.is_none(),
                "fixed admission requires fixed-ticket append"
            );
            anyhow::ensure!(
                !view.closed(admission.invocation_id.as_str(), message_id),
                "fixed admission closed without prompt; cannot replay through ordinary admission"
            );
            if let Some(seq) = self
                .metadata_store
                .invocation_prompt_seq_view(
                    &self.storage_key,
                    admission.invocation_id.as_str(),
                    view,
                )
                .await?
            {
                if view.terminal(seq).is_some() {
                    return Err(crate::nats_session::prompt_append::LateSteeringRefusal.into());
                }
            }
            plan.cut().validate().await?;
            if let Some(sequence) = plan
                .cut()
                .try_append(log, entry, Some(tail), message_id)
                .await?
            {
                return Ok(sequence);
            }
            plan = Box::pin(self.observer_plan()).await?;
        }
        // The last conflict can have been a delivery of this same prompt.
        if let Some(sequence) = user_row(&plan, message_id) {
            return Ok(sequence);
        }
        anyhow::bail!("session log tail kept moving; prompt not appended")
    }
}

/// Where the plan's log has the user message `id`.
fn user_row(plan: &ReplayPlan, id: &str) -> Option<u64> {
    plan.raw()
        .iter()
        .find(|row| {
            matches!(&row.kind, EntryKind::Message { id: Some(found), role, .. }
                if role.is_user() && found == id)
        })
        .map(|row| row.source.sequence())
}

pub(in crate::nats_session) fn steered_rows_outstanding_metadata<
    T: harnx_core::session_reconstruct::turn_metadata::TurnEntry,
>(
    raw: &[T],
    effective: &[T],
    prompt: u64,
) -> bool {
    let Some(through) = crate::nats_session::steered_covered_through(raw, prompt) else {
        return false;
    };
    let mut seen = std::collections::HashSet::new();
    for row in effective.iter().filter(|row| row.sequence() <= through) {
        if let Some(identity) = row
            .prompt_identity()
            .filter(|id| id.is_user && !id.is_context)
        {
            if let Some(id) = identity.id {
                seen.insert(id);
            }
        }
    }
    effective
        .iter()
        .filter(|row| row.sequence() > through)
        .any(|row| {
            row.prompt_identity()
                .filter(|id| id.is_user && !id.is_context)
                .is_some_and(|identity| identity.id.is_none_or(|id| seen.insert(id)))
        })
}
