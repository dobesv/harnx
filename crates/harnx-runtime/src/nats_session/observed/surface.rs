//! Surface probes retain at most the selected publication or accepted action.

use crate::nats_session::NatsSession;
use crate::observer_replay::EntryKind;
use crate::surfaces::{self, SurfaceActionSubmission};
use anyhow::Result;
use harnx_core::session::SessionLogEntry;

pub(in crate::nats_session) struct SurfaceRead {
    pub entries: Vec<(u64, SessionLogEntry)>,
    pub tail: u64,
    pub cut: Option<crate::nats_session_log::ObserverCut>,
}

impl NatsSession {
    // qual:allow(dry, boilerplate) reason: "Raw first-wins action and effective publication are disjoint alternatives, not struct copies."
    pub(in crate::nats_session) async fn read_surface_action(
        &self,
        submission: &SurfaceActionSubmission,
    ) -> Result<SurfaceRead> {
        if self.observer_admission.is_none() {
            let entries = self.load_durable_entries().await?;
            return Ok(SurfaceRead {
                tail: entries.last().map_or(0, |(seq, _)| *seq),
                entries,
                cut: None,
            });
        }
        let plan = self.observer_plan().await?;
        let mut reader = plan.reader();
        let mut read = SurfaceRead {
            entries: Vec::new(),
            tail: plan.cut().upper_sequence(),
            cut: Some(plan.cut().clone()),
        };
        // Existing action lookup is raw, deliberately not mutation-aware.
        for row in plan
            .raw()
            .iter()
            .rev()
            .filter(|row| matches!(row.kind, EntryKind::SurfaceAction))
        {
            let entry = reader.read_descriptor(row).await?;
            let entries = [(row.source.sequence(), entry)];
            if surfaces::existing_surface_action(
                &entries,
                &submission.surface_id,
                submission.publish_seq,
            )
            .is_some()
            {
                read.entries.extend(entries);
                return Ok(read);
            }
        }
        for row in plan.effective().iter().filter(|row| {
            row.source.sequence() == submission.publish_seq
                && matches!(
                    row.kind,
                    EntryKind::ToolResults {
                        has_surfaces: true,
                        ..
                    }
                )
        }) {
            let entries = [(row.source.sequence(), reader.read_descriptor(row).await?)];
            if surfaces::find_published_surface(
                &entries,
                &submission.surface_id,
                submission.publish_seq,
            )?
            .is_some()
            {
                read.entries.extend(entries);
                break;
            }
        }
        Ok(read)
    }

    pub(in crate::nats_session) async fn observed_turn_text_delivered(
        &self,
        text: &str,
    ) -> Result<bool> {
        let plan = self.observer_plan().await?;
        let mut reader = plan.reader();
        for row in plan
            .raw()
            .iter()
            .filter(|row| matches!(&row.kind, EntryKind::Message { role, .. } if role.is_user()))
        {
            let entry = reader.read_descriptor(row).await?;
            if super::super::surface_action::self_turn_row(&entry, text) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
