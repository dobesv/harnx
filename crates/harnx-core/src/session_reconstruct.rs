use crate::message::{Message, MessageRole};
use crate::session::{SessionLogEntry, ToolOutput};
use crate::tool::ToolCall;
use anyhow::{bail, Result};

mod turn_status;
pub use turn_status::{
    current_turn_entries, current_turn_is_cancelled, last_terminator_is_cancel,
    last_terminator_seq, latest_prompt_seq, pending_prompt_seq, prompt_interrupted_at,
    prompt_is_covered, prompt_terminal_entry, prompt_was_interrupted,
};

/// Apply mutation entries (EditEntries, Rewind) to build the effective entry stream.
///
/// This is the canonical resolver for mutation semantics:
/// - `EditEntries { from, to, replacements: [] }` deletes entries in [from, to]
/// - `EditEntries { from, to, replacements: [yaml, ...] }` replaces with parsed entries
/// - `Rewind { after_seq }` truncates effective entries to <= after_seq
///
/// Invalid/malformed mutations are skipped with warnings (logged via the `log` crate).
/// Replacements inherit the mutation's seq number for future addressing.
///
/// Complexity: O(N*M) in worst case because each mutation may scan current
/// effective entries with linear `position`/`rposition` lookups. Acceptable for
/// typical session sizes.
pub fn apply_log_mutations(
    raw_entries: &[(usize, SessionLogEntry)],
) -> Vec<(usize, SessionLogEntry)> {
    apply_log_mutations_with_name(raw_entries, "session")
}

/// NATS-seq wrapper for [`apply_log_mutations`].
///
/// Preserves exact mutation semantics while accepting JetStream `u64`
/// sequence numbers and returning same typed sequence numbers.
pub fn apply_log_mutations_nats(
    raw_entries: &[(u64, SessionLogEntry)],
) -> Result<Vec<(u64, SessionLogEntry)>> {
    let raw_with_seq: Vec<_> = raw_entries
        .iter()
        .map(|(seq, entry)| {
            let Ok(seq) = usize::try_from(*seq) else {
                bail!("JetStream seq {seq} does not fit into usize");
            };
            Ok((seq, entry.clone()))
        })
        .collect::<Result<_>>()?;
    Ok(apply_log_mutations(&raw_with_seq)
        .into_iter()
        .map(|(seq, entry)| {
            // SAFETY: effective seqs are a subset of input seqs. Resolver only
            // deletes/replaces existing entries, and replacements inherit the
            // EditEntries seq, so no new seq can exceed input JetStream seq range.
            (u64::try_from(seq).expect("effective seq fits u64"), entry)
        })
        .collect())
}

/// Variant that accepts a session name for logging context.
pub fn apply_log_mutations_with_name(
    raw_entries: &[(usize, SessionLogEntry)],
    name: &str,
) -> Vec<(usize, SessionLogEntry)> {
    let mut effective_entries = Vec::new();

    for (seq, entry) in raw_entries {
        match entry {
            SessionLogEntry::Rewind { after_seq } => {
                // Rewind can only reference entries that come before it in the log
                if !effective_entries
                    .iter()
                    .any(|(existing_seq, _)| existing_seq == after_seq)
                {
                    log::warn!(
                        "Skipping rewind entry #{seq} in session {name}: after_seq {after_seq} not present in replay state"
                    );
                    continue;
                }
                effective_entries.retain(|(existing_seq, _)| *existing_seq <= *after_seq);
            }
            SessionLogEntry::EditEntries {
                from,
                to,
                replacements,
            } => {
                if from > to {
                    log::warn!(
                        "Skipping edit_entries entry #{seq} in session {name}: invalid range [{from}, {to}]"
                    );
                    continue;
                }
                // Note: to >= seq check is SKIPPED intentionally for NATS sequences
                // which start at 1 (not 0). The validation that from/to reference
                // earlier entries is done by checking they exist in effective_entries.

                let Some(start_idx) = effective_entries
                    .iter()
                    .position(|(existing_seq, _)| existing_seq == from)
                else {
                    log::warn!(
                        "Skipping edit_entries entry #{seq} in session {name}: from seq {from} not present in replay state"
                    );
                    continue;
                };
                let Some(end_idx) = effective_entries
                    .iter()
                    .rposition(|(existing_seq, _)| existing_seq == to)
                else {
                    log::warn!(
                        "Skipping edit_entries entry #{seq} in session {name}: to seq {to} not present in replay state"
                    );
                    continue;
                };
                if start_idx > end_idx {
                    log::warn!(
                        "Skipping edit_entries entry #{seq} in session {name}: range [{from}, {to}] not in replay order"
                    );
                    continue;
                }

                let parsed_replacements: Vec<_> = replacements
                    .iter()
                    .enumerate()
                    .filter_map(|(replacement_idx, replacement)| {
                        match serde_yaml::from_str::<SessionLogEntry>(replacement) {
                            Ok(parsed) => {
                                // Replacements inherit EditEntries seq because originals are
                                // logically removed from effective stream. Future rewind/edit
                                // operations must target mutation seq, not replaced seqs.
                                Some((*seq, parsed))
                            }
                            Err(err) => {
                                log::warn!(
                                    "Skipping replacement #{replacement_idx} in edit_entries entry #{seq} for session {name}: {err}"
                                );
                                None
                            }
                        }
                    })
                    .collect();

                effective_entries.splice(start_idx..=end_idx, parsed_replacements);
            }
            // TurnEnd is durable control metadata, not a logical transcript
            // row. Drop it from effective history so it cannot shift the
            // user-visible logical sequence numbers.
            SessionLogEntry::TurnEnd { .. }
            | SessionLogEntry::AdmissionClosed { .. }
            | SessionLogEntry::Unknown => {}
            _ => effective_entries.push((*seq, entry.clone())),
        }
    }

    effective_entries
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalEntryRef<P> {
    pub logical_index: usize,
    pub physical_seq: P,
}

pub trait PhysicalSessionEntry {
    type PhysicalSeq: Copy;

    fn physical_seq(&self) -> Self::PhysicalSeq;
    fn entry(&self) -> &SessionLogEntry;
}

impl PhysicalSessionEntry for (usize, SessionLogEntry) {
    type PhysicalSeq = usize;

    fn physical_seq(&self) -> Self::PhysicalSeq {
        self.0
    }

    fn entry(&self) -> &SessionLogEntry {
        &self.1
    }
}

impl PhysicalSessionEntry for (u64, SessionLogEntry) {
    type PhysicalSeq = u64;

    fn physical_seq(&self) -> Self::PhysicalSeq {
        self.0
    }

    fn entry(&self) -> &SessionLogEntry {
        &self.1
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveContextWindow<'a, T: PhysicalSessionEntry> {
    entries: &'a [T],
    boundary_index: Option<usize>,
}

impl<'a, T: PhysicalSessionEntry> ActiveContextWindow<'a, T> {
    pub fn entries(&self) -> &'a [T] {
        self.entries
    }

    pub fn boundary_index(&self) -> Option<usize> {
        self.boundary_index
    }

    pub fn logical_entries(&self) -> impl Iterator<Item = LogicalEntryRef<T::PhysicalSeq>> + '_ {
        self.entries
            .iter()
            .enumerate()
            .map(|(logical_index, entry)| LogicalEntryRef {
                logical_index,
                physical_seq: entry.physical_seq(),
            })
    }

    pub fn physical_seq_for_logical(&self, logical_index: usize) -> Option<T::PhysicalSeq> {
        self.entries
            .get(logical_index)
            .map(PhysicalSessionEntry::physical_seq)
    }

    pub fn logical_indices_for_physical(
        &self,
        physical_seq: T::PhysicalSeq,
    ) -> impl Iterator<Item = usize> + '_
    where
        T::PhysicalSeq: PartialEq,
    {
        self.logical_entries()
            .filter(move |entry| entry.physical_seq == physical_seq)
            .map(|entry| entry.logical_index)
    }

    pub fn is_protected_logical_index(&self, logical_index: usize) -> bool {
        self.entries
            .get(logical_index)
            .map(PhysicalSessionEntry::entry)
            .is_some_and(is_context_boundary)
    }
}

