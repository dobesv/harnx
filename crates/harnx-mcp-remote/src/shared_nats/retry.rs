//! Startup retries for shared NATS mode. The process keeps trying to reach
//! NATS and then the upstream, with capped exponential backoff and no attempt
//! limit, instead of exiting: a supervisor that restarts it (Kubernetes) would
//! otherwise crash-loop. Under the harnx worker the retry only covers the
//! worker's 15 s registration timeout, after which the worker kills the
//! process and starts it again only on a later activation.

use std::future::Future;
use std::time::Duration;

use harnx_nats_common::recovery::RecoveryDeadlineExceeded;
use tokio_util::sync::CancellationToken;

/// The wait after the first failed attempt.
const INITIAL_DELAY: Duration = Duration::from_secs(1);

/// The longest wait between two attempts.
const MAX_DELAY: Duration = Duration::from_secs(60);

/// Capped exponential backoff: [`INITIAL_DELAY`], doubling up to
/// [`MAX_DELAY`]. No jitter: one process retries one endpoint.
struct Backoff {
    next: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self {
            next: INITIAL_DELAY,
        }
    }

    /// The delay to wait now; the following one doubles, up to the cap.
    fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = delay.saturating_mul(2).min(MAX_DELAY);
        delay
    }
}

/// Run `attempt` until it succeeds or `shutdown` fires, sleeping with
/// backoff after each failure. `None` means shutdown came first, either
/// during an attempt (the attempt is dropped) or during a sleep.
///
/// Each failure is logged as one warning, the line `warning` builds from
/// the error, the 1-based attempt number and the delay before the next
/// attempt. That function is the logging boundary: nothing else about the
/// error is printed. A success after earlier failures is logged once, naming
/// `what` succeeded.
pub(super) async fn retry_with_backoff<T, E, F, Fut>(
    shutdown: &CancellationToken,
    what: &str,
    mut attempt: F,
    warning: impl Fn(&E, u32, Duration) -> String,
) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut backoff = Backoff::new();
    let mut attempts: u32 = 0;
    loop {
        attempts = attempts.saturating_add(1);
        // Biased, shutdown first: a signal that is already pending wins over
        // an attempt that finishes at the same moment, so nothing is served
        // after shutdown was requested.
        let outcome = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return None,
            outcome = attempt() => outcome,
        };
        let error = match outcome {
            Ok(value) => {
                if attempts > 1 {
                    log::info!("harnx-mcp-remote: {what} succeeded after {attempts} attempts");
                }
                return Some(value);
            }
            Err(error) => error,
        };
        // A signal that arrived during the failed attempt ends it here,
        // without announcing a retry that won't happen.
        if shutdown.is_cancelled() {
            return None;
        }
        let delay = backoff.next_delay();
        let line = warning(&error, attempts, delay);
        log::warn!("{line}");
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return None,
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// The warning for a failed upstream startup attempt. `reason` is the
/// startup diagnostic (`SharedUpstream::startup_error`): the redacted error
/// chain, or the static client-credentials text.
pub(super) fn upstream_retry_warning(
    reason: &anyhow::Error,
    attempt: u32,
    delay: Duration,
) -> String {
    format!(
        "harnx-mcp-remote: remote MCP startup attempt {attempt} failed: {reason}; retrying in {}",
        delay_text(delay)
    )
}

/// The warning for a failed NATS connect. Fixed text plus an allowlisted
/// label for the error's type: the error chain can quote the broker URL
/// (userinfo, token query) and broker-sent text, so none of it is printed.
pub(super) fn nats_retry_warning(error: &anyhow::Error, attempt: u32, delay: Duration) -> String {
    format!(
        "harnx-mcp-remote: NATS connect attempt {attempt} failed ({}); retrying in {}",
        nats_failure_kind(error),
        delay_text(delay)
    )
}

fn delay_text(delay: Duration) -> String {
    format!("{}s", delay.as_secs())
}

