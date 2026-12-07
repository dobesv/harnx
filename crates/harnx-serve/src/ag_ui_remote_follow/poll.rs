use super::{RemoteFollowTerminal, Result};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::observer_replay::ReplayPlan;

/// Preserve first raw covering terminal, including its physical row sequence.
/// through_seq is coverage, never the live upper fence.
pub(super) async fn terminal(
    replay: &ReplayPlan,
    watched: u64,
) -> Result<Option<(RemoteFollowTerminal, Option<u64>)>> {
    if watched == 0 {
        return Ok(None);
    }
    if let Some(row) = replay.raw_terminal_for_prompt(watched) {
        let entry = replay.reader().read_descriptor(row).await?;
        let terminal = match entry {
            SessionLogEntry::Error { message, .. } => RemoteFollowTerminal::Error(message),
            SessionLogEntry::Cancel { requested_by, .. } => requested_by
                .filter(|reason| harnx_runtime::parse_timeout_terminal(reason).is_some())
                .map(RemoteFollowTerminal::Error)
                .unwrap_or(RemoteFollowTerminal::Finished),
            _ => RemoteFollowTerminal::Finished,
        };
        return Ok(Some((terminal, Some(row.source.sequence()))));
    }
    let pending = replay.pending_prompt_sequence();
    let modal = pending == Some(watched) && !replay.pending_interaction_sources().is_empty();
    Ok((modal || pending.is_none()).then_some((RemoteFollowTerminal::Finished, None)))
}

/// Interrupt priority remains independent of FIFO credits and main discovery.
/// Each poll holds one bounded raw window, not a prompt-sized suffix.
pub(super) async fn interrupt(
    mut reader: harnx_runtime::nats_session_log::DurableObserver,
    watched: u64,
) -> Result<(u64, Option<String>)> {
    if watched == 0 {
        return std::future::pending().await;
    }
    let mut scanned = watched;
    let mut answered = false;
    let mut failures = 0;
    loop {
        let result = scan_interrupt(&mut reader, watched, &mut scanned, &mut answered).await;
        match result {
            Ok(Some(receipt)) => return Ok(receipt),
            Ok(None) => failures = 0,
            Err(error) => {
                failures += 1;
                if failures >= INTERRUPT_READ_ATTEMPTS {
                    return Err(error);
                }
            }
        }
        tokio::time::sleep(INTERRUPT_POLL_INTERVAL).await;
    }
}

use anyhow::Context;
const INTERRUPT_READ_ATTEMPTS: usize = 5;
const INTERRUPT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

async fn scan_interrupt(
    reader: &mut harnx_runtime::nats_session_log::DurableObserver,
    watched: u64,
    scanned: &mut u64,
    answered: &mut bool,
) -> Result<Option<(u64, Option<String>)>> {
    let cut = reader.capture_cut().await?;
    while !*answered && *scanned < cut.upper_sequence() {
        let window = cut.read_window(*scanned).await?;
        for (sequence, entry) in window.entries {
            match entry {
                SessionLogEntry::Cancel { requested_by, .. } => {
                    let timeout = requested_by
                        .filter(|reason| harnx_runtime::parse_timeout_terminal(reason).is_some());
                    return Ok(Some((sequence, timeout)));
                }
                SessionLogEntry::TurnEnd { through_seq, .. } if through_seq >= watched => {
                    *answered = true;
                    break;
                }
                SessionLogEntry::Error { .. } => {
                    *answered = true;
                    break;
                }
                _ => {}
            }
        }
        *scanned = window
            .scanned_through
            .context("Interrupt scan made no progress")?;
    }
    Ok(None)
}