pub fn active_context_window<T: PhysicalSessionEntry>(entries: &[T]) -> ActiveContextWindow<'_, T> {
    let start = after_last(entries, |entry| is_context_boundary(entry.entry()));
    ActiveContextWindow {
        entries: &entries[start..],
        boundary_index: start.checked_sub(1),
    }
}

/// Where the suffix after the last entry matching `boundary` begins, or 0 when
/// nothing matches. Every boundary in this module -- a compaction point, a turn
/// barrier, a turn terminator -- cuts the log the same way, so they all read
/// their suffix from here rather than repeating the off-by-one.
fn after_last<T>(entries: &[T], boundary: impl Fn(&T) -> bool) -> usize {
    entries
        .iter()
        .rposition(boundary)
        .map_or(0, |index| index + 1)
}

fn is_context_boundary(entry: &SessionLogEntry) -> bool {
    matches!(entry, SessionLogEntry::Compress { .. })
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrphanToolCalls {
    pub seq: u64,
    pub calls: Vec<ToolCall>,
}

// `ToolCall` doesn't implement `Eq` (it holds a `serde_json::Value`
// argument bag), so neither this enum nor `OrphanToolCalls` can derive it;
// `PartialEq` is all `assert_eq!`/`matches!` in the tests need.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnStatus {
    Idle,
    /// The last terminator is a Cancel and at least one ToolCalls entry before
    /// it has no ToolResults anywhere in the log. The worker must wind up.
    InterruptedPendingWindUp {
        cancel_seq: u64,
        cancellation_id: Option<String>,
        orphans: Vec<OrphanToolCalls>,
    },
    /// A user message follows the last terminator; `orphans` are ToolCalls in
    /// this turn without results.
    InFlightResumable {
        orphans: Vec<OrphanToolCalls>,
    },
}

#[derive(Debug, Clone)]
pub struct ReconstructedState {
    pub turn_status: TurnStatus,
    pub next_turn_messages: Vec<Message>,
    pub resumable_ctx: Option<ResumableCtx>,
}

#[derive(Debug, Clone)]
pub struct ResumableCtx {
    pub last_user: Option<Message>,
    pub last_assistant: Option<AssistantTurn>,
    pub pending_tool_results: Vec<ToolOutput>,
    pub fence_token: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum AssistantTurn {
    Message(Message),
    ToolCalls {
        text: String,
        thought: Option<String>,
        calls: Vec<ToolCall>,
    },
}

/// Reconstruct session state from raw log entries.
///
/// This function applies mutation entries (EditEntries, Rewind) automatically
/// before reconstruction, so retract/edit operations are honored.
///
/// For direct control over mutation resolution, use `apply_log_mutations` then
/// `reconstruct_state_effective`.
pub fn reconstruct_state(entries: &[SessionLogEntry]) -> ReconstructedState {
    // Apply mutations first: convert raw entries to effective entries
    // Use 0-based indexing for local entries
    let raw_with_seq: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (i, e.clone()))
        .collect();
    let effective_entries = apply_log_mutations(&raw_with_seq);

    // Convert to the format expected by reconstruct_state_with_seq
    reconstruct_state_effective(&effective_entries)
}

/// Reconstruct session state from entries with NATS JetStream sequence numbers.
///
/// This function applies mutation entries (EditEntries, Rewind) automatically
/// before reconstruction, so retract/edit operations are honored.
///
/// NATS sequences start at 1, not 0.
pub fn reconstruct_state_from_nats(entries: &[(u64, SessionLogEntry)]) -> ReconstructedState {
    // Convert u64 sequences to usize once upfront, avoiding the double round-trip
    // through apply_log_mutations_nats (which would convert u64→usize→u64, then we'd
    // convert back to usize for reconstruct_state_effective).
    let raw_with_usize: Vec<_> = match entries
        .iter()
        .map(|(seq, entry)| {
            usize::try_from(*seq)
                .map(|s| (s, entry.clone()))
                .map_err(|_| format!("JetStream seq {seq} does not fit into usize"))
        })
        .collect::<Result<_, _>>()
    {
        Ok(v) => v,
        Err(err) => {
            log::warn!("failed to convert NATS sequences during reconstruction: {err}");
            return reconstruct_state_effective(&[]);
        }
    };
    let effective_entries = apply_log_mutations(&raw_with_usize);
    reconstruct_state_effective(&effective_entries)
}

/// Reconstruct from pre-resolved effective entries (mutations already applied).
pub fn reconstruct_state_effective(entries: &[(usize, SessionLogEntry)]) -> ReconstructedState {
    let with_seq: Vec<_> = entries
        .iter()
        .map(|(seq, e)| (Some(*seq), e.clone()))
        .collect();
    reconstruct_state_with_seq(&with_seq)
}

/// Variant that accepts entries with JetStream sequence numbers attached.
///
/// IMPORTANT: Callers should use `reconstruct_state` or ensure they pass
/// already-resolved entries. This function does NOT apply mutations.
pub fn reconstruct_state_with_seq(
    entries: &[(Option<usize>, SessionLogEntry)],
) -> ReconstructedState {
    let split = after_last(entries, |(_, entry)| is_terminal_barrier(entry));
    let mut replay = ReplayAccumulator::default();
    // Compaction re-logs kept user rows after the Compress marker under their
    // original ids. A keep plan can retain an answered prompt without its
    // assistant reply, so a copy would otherwise resurface in
    // `next_turn_messages` as pending input for the next invocation and get
    // silently re-executed (issue #2493). Seed the seen-id set with every
    // pre-barrier user id, settled or not; replay then treats their copies
    // as non-pending.
    replay.seed_settled_user_ids(&entries[..split]);
    for (idx, entry) in &entries[split..] {
        replay.apply_entry_with_seq(*idx, entry);
    }

    replay.finish()
}

#[derive(Debug, Default)]
struct ReplayAccumulator {
    next_turn_messages: Vec<Message>,
    resumable_last_user: Option<Message>,
    resumable_last_assistant: Option<AssistantTurn>,
    pending_tool_results: Vec<ToolOutput>,
    active_fence_token: Option<u64>,
    /// ToolCalls of the current turn that have no ToolResults yet, in order.
    open_calls: Vec<OrphanToolCalls>,
    /// Set by Cancel: the interrupted turn's still-open calls and the Cancel identity.
    interrupted: Option<(u64, Option<String>, Vec<OrphanToolCalls>)>,
    /// User message ids already replayed (or answered before the replay
    /// window), so compaction copies of the same admission are skipped
    /// instead of resurfacing as pending input.
    seen_user_ids: std::collections::HashSet<String>,
    /// The last user message before the replay barrier. A steered
    /// continuation round (issue #2774) runs below the barrier's terminator
    /// but is initiated by that row, so an in-flight round whose window has
    /// no user message resumes with it.
    last_pre_barrier_user: Option<Message>,
}

impl ReplayAccumulator {
    #[allow(dead_code)]
    fn apply_entry(&mut self, entry: &SessionLogEntry) {
        self.apply_entry_with_seq(None, entry);
    }

    fn apply_entry_with_seq(&mut self, log_seq: Option<usize>, entry: &SessionLogEntry) {
        match entry {
            SessionLogEntry::Cancel {
                cancellation_id, ..
            } => self.on_cancel(
                log_seq.map_or(0, |s| u64::try_from(s).unwrap_or(0)),
                cancellation_id.clone(),
            ),
            SessionLogEntry::Message {
                id, role, content, ..
            } if role.is_user() => {
                // Timing notices are non-executable context: don't treat them as prompts.
                // Use the shared classifier to ensure only valid timing notices are skipped.
                if crate::timing_identity::is_timing_notice(&content.to_text()) {
                    return;
                }
                // Runtime notes (sub-agent starts, cancels) and
                // hook-added context rows are context too. Replay
                // synthesized the notes from control events and event hooks
                // appended the context mid-turn; a compaction re-log
                // persists both as user rows, and they must not be
                // executed or queued as pending input.
                if crate::runtime_note::is_runtime_context_id(id.as_deref()) {
                    return;
                }
                self.on_user_message_with_seq(log_seq, entry)
            }
            SessionLogEntry::Message { role, .. } if role.is_assistant() => {
                self.on_assistant_message(entry)
            }
            SessionLogEntry::ToolCalls { calls, .. } => {
                self.open_calls.push(OrphanToolCalls {
                    seq: log_seq.map_or(0, |s| u64::try_from(s).unwrap_or(0)),
                    calls: calls.clone(),
                });
                self.on_tool_calls(entry)
            }
            SessionLogEntry::ToolResults { results, .. } => {
                self.close_calls(results);
                self.on_tool_results(results)
            }
            _ => {}
        }
    }

