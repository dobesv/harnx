//! Carrying a plan forward to a newer cut of the same log, and the reasons
//! an advance is refused so its caller reads the cut from the start.

use super::ReplayPlan;
use crate::nats_session_log::{ObserverCut, ObserverIdentityLost};
use anyhow::{ensure, Result};

/// `previous` advanced to `cut` and reseeded: the plan a scan of `cut` from
/// the start makes, read from only the entries after `previous`'s cut.
/// `previous` is left as it was, so a failed advance leaves no
/// half-advanced plan behind.
///
/// A legacy stream can lose records below `previous`'s cut without a new
/// incarnation. Its plan still names them, and every pass that reads them
/// back would fail, so the advance fails instead when the cut counts fewer
/// entries than the plan holds; its caller reads the cut from the start.
pub async fn advanced(previous: &ReplayPlan, cut: ObserverCut) -> Result<ReplayPlan> {
    let metadata = Box::pin(previous.advanced_metadata(&cut)).await?;
    ensure!(
        metadata.raw.len() as u64 == cut.retained_entries(),
        RetainedEntriesChanged
    );
    let mut plan = ReplayPlan {
        cut,
        metadata,
        seed: previous.seed.clone(),
    };
    plan.reseed()?;
    Ok(plan)
}

/// A plan can't advance to a cut behind its own.
#[derive(Debug)]
pub struct FrontierMovedBack;

// qual:allow(dry, boilerplate) reason: "The marker rides the anyhow boundary so log_advance_fallback can tell it apart; derive_more is not a workspace dependency and a macro for one impl is more boilerplate than the impl."
impl std::fmt::Display for FrontierMovedBack {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Observer durable frontier moved backwards")
    }
}

impl std::error::Error for FrontierMovedBack {}

/// Records a plan names are no longer all in the log: a legacy stream lost
/// some without changing its incarnation.
#[derive(Debug)]
pub struct RetainedEntriesChanged;

// qual:allow(dry, boilerplate) reason: "The marker rides the anyhow boundary so log_advance_fallback can tell it apart; derive_more is not a workspace dependency and a macro for one impl is more boilerplate than the impl."
impl std::fmt::Display for RetainedEntriesChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Observer log no longer holds every entry the plan names")
    }
}

impl std::error::Error for RetainedEntriesChanged {}

/// Log why a plan couldn't advance before its caller reads the cut from the
/// start instead. A cut of another incarnation, one behind the plan's, or a
/// legacy log that lost records is expected and logged at debug; any other
/// failure is worth a warning.
pub fn log_advance_fallback(reader: &str, error: &anyhow::Error) {
    if error.is::<ObserverIdentityLost>()
        || error.is::<FrontierMovedBack>()
        || error.is::<RetainedEntriesChanged>()
    {
        log::debug!("{reader}: reading the cut from the start: {error:#}");
    } else {
        log::warn!("{reader}: reading the cut from the start: {error:#}");
    }
}