/// A fixed label for a failed NATS connect, from the type of the first
/// recognized error in its chain. A connect error is named by its
/// `ConnectErrorKind`, whose `Display` is a constant per variant and never
/// includes the error's source or the URL.
// qual:allow(coupling, deh) reason: "NatsEndpoint::connect returns anyhow; the typed async-nats ConnectError and the recovery deadline marker survive only inside the chain, and their type is the only thing the warning may name."
fn nats_failure_kind(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(connect) = cause.downcast_ref::<async_nats::ConnectError>() {
            return connect.kind().to_string();
        }
        if cause.is::<RecoveryDeadlineExceeded>() {
            return "recovery deadline exceeded".into();
        }
    }
    "other".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Arc;

    use anyhow::Context;
    use tokio::time::Instant;

    #[test]
    fn backoff_doubles_from_one_second_and_stops_at_the_cap() {
        harnx_core::require_nextest();
        let mut backoff = Backoff::new();
        let delays: Vec<u64> = (0..10).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, vec![1, 2, 4, 8, 16, 32, 60, 60, 60, 60]);
    }

    #[test]
    fn backoff_stays_at_the_cap_for_unlimited_attempts() {
        harnx_core::require_nextest();
        let mut backoff = Backoff::new();
        for _ in 0..10_000 {
            assert!(backoff.next_delay() <= MAX_DELAY);
        }
        assert_eq!(backoff.next_delay(), MAX_DELAY);
    }

    fn never_warn(_: &&str, _: u32, _: Duration) -> String {
        String::new()
    }

    /// Fails four times, then succeeds, recording when each attempt started
    /// (relative to the paused clock's start).
    #[tokio::test(start_paused = true)]
    async fn retries_with_doubling_delays_until_success() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        let start = Instant::now();
        let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls = AtomicU32::new(0);
        let result = retry_with_backoff(
            &shutdown,
            "test",
            || {
                starts.lock().unwrap().push(start.elapsed().as_secs());
                let call = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if call < 4 {
                        Err("down")
                    } else {
                        Ok(call)
                    }
                }
            },
            never_warn,
        )
        .await;
        assert_eq!(result, Some(4));
        assert_eq!(*starts.lock().unwrap(), vec![0, 1, 3, 7, 15]);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_during_the_backoff_sleep_stops_retrying() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        let calls = AtomicU32::new(0);
        let canceller = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            canceller.cancel();
        });
        let start = Instant::now();
        let result: Option<()> = retry_with_backoff(
            &shutdown,
            "test",
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err("down") }
            },
            never_warn,
        )
        .await;
        assert_eq!(result, None);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no attempt after shutdown");
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    /// Sets its flag when dropped.
    struct DropWitness(Arc<AtomicBool>);

    impl Drop for DropWitness {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_during_an_attempt_drops_it() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        let canceller = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            canceller.cancel();
        });
        let polled = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        let result: Option<()> = retry_with_backoff(
            &shutdown,
            "test",
            || {
                let polled = Arc::clone(&polled);
                let witness = DropWitness(Arc::clone(&dropped));
                async move {
                    let _witness = witness;
                    polled.store(true, Ordering::SeqCst);
                    std::future::pending::<Result<(), &str>>().await
                }
            },
            never_warn,
        )
        .await;
        assert_eq!(result, None);
        assert!(polled.load(Ordering::SeqCst), "the attempt was running");
        assert!(dropped.load(Ordering::SeqCst), "the attempt was dropped");
        assert_eq!(start.elapsed(), Duration::from_secs(5));
    }

    /// An attempt that is ready at the moment shutdown is already requested
    /// loses: the select is biased toward shutdown. An unbiased select picks
    /// a ready branch at random, so one round would pass half the time;
    /// 64 rounds leave it a 2^-64 chance.
    #[tokio::test(start_paused = true)]
    async fn shutdown_wins_over_an_attempt_that_succeeds_at_the_same_time() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        for _ in 0..64 {
            let polled = AtomicBool::new(false);
            let result = retry_with_backoff(
                &shutdown,
                "test",
                || async {
                    polled.store(true, Ordering::SeqCst);
                    Ok::<_, &str>(())
                },
                never_warn,
            )
            .await;
            assert_eq!(result, None);
            assert!(!polled.load(Ordering::SeqCst), "shutdown is polled first");
        }
    }

    /// Shutdown requested while an attempt fails ends the retries there:
    /// no retry warning, no backoff sleep, and no next attempt.
    #[tokio::test(start_paused = true)]
    async fn shutdown_during_a_failing_attempt_skips_the_retry() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        let calls = AtomicU32::new(0);
        let warnings = AtomicU32::new(0);
        let start = Instant::now();
        let result: Option<()> = retry_with_backoff(
            &shutdown,
            "test",
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                let canceller = shutdown.clone();
                async move {
                    canceller.cancel();
                    Err("down")
                }
            },
            |_, _, _| {
                warnings.fetch_add(1, Ordering::SeqCst);
                String::new()
            },
        )
        .await;
        assert_eq!(result, None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(warnings.load(Ordering::SeqCst), 0, "no retry is announced");
        assert_eq!(start.elapsed(), Duration::ZERO, "no backoff sleep");
    }

    #[tokio::test(start_paused = true)]
    async fn each_failure_is_formatted_with_its_attempt_and_delay() {
        harnx_core::require_nextest();
        let shutdown = CancellationToken::new();
        let seen = std::sync::Mutex::new(Vec::new());
        let calls = AtomicU32::new(0);
        retry_with_backoff(
            &shutdown,
            "test",
            || {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if call < 3 {
                        Err("down")
                    } else {
                        Ok(())
                    }
                }
            },
            |error, attempt, delay| {
                seen.lock()
                    .unwrap()
                    .push((*error, attempt, delay.as_secs()));
                String::new()
            },
        )
        .await
        .expect("succeeds on the fourth attempt");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("down", 1, 1), ("down", 2, 2), ("down", 3, 4)]
        );
    }

    const SENTINEL: &str = "nats-sentinel-9f3e";

    /// Every connect error kind and the label its warning carries: the
    /// kind's own fixed `Display` text in async-nats.
    const CONNECT_KINDS: &[(async_nats::ConnectErrorKind, &str)] = &[
        (
            async_nats::ConnectErrorKind::ServerParse,
            "failed to parse server or server list",
        ),
        (async_nats::ConnectErrorKind::Dns, "DNS error"),
        (
            async_nats::ConnectErrorKind::Authentication,
            "failed signing nonce",
        ),
        (
            async_nats::ConnectErrorKind::AuthorizationViolation,
            "authorization violation",
        ),
        (async_nats::ConnectErrorKind::TimedOut, "timed out"),
        (async_nats::ConnectErrorKind::Tls, "TLS error"),
        (async_nats::ConnectErrorKind::Io, "IO error"),
        (
            async_nats::ConnectErrorKind::MaxReconnects,
            "reached maximum number of reconnects",
        ),
        (
            async_nats::ConnectErrorKind::Configuration,
            "configuration error",
        ),
    ];

    fn assert_nats_warning_is_fixed(error: anyhow::Error, kind: &str) {
        assert!(
            format!("{error:#}").contains(SENTINEL),
            "the test error must carry the sentinel"
        );
        let line = nats_retry_warning(&error, 3, Duration::from_secs(4));
        assert_eq!(
            line,
            format!("harnx-mcp-remote: NATS connect attempt 3 failed ({kind}); retrying in 4s")
        );
        assert!(!line.contains(SENTINEL), "{line}");
    }

    #[test]
    fn nats_warning_names_only_the_kind_of_a_connect_error() {
        harnx_core::require_nextest();
        for (kind, label) in CONNECT_KINDS {
            let connect = async_nats::ConnectError::with_source(
                *kind,
                std::io::Error::other(format!("broker said {SENTINEL}")),
            );
            let error = Err::<(), _>(connect)
                .with_context(|| format!("connect to NATS at nats://user:{SENTINEL}@broker:4222"))
                .unwrap_err();
            assert_nats_warning_is_fixed(error, label);
        }
    }

    #[test]
    fn nats_warning_drops_a_url_in_the_context() {
        harnx_core::require_nextest();
        let io = async_nats::ConnectError::with_source(
            async_nats::ConnectErrorKind::Io,
            std::io::Error::other("connection refused"),
        );
        let error = Err::<(), _>(io)
            .with_context(|| {
                format!("connect to NATS at nats://broker:4222/{SENTINEL}?token={SENTINEL}")
            })
            .unwrap_err();
        assert_nats_warning_is_fixed(error, "IO error");
    }

    #[test]
    fn nats_warning_labels_the_recovery_deadline() {
        harnx_core::require_nextest();
        let error = anyhow::Error::new(RecoveryDeadlineExceeded)
            .context(format!("connect to NATS at tls://{SENTINEL}:4222"));
        assert_nats_warning_is_fixed(error, "recovery deadline exceeded");
    }

    #[test]
    fn nats_warning_labels_anything_else_other() {
        harnx_core::require_nextest();
        let error = anyhow::anyhow!("read HARNX_NATS_TLS_CA {SENTINEL}: permission denied");
        assert_nats_warning_is_fixed(error, "other");
    }

    #[test]
    fn upstream_warning_carries_the_startup_diagnostic() {
        harnx_core::require_nextest();
        let line = upstream_retry_warning(
            &anyhow::anyhow!("start shared NATS mode: connect refused"),
            1,
            Duration::from_secs(1),
        );
        assert_eq!(
            line,
            "harnx-mcp-remote: remote MCP startup attempt 1 failed: start shared NATS mode: connect refused; retrying in 1s"
        );
    }
}