    fn finish(self) -> ReconstructedState {
        let is_resumable = matches!(
            self.resumable_last_assistant,
            Some(AssistantTurn::ToolCalls { .. })
        );

        if let Some((cancel_seq, cancellation_id, orphans)) = self.interrupted {
            if !orphans.is_empty() {
                // The Cancel still has tool calls nobody answered. This holds
                // regardless of anything queued after the Cancel: the worker
                // owes those calls a result before the turn can be considered
                // over, so report the accumulated next_turn_messages too
                // rather than dropping a steering message on the floor.
                return ReconstructedState {
                    turn_status: TurnStatus::InterruptedPendingWindUp {
                        cancel_seq,
                        cancellation_id,
                        orphans,
                    },
                    next_turn_messages: self.next_turn_messages,
                    resumable_ctx: None,
                };
            }
            if self.next_turn_messages.is_empty() {
                return ReconstructedState {
                    turn_status: TurnStatus::Idle,
                    next_turn_messages: Vec::new(),
                    resumable_ctx: None,
                };
            }
            // No tool call is still waiting on a result (either none were
            // made, or all were answered), and a user message followed the
            // Cancel: the interruption is fully resolved, so fall through
            // and report the new turn's messages normally.
        }

        if !self.next_turn_messages.is_empty() && !is_resumable {
            return ReconstructedState {
                turn_status: TurnStatus::Idle,
                next_turn_messages: self.next_turn_messages,
                resumable_ctx: None,
            };
        }

        let next_turn_messages = self.next_turn_messages;
        ReconstructedState {
            turn_status: if is_resumable {
                TurnStatus::InFlightResumable {
                    orphans: self.open_calls,
                }
            } else {
                TurnStatus::Idle
            },
            next_turn_messages: if is_resumable {
                next_turn_messages
            } else {
                Vec::new()
            },
            resumable_ctx: is_resumable.then_some(ResumableCtx {
                last_user: self.resumable_last_user,
                last_assistant: self.resumable_last_assistant,
                pending_tool_results: self.pending_tool_results,
                fence_token: self.active_fence_token,
            }),
        }
    }

    /// Remove any open call (queued or already recorded on an interrupted
    /// turn) that this batch of results answers. A round with several calls
    /// can be answered partially: only the answered calls are dropped from
    /// an entry, and the entry itself is dropped only once every call in it
    /// has been answered (an unset `id` never counts as answered).
    fn close_calls(&mut self, results: &[ToolOutput]) {
        let answered: std::collections::HashSet<&str> =
            results.iter().filter_map(|r| r.id.as_deref()).collect();
        let close = |orphans: &mut Vec<OrphanToolCalls>| {
            for orphan in orphans.iter_mut() {
                orphan
                    .calls
                    .retain(|c| !c.id.as_deref().is_some_and(|id| answered.contains(id)));
            }
            orphans.retain(|o| !o.calls.is_empty());
        };
        close(&mut self.open_calls);
        if let Some((_, _, orphans)) = self.interrupted.as_mut() {
            close(orphans);
        }
    }

    fn on_cancel(&mut self, seq: u64, cancellation_id: Option<String>) {
        let mut orphans = std::mem::take(&mut self.open_calls);
        // A repeated Cancel with no intervening ToolCalls/ToolResults (a
        // client retrying cancellation, or two independent cancel sources)
        // must not forget orphans the previous Cancel already recorded: carry
        // them forward and only update the cancel identity to the latest.
        if let Some((_, _, mut previous_orphans)) = self.interrupted.take() {
            previous_orphans.append(&mut orphans);
            orphans = previous_orphans;
        }
        self.interrupted = Some((seq, cancellation_id, orphans));
        self.next_turn_messages.clear();
        self.resumable_last_user = None;
        self.resumable_last_assistant = None;
        self.pending_tool_results.clear();
        self.active_fence_token = None;
    }

    #[allow(dead_code)]
    fn on_user_message(&mut self, entry: &SessionLogEntry) {
        self.on_user_message_with_seq(None, entry);
    }

    /// Seed the seen-id set with every user message id before the replay
    /// window, answered or not. Compaction can re-log any kept row after the
    /// barrier under its original id, and a copy of a pre-barrier prompt must
    /// not resurface as pending input. The copy's history text reaches the
    /// model through `active_context_window`, which replays the post-Compress
    /// window; this set only keeps the copy out of `next_turn_messages`.
    fn seed_settled_user_ids(&mut self, entries: &[(Option<usize>, SessionLogEntry)]) {
        for (log_seq, entry) in entries {
            let SessionLogEntry::Message {
                id, role, content, ..
            } = entry
            else {
                continue;
            };
            if !role.is_user() {
                continue;
            }
            // Every user id is seeded, settled or not: a compaction copy of
            // any pre-barrier row must not resurface as pending input. The
            // initiating-user fallback below is different: it must name an
            // executable row, so it applies the same timing-notice and
            // runtime-context filters as the normal user-message path, and
            // skips non-executable rows instead of adopting them.
            if let Some(id) = id {
                if !self.seen_user_ids.insert(id.clone()) {
                    // Already seen: this is a re-logged copy, and the
                    // original occurrence stays the seeded fallback —
                    // first occurrence wins, matching the live path's
                    // dedupe.
                    continue;
                }
            }
            if crate::timing_identity::is_timing_notice(&content.to_text())
                || crate::runtime_note::is_runtime_context_id(id.as_deref())
            {
                continue;
            }
            if let Some(message) = cloned_message(entry) {
                // The resume path keys the initiating user row by its
                // durable sequence, so keep it attached.
                let mut message = message;
                message.log_seq = *log_seq;
                self.last_pre_barrier_user = Some(message);
            }
        }
    }

    fn on_user_message_with_seq(&mut self, log_seq: Option<usize>, entry: &SessionLogEntry) {
        let Some(mut message) = cloned_message(entry) else {
            return;
        };
        // Attach log_seq if provided
        if let Some(seq) = log_seq {
            message.log_seq = Some(seq);
        }
        // A repeated id is a compaction copy of a row already replayed (or
        // settled before the window): the copy still replays as history via
        // `active_context_window`, but it is not pending input for the next
        // turn.
        if let Some(id) = &message.id {
            if !self.seen_user_ids.insert(id.clone()) {
                return;
            }
        }

        // A user message never clears `interrupted`: if the Cancel it
        // followed left tool calls unanswered, the turn still owes the
        // worker a wind-up regardless of what the user says next (see
        // `finish`). Messages queued before the Cancel were already
        // discarded there, so there is nothing left to clear here.
        if matches!(
            self.resumable_last_assistant,
            Some(AssistantTurn::ToolCalls { .. })
        ) {
            self.next_turn_messages.push(message);
            return;
        }

        self.next_turn_messages.push(message.clone());
        self.resumable_last_user = None;
        self.resumable_last_assistant = None;
        self.pending_tool_results.clear();
        self.active_fence_token = None;
    }

    fn on_assistant_message(&mut self, _entry: &SessionLogEntry) {
        self.next_turn_messages.clear();
        self.resumable_last_user = None;
        self.resumable_last_assistant = None;
        self.pending_tool_results.clear();
        self.active_fence_token = None;
        self.interrupted = None;
    }

