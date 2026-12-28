//! Request timeouts for a stream lookup or creation that is retried.

use async_nats::jetstream::context::{
    CreateStreamError, CreateStreamErrorKind, GetStreamError, RequestError, RequestErrorKind,
};
use async_nats::jetstream::{Context, ErrorCode};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// How long the first lookup or creation of a stream waits for its
/// answer.
const STREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest any later attempt waits for its answer.
const STREAM_REQUEST_TIMEOUT_MAX: Duration = Duration::from_secs(8);

/// The request timeout of an attempt that follows `timed_out` attempts
/// whose request went unanswered: `STREAM_REQUEST_TIMEOUT`, doubled for
/// each, up to `STREAM_REQUEST_TIMEOUT_MAX`. The first attempt is short so
/// that a dropped lookup is cut off quickly; a cluster that is slow to
/// answer, but does answer, gets longer and longer waits and still gets
/// through within the recovery window.
fn attempt_timeout(timed_out: u32) -> Duration {
    STREAM_REQUEST_TIMEOUT
        .saturating_mul(2u32.saturating_pow(timed_out))
        .min(STREAM_REQUEST_TIMEOUT_MAX)
}

/// The request timeouts of one retried stream request, as
/// [`attempt_timeout`] sets them.
///
/// A clustered server answers no one for a lookup that arrives in the few
/// milliseconds after the meta leader accepts the stream's creation and
/// before the stream's preferred replica has applied it: only that replica
/// or the stream's leader may answer, and neither exists yet. A JetStream
/// context that sets no timeout of its own uses the connection's request
/// timeout, 10 seconds by default, so every creator caught in that gap would
/// wait that long. A short first timeout turns the dropped lookup into a
/// quick failure; the retry's lookup is answered, because by then the stream
/// has a leader.
///
/// Only an attempt that timed out lengthens the next one's wait. A quick
/// failure, such as no responders while a cluster starts or elects a
/// leader, says nothing about how long an answer takes, so it leaves the
/// next lookup's wait short.
#[derive(Default)]
pub(crate) struct RequestTimeouts {
    timed_out: AtomicU32,
}

impl RequestTimeouts {
    /// `js` with the next attempt's request timeout.
    pub(crate) fn context(&self, js: &Context) -> Context {
        let mut short = js.clone();
        short.set_timeout(self.next());
        short
    }

    fn next(&self) -> Duration {
        attempt_timeout(self.timed_out.load(Ordering::Relaxed))
    }

    /// Note whether an attempt's request went unanswered.
    pub(crate) fn observe(&self, timed_out: bool) {
        // Each timeout costs at least 2 seconds of a 15-second window, so
        // the count stays far from overflowing.
        if timed_out {
            self.timed_out.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Whether a stream creation failed because a request went unanswered.
pub(crate) fn creation_timed_out(error: &CreateStreamError) -> bool {
    error.kind() == CreateStreamErrorKind::TimedOut
}

/// Whether opening or creating a stream may succeed when repeated: the
/// request went unanswered, or the cluster said that it or the stream is
/// unavailable for now.
pub(crate) fn creation_transient(error: &CreateStreamError) -> bool {
    match error.kind() {
        CreateStreamErrorKind::TimedOut
        | CreateStreamErrorKind::JetStreamUnavailable
        | CreateStreamErrorKind::Response => true,
        CreateStreamErrorKind::JetStream(error) => {
            [ErrorCode::CLUSTER_NOT_AVAILABLE, ErrorCode::STREAM_OFFLINE]
                .contains(&error.error_code())
        }
        _ => false,
    }
}

/// Whether a stream lookup failed because its request went unanswered.
// qual:allow(coupling, deh) reason: "async-nats keeps a failed lookup's timeout only on its source, typed as RequestError."
pub(crate) fn lookup_timed_out(error: &GetStreamError) -> bool {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<RequestError>())
        .is_some_and(|request| request.kind() == RequestErrorKind::TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_timeout_doubles_from_two_seconds_and_stops_at_eight() {
        let seconds = [0, 1, 2, 3, u32::MAX].map(|attempt| attempt_timeout(attempt).as_secs());
        assert_eq!(seconds, [2, 4, 8, 8, 8]);
    }

    /// A failure that came back at once, as during a cluster's startup or
    /// failover, keeps the next lookup's wait short; only an unanswered
    /// request, from either kind of lookup, lengthens it.
    #[test]
    fn only_a_timed_out_attempt_lengthens_the_next_wait() {
        let lookup = |kind| {
            lookup_timed_out(&GetStreamError::with_source(
                async_nats::jetstream::context::GetStreamErrorKind::Request,
                RequestError::new(kind),
            ))
        };
        let open = |kind| creation_timed_out(&CreateStreamError::new(kind));
        let timeouts = RequestTimeouts::default();
        let mut seconds = vec![timeouts.next().as_secs()];
        for timed_out in [
            open(CreateStreamErrorKind::JetStreamUnavailable),
            lookup(RequestErrorKind::NoResponders),
            false,
            open(CreateStreamErrorKind::TimedOut),
            lookup(RequestErrorKind::NoResponders),
            lookup(RequestErrorKind::TimedOut),
        ] {
            timeouts.observe(timed_out);
            seconds.push(timeouts.next().as_secs());
        }
        assert_eq!(seconds, [2, 2, 2, 2, 4, 4, 8]);
    }

    fn refused_with(code: ErrorCode) -> CreateStreamError {
        let server: async_nats::jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 503,
            "err_code": code,
            "description": "refused by the test",
        }))
        .unwrap();
        CreateStreamError::new(CreateStreamErrorKind::JetStream(server))
    }

    #[test]
    fn only_a_creation_that_may_succeed_later_is_repeated() {
        for passing in [
            CreateStreamError::new(CreateStreamErrorKind::TimedOut),
            CreateStreamError::new(CreateStreamErrorKind::JetStreamUnavailable),
            refused_with(ErrorCode::CLUSTER_NOT_AVAILABLE),
            refused_with(ErrorCode::STREAM_OFFLINE),
        ] {
            assert!(creation_transient(&passing), "{passing:?}");
        }
        for lasting in [
            CreateStreamError::new(CreateStreamErrorKind::InvalidStreamName),
            refused_with(ErrorCode::STREAM_SUBJECT_OVERLAP),
        ] {
            assert!(!creation_transient(&lasting), "{lasting:?}");
        }
    }
}
