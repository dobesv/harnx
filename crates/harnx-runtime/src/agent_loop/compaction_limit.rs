//! Stops a turn that keeps compacting its context without new outside input
//! (`max_compactions_without_input`, issue #319).
//!
//! The count lives on the session (`Session::compactions_since_prompt`):
//! every compaction adds one, and replay rebuilds it from the log. A round
//! that delivers new outside input is exempt from the check. New input resets
//! the count where its row enters the log: folded steering at the start of the
//! round, local text and prompts when `session::input_append` logs them.

use super::AgentLoopContext;
use crate::config::{GlobalConfig, Input};
use anyhow::Result;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Asks the transport whether admitted outside input is waiting that this
/// turn hasn't folded yet. Worker turns check the durable log; local modes
/// fold pending input at the next round and pass no probe.
pub type PendingInputProbeFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Marks a round that carries no new outside input: an approval decision or a
/// stop-hook resume gets no fresh allowance under the compaction limit.
pub(super) fn continuation(mut input: Input) -> Input {
    input.outside_input = Some(false);
    input
}

/// The input for a stop-hook or pending-context resume of this turn.
pub(super) fn resume_input(config: &GlobalConfig, context: &str) -> Input {
    let mut input = continuation(crate::config::input::from_str(config, context, None));
    input.turn_resume = true;
    input
}

/// Steering admitted by a worker during the previous round and folded into
/// this one, ids intact.
fn folds_steering(input: &Input) -> bool {
    input.injected_user_messages.iter().any(|message| {
        harnx_core::runtime_note::is_executable_user_prompt(
            message.id.as_deref(),
            &message.role,
            &message.content,
        ) && message.id.is_some()
    })
}

/// Text a local frontend injected after a tool round (a message typed while
/// the turn ran). Worker hook context travels separately in `hook_context`.
fn folds_local_text(input: &Input) -> bool {
    input.injected_user_text.is_some()
        && input.injected_user_messages.is_empty()
        && !input.skip_user_log_append
}

/// A fresh prompt from a local frontend: not a worker turn, not a tool
/// continuation, and not a re-run of an earlier reply.
fn is_local_fresh_prompt(input: &Input) -> bool {
    !input.skip_user_log_append
        && input.tool_calls.is_none()
        && input.session_input_start.is_none()
        && !input.is_empty()
        && input.continue_output.is_none()
        && !input.regenerate
}

/// Whether this round brings new input into the session, so its count
/// starts again from zero.
fn resets_count(input: &Input) -> bool {
    folds_steering(input)
        || folds_local_text(input)
        || (input.outside_input.is_none() && is_local_fresh_prompt(input))
}

fn is_delivery_round(input: &Input) -> bool {
    resets_count(input) || input.outside_input == Some(true)
}

/// Start of a round: settle whether it delivers outside input, then run check
/// point (i), before preflight compaction can call the summarizer.
///
/// Folded steering is already durable (the worker admitted it before this
/// round), so its reset happens here, ahead of any `Compress` this round logs.
/// Local input (a fresh prompt or injected text) is logged only after
/// preflight, so its reset happens where the row is appended
/// (`session::input_append`), keeping the live count equal to what replay
/// rebuilds from the log.
pub(super) async fn begin_round(ctx: &AgentLoopContext, input: &mut Input) -> Result<()> {
    let delivery = is_delivery_round(input);
    if folds_steering(input) {
        if let Some(session) = ctx.config.write().session.as_mut() {
            session.compactions_since_prompt = 0;
        }
    }
    input.outside_input = Some(delivery);
    enforce(ctx, input).await
}

/// Fails the turn with the compaction-limit stop when the session has
/// compacted `limit` times since its last outside input, unless this round
/// delivers input or the transport reports input it hasn't folded yet (that
/// input resets the count when the next round folds it).
pub(super) async fn enforce(ctx: &AgentLoopContext, input: &Input) -> Result<()> {
    if is_delivery_round(input) {
        return Ok(());
    }
    let (limit, count) = {
        let config = ctx.config.read();
        let Some(limit) = config.compaction_limit_for(input.agent()) else {
            return Ok(());
        };
        let count = config
            .session
            .as_ref()
            .map_or(0, |session| session.compactions_since_prompt);
        (limit, count)
    };
    if count < limit {
        return Ok(());
    }
    if let Some(probe) = &ctx.pending_input_probe {
        if probe().await {
            return Ok(());
        }
    }
    Err(crate::terminated_result::compaction_limit_error(
        limit, count,
    ))
}
