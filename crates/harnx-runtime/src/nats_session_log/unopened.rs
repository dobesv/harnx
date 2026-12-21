//! Why a read's consumer wasn't opened, and how a load that goes on without
//! it says so.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How often at most a load warns that the broker refused it a consumer.
const REFUSAL_WARNING_INTERVAL: Duration = Duration::from_secs(60);

/// Where the process's refusal-warning clock starts. A monotonic clock, so
/// a wall clock stepped back doesn't hold the next warning off.
static WARNING_CLOCK: OnceLock<Instant> = OnceLock::new();

/// When a load last warned of a refused consumer, in seconds on
/// [`WARNING_CLOCK`] counted from one; zero before the first warning.
static LAST_REFUSAL_WARNING: AtomicU64 = AtomicU64::new(0);

/// A consumer the broker didn't open.
#[derive(Debug)]
pub(in crate::nats_session_log) struct Unopened {
    /// The broker answered the create with a JetStream error, as one at
    /// its consumer limit does, rather than not answering in time or the
    /// request failing on its way.
    pub(in crate::nats_session_log) refused: bool,
    error: anyhow::Error,
}

impl Unopened {
    pub(in crate::nats_session_log) fn refused(error: anyhow::Error) -> Self {
        Self {
            refused: true,
            error,
        }
    }

    pub(in crate::nats_session_log) fn failed(error: anyhow::Error) -> Self {
        Self {
            refused: false,
            error,
        }
    }
}

/// A read with no fallback fails with the reason.
impl From<Unopened> for anyhow::Error {
    fn from(unopened: Unopened) -> Self {
        unopened.error
    }
}

/// Log that a load reads `log` one entry at a time from stream sequence
/// `from` because it couldn't open a consumer. A broker that refuses
/// consumers refuses every load until someone acts, so that is a warning,
/// at most once a minute; a timeout or a lost connection passes and stays
/// at debug.
pub(in crate::nats_session_log) fn log_unopened(log: &str, from: u64, unopened: &Unopened) {
    if unopened.refused && refusal_warning_due() {
        log::warn!(
            "The broker refused a consumer to read session log '{log}', so loads read one \
             entry at a time (warned at most once a minute): {:#}",
            unopened.error
        );
    } else {
        log::debug!(
            "Reading session log '{log}' one entry at a time from stream sequence {from}: {:#}",
            unopened.error
        );
    }
}

/// Whether no refusal warning went out in the last minute, claiming this
/// one if so.
fn refusal_warning_due() -> bool {
    let now = WARNING_CLOCK.get_or_init(Instant::now).elapsed().as_secs() + 1;
    let interval = REFUSAL_WARNING_INTERVAL.as_secs();
    LAST_REFUSAL_WARNING
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            (last == 0 || now >= last + interval).then_some(now)
        })
        .is_ok()
}
