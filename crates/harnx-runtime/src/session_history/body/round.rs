//! Checking a body read's `open_round` continuation against the log.
//!
//! An `open_round` comes back from the caller, so it is checked before it
//! pairs anything: the entry it names must be the calls entry it claims,
//! and replay's ordering over the log from there to the read's `index_min`
//! must leave that round open. Matching ids alone prove the calls entry
//! exists, not that a later calls entry, message or `Clear` hasn't closed
//! the round since.

use super::BodyRead;
use crate::config::session::replay::assembly::classify;
use crate::config::session::replay::ordering::{Action, Ordering};
use crate::nats_session_log::LogWindow;
use harnx_core::session::SessionLogEntry;
use serde_json::{json, Value};

/// The `open_round` argument for the round whose calls entry is `entry`.
pub(super) fn open_round(at: u64, entry: &SessionLogEntry) -> Value {
    let ids: Vec<Option<&str>> = match entry {
        SessionLogEntry::ToolCalls { calls, .. } => {
            calls.iter().map(|call| call.id.as_deref()).collect()
        }
        _ => Vec::new(),
    };
    // JSON text, since tool parameters stay scalars.
    Value::String(json!({"entry": at, "calls": ids}).to_string())
}

/// Replay of the log from an `open_round`'s calls entry to the entry
/// before the read's `index_min`, fed a loaded page at a time.
pub(crate) struct RoundCheck {
    /// The calls entry's index.
    at: u64,
    /// The last entry to replay: the one before `index_min`.
    through: u64,
    claimed: Vec<Option<String>>,
    ordering: Ordering<u64>,
    /// The logged calls entry, once found at `at` with the claimed ids.
    calls: Option<SessionLogEntry>,
    /// Where replay closed the round, or that the entry at `at` isn't the
    /// claimed calls entry.
    refused: Option<Refusal>,
}

#[derive(Debug, Clone, Copy)]
enum Refusal {
    Mismatch,
    Closed(u64),
}

impl RoundCheck {
    /// The inclusive range of entries to load and [`Self::feed`].
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.at, self.through)
    }

    /// Replay `entries`, the next loaded entries of [`Self::span`] in log
    /// order. Returns whether more are needed: false once the round is
    /// refused (loading the rest can't change that).
    pub(crate) fn feed(&mut self, entries: Vec<(u64, SessionLogEntry)>) -> bool {
        for (index, entry) in entries {
            if self.refused.is_some() {
                break;
            }
            if index < self.at || index > self.through {
                continue;
            }
            if self.calls.is_none() {
                self.start(index, entry);
                continue;
            }
            // A row replay rejects is skipped, as the body lookup skips it.
            let Ok(kind) = classify(&entry, "", true) else {
                continue;
            };
            let closed =
                self.ordering
                    .accept_row(index, kind)
                    .into_iter()
                    .any(|action| match action {
                        Action::Clear => true,
                        Action::Round { calls, .. } => calls == self.at,
                        _ => false,
                    });
            if closed {
                self.refused = Some(Refusal::Closed(index));
            }
        }
        self.refused.is_none()
    }

    /// The first entry of the span: it must be the claimed calls entry.
    fn start(&mut self, index: u64, entry: SessionLogEntry) {
        let ids = match &entry {
            SessionLogEntry::ToolCalls { calls, .. } if index == self.at => {
                calls.iter().map(|call| call.id.clone()).collect::<Vec<_>>()
            }
            _ => {
                self.refused = Some(Refusal::Mismatch);
                return;
            }
        };
        if ids != self.claimed {
            self.refused = Some(Refusal::Mismatch);
            return;
        }
        if let Ok(kind) = classify(&entry, "", true) {
            self.ordering.accept_row(index, kind);
        }
        self.calls = Some(entry);
    }
}

/// Load `check`'s span a capped page at a time with `load(index_min,
/// index_max)`, stopping once it is refused. The replay only runs on while
/// the round stays open, so a forged `open_round` costs no more loading
/// than the scans that would have carried a genuine one that far.
pub(crate) async fn replay_round<F, Fut>(
    mut check: RoundCheck,
    mut load: F,
) -> anyhow::Result<RoundCheck>
where
    F: FnMut(u64, u64) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<LogWindow>>,
{
    let (mut start, through) = check.span();
    loop {
        let window = load(start, through).await?;
        let more = check.feed(window.entries);
        match window.scanned_through {
            Some(seen) if more && window.capped && seen < through => start = seen + 1,
            _ => return Ok(check),
        }
    }
}

