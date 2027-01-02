//! Ordinary interactive prompt appends may follow a moving tail; fixed tickets cannot.
use super::{invocation_terminal_seq, NatsSession};
use crate::nats_session_log::{FencedAppend, NatsSessionLog};
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;

/// The bound invocation's turn already ended before this prompt's message
/// was appended — a steering join raced the turn's `TurnEnd` (CodeRabbit O1).
/// `append_user_content` re-decides the admission when it catches this in a
/// session with `with_steering_admission`. From any other entry point the
/// refusal stays an error, and delivering the same prompt id again as steering
/// re-decides it.
#[derive(Debug)]
pub(super) struct LateSteeringRefusal;

impl std::fmt::Display for LateSteeringRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session admission already completed; cannot append late steering"
        )
    }
}

impl std::error::Error for LateSteeringRefusal {}

impl NatsSession {
    /// Reuse a committed prompt on recovery even after the broker's dedup
    /// window expires. A conflict carrying our own id is also a successful
    /// append, so retry at a new tail only when the row is still absent.
    ///
    /// An append requires the prompt's admission binding to exist first, and
    /// refuses once the bound invocation is terminal. That bind-before-append
    /// order is what keeps the void-join release proof (`join_is_void` in
    /// `nats_session/dispatch.rs`) stable: a prompt proven "terminal turn +
    /// message absent" can never gain a message afterwards.
    pub(super) async fn append_prompt_entry(
        &self,
        log: &NatsSessionLog,
        entry: &SessionLogEntry,
        message_id: &str,
        steered: bool,
    ) -> Result<u64> {
        if self.observer_admission.is_some() {
            return self
                .append_observer_prompt(log, entry, message_id, steered)
                .await;
        }
        let mut entries = log.load_events_latest_async().await?;
        for _ in 0..16 {
            let tail = entries.last().map_or(0, |(seq, _)| *seq);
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
                !super::fixed_admission::admission_closed(
                    &entries,
                    admission.invocation_id.as_str(),
                    message_id
                ),
                "fixed admission closed without prompt; cannot replay through ordinary admission"
            );
            if let Some(seq) = committed_prompt_seq(&entries, entry, message_id, steered)? {
                return Ok(seq);
            }
            if let Some(seq) = self
                .metadata_store
                .invocation_prompt_seq(
                    &self.storage_key,
                    admission.invocation_id.as_str(),
                    &entries,
                )
                .await?
            {
                if invocation_terminal_seq(&entries, seq).is_some() {
                    // Typed (CodeRabbit O1) so a steering caller
                    // can re-decide this proven-undeliverable join in-call;
                    // everyone else still surfaces the refusal.
                    return Err(LateSteeringRefusal.into());
                }
            }

            match log.append_fenced(entry, tail, message_id).await? {
                FencedAppend::Appended(seq) => return Ok(seq),
                FencedAppend::Conflict { entries } => {
                    if let Some(seq) = committed_prompt_seq(&entries, entry, message_id, steered)? {
                        return Ok(seq);
                    }
                    // Refresh full history before validating the same admission on retry.
                    // Conflict entries start after the previous tail.
                }
            }
            entries = log.load_events_latest_async().await?;
        }
        anyhow::bail!("session log tail kept moving; prompt not appended")
    }
}

// During post-turn maintenance, a frontend can see a durable assistant reply
// before TurnEnd and try to recover the still-active admission. Search the
// same snapshot that provides the CAS tail for the original prompt.
fn committed_prompt_seq(
    entries: &[(u64, SessionLogEntry)],
    entry: &SessionLogEntry,
    message_id: &str,
    steered: bool,
) -> Result<Option<u64>> {
    let Some((seq, committed)) = entries.iter().find_map(|(seq, row)| match row {
        SessionLogEntry::Message {
            id: Some(id),
            role,
            content,
            ..
        } if role.is_user() && id == message_id => Some((*seq, content)),
        _ => None,
    }) else {
        return Ok(None);
    };
    if steered && matches!(entry, SessionLogEntry::Message { content, .. } if content != committed)
    {
        return Err(super::steering::SteeredContentMismatch.into());
    }
    Ok(Some(seq))
}