    fn on_tool_calls(&mut self, entry: &SessionLogEntry) {
        if self.interrupted.is_some() {
            return;
        }

        let SessionLogEntry::ToolCalls {
            text,
            thought,
            calls,
            fence_token,
            ..
        } = entry
        else {
            return;
        };

        // A later tool round usually has no newly queued user message: keep
        // the user that initiated the in-flight turn in that case. When a
        // user message was injected between rounds, promote its latest seq to
        // the resume cursor and consume the queued block into this turn.
        if let Some(last_user) = self.next_turn_messages.last().cloned() {
            self.resumable_last_user = Some(last_user);
            self.next_turn_messages.clear();
        } else if self.resumable_last_user.is_none() {
            // A steered continuation round (issue #2774) starts below the
            // replay barrier's terminator: its initiating user row was
            // seeded, not queued, so resume with that row instead of
            // refusing the in-flight round.
            self.resumable_last_user = self.last_pre_barrier_user.clone();
        }
        self.resumable_last_assistant = Some(AssistantTurn::ToolCalls {
            text: text.clone(),
            thought: thought.clone(),
            calls: calls.clone(),
        });
        self.pending_tool_results.clear();
        self.active_fence_token = *fence_token;
    }

    fn on_tool_results(&mut self, results: &[ToolOutput]) {
        if self.interrupted.is_none()
            && matches!(
                self.resumable_last_assistant,
                Some(AssistantTurn::ToolCalls { .. })
            )
        {
            self.pending_tool_results = results.to_vec();
        }
    }
}

fn cloned_message(entry: &SessionLogEntry) -> Option<Message> {
    let SessionLogEntry::Message {
        id,
        role,
        content,
        timestamp,
        ..
    } = entry
    else {
        return None;
    };

    Some(Message {
        role: *role,
        content: content.clone(),
        id: id.clone(),
        log_seq: None,
        log_timestamp: *timestamp,
    })
}

#[allow(dead_code)]
fn entries_after_last_barrier(entries: &[SessionLogEntry]) -> &[SessionLogEntry] {
    &entries[after_last(entries, is_terminal_barrier)..]
}

fn is_terminal_barrier(entry: &SessionLogEntry) -> bool {
    // Tool calls live in separate `ToolCalls` entries, so an assistant Message
    // closes a successful turn. Error closes a failed turn and prevents a
    // completed tool round from being resumed after the worker stops.
    //
    // Invariant: a terminal Error ends reconstruction; later user messages
    // start a fresh turn. This barrier is required for budget-terminal handling
    // and also fixes a latent replay gap for ordinary worker errors.
    matches!(
        entry,
        SessionLogEntry::Message {
            role: MessageRole::Assistant,
            ..
        } | SessionLogEntry::Error { .. }
    )
}

/// Builds a "user -> tool calls -> cancel [-> user]" log: a user message, one
/// `ToolCalls` entry that never gets a matching `ToolResults` (an orphan), a
/// `Cancel`, and -- when `trailing_user` is set -- one more user message
/// appended after it. Shared between `tests` (which replays it through
/// `reconstruct_state`, seq-agnostic) and `turn_status_tests` (which needs
/// the explicit NATS sequence numbers for `reconstruct_state_from_nats`).
#[cfg(test)]
fn cancel_after_orphan_tool_call(trailing_user: bool) -> Vec<(u64, SessionLogEntry)> {
    let mut log = vec![
        (
            1,
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: crate::message::MessageContent::Text("go".to_string()),
                timestamp: None,
                fence_token: None,
            },
        ),
        (
            2,
            SessionLogEntry::ToolCalls {
                text: String::new(),
                thought: None,
                calls: vec![ToolCall {
                    name: "bash".to_string(),
                    arguments: serde_json::json!({}),
                    id: Some("c1".to_string()),
                    thought_signature: None,
                    reasoning_provenance: None,
                }],
                timestamp: None,
                fence_token: None,
            },
        ),
        (
            3,
            SessionLogEntry::cancel_request("x".to_string(), "tui:t".to_string()),
        ),
    ];
    if trailing_user {
        log.push((
            4,
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: crate::message::MessageContent::Text("steer".to_string()),
                timestamp: None,
                fence_token: None,
            },
        ));
    }
    log
}

