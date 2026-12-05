use crate::{
    nats_event_sink::{AdvisoryEnvelope, SessionObserver},
    observer_replay::{EntryDescriptor, EntryKind, EntrySource, ReplayPlan},
};
use anyhow::Result;
use harnx_core::event::{AgentEvent, AgentEventSink, ModelEvent, SessionEvent};
use std::{collections::HashSet, sync::Arc};

#[derive(Default)]
pub(super) struct FollowOutput {
    logical: HashSet<usize>,
    child_completions: HashSet<String>,
    child_sources: HashSet<EntrySource>,
    pub(super) saw_model_error: bool,
}
fn active_rows(plan: &ReplayPlan) -> &[EntryDescriptor] {
    let rows = plan.effective();
    let start = rows
        .iter()
        .rposition(|row| matches!(row.kind, EntryKind::Compress))
        .map_or(0, |index| index + 1);
    &rows[start..]
}

impl FollowOutput {
    pub fn advisory(
        &mut self,
        envelope: AdvisoryEnvelope,
        observer: &SessionObserver,
        plan: &ReplayPlan,
        sink: &Arc<dyn super::ObservedEventSink>,
    ) {
        let agent_sink: Arc<dyn AgentEventSink> = sink.clone();
        if !observer.should_render(&envelope) {
            return;
        }
        if let Some(index) = active_rows(plan)
            .iter()
            .rposition(|row| row.source.sequence() == envelope.after_seq)
        {
            super::super::emit_deduped_logical_seq(index, &agent_sink, &mut self.logical);
        }
        self.saw_model_error |= matches!(envelope.event, AgentEvent::Model(ModelEvent::Error(_)));
        if !matches!(
            envelope.event,
            AgentEvent::Session(SessionEvent::LogSeqAssigned { .. })
        ) {
            sink.emit_observed(envelope, observer.live_state().clone());
        }
    }

    pub async fn sync(
        &mut self,
        plan: &ReplayPlan,
        prompt: u64,
        sink: &Arc<dyn AgentEventSink>,
    ) -> Result<()> {
        for (index, row) in active_rows(plan).iter().enumerate() {
            if matches!(
                row.kind,
                EntryKind::Message { .. } | EntryKind::ToolCalls { .. }
            ) {
                super::super::emit_deduped_logical_seq(index, sink, &mut self.logical);
            }
        }
        let through = plan
            .raw_terminal_for_prompt(prompt)
            .map_or(u64::MAX, |row| row.source.sequence());
        let mut reader = plan.reader();
        for row in plan.effective().iter().filter(|row| {
            row.source.sequence() > prompt
                && row.source.sequence() <= through
                && matches!(row.kind, EntryKind::ToolResults { .. })
        }) {
            if self.child_sources.contains(&row.source) {
                continue;
            }
            let entry = reader.read_descriptor(row).await?;
            super::super::completion::reconcile_subagent_progress(
                &[(row.source.sequence(), entry)],
                prompt,
                sink,
                &mut self.child_completions,
            );
            self.child_sources.insert(row.source);
        }
        Ok(())
    }
}
