use super::{FirstFollow, ObservedPrompt};
use crate::nats_session::{requested_seq_status_metadata, NatsSession, RequestedSeqStatus};
use crate::nats_session_log::ObserverIdentityLost;
use crate::observer_replay::{advanced, log_advance_fallback, EntryKind, ReplayPlan};
use anyhow::{Context, Result};
use std::sync::Arc;

impl NatsSession {
    /// Observe already-admitted work after reconnect, without appending a prompt.
    /// Subscription precedes the cut used for initial hydration and live fencing.
    /// `previous` is the caller's plan of the session; only the entries after
    /// its cut are read, unless it can't be advanced.
    // qual:allow(iosp) — Subscribe-before-read recovery validates prompt identity before constructing its single-use receipt.
    pub async fn observe_existing_prompt_pinned(
        &self,
        previous: &ReplayPlan,
        sequence: u64,
    ) -> Result<Option<ObservedPrompt>> {
        let expected = previous.cut();
        expected.validate().await?;
        anyhow::ensure!(
            expected.identity().storage_key == self.storage_key,
            "observer belongs to another session"
        );
        let observer = crate::nats_event_sink::SessionObserver::attach(
            self.jetstream.clone(),
            &self.storage_key,
            self.metadata_store.clone(),
            expected.identity().metadata_created_at,
        )
        .await?;
        expected.validate().await?;
        let old = expected.identity();
        let new = observer.cut().identity();
        anyhow::ensure!(
            old.admits(new),
            "Observer incarnation changed during reconnect"
        );
        let plan = match advanced(previous, observer.cut().clone()).await {
            Ok(plan) => plan,
            Err(error) => {
                log_advance_fallback("prompt reconnect", &error);
                Box::pin(ReplayPlan::discover(observer.cut().clone())).await?
            }
        };
        if requested_seq_status_metadata(plan.raw(), plan.effective(), sequence)
            == RequestedSeqStatus::Covered
        {
            return Ok(None);
        }
        anyhow::ensure!(sequence > 0, "Cannot observe a missing prompt");
        let id = plan
            .raw()
            .iter()
            .find_map(|row| match &row.kind {
                EntryKind::Message { id, role, .. }
                    if row.source.sequence() == sequence && role.is_user() =>
                {
                    id.clone()
                }
                _ => None,
            })
            .unwrap_or_default();
        Ok(Some(ObservedPrompt {
            user_msg_id: id,
            user_msg_seq: sequence,
            execution_id: None,
            initial_cut: observer.cut().clone(),
            first_follow: Arc::new(FirstFollow {
                plan: tokio::sync::Mutex::new(Some(plan)),
                lease_baseline: Default::default(),
            }),
            reader: observer.durable_reader(),
            observer: Arc::new(tokio::sync::Mutex::new(Some(observer))),
        }))
    }

    /// Opt into payload-light admission before the first history read. Legacy
    /// frontends keep `admit_input` and the worker's materialized replay.
    pub async fn admit_observed_input(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
    ) -> Result<ObservedPrompt> {
        self.admit_observed_input_pinned(input, source_dir, None)
            .await
    }

    /// Keep an existing actor's incarnation pin across admission. Validation
    /// brackets subscription setup so deletion/recreation cannot rebind it.
    // qual:allow(iosp) — Admission must bind, externalize, append, validate and activate in order under one authorized pin.
    // qual:allow(complexity, max_function_lines=65) reason: "Single admission transaction keeps subscribe, identity validation and append ordering visible."
    pub async fn admit_observed_input_pinned(
        &self,
        input: &crate::config::Input,
        source_dir: Option<&std::path::Path>,
        expected: Option<&crate::nats_session_log::ObserverCut>,
    ) -> Result<ObservedPrompt> {
        if let Some(expected) = expected {
            expected.validate().await?;
        }
        let mut content = input.message_content();
        crate::nats_attachments::externalize_message_attachments(
            crate::nats_attachments::AttachmentLocation::new(
                &self.jetstream,
                self.attachment_replicas,
                &self.session_ref()?,
            ),
            &mut content,
            source_dir,
        )
        .await?;
        let metadata = self
            .metadata_store
            .get(&self.storage_key)
            .await?
            .ok_or(ObserverIdentityLost::SessionMissing)
            .context("session metadata missing")?
            .metadata;
        let mut observer = crate::nats_event_sink::SessionObserver::attach(
            self.jetstream.clone(),
            &self.storage_key,
            self.metadata_store.clone(),
            metadata.created_at,
        )
        .await?;
        if let Some(expected) = expected {
            expected.validate().await?;
            let old = expected.identity();
            let new = observer.cut().identity();
            anyhow::ensure!(old.admits(new), ObserverIdentityLost::SessionChanged);
        }
        let mut admitting = self.clone();
        admitting.observer_admission =
            Some(Arc::new(tokio::sync::Mutex::new(observer.durable_reader())));
        // SUB and fixed identity precede bind/append, including a steering join
        // whose running worker can consume the row immediately.
        let (lease_baseline, prompt) = tokio::join!(
            self.lease_baseline(),
            admitting.append_user_content(content)
        );
        let prompt = prompt?;
        // First admission can create the stream. Adopt its identity now without
        // moving the subscription's initial output fence to the discovery tail.
        let initial_cut = observer.capture_cut().await?;
        if let Err(error) = admitting
            .publish_activation(prompt.user_msg_seq, None, None)
            .await
        {
            log::warn!("admitted prompt requires activation retry: {error:#}");
        }
        let reader = observer.durable_reader();
        Ok(ObservedPrompt {
            user_msg_id: prompt.user_msg_id,
            user_msg_seq: prompt.user_msg_seq,
            execution_id: prompt.execution_id,
            reader,
            initial_cut,
            first_follow: Arc::new(FirstFollow {
                plan: Default::default(),
                lease_baseline: crate::nats_lease::AdmissionBaseline::new(lease_baseline),
            }),
            observer: Arc::new(tokio::sync::Mutex::new(Some(observer))),
        })
    }
}
