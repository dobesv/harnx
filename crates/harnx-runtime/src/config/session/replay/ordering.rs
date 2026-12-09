//! Canonical message/tool ordering, independent of retained payloads.

use harnx_core::message::MessageRole;
use std::collections::HashSet;

pub(crate) enum RowKind {
    Message(MessageRole),
    Note,
    Calls(Vec<Option<String>>),
    Results(Vec<Option<String>>),
    Compress,
    Clear,
    DataUrls,
    Ignore,
}

pub(crate) enum Action<T> {
    Message(T),
    Round {
        calls: T,
        results: Option<T>,
        pending: bool,
    },
    Orphan {
        row: T,
        duplicate: bool,
    },
    Compress(T),
    /// Emitted when `RowKind::Clear` drops any pending round without closing
    /// it as `Round`; callers tracking an open round must reset here too.
    Clear,
    DataUrls(T),
}

/// Observers use source coordinates for T; worker replay uses owned entries.
/// In particular, a long open round never requires buffering user bodies here.
pub(crate) struct Ordering<T> {
    pending: Option<(T, Vec<Option<String>>)>,
    queued: Vec<T>,
    completed: HashSet<String>,
    ignore_system: bool,
}

impl<T> Ordering<T> {
    /// Pass `ignore_system` from `!session.agent_instructions.is_empty()` so
    /// system rows keep a pending round open exactly when replay skips them.
    pub(crate) fn new(ignore_system: bool) -> Self {
        Self {
            pending: None,
            queued: Vec::new(),
            completed: HashSet::new(),
            ignore_system,
        }
    }

    // qual:allow(complexity, max_cyclomatic=15) reason: "one canonical transition table keeps worker and observer tool-round order identical"
    pub(crate) fn accept_row(&mut self, row: T, kind: RowKind) -> Vec<Action<T>> {
        let mut ready = Vec::new();
        match kind {
            RowKind::Message(role) => {
                if role == MessageRole::System && self.ignore_system {
                    return ready;
                }
                if role.is_user() && self.pending.is_some() {
                    self.queued.push(row);
                } else {
                    self.flush(&mut ready, false);
                    ready.push(Action::Message(row));
                }
            }
            RowKind::Note => {
                if self.pending.is_some() {
                    self.queued.push(row);
                } else {
                    ready.push(Action::Message(row));
                }
            }
            RowKind::Calls(ids) => {
                self.flush(&mut ready, false);
                for id in ids.iter().flatten() {
                    self.completed.remove(id);
                }
                self.pending = Some((row, ids));
            }
            RowKind::Results(ids) => {
                if let Some((calls, call_ids)) = self.pending.take() {
                    self.completed.extend(call_ids.into_iter().flatten());
                    ready.push(Action::Round {
                        calls,
                        results: Some(row),
                        pending: false,
                    });
                    ready.extend(self.queued.drain(..).map(Action::Message));
                } else {
                    let duplicate = !ids.is_empty()
                        && ids
                            .iter()
                            .all(|id| id.as_ref().is_some_and(|id| self.completed.contains(id)));
                    ready.push(Action::Orphan { row, duplicate });
                }
            }
            RowKind::Compress => {
                self.flush(&mut ready, false);
                ready.push(Action::Compress(row));
            }
            RowKind::Clear => {
                self.pending = None;
                self.queued.clear();
                self.completed.clear();
                ready.push(Action::Clear);
            }
            RowKind::DataUrls => ready.push(Action::DataUrls(row)),
            RowKind::Ignore => {}
        }
        ready
    }

    pub(crate) fn finish(mut self, preserve_pending: bool) -> Vec<Action<T>> {
        let mut ready = Vec::new();
        self.flush(&mut ready, preserve_pending);
        ready
    }

    fn flush(&mut self, ready: &mut Vec<Action<T>>, pending: bool) {
        if let Some((calls, _)) = self.pending.take() {
            ready.push(Action::Round {
                calls,
                results: None,
                pending,
            });
        }
        ready.extend(self.queued.drain(..).map(Action::Message));
    }
}