/// A `ToolResults` entry answering call id `"c1"` with an ok result. Shared
/// between `tests::tool_results` and `turn_status_tests::results`, which
/// otherwise built the same `ToolOutput` independently; neither module's
/// assertions depend on the specific id/name, only on a result existing.
#[cfg(test)]
fn tool_result_ok() -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        results: vec![ToolOutput {
            user_surfaces: Vec::new(),
            id: Some("c1".to_string()),
            name: "bash".to_string(),
            output: serde_json::json!({"ok": true}),
            markdown: None,
            content: Vec::new(),
            switch_agent: None,
        }],
        timestamp: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::MessageContent;
    use serde_json::json;

    fn worker_error(fence_token: u64) -> SessionLogEntry {
        SessionLogEntry::Error {
            message: "worker failed".to_string(),
            fence_token,
            timestamp: None,
        }
    }
    #[test]
    fn empty_log_is_idle_with_no_next_turn_messages() {
        assert_case(
            vec![],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn barrier_only_is_idle_with_no_next_turn_messages() {
        assert_case(
            vec![final_assistant("done")],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn error_is_terminal_and_later_user_starts_next_turn() {
        let failed_turn = vec![
            user_message("u1"),
            tool_calls_assistant(7),
            tool_results(),
            worker_error(7),
        ];
        assert_case(
            failed_turn.clone(),
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );

        assert_case(
            failed_turn
                .into_iter()
                .chain([user_message("u2")])
                .collect(),
            ExpectedState::Idle {
                next_turn_messages: &["u2"],
            },
        );
    }

    #[test]
    fn post_barrier_single_user_folds_into_next_turn_messages() {
        assert_case(
            vec![final_assistant("done"), user_message("u1")],
            ExpectedState::Idle {
                next_turn_messages: &["u1"],
            },
        );
    }

    #[test]
    fn post_barrier_multiple_users_fold_in_order() {
        assert_case(
            vec![
                final_assistant("done"),
                user_message("u1"),
                user_message("u2"),
                user_message("u3"),
            ],
            ExpectedState::Idle {
                next_turn_messages: &["u1", "u2", "u3"],
            },
        );
    }

    #[test]
    fn tool_calls_after_post_barrier_user_are_resumable() {
        assert_case(
            vec![
                final_assistant("done"),
                user_message("u1"),
                tool_calls_assistant(7),
            ],
            ExpectedState::Resumable {
                fence_token: Some(7),
                last_user: Some("u1"),
                assistant: ExpectedAssistant::ToolCalls,
                pending_tool_results_len: 0,
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn users_after_tool_calls_queue_for_next_turn() {
        assert_case(
            vec![
                final_assistant("done"),
                user_message("u1"),
                tool_calls_assistant(7),
                user_message("u2"),
            ],
            ExpectedState::Resumable {
                fence_token: Some(7),
                last_user: Some("u1"),
                assistant: ExpectedAssistant::ToolCalls,
                pending_tool_results_len: 0,
                next_turn_messages: &["u2"],
            },
        );
    }

    #[test]
    fn tool_results_without_matching_tool_calls_are_ignored() {
        assert_case(
            vec![final_assistant("done"), tool_results()],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn tool_results_attach_to_resumable_ctx_but_keep_queued_users() {
        assert_case(
            vec![
                final_assistant("done"),
                user_message("u1"),
                tool_calls_assistant(7),
                user_message("u2"),
                tool_results(),
            ],
            ExpectedState::Resumable {
                fence_token: Some(7),
                last_user: Some("u1"),
                assistant: ExpectedAssistant::ToolCalls,
                pending_tool_results_len: 1,
                next_turn_messages: &["u2"],
            },
        );
    }

    fn assert_later_tool_round(
        injected_user: Option<&str>,
        queued_user: Option<&str>,
        expected_last_user: &str,
        expected_queued_users: &[&str],
    ) {
        let mut entries = vec![
            final_assistant("done"),
            user_message("u1"),
            tool_calls_assistant(7),
        ];
        entries.extend(injected_user.map(user_message));
        entries.extend([tool_results(), tool_calls_assistant(8)]);
        entries.extend(queued_user.map(user_message));
        assert_case(
            entries,
            ExpectedState::Resumable {
                fence_token: Some(8),
                last_user: Some(expected_last_user),
                assistant: ExpectedAssistant::ToolCalls,
                pending_tool_results_len: 0,
                next_turn_messages: expected_queued_users,
            },
        );
    }

    #[test]
    fn later_tool_round_preserves_the_correct_user_position() {
        assert_later_tool_round(None, None, "u1", &[]);
        assert_later_tool_round(Some("injected"), None, "injected", &[]);
        assert_later_tool_round(None, Some("queued"), "u1", &["queued"]);
    }

    /// The shared cancel-after-orphan log behind a turn barrier, replayed
    /// without sequence numbers the way `reconstruct_state` reads it.
    fn barrier_then_cancel_after_orphan(trailing_user: bool) -> Vec<SessionLogEntry> {
        let mut entries = vec![final_assistant("done")];
        entries.extend(
            cancel_after_orphan_tool_call(trailing_user)
                .into_iter()
                .map(|(_, entry)| entry),
        );
        entries
    }

    #[test]
    fn cancel_after_tool_calls_marks_inflight_cancelled() {
        assert_case(
            barrier_then_cancel_after_orphan(false),
            ExpectedState::Cancelled {
                next_turn_messages: &[],
            },
        );
    }

    /// The cancelled tool call is still unanswered, so a message sent while
    /// wind-up is pending does not clear it back to a plain new turn: the
    /// worker still owes the call a result (see `turn_status_tests` for the
    /// precise `InterruptedPendingWindUp` shape this produces).
    #[test]
    fn user_after_cancel_keeps_pending_wind_up_when_orphan_is_unanswered() {
        assert_case(
            barrier_then_cancel_after_orphan(true),
            ExpectedState::Cancelled {
                next_turn_messages: &["steer"],
            },
        );
    }

    /// The second Cancel must not forget the first Cancel's still-unanswered
    /// orphan: the tool call from `tool_calls_assistant(7)` never got a
    /// result, so this stays a pending wind-up under the latest cancel's seq
    /// rather than collapsing to `Idle`.
    #[test]
    fn latest_cancel_tombstone_wins() {
        let state = reconstruct_state(&[
            final_assistant("done"),
            user_message("u1"),
            tool_calls_assistant(7),
            cancel(7),
            cancel(8),
        ]);
        match state.turn_status {
            TurnStatus::InterruptedPendingWindUp {
                cancel_seq,
                orphans,
                ..
            } => {
                assert_eq!(cancel_seq, 4, "the latest cancel's own log seq wins");
                assert_eq!(orphans.len(), 1);
            }
            other => panic!("expected wind-up under the latest cancel, got {other:?}"),
        }
        assert!(state.next_turn_messages.is_empty());
    }

    #[test]
    fn cancel_without_barrier_is_cancelled() {
        assert_case(
            vec![cancel(9)],
            ExpectedState::Cancelled {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn tool_results_without_tool_calls_after_barrier_stay_idle() {
        assert_case(
            vec![final_assistant("done"), tool_results()],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn final_assistant_message_is_barrier_even_after_cancelled_tail() {
        assert_case(
            vec![cancel(3), final_assistant("done")],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    #[test]
    fn fenced_final_assistant_is_a_barrier() {
        // Worker-originated (NATS HA) final assistant messages carry a fence_token.
        // They MUST still be recognized as turn barriers, otherwise the worker
        // re-folds already-answered user messages and re-runs completed turns.
        assert_case(
            vec![user_message("u1"), fenced_final_assistant("done", 5)],
            ExpectedState::Idle {
                next_turn_messages: &[],
            },
        );
    }

    fn to_yaml(entry: &SessionLogEntry) -> String {
        serde_yaml::to_string(entry).expect("serialize replacement")
    }

    fn edited_user_replacement_yaml() -> String {
        serde_yaml::to_string(&SessionLogEntry::Message {
            id: Some("edited-id".to_string()),
            role: MessageRole::User,
            content: MessageContent::Text("edited".to_string()),
            timestamp: None,
            fence_token: None,
        })
        .expect("serialize replacement")
    }

    fn apply_edit_replacement_case(
        from: usize,
        to: usize,
        replacements: Vec<String>,
        prefix_entries: Vec<(usize, SessionLogEntry)>,
        edit_seq: usize,
        suffix_entries: Vec<(usize, SessionLogEntry)>,
    ) -> Vec<(usize, SessionLogEntry)> {
        let mut entries = prefix_entries;
        entries.push((
            edit_seq,
            SessionLogEntry::EditEntries {
                from,
                to,
                replacements,
            },
        ));
        entries.extend(suffix_entries);
        apply_log_mutations(&entries)
    }

    #[test]
    fn edit_entries_replacement_yaml_is_applied() {
        let effective = apply_edit_replacement_case(
            1,
            1,
            vec![edited_user_replacement_yaml()],
            vec![(1, user_message("original"))],
            2,
            vec![],
        );

        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].0, 2);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "edited");
    }

    /// Apply `[first, second, edit]` and assert the malformed `edit` was skipped,
    /// leaving the original two user messages untouched.
    fn assert_edit_is_skipped(edit: SessionLogEntry) {
        let effective = apply_log_mutations(&[
            (1, user_message("first")),
            (2, user_message("second")),
            (3, edit),
        ]);

        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].0, 1);
        assert_eq!(effective[1].0, 2);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "first");
        assert_eq!(message_text(&entry_as_message(&effective[1].1)), "second");
    }

    #[test]
    fn edit_entries_invalid_range_is_skipped() {
        assert_edit_is_skipped(SessionLogEntry::EditEntries {
            from: 2,
            to: 1,
            replacements: vec![edited_user_replacement_yaml()],
        });
    }

    #[test]
    fn edit_entries_missing_from_seq_is_skipped() {
        assert_edit_is_skipped(SessionLogEntry::EditEntries {
            from: 99,
            to: 2,
            replacements: vec![edited_user_replacement_yaml()],
        });
    }

    #[test]
    fn edit_entries_missing_to_seq_is_skipped() {
        assert_edit_is_skipped(SessionLogEntry::EditEntries {
            from: 1,
            to: 99,
            replacements: vec![edited_user_replacement_yaml()],
        });
    }

    #[test]
    fn edit_entries_not_in_replay_order_is_skipped() {
        let effective = apply_log_mutations(&[
            (1, user_message("first")),
            (2, user_message("second")),
            (
                3,
                SessionLogEntry::EditEntries {
                    from: 1,
                    to: 1,
                    replacements: vec![to_yaml(&user_message("first replacement one"))],
                },
            ),
            (
                4,
                SessionLogEntry::EditEntries {
                    from: 2,
                    to: 3,
                    replacements: vec![edited_user_replacement_yaml()],
                },
            ),
        ]);

        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].0, 3);
        assert_eq!(effective[1].0, 2);
        assert_eq!(
            message_text(&entry_as_message(&effective[0].1)),
            "first replacement one"
        );
        assert_eq!(message_text(&entry_as_message(&effective[1].1)), "second");
    }

    #[test]
    fn rewind_missing_after_seq_is_skipped() {
        let effective = apply_log_mutations(&[
            (1, user_message("first")),
            (2, final_assistant("done")),
            (3, SessionLogEntry::Rewind { after_seq: 99 }),
        ]);

        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].0, 1);
        assert_eq!(effective[1].0, 2);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "first");
        assert_eq!(message_text(&entry_as_message(&effective[1].1)), "done");
    }

    #[test]
    fn edit_entries_all_malformed_replacements_delete_target_range() {
        let effective = apply_log_mutations(&[
            (1, user_message("first")),
            (2, user_message("second")),
            (
                3,
                SessionLogEntry::EditEntries {
                    from: 1,
                    to: 2,
                    replacements: vec![": not valid yaml for session entry".to_string()],
                },
            ),
            (4, user_message("tail")),
        ]);

        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].0, 4);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "tail");
    }

    #[test]
    fn edit_entries_malformed_replacement_is_dropped_while_valid_one_is_applied() {
        let effective = apply_edit_replacement_case(
            1,
            2,
            vec![
                edited_user_replacement_yaml(),
                ": not valid yaml for session entry".to_string(),
            ],
            vec![(1, user_message("original")), (2, final_assistant("done"))],
            3,
            vec![],
        );

        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].0, 3);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "edited");
    }

    #[test]
    fn rewind_truncates_effective_entries_after_prior_edit() {
        let effective = apply_edit_replacement_case(
            1,
            1,
            vec![edited_user_replacement_yaml()],
            vec![(1, user_message("original"))],
            2,
            vec![
                (3, final_assistant("done")),
                (4, SessionLogEntry::Rewind { after_seq: 2 }),
            ],
        );

        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].0, 2);
        assert_eq!(message_text(&entry_as_message(&effective[0].1)), "edited");
    }

    #[test]
    fn post_fenced_barrier_user_folds_into_next_turn() {
        assert_case(
            vec![
                user_message("u1"),
                fenced_final_assistant("answer1", 5),
                user_message("u2"),
            ],
            ExpectedState::Idle {
                next_turn_messages: &["u2"],
            },
        );
    }

    enum ExpectedState<'a> {
        Idle {
            next_turn_messages: &'a [&'a str],
        },
        Resumable {
            fence_token: Option<u64>,
            last_user: Option<&'a str>,
            assistant: ExpectedAssistant,
            pending_tool_results_len: usize,
            next_turn_messages: &'a [&'a str],
        },
        Cancelled {
            next_turn_messages: &'a [&'a str],
        },
    }

    enum ExpectedAssistant {
        ToolCalls,
    }

    fn assert_case(entries: Vec<SessionLogEntry>, expected: ExpectedState<'_>) {
        let state = reconstruct_state(&entries);
        match expected {
            ExpectedState::Idle { next_turn_messages } => {
                assert_eq!(state.turn_status, TurnStatus::Idle);
                assert_next_turn_messages(&state.next_turn_messages, next_turn_messages);
                assert!(state.resumable_ctx.is_none());
            }
            ExpectedState::Resumable {
                fence_token,
                last_user,
                assistant,
                pending_tool_results_len,
                next_turn_messages,
            } => {
                assert!(matches!(
                    state.turn_status,
                    TurnStatus::InFlightResumable { .. }
                ));
                assert_next_turn_messages(&state.next_turn_messages, next_turn_messages);
                let ctx = state.resumable_ctx.expect("resumable ctx");
                assert_eq!(ctx.fence_token, fence_token);
                assert_eq!(
                    ctx.last_user.as_ref().map(message_text).as_deref(),
                    last_user
                );
                match assistant {
                    ExpectedAssistant::ToolCalls => {
                        assert!(matches!(
                            ctx.last_assistant,
                            Some(AssistantTurn::ToolCalls { .. })
                        ));
                    }
                }
                assert_eq!(ctx.pending_tool_results.len(), pending_tool_results_len);
            }
            ExpectedState::Cancelled { next_turn_messages } => {
                assert!(matches!(
                    state.turn_status,
                    TurnStatus::Idle | TurnStatus::InterruptedPendingWindUp { .. }
                ));
                assert_next_turn_messages(&state.next_turn_messages, next_turn_messages);
                assert!(state.resumable_ctx.is_none());
            }
        }
    }

    fn assert_next_turn_messages(messages: &[Message], expected: &[&str]) {
        let actual: Vec<_> = messages.iter().map(message_text).collect();
        assert_eq!(actual, expected);
    }

    fn message_text(message: &Message) -> String {
        message.content.to_text()
    }

    fn final_assistant(text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn entry_as_message(entry: &SessionLogEntry) -> Message {
        match entry {
            SessionLogEntry::Message {
                id,
                role,
                content,
                timestamp,
                ..
            } => Message {
                role: *role,
                content: content.clone(),
                id: id.clone(),
                log_seq: None,
                log_timestamp: *timestamp,
            },
            other => panic!("expected message entry, got {other:?}"),
        }
    }

    fn fenced_final_assistant(text: &str, fence_token: u64) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: Some(fence_token),
        }
    }

    fn user_message(text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn tool_calls_assistant(fence_token: u64) -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: "working".to_string(),
            thought: Some("thinking".to_string()),
            calls: vec![ToolCall::new(
                "tool-a".to_string(),
                json!({"arg": 1}),
                Some("call-1".to_string()),
                None,
            )],
            timestamp: None,
            fence_token: Some(fence_token),
        }
    }

    /// A `ToolResults` entry closing out the turn's open tool call. No test
    /// in this module inspects its id/name, so it shares `tool_result_ok`'s
    /// fixed values with `turn_status_tests::results`.
    fn tool_results() -> SessionLogEntry {
        tool_result_ok()
    }

    #[test]
    fn active_context_window_uses_whole_log_without_compaction() {
        let entries = vec![(0_usize, user_message("u1")), (1, final_assistant("a1"))];

        let window = active_context_window(&entries);
        let logical_entries: Vec<_> = window.logical_entries().collect();

        assert_eq!(window.boundary_index(), None);
        assert_eq!(window.entries().len(), 2);
        assert_eq!(
            logical_entries,
            vec![
                LogicalEntryRef {
                    logical_index: 0,
                    physical_seq: 0
                },
                LogicalEntryRef {
                    logical_index: 1,
                    physical_seq: 1
                },
            ]
        );
        assert_eq!(window.physical_seq_for_logical(0), Some(0));
        assert_eq!(window.physical_seq_for_logical(1), Some(1));
        assert!(!window.is_protected_logical_index(0));
    }

    #[test]
    fn active_context_window_starts_after_most_recent_compress() {
        let entries = vec![
            (21_u64, user_message("u1")),
            (22, final_assistant("a1")),
            (
                30,
                SessionLogEntry::Compress {
                    prompt: "summary".to_string(),
                },
            ),
            (31, user_message("u2")),
            (32, final_assistant("a2")),
        ];

        let window = active_context_window(&entries);
        let logical_entries: Vec<_> = window.logical_entries().collect();

        assert_eq!(window.boundary_index(), Some(2));
        assert_eq!(window.entries().len(), 2);
        assert_eq!(
            logical_entries,
            vec![
                LogicalEntryRef {
                    logical_index: 0,
                    physical_seq: 31
                },
                LogicalEntryRef {
                    logical_index: 1,
                    physical_seq: 32
                },
            ]
        );
        assert_eq!(window.physical_seq_for_logical(0), Some(31));
        assert_eq!(
            window.logical_indices_for_physical(30).collect::<Vec<_>>(),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn active_context_window_preserves_many_logical_entries_for_one_physical_seq() {
        let entries = vec![
            (50_u64, user_message("u1")),
            (
                51,
                SessionLogEntry::EditEntries {
                    from: 50,
                    to: 50,
                    replacements: vec![
                        to_yaml(&user_message("u1 clone")),
                        to_yaml(&user_message("u2 clone")),
                        to_yaml(&final_assistant("a1 clone")),
                    ],
                },
            ),
        ];
        let effective = apply_log_mutations_nats(&entries).expect("mutations apply");
        let window = active_context_window(&effective);
        let logical_entries: Vec<_> = window.logical_entries().collect();

        assert_eq!(window.boundary_index(), None);
        assert_eq!(
            logical_entries,
            vec![
                LogicalEntryRef {
                    logical_index: 0,
                    physical_seq: 51
                },
                LogicalEntryRef {
                    logical_index: 1,
                    physical_seq: 51
                },
                LogicalEntryRef {
                    logical_index: 2,
                    physical_seq: 51
                },
            ]
        );
        assert_eq!(window.physical_seq_for_logical(0), Some(51));
        assert_eq!(window.physical_seq_for_logical(1), Some(51));
        assert_eq!(window.physical_seq_for_logical(2), Some(51));
        assert_eq!(
            window.logical_indices_for_physical(51).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    fn cancel(fence_token: u64) -> SessionLogEntry {
        SessionLogEntry::Cancel {
            fence_token,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        }
    }
}

#[cfg(test)]
mod timing_non_executable_tests {
    use super::*;
    use crate::message::{MessageContent, MessageRole};
    use crate::timing_identity::{TimingReceipt, TIMING_HEADER};
    use chrono::{TimeZone, Utc};

    /// Create a valid timing notice with proper JSON receipt
    fn timing_notice() -> SessionLogEntry {
        let origin = Utc.with_ymd_and_hms(2024, 1, 15, 12, 0, 0).unwrap();
        let receipt = TimingReceipt::initial(origin, "inv-123".to_string());
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text(format!(
                "{}{} | Elapsed: 0s",
                TIMING_HEADER,
                receipt.to_json()
            )),
            timestamp: None,
            fence_token: None,
        }
    }

    /// Create a user prompt with reserved header prefix but invalid JSON - should execute normally
    fn user_prompt_with_reserved_prefix(text: &str) -> SessionLogEntry {
        // User prompt with timing-like text but NOT a valid timing notice
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text(format!("{} {}", TIMING_HEADER, text)),
            timestamp: None,
            fence_token: None,
        }
    }

    fn assert_idle_queued_prompts(state: &ReconstructedState, expected: &[&str]) {
        assert!(matches!(state.turn_status, TurnStatus::Idle));
        let actual: Vec<String> = state
            .next_turn_messages
            .iter()
            .map(|m| m.content.to_text())
            .collect();
        assert_eq!(actual.as_slice(), expected);
    }

    fn user_prompt(text: &str, seq: u64) -> (u64, SessionLogEntry) {
        (
            seq,
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: MessageContent::Text(text.to_string()),
                timestamp: None,
                fence_token: None,
            },
        )
    }

    #[test]
    fn timing_notice_between_tool_results_and_user_does_not_advance_prompt_cursor() {
        // Scenario: tool calls -> tool results -> timing notice -> user prompt
        // The timing notice should NOT count as a prompt for next_turn_messages
        let log: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("first prompt", 1),
            (
                2,
                SessionLogEntry::ToolCalls {
                    text: String::new(),
                    thought: None,
                    calls: vec![],
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                3,
                SessionLogEntry::ToolResults {
                    handoff_selection: None,
                    results: vec![],
                    timestamp: None,
                },
            ),
            (4, timing_notice()),
            user_prompt("second prompt", 5),
            // An assistant message acts as barrier
            (
                6,
                SessionLogEntry::Message {
                    id: None,
                    role: MessageRole::Assistant,
                    content: MessageContent::Text("response".to_string()),
                    timestamp: None,
                    fence_token: None,
                },
            ),
        ];

        let state = reconstruct_state_from_nats(&log);
        // Timing notice skipped, second prompt bound to assistant response
        // Turn is now Idle (assistant acted as barrier)
        assert!(matches!(state.turn_status, TurnStatus::Idle));
        // next_turn_messages should be empty since assistant consumed the pending prompt
        assert!(state.next_turn_messages.is_empty());
    }

    #[test]
    fn interleaved_timing_notices_and_user_prompts_preserve_order() {
        // Multiple timing notices interleaved with real user prompts
        let log: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("prompt one", 1),
            (2, timing_notice()),
            user_prompt("prompt two", 3),
            (4, timing_notice()),
            user_prompt("prompt three", 5),
        ];

        let state = reconstruct_state_from_nats(&log);
        // All timing notices skipped, prompts are queued
        assert_idle_queued_prompts(&state, &["prompt one", "prompt two", "prompt three"]);
    }

    #[test]
    fn pending_prompt_seq_ignores_timing_notices() {
        use crate::session_reconstruct::pending_prompt_seq;

        let entries: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("first", 1),
            (2, timing_notice()),
            user_prompt("second", 3),
        ];

        // pending_prompt_seq should return seq 3 (second prompt), skipping timing notice at 2
        assert_eq!(pending_prompt_seq(&entries), Some(3));
    }

    #[test]
    fn latest_prompt_seq_skips_timing_notices() {
        use crate::session_reconstruct::latest_prompt_seq;

        let entries: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("first", 1),
            (2, timing_notice()),
            user_prompt("second", 3),
        ];

        // latest_prompt_seq should return 3 (second prompt), skipping timing notice at 2
        assert_eq!(latest_prompt_seq(&entries), Some(3));
    }

    #[test]
    fn timing_notice_does_not_create_invocation_or_demand_admission() {
        // In resumable context (tool calls pending), timing notice should not clear state
        let log: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("start", 1),
            (
                2,
                SessionLogEntry::ToolCalls {
                    text: "working".to_string(),
                    thought: None,
                    calls: vec![],
                    timestamp: None,
                    fence_token: Some(100),
                },
            ),
            (3, timing_notice()),
        ];

        let state = reconstruct_state_from_nats(&log);
        // Should still be resumable (timing notice didn't clear state or become a prompt)
        assert!(matches!(
            state.turn_status,
            TurnStatus::InFlightResumable { .. }
        ));
        assert!(state.resumable_ctx.is_some());
        // next_turn_messages should be empty (timing notice skipped, no new user)
        assert!(state.next_turn_messages.is_empty());
    }

    #[test]
    fn user_prompt_with_reserved_prefix_but_invalid_receipt_executes_normally() {
        // Regression: User prompt starting with reserved header but without valid JSON
        // must NOT be silenced - it should be treated as a real user prompt
        let log: Vec<(u64, SessionLogEntry)> = vec![(
            1,
            user_prompt_with_reserved_prefix("Please explain the timing budget"),
        )];

        let state = reconstruct_state_from_nats(&log);
        // Should be Idle with the "fake timing" prompt queued for execution
        assert!(matches!(state.turn_status, TurnStatus::Idle));
        assert_eq!(state.next_turn_messages.len(), 1);
        let msg = &state.next_turn_messages[0];
        // The message should contain the full text including the reserved prefix
        let text = msg.content.to_text();
        assert!(text.starts_with(TIMING_HEADER));
        assert!(text.contains("Please explain the timing budget"));
    }

    #[test]
    fn latest_prompt_seq_includes_user_prompts_with_reserved_prefix_invalid_receipt() {
        use crate::session_reconstruct::latest_prompt_seq;

        // Real user prompts with reserved header but invalid receipt should count as prompts
        let entries: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("first", 1),
            (
                2,
                user_prompt_with_reserved_prefix("second - invalid receipt"),
            ),
            user_prompt("third", 3),
        ];

        // latest_prompt_seq should return 3 (third prompt), NOT skip the "fake timing" at seq 2
        assert_eq!(latest_prompt_seq(&entries), Some(3));
    }

    #[test]
    fn pending_prompt_seq_includes_user_prompts_with_reserved_prefix_invalid_receipt() {
        use crate::session_reconstruct::pending_prompt_seq;

        let entries: Vec<(u64, SessionLogEntry)> = vec![
            user_prompt("first", 1),
            (
                2,
                user_prompt_with_reserved_prefix("second - invalid receipt"),
            ),
        ];

        // pending_prompt_seq should return 2 (the fake timing prompt), not skip it
        assert_eq!(pending_prompt_seq(&entries), Some(2));
    }
}

