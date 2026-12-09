//! Why a session's log can no longer be used, as an error callers can match
//! by type rather than by its words.

use std::fmt;

/// Why a session's log can no longer be read, appended to or followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogEnded {
    /// The session was deleted.
    Deleted,
    /// The session was deleted and created again, so the log a caller was
    /// using is not the session's any more.
    CreatedAgain,
}

/// An `anyhow` error that downcasts to this.
#[derive(Debug)]
pub(crate) struct LogEndedError {
    pub storage_key: String,
    pub ended: LogEnded,
}

impl fmt::Display for LogEndedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = &self.storage_key;
        match self.ended {
            LogEnded::Deleted => write!(f, "The transcript of session '{key}' was deleted"),
            LogEnded::CreatedAgain => write!(
                f,
                "The transcript of session '{key}' was deleted and the session created again"
            ),
        }
    }
}

impl std::error::Error for LogEndedError {}

/// Whether `error` says the log can no longer be used: asking again gets
/// the same answer.
pub(crate) fn log_ended(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<LogEndedError>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(ended: LogEnded) -> String {
        anyhow::Error::new(LogEndedError {
            storage_key: "agent:s".into(),
            ended,
        })
        .to_string()
    }

    #[test]
    fn a_deleted_log_keeps_the_words_callers_already_match() {
        assert_eq!(
            text(LogEnded::Deleted),
            "The transcript of session 'agent:s' was deleted"
        );
        assert_eq!(
            text(LogEnded::CreatedAgain),
            "The transcript of session 'agent:s' was deleted and the session created again"
        );
    }
}
