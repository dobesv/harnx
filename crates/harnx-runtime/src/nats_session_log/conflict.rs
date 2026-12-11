//! Telling a refused append apart from a failed one.

use async_nats::jetstream::{
    self,
    context::{PublishError, PublishErrorKind},
    ErrorCode,
};
use harnx_nats_common::recovery::transient_publish;

/// A fenced append to a cohort log found the session's tail elsewhere.
#[derive(Debug)]
pub(crate) struct TailConflict;

// qual:allow(dry, boilerplate) reason: "One fixed sentence identifies the typed conflict in logs; derive_more is not a workspace dependency."
impl std::fmt::Display for TailConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "session log tail is not the expected entry")
    }
}

impl std::error::Error for TailConflict {}

/// Whether `error` says another append moved the tail first.
// qual:allow(coupling, deh) reason: "Append failures ride the anyhow boundary typed; matching the typed conflict and the publish error by downcast is the house pattern."
pub(crate) fn is_sequence_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<TailConflict>()
            || cause
                .downcast_ref::<PublishError>()
                .is_some_and(is_wrong_last_sequence)
    })
}

/// A replicated stream refuses most losers of a per-subject fence race with
/// 10071 and some with 10164 ("wrong last sequence", no number); the second
/// looks like the leader's answer while the winning publish is still in
/// flight. async-nats types only the first.
fn is_wrong_last_sequence(error: &PublishError) -> bool {
    error.kind() == PublishErrorKind::WrongLastSequence
        || server_error_code(error) == Some(ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT)
}

/// A cohort publish worth repeating unchanged: the legacy transient errors,
/// or 10163, which the leader answers while it can't yet check a per-subject
/// expected sequence. The repeat carries the same message id and expectation,
/// so it can't store a second copy.
pub(super) fn transient_cohort_publish(error: &PublishError) -> bool {
    transient_publish(error)
        || server_error_code(error)
            == Some(ErrorCode::STREAM_EXPECTED_LAST_SEQ_PER_SUBJECT_NOT_READY)
}

/// A publish of entry 1 worth repeating unchanged: what `transient_cohort_publish`
/// accepts, or stream-not-found, which is how a server that has not yet learned of
/// a stream this handle just looked up or created answers.
pub(super) fn transient_first_publish(error: &PublishError) -> bool {
    transient_cohort_publish(error) || error.kind() == PublishErrorKind::StreamNotFound
}

/// The JetStream error a publish refusal carries as its source.
// qual:allow(coupling, deh) reason: "async-nats keeps the server's error code only on the publish error's source, typed as jetstream::Error."
fn server_error_code(error: &PublishError) -> Option<ErrorCode> {
    std::error::Error::source(error)?
        .downcast_ref::<jetstream::Error>()
        .map(jetstream::Error::error_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A publish refusal as async-nats builds it from the server's answer.
    fn refused(kind: PublishErrorKind, code: ErrorCode) -> PublishError {
        let server: jetstream::Error = serde_json::from_value(serde_json::json!({
            "code": 400,
            "err_code": code.0,
            "description": "refused",
        }))
        .unwrap();
        PublishError::with_source(kind, server)
    }

    #[test]
    fn both_wrong_last_sequence_codes_are_conflicts() {
        let typed = refused(
            PublishErrorKind::WrongLastSequence,
            ErrorCode::STREAM_WRONG_LAST_SEQUENCE,
        );
        let untyped = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT,
        );
        for error in [typed, untyped] {
            assert!(is_sequence_conflict(
                &anyhow::Error::new(error).context("append")
            ));
        }
    }

    #[test]
    fn other_refusals_are_not_conflicts() {
        let not_ready = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_EXPECTED_LAST_SEQ_PER_SUBJECT_NOT_READY,
        );
        assert!(!is_sequence_conflict(&anyhow::Error::new(not_ready)));
        let timed_out = PublishError::new(PublishErrorKind::TimedOut);
        assert!(!is_sequence_conflict(&anyhow::Error::new(timed_out)));
    }

    #[test]
    fn a_not_ready_expectation_is_retried_only_on_the_cohort_path() {
        let not_ready = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_EXPECTED_LAST_SEQ_PER_SUBJECT_NOT_READY,
        );
        assert!(transient_cohort_publish(&not_ready));
        assert!(!transient_publish(&not_ready), "legacy classification");
        let timed_out = PublishError::new(PublishErrorKind::TimedOut);
        assert!(transient_cohort_publish(&timed_out));
        let conflict = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT,
        );
        assert!(!transient_cohort_publish(&conflict));
        assert!(!transient_cohort_publish(&PublishError::new(
            PublishErrorKind::StreamNotFound
        )));
    }

    #[test]
    fn stream_not_found_is_transient_for_a_first_entry_only() {
        let missing = PublishError::new(PublishErrorKind::StreamNotFound);
        assert!(transient_first_publish(&missing));
        assert!(!transient_cohort_publish(&missing));

        let not_ready = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_EXPECTED_LAST_SEQ_PER_SUBJECT_NOT_READY,
        );
        for accepted in [
            not_ready,
            PublishError::new(PublishErrorKind::TimedOut),
            PublishError::new(PublishErrorKind::BrokenPipe),
        ] {
            assert!(transient_cohort_publish(&accepted), "{accepted:?}");
            assert!(transient_first_publish(&accepted), "{accepted:?}");
        }
        let conflict = refused(
            PublishErrorKind::Other,
            ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT,
        );
        assert!(!transient_first_publish(&conflict));
    }
}