/// Issue #2493: compaction re-logs kept user rows after the Compress marker
/// under their original ids. A keep plan can retain an answered prompt without
/// its assistant reply; without id dedup, replay returned that stale copy in
/// `next_turn_messages` and the next invocation silently re-executed it.
#[cfg(test)]
mod steered_resume_tests {
    use super::*;
    use crate::message::{MessageContent, MessageRole};
    use serde_json::json;

    fn user_with_id(id: &str, text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: Some(id.to_string()),
            role: MessageRole::User,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn nats_entries(entries: Vec<SessionLogEntry>) -> Vec<(u64, SessionLogEntry)> {
        entries
            .into_iter()
            .enumerate()
            .map(|(i, entry)| ((i + 1) as u64, entry))
            .collect()
    }

    fn final_assistant(text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn tool_calls_assistant(fence_token: u64) -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: "working".to_string(),
            thought: Some("thinking".to_string()),
            calls: vec![ToolCall::new(
                "tool-a".to_string(),
                json!({"arg": 1}),
                Some("call-1".to_string()),
                None,
            )],
            timestamp: None,
            fence_token: Some(fence_token),
        }
    }

    /// A steered continuation round (issue #2774) starts below the replay
    /// barrier's terminator, so its initiating user row was seeded pre-barrier
    /// rather than queued: the round must resume with that row, keyed by id
    /// and durable sequence. The barrier keys on the assistant Message, not
    /// `TurnEnd`, so the continuation's `ToolCalls` stay post-barrier.
    #[test]
    fn resumable_continuation_below_the_barrier_resumes_with_the_seeded_initiating_user() {
        let entries = nats_entries(vec![
            user_with_id("steer-row", "steer me"),
            final_assistant("root answer"),
            tool_calls_assistant(7),
        ]);

        assert_seeded_steer_row(&reconstruct_state_from_nats(&entries));
    }

