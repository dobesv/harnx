//! Per-invocation sub-agent progress state and transcript correlation.

use crate::subagent_rows::{
    has_visible_origin, upsert_invocation, upsert_legacy, RowChange, RowUpdate, TranscriptEdit,
};
use crate::subagent_transcript::update_row;
use crate::types::{
    MonitoredSessionKey, MonitoredSessionState, SubAgentInvocationProgress, SubAgentStatus, Tui,
};
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use std::time::{Duration, Instant};

impl Tui {
    pub(super) fn record_subagent_completed(
        &mut self,
        parent: Option<&MonitoredSessionKey>,
        key: MonitoredSessionKey,
    ) -> bool {
        let change = self.upsert_subagent_row(
            parent,
            RowUpdate {
                key: key.clone(),
                status: SubAgentStatus::Completed,
                invocation_id: None,
                progress: None,
            },
        );
        let state = self
            .app
            .monitored_sessions
            .entry(key.clone())
            .or_insert_with(|| MonitoredSessionState::new(SubAgentStatus::Completed));
        if state.status != SubAgentStatus::Failed {
            state.status = SubAgentStatus::Completed;
        }
        let status = state.status.clone();
        self.update_subagent_row_status(&key, status);
        self.ensure_subagent_monitor(key);
        self.pin_transcript_to_bottom();
        change != RowChange::Rejected
    }

    pub(super) fn record_subagent_progress(
        &mut self,
        parent: Option<&MonitoredSessionKey>,
        snapshot: SubAgentProgress,
    ) -> bool {
        if !valid_snapshot(&snapshot) {
            return false;
        }
        let key = MonitoredSessionKey {
            cluster: parent.map_or_else(
                || self.current_session_cluster(),
                |parent| parent.cluster.clone(),
            ),
            agent: snapshot.agent.clone(),
            session_id: snapshot.session_id.clone(),
        };
        let invocation_id = snapshot.invocation_id.clone();
        let running = snapshot.status == SubAgentProgressStatus::Running;
        let status = SubAgentStatus::from_progress(snapshot.status);
        let progress = SubAgentInvocationProgress::new(snapshot);
        let change = self.upsert_subagent_row(
            parent,
            RowUpdate {
                key: key.clone(),
                status: status.clone(),
                invocation_id: Some(invocation_id.clone()),
                progress: Some(progress.clone()),
            },
        );
        if change == RowChange::Rejected {
            return false;
        }
        self.app
            .monitored_sessions
            .entry(key.clone())
            .or_insert_with(|| MonitoredSessionState::new(status.clone()))
            .status = status.clone();
        // A terminal snapshot replayed from history must not pull a live
        // monitor backwards.
        if running {
            self.follow_if_newer(&key, &invocation_id, progress.snapshot.elapsed_ms);
        }
        self.show_in_open_views(&invocation_id, &status, &progress);
        self.ensure_subagent_monitor(key);
        self.pin_transcript_to_bottom();
        true
    }

    pub(super) fn record_recovered_subagent_progress(&mut self, snapshot: SubAgentProgress) {
        if !valid_snapshot(&snapshot) {
            return;
        }
        if has_visible_origin(&self.app.transcript, &snapshot) {
            let _ = self.record_subagent_progress(None, snapshot);
        } else {
            // Compaction may have hidden the originating call. Keep an open
            // child view current without resurrecting archived rows at the tail.
            let status = SubAgentStatus::from_progress(snapshot.status);
            let invocation_id = snapshot.invocation_id.clone();
            self.show_in_open_views(
                &invocation_id,
                &status,
                &SubAgentInvocationProgress::new(snapshot),
            );
        }
    }

    /// Show an invocation's latest status and metrics in every open view of it.
    fn show_in_open_views(
        &mut self,
        invocation_id: &str,
        status: &SubAgentStatus,
        progress: &SubAgentInvocationProgress,
    ) {
        for view in &mut self.app.subagent_view_stack {
            if view_matches_invocation(view.progress.as_ref(), invocation_id)
                && !view
                    .progress
                    .as_ref()
                    .is_some_and(SubAgentInvocationProgress::is_terminal)
            {
                view.status = status.clone();
                view.progress = Some(progress.clone());
            }
        }
    }

    fn upsert_subagent_row(
        &mut self,
        parent: Option<&MonitoredSessionKey>,
        update: RowUpdate,
    ) -> RowChange {
        let transcript = match parent {
            Some(parent) => {
                &mut self
                    .app
                    .monitored_sessions
                    .entry(parent.clone())
                    .or_insert_with(|| MonitoredSessionState::new(SubAgentStatus::Running))
                    .transcript
            }
            None => &mut self.app.transcript,
        };
        let change = match update.invocation_id.clone() {
            Some(invocation_id) => upsert_invocation(transcript, update, invocation_id),
            None => upsert_legacy(transcript, update),
        };
        let edit = match change {
            RowChange::Created(position) => Some(TranscriptEdit::Splice {
                replaced: position..position,
                added: 1,
            }),
            RowChange::Relocated { from, to } => Some(TranscriptEdit::Move { from, to }),
            _ => None,
        };
        if let Some(edit) = edit {
            self.rebase_subagent_transcript_indices(parent, edit);
        }
        change
    }

    /// Point the child's monitor at `invocation_id` if it started after the one
    /// being followed. A child prompted again runs a new turn, and its monitor
    /// has to follow that turn rather than the one it was started for.
    ///
    /// Start order decides, not arrival or a missing row: two invocations can
    /// run on one child at once, and after a transcript rebuild the next
    /// heartbeat of each opens its row again. Following whichever came last
    /// would reload the child's log and could settle on the older prompt.
    fn follow_if_newer(&mut self, key: &MonitoredSessionKey, invocation_id: &str, elapsed_ms: u64) {
        let Some(state) = self.app.monitored_sessions.get_mut(key) else {
            return;
        };
        // Keep the first estimate. Later ones shift with delivery delay, and
        // could reorder prompts that started close together.
        let started = *state
            .invocation_starts
            .entry(invocation_id.to_string())
            .or_insert_with(|| Instant::now().checked_sub(Duration::from_millis(elapsed_ms)));
        let followed = state
            .invocation_id
            .as_ref()
            .and_then(|followed| state.invocation_starts.get(followed));
        if followed.is_some_and(|followed| started <= *followed) {
            return;
        }
        state.invocation_id = Some(invocation_id.to_string());
        state.streaming_open = false;
        state.streamed_text_idx = None;
        if let Some(handle) = self.subagent_monitor_handles.remove(key) {
            handle.abort();
        }
    }

    pub(super) fn update_subagent_row_status(
        &mut self,
        key: &MonitoredSessionKey,
        status: SubAgentStatus,
    ) {
        update_row(&mut self.app.transcript, key, &status);
        for state in self.app.monitored_sessions.values_mut() {
            update_row(&mut state.transcript, key, &status);
        }
        for view in &mut self.app.subagent_view_stack {
            if &view.key == key && view.progress.is_none() {
                view.status = status.clone();
            }
        }
    }
}

fn valid_snapshot(snapshot: &SubAgentProgress) -> bool {
    if snapshot.invocation_id.trim().is_empty() {
        return false;
    }
    if snapshot.agent.trim().is_empty() {
        return false;
    }
    !snapshot.session_id.trim().is_empty()
}

fn view_matches_invocation(
    progress: Option<&SubAgentInvocationProgress>,
    invocation_id: &str,
) -> bool {
    progress.is_some_and(|current| current.snapshot.invocation_id == invocation_id)
}
