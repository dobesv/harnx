use crate::nats_session::NatsSession;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::AdmissionView;
use crate::observer_replay::ReplayPlan;
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;
use std::sync::Arc;

/// Whether [`NatsSession::republish_observed_activation`] might act on
/// `plan`: a wind-up, a resumable prompt, or an admission the plan doesn't
/// show closed. Reads only the admission records, so an idle session's
/// attach can skip building the control session recovery needs. A plan
/// recovery reads later holds everything this one does, so `false` here
/// means recovery would find nothing either, unless the session changed in
/// between; the next attach or refresh picks that up.
pub async fn observed_activation_may_be_pending(plan: &ReplayPlan) -> Result<bool> {
    let (windup, resumable) = plan.activation_state();
    if windup.is_some() || resumable {
        return Ok(true);
    }
    let cut = plan.cut();
    Ok(cut
        .metadata_store()
        .active_admission_view(&cut.identity().storage_key, AdmissionView::Observer(plan))
        .await?
        .is_some())
}

impl NatsSession {
    /// Retry attachment recovery under the pin of the plan the caller already
    /// holds. Recovery decides from a cut it captures now, as a fresh
    /// discovery would, but reads only the entries after `previous`'s cut, so
    /// an attach doesn't scan the log a second time. Any append stays fenced
    /// on the plan's own durable observer, so it can't land in a recreated
    /// session's log. A new case this acts on belongs in
    /// [`observed_activation_may_be_pending`] too, or an idle attach skips it.
    // qual:allow(iosp) — Recovery checks raw root evidence before selecting either wake-up or bind-before-append repair.
    // qual:allow(complexity, max_cognitive=16) reason: "Raw-root recovery prevents duplicate append while effective membership controls activation."
    // qual:allow(complexity, max_function_lines=89) reason: "Recovery transaction preserves fixed-ticket ownership and bind-before-append sequencing."
    pub async fn republish_observed_activation(&self, previous: &ReplayPlan) -> Result<bool> {
        let expected = previous.cut();
        expected.validate().await?;
        anyhow::ensure!(
            expected.identity().storage_key == self.storage_key,
            "observer belongs to another session"
        );
        let mut session = self.clone();
        session.observer_admission = Some(Arc::new(tokio::sync::Mutex::new(
            expected.durable_observer(),
        )));
        let plan = &session.observer_plan_after(previous).await?;
        let (windup, resumable) = plan.activation_state();
        let requested = if let Some(cancel) = windup {
            cancel
        } else if resumable {
            plan.pending_prompt_sequence()
                .or_else(|| plan.latest_prompt_sequence())
                .unwrap_or(0)
        } else {
            let Some(intent) = session
                .metadata_store
                .active_admission_view(&session.storage_key, AdmissionView::Observer(plan))
                .await?
            else {
                return Ok(false);
            };
            let id = intent.invocation_id.as_str();
            if let Some(sequence) = AdmissionView::Observer(plan).root(
                id,
                intent
                    .fixed_ticket
                    .as_ref()
                    .map(|ticket| ticket.prompt_id()),
            ) {
                // Raw root evidence prevents a duplicate append, but cannot
                // authorize a prompt removed from the effective history.
                if !plan
                    .effective()
                    .iter()
                    .any(|row| row.source.sequence() == sequence)
                {
                    return Ok(false);
                }
                session
                    .publish_control_activation(sequence, None, intent.token_budget)
                    .await?;
                return Ok(true);
            }
            // An unappended fixed ticket must be recovered by its ticket owner.
            if intent.fixed_ticket.is_some() {
                return Ok(false);
            }
            session
                .metadata_store
                .bind_prompt_admission(&session.storage_key, id, id)
                .await?;
            let prompt = match intent.prompt_content.clone() {
                Some(content) => {
                    session
                        .append_user_content_unchecked(content, id.to_owned())
                        .await?
                        .user_msg_seq
                }
                None => {
                    let log = NatsSessionLog::new_with_replicas(
                        session.jetstream.clone(),
                        &session.storage_key,
                        session.attachment_replicas,
                    );
                    let entry = SessionLogEntry::compact_request(
                        id.to_owned(),
                        Some("admission recovery".into()),
                    );
                    plan.cut()
                        .try_append(&log, &entry, None, id)
                        .await?
                        .context("unfenced compaction request reported a tail conflict")?
                }
            };
            session
                .publish_control_activation(prompt, None, intent.token_budget)
                .await?;
            return Ok(true);
        };
        session
            .publish_control_activation(requested, None, None)
            .await?;
        Ok(true)
    }
}
