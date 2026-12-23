//! Repeats a session ID reservation on the local cluster while its broker
//! passes from one owning process to the next.

use anyhow::{anyhow, Context, Error, Result};
use async_nats::jetstream::{
    self,
    context::{AccountErrorKind, CreateStreamErrorKind, GetStreamErrorKind, PublishErrorKind},
    kv::{EntryErrorKind, UpdateErrorKind},
    stream::{DirectGetErrorKind, LastRawMessageErrorKind},
    ErrorCode,
};
use async_nats::{ConnectErrorKind, StatusCode};
use harnx_nats_common::recovery::RecoveryDeadlineExceeded;
use std::fmt::{Debug, Display};
use std::future::Future;
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};

pub(super) const TIMED_OUT: &str = "Timed out reserving a new NATS session ID";
const RETRY_DELAY: Duration = Duration::from_millis(50);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);

type Cause = dyn std::error::Error + 'static;

/// Repeat `attempt` until it succeeds, fails in a way a broker hand-off
/// doesn't explain, or `deadline` passes. The timeout error carries the last
/// failure an attempt returned as its cause.
pub(super) async fn reserve_until<T, F, Fut>(deadline: Instant, mut attempt: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut last_failure = None;
    loop {
        let attempt_deadline = deadline.min(Instant::now() + ATTEMPT_TIMEOUT);
        match timeout_at(attempt_deadline, attempt()).await {
            Ok(Err(error)) if may_pass(&error) => last_failure = Some(error),
            Ok(answer) => return answer,
            // An attempt cut short names no cause, so an earlier one that
            // did stays the failure to report.
            Err(_) => {}
        }
        if timeout_at(deadline, sleep(RETRY_DELAY)).await.is_err() {
            let cause = last_failure.unwrap_or_else(|| anyhow!("no attempt finished in time"));
            return Err(cause).context(TIMED_OUT);
        }
    }
}

/// Whether a hand-off of the local broker can produce this failure, so that
/// the next owner may accept the same reservation.
fn may_pass(error: &Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<RecoveryDeadlineExceeded>()
            || request_unanswered(cause)
            || store_unanswered(cause)
            || server_error(cause).is_some_and(refused_for_now)
    })
}

/// The kind of an async-nats error whose kind type is `K`.
fn kind_of<K>(cause: &Cause) -> Option<K>
where
    K: Clone + Debug + Display + PartialEq + 'static,
{
    // qual:allow(coupling, deh) reason: "async-nats publishes its failure modes only as concrete error types, some of whose conversions drop the source, so each wrapper on the reservation path is found by downcast, the house pattern."
    cause
        .downcast_ref::<async_nats::error::Error<K>>()
        .map(|error| error.kind())
}

/// Whether a connection or a request got no answer: the connection was lost,
/// time ran out, or no JetStream was there to respond.
fn request_unanswered(cause: &Cause) -> bool {
    use async_nats::RequestErrorKind as CoreRequest;
    use jetstream::context::RequestErrorKind as ApiRequest;
    matches!(
        kind_of(cause),
        Some(ConnectErrorKind::Io | ConnectErrorKind::Dns | ConnectErrorKind::TimedOut)
    ) || matches!(
        kind_of(cause),
        Some(CoreRequest::TimedOut | CoreRequest::NoResponders)
    ) || matches!(
        kind_of(cause),
        Some(ApiRequest::TimedOut | ApiRequest::NoResponders)
    ) || matches!(
        kind_of(cause),
        Some(
            PublishErrorKind::TimedOut
                | PublishErrorKind::BrokenPipe
                | PublishErrorKind::StreamNotFound
        )
    )
}

/// The same for the stream and bucket operations whose errors keep only
/// their own kind and drop the request's.
fn store_unanswered(cause: &Cause) -> bool {
    matches!(
        kind_of(cause),
        Some(AccountErrorKind::TimedOut | AccountErrorKind::JetStreamUnavailable)
    ) || matches!(
        kind_of(cause),
        Some(CreateStreamErrorKind::TimedOut | CreateStreamErrorKind::JetStreamUnavailable)
    ) || matches!(kind_of(cause), Some(UpdateErrorKind::TimedOut))
        || matches!(kind_of(cause), Some(EntryErrorKind::TimedOut))
        || matches!(
            kind_of(cause),
            Some(
                DirectGetErrorKind::TimedOut
                    | DirectGetErrorKind::ErrorResponse(StatusCode::NO_RESPONDERS, _)
            )
        )
        || matches!(kind_of(cause), Some(LastRawMessageErrorKind::Other))
}