    /// Both steered-resume fixtures resume with the same seeded initiating
    /// row: id, text and durable sequence must all survive the barrier.
    fn assert_seeded_steer_row(state: &ReconstructedState) {
        assert!(matches!(
            state.turn_status,
            TurnStatus::InFlightResumable { .. }
        ));
        let ctx = state
            .resumable_ctx
            .as_ref()
            .expect("resumable continuation ctx");
        let user = ctx.last_user.as_ref().expect("seeded initiating user");
        assert_eq!(user.id.as_deref(), Some("steer-row"));
        assert_eq!(user.content.to_text(), "steer me");
        assert_eq!(user.log_seq, Some(1));
    }

    fn timing_notice_row() -> SessionLogEntry {
        let origin: chrono::DateTime<chrono::Utc> = "2024-01-15T12:00:00Z".parse().unwrap();
        let receipt =
            crate::timing_identity::TimingReceipt::initial(origin, "inv-replay-test".to_string());
        user_with_id(
            "timing-row",
            &format!(
                "{}{}{}Elapsed: 0s, Budget: 1h",
                crate::timing_identity::TIMING_HEADER,
                receipt.to_json(),
                crate::timing_identity::TIMING_CONTEXT_SEPARATOR
            ),
        )
    }

    /// The seeded initiating-user fallback must name an executable row: a
    /// timing notice or runtime note before the barrier is context, never
    /// the resumed round's initiating user.
    #[test]
    fn seeded_initiating_user_skips_timing_notices_and_runtime_notes() {
        let entries = nats_entries(vec![
            user_with_id("steer-row", "steer me"),
            user_with_id("runtime-note-v1-abc", "sub-agent bookkeeping"),
            timing_notice_row(),
            final_assistant("root answer"),
            tool_calls_assistant(7),
        ]);

        assert_seeded_steer_row(&reconstruct_state_from_nats(&entries));
    }