impl BodyRead {
    /// The replay that confirms this read's `open_round`, if it has one.
    /// The caller loads [`RoundCheck::span`] into it, then passes it to
    /// [`Self::confirm_open_round`].
    pub(crate) fn round_check(&self) -> Option<RoundCheck> {
        let (at, claimed) = self.open_round.as_ref()?;
        let claimed = match claimed {
            SessionLogEntry::ToolCalls { calls, .. } => {
                calls.iter().map(|call| call.id.clone()).collect()
            }
            _ => Vec::new(),
        };
        // Parsing requires index_min after the calls entry.
        let through = self.index_min.map_or(*at, |index_min| index_min - 1);
        Some(RoundCheck {
            at: *at,
            through,
            claimed,
            ordering: Ordering::new(self.ignore_system),
            calls: None,
            refused: None,
        })
    }

    /// Accept this read's `open_round` only if `check` found the claimed
    /// calls entry and the round still open at `index_min`. The logged
    /// entry then stands in for the round, so a hand-made argument can't
    /// pair a result with a call the log doesn't hold there.
    pub(crate) fn confirm_open_round(&mut self, check: Option<RoundCheck>) -> Result<(), String> {
        let Some((at, claimed)) = &mut self.open_round else {
            return Ok(());
        };
        let at = *at;
        let retry = format!(
            "repeat the read without open_round and with an index_min at or before entry {at}"
        );
        match check {
            Some(RoundCheck {
                calls: Some(entry),
                refused: None,
                ..
            }) => {
                *claimed = entry;
                Ok(())
            }
            Some(RoundCheck {
                refused: Some(Refusal::Closed(index)),
                ..
            }) => Err(format!(
                "open_round's round (entry {at}) was closed at entry {index}, before index_min; \
                 {retry}"
            )),
            _ => Err(format!(
                "open_round does not match the tool calls logged at entry {at}; {retry}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{MessageContent, MessageRole};
    use harnx_core::tool::ToolCall;

    fn calls(id: &str) -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(
                "bash".into(),
                serde_json::json!({}),
                Some(id.into()),
                None,
            )],
            timestamp: None,
            fence_token: None,
        }
    }

    fn said(role: MessageRole) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role,
            content: MessageContent::Text("x".into()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn check(through: u64) -> RoundCheck {
        RoundCheck {
            at: 2,
            through,
            claimed: vec![Some("c1".into())],
            ordering: Ordering::new(false),
            calls: None,
            refused: None,
        }
    }

    /// Replay `log` (indexes from 1) through a loader capped at two entries
    /// a page, returning the check and each page's start.
    async fn replay(log: &[SessionLogEntry], through: u64) -> (RoundCheck, Vec<u64>) {
        let mut starts = Vec::new();
        let check = replay_round(check(through), |from, to| {
            starts.push(from);
            let mut window = LogWindow::default();
            window.entries = (1..)
                .zip(log.iter().cloned())
                .filter(|(index, _)| (from..=to).contains(index))
                .take(2)
                .collect();
            window.scanned_through = window.entries.last().map(|(index, _)| *index);
            window.capped = window.scanned_through.is_some_and(|seen| seen < to);
            std::future::ready(Ok(window))
        })
        .await
        .expect("replay");
        (check, starts)
    }

    #[tokio::test]
    async fn a_round_open_across_capped_pages_is_confirmed() {
        let mut log = vec![said(MessageRole::User), calls("c1")];
        log.extend((0..5).map(|_| said(MessageRole::User)));
        let (check, starts) = replay(&log, 7).await;
        assert_eq!(starts, [2, 4, 6]);
        assert!(check.calls.is_some());
        assert!(check.refused.is_none());
    }

    #[tokio::test]
    async fn loading_stops_at_the_entry_that_closes_the_round() {
        let mut log = vec![said(MessageRole::User), calls("c1")];
        log.extend((0..5).map(|_| said(MessageRole::User)));
        log[2] = said(MessageRole::Assistant);
        let (check, starts) = replay(&log, 7).await;
        assert_eq!(starts, [2]);
        assert!(matches!(check.refused, Some(Refusal::Closed(3))));
    }
}