/// The JetStream error a server answered with. async-nats moves it into the
/// kind of most wrappers, out of the source chain.
fn server_error(cause: &Cause) -> Option<ErrorCode> {
    let answered = if let Some(GetStreamErrorKind::JetStream(error)) = kind_of(cause) {
        error
    } else if let Some(CreateStreamErrorKind::JetStream(error)) = kind_of(cause) {
        error
    } else if let Some(AccountErrorKind::JetStream(error)) = kind_of(cause) {
        error
    } else if let Some(LastRawMessageErrorKind::JetStream(error)) = kind_of(cause) {
        error
    } else {
        // qual:allow(coupling, deh) reason: "same as `kind_of`: a refused publish keeps the server's error as its source, typed as jetstream::Error."
        return cause
            .downcast_ref::<jetstream::Error>()
            .map(jetstream::Error::error_code);
    };
    Some(answered.error_code())
}

/// Whether the server's refusal describes a broker that is starting or
/// stopping, or a bucket its new owner has not opened yet.
fn refused_for_now(code: ErrorCode) -> bool {
    [
        ErrorCode::CLUSTER_NOT_AVAILABLE,
        ErrorCode::JETSTREAM_NOT_ENABLED,
        ErrorCode::JETSTREAM_NOT_ENABLED_FOR_ACCOUNT,
        ErrorCode::STREAM_NOT_FOUND,
        ErrorCode::STREAM_OFFLINE,
    ]
    .contains(&code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const BUDGET: Duration = Duration::from_secs(15);

    fn no_responders() -> Error {
        Error::new(async_nats::RequestError::from(
            async_nats::RequestErrorKind::NoResponders,
        ))
        .context("open the bucket")
    }

    /// A record create whose acknowledgement never came, converted the way
    /// `kv::Store::create` converts it.
    fn unacknowledged_create() -> Error {
        let publish = jetstream::context::PublishError::from(PublishErrorKind::TimedOut);
        let update = jetstream::kv::UpdateError::from(publish);
        Error::new(jetstream::kv::CreateError::from(update)).context("create the record")
    }

    fn refused_with(code: ErrorCode) -> Error {
        let server: jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 503,
            "err_code": code,
            "description": "refused by the test",
        }))
        .unwrap();
        Error::new(jetstream::context::GetStreamError::from(
            GetStreamErrorKind::JetStream(server),
        ))
        .context("open the bucket")
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_a_hand_off_explains_is_repeated_until_the_new_owner_answers() {
        let failures = Cell::new(vec![
            no_responders(),
            refused_with(ErrorCode::STREAM_NOT_FOUND),
            unacknowledged_create(),
        ]);
        let answer = reserve_until(Instant::now() + BUDGET, || {
            let mut left = failures.take();
            let failure = left.pop();
            failures.set(left);
            async move { failure.map_or(Ok("reserved"), Err) }
        })
        .await;
        assert_eq!(answer.unwrap(), "reserved");
    }

    #[tokio::test(start_paused = true)]
    async fn any_other_failure_is_returned_by_the_first_attempt() {
        for refusal in [
            anyhow!("the record is invalid"),
            refused_with(ErrorCode::STREAM_STORE_FAILED),
        ] {
            let started = Instant::now();
            let expected = format!("{refusal:#}");
            let refusal = Cell::new(Some(refusal));
            let error = reserve_until(started + BUDGET, || {
                let refusal = refusal.take().expect("the refusal was retried");
                async move { Err::<(), _>(refusal) }
            })
            .await
            .unwrap_err();
            assert_eq!(format!("{error:#}"), expected);
            assert_eq!(started.elapsed(), Duration::ZERO);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_timeout_carries_the_last_failure() {
        let started = Instant::now();
        let error = reserve_until(started + BUDGET, || async { Err::<(), _>(no_responders()) })
            .await
            .unwrap_err();
        assert_eq!(started.elapsed(), BUDGET);
        assert_eq!(
            format!("{error:#}"),
            format!("{TIMED_OUT}: {:#}", no_responders())
        );
    }

    /// The budget outlasts several attempts here, so some are cut short by
    /// their own time limit and the last by the deadline.
    #[tokio::test(start_paused = true)]
    async fn attempts_cut_short_do_not_replace_the_last_failure() {
        let started = Instant::now();
        let attempts = Cell::new(0);
        let error = reserve_until(started + BUDGET, || {
            attempts.set(attempts.get() + 1);
            let first = attempts.get() == 1;
            async move {
                if !first {
                    std::future::pending::<()>().await;
                }
                Err::<(), _>(no_responders())
            }
        })
        .await
        .unwrap_err();
        assert_eq!(started.elapsed(), BUDGET);
        assert!(attempts.get() > 2, "only {} attempts", attempts.get());
        assert_eq!(
            format!("{error:#}"),
            format!("{TIMED_OUT}: {:#}", no_responders())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_timeout_says_so_when_no_attempt_finished() {
        let error = reserve_until(Instant::now() + BUDGET, std::future::pending::<Result<()>>)
            .await
            .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!("{TIMED_OUT}: no attempt finished in time")
        );
    }
}