    /// Only non-executable user rows before the barrier: the fallback adopts
    /// none of them, so the resumable round has no initiating user to resume
    /// with rather than a bogus one.
    #[test]
    fn seeded_initiating_user_stays_unset_when_only_notices_precede_the_barrier() {
        let entries = nats_entries(vec![
            user_with_id("runtime-note-v1-abc", "sub-agent bookkeeping"),
            timing_notice_row(),
            final_assistant("root answer"),
            tool_calls_assistant(7),
        ]);

        let state = reconstruct_state_from_nats(&entries);
        assert!(matches!(
            state.turn_status,
            TurnStatus::InFlightResumable { .. }
        ));
        let ctx = state.resumable_ctx.expect("resumable continuation ctx");
        assert!(
            ctx.last_user.is_none(),
            "a non-executable row must not become the initiating user"
        );
    }

    /// A compaction re-log of a pre-barrier row must not displace the latest
    /// first-occurrence row as the seeded fallback: `user-a`'s copy at seq 3
    /// is skipped, and the resume stays keyed to `user-b` by id and
    /// sequence.
    #[test]
    fn seeded_initiating_user_survives_a_compaction_relog() {
        let entries = nats_entries(vec![
            user_with_id("user-a", "first task"),
            user_with_id("user-b", "steer me"),
            user_with_id("user-a", "first task"),
            final_assistant("root answer"),
            tool_calls_assistant(7),
        ]);

        let state = reconstruct_state_from_nats(&entries);
        assert!(matches!(
            state.turn_status,
            TurnStatus::InFlightResumable { .. }
        ));
        let ctx = state
            .resumable_ctx
            .as_ref()
            .expect("resumable continuation ctx");
        let user = ctx.last_user.as_ref().expect("seeded initiating user");
        assert_eq!(user.id.as_deref(), Some("user-b"));
        assert_eq!(user.content.to_text(), "steer me");
        assert_eq!(user.log_seq, Some(2));
    }
}

#[cfg(test)]
mod compaction_copy_dedup_tests {
    use super::*;
    use crate::message::MessageContent;
    use crate::message::MessageRole;
    use crate::session_reconstruct::TurnStatus;

    fn user_with_id(id: &str, text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: Some(id.to_string()),
            role: MessageRole::User,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn assistant(text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn turn_end(through_seq: u64) -> SessionLogEntry {
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq,
            fence_token: 0,
            timestamp: None,
            usage: None,
        }
    }

    fn compress() -> SessionLogEntry {
        SessionLogEntry::Compress {
            prompt: "summary".to_string(),
        }
    }

    fn calls() -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: "working".to_string(),
            thought: None,
            calls: vec![crate::tool::ToolCall {
                name: "bash".into(),
                arguments: serde_json::json!({}),
                id: Some("c1".into()),
                thought_signature: None,
                reasoning_provenance: None,
            }],
            timestamp: None,
            fence_token: None,
        }
    }

    fn nats(entries: Vec<SessionLogEntry>) -> Vec<(u64, SessionLogEntry)> {
        entries
            .into_iter()
            .enumerate()
            .map(|(i, entry)| ((i + 1) as u64, entry))
            .collect()
    }

    #[test]
    fn compaction_copy_of_an_answered_prompt_is_not_pending_input() {
        // A keep plan retained the answered "old" prompt but dropped its
        // assistant reply; the copy sits past the barrier with the fresh prompt.
        let entries = nats(vec![
            user_with_id("old", "first task"),
            assistant("first answer"),
            turn_end(1),
            compress(),
            user_with_id("old", "first task"),
            user_with_id("new", "second task"),
        ]);

        let state = reconstruct_state_from_nats(&entries);
        assert_eq!(state.turn_status, TurnStatus::Idle);
        let texts: Vec<String> = state
            .next_turn_messages
            .iter()
            .map(|message| message.content.to_text())
            .collect();
        assert_eq!(
            texts,
            vec!["second task".to_string()],
            "the stale copy must not be re-executed as pending input"
        );
    }

    #[test]
    fn compaction_copy_of_an_in_flight_prompt_is_not_requeued() {
        // Mid-turn compaction re-logs the current prompt; on resume the copy
        // must not appear next to the original as a second queued message.
        let entries = nats(vec![
            user_with_id("cur", "current task"),
            calls(),
            compress(),
            user_with_id("cur", "current task"),
        ]);

        let state = reconstruct_state_from_nats(&entries);
        assert!(matches!(
            state.turn_status,
            TurnStatus::InFlightResumable { .. }
        ));
        let resumable = state.resumable_ctx.expect("resumable context");
        assert_eq!(
            resumable
                .last_user
                .as_ref()
                .map(|message| message.content.to_text()),
            Some("current task".to_string())
        );
        assert!(
            state.next_turn_messages.is_empty(),
            "the prompt's compaction copy must not queue as fresh input"
        );
    }

    #[test]
    fn distinct_ids_stay_pending_together() {
        // The dedup is per admission id, not per text: two prompts with
        // different ids remain separate pending input.
        let entries = nats(vec![
            user_with_id("a", "same text"),
            user_with_id("b", "same text"),
        ]);

        let state = reconstruct_state_from_nats(&entries);
        let ids: Vec<&str> = state
            .next_turn_messages
            .iter()
            .filter_map(|message| message.id.as_deref())
            .collect();
        assert_eq!(ids, vec!["a", "b"]);
    }
}
