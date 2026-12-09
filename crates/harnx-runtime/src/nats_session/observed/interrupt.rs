use crate::{
    nats_session::{
        interrupt::{PROMPT_INTERRUPT_POLL, PROMPT_INTERRUPT_READ_ATTEMPTS},
        NatsSession,
    },
    nats_session_log::DurableObserver,
};
use anyhow::{Context, Result};
use harnx_core::session::SessionLogEntry;

impl NatsSession {
    // qual:allow(iosp) — Read retry budget belongs to the watched-prompt polling loop, not to an individual broker call.
    pub(super) async fn wait_observed_interrupt(
        reader: &mut DurableObserver,
        prompt: u64,
    ) -> Result<(u64, Option<String>)> {
        let mut failures = 0;
        loop {
            match Self::observed_interrupt_receipt(reader, prompt).await {
                Ok(Some(receipt)) => return Ok(receipt),
                Ok(None) => failures = 0,
                Err(error) => {
                    failures += 1;
                    if failures == PROMPT_INTERRUPT_READ_ATTEMPTS {
                        return Err(error);
                    }
                    log::debug!(
                        "interrupt watch retrying a failed log read ({failures}/{PROMPT_INTERRUPT_READ_ATTEMPTS}): {error:#}"
                    );
                }
            }
            tokio::time::sleep(PROMPT_INTERRUPT_POLL).await;
        }
    }

    pub(super) async fn observed_interrupt_receipt(
        reader: &mut DurableObserver,
        prompt: u64,
    ) -> Result<Option<(u64, Option<String>)>> {
        let cut = reader.capture_cut().await?;
        let mut scanned = prompt;
        while scanned < cut.upper_sequence() {
            let window = cut.read_window(scanned).await?;
            scanned = window
                .scanned_through
                .context("interrupt scan made no progress")?;
            for (sequence, entry) in window.entries {
                match entry {
                    SessionLogEntry::Cancel { requested_by, .. } => {
                        let error = requested_by
                            .filter(|reason| crate::parse_timeout_terminal(reason).is_some());
                        return Ok(Some((sequence, error)));
                    }
                    SessionLogEntry::TurnEnd { .. } | SessionLogEntry::Error { .. } => {
                        return Ok(None)
                    }
                    _ => {}
                }
            }
        }
        Ok(None)
    }
}
