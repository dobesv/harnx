//! Whether a `SESSIONS_` stream is read as a cohort stream. A prefix is
//! found by its entry 1, which is sound only while nothing removes one entry
//! of a prefix on its own, so a stream is read as one only with the settings
//! a cohort stream is created with.

use crate::session_log_layout::{reaches_session_log_subjects, CohortStream};
use async_nats::jetstream::stream::{Config as StreamConfig, RetentionPolicy};
use std::time::Duration;

/// Why a `SESSIONS_` stream is not read as a cohort stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unmapped {
    /// Its name or its subjects are not a cohort stream's, and none of its
    /// subjects reaches the session logs'.
    NotCohort(String),
    /// Its name or its subjects are not a cohort stream's, and a subject of
    /// its own reaches the session logs', so it could hold some.
    LogSubjects(String),
    /// It has a cohort stream's name and subjects, and settings under which
    /// one entry of a prefix can leave on its own.
    Settings(String),
}

impl Unmapped {
    pub(crate) fn reason(&self) -> &str {
        match self {
            Unmapped::NotCohort(reason)
            | Unmapped::LogSubjects(reason)
            | Unmapped::Settings(reason) => reason,
        }
    }

    /// Whether the stream could hold session logs that nothing lists while
    /// it is not read as a cohort stream.
    pub(crate) fn may_hold_session_logs(&self) -> bool {
        !matches!(self, Unmapped::NotCohort(_))
    }
}

/// The cohort stream `config` describes, when its name parses, its
/// subjects are exactly the ones a cohort stream is created with, and it
/// has the limits, retention, rollup and message TTL settings one is
/// created with and denies single-message deletion as one does. `Err` says
/// why it can't be read as one.
pub(crate) fn mapped_stream(config: &StreamConfig) -> std::result::Result<CohortStream, Unmapped> {
    let stream = CohortStream::parse(&config.name).ok_or_else(|| {
        not_cohort(
            config,
            "the name is not one a cohort session's log is given".to_string(),
        )
    })?;
    let expected = stream.subjects();
    if config.subjects != [expected.as_str()] {
        return Err(not_cohort(
            config,
            format!(
                "the stream's subjects are {:?}, not [\"{expected}\"]",
                config.subjects
            ),
        ));
    }
    // A prefix is listed by its entry 1, which is sound only while nothing
    // removes one entry on its own.
    let created_with = stream.stream_config(1);
    if entry_removing_limits(config) != entry_removing_limits(&created_with) {
        return Err(Unmapped::Settings(
            "its limits can remove entries individually".to_string(),
        ));
    }
    if entry_removing_settings(config) != entry_removing_settings(&created_with) {
        return Err(Unmapped::Settings(
            "its retention, rollup or message TTL settings can remove entries individually"
                .to_string(),
        ));
    }
    // A cohort stream is created denying single-message deletion, and NATS
    // can't turn the setting off afterwards, so a stream that allows it was
    // not created as one.
    if !config.deny_delete {
        return Err(Unmapped::Settings(
            "it allows single messages to be deleted".to_string(),
        ));
    }
    Ok(stream)
}

/// Why a stream whose name or subjects are not a cohort stream's is not read
/// as one, by whether its subjects could still hold session logs.
fn not_cohort(config: &StreamConfig, reason: String) -> Unmapped {
    let reaches_logs = config
        .subjects
        .iter()
        .any(|subject| reaches_session_log_subjects(subject));
    if reaches_logs {
        Unmapped::LogSubjects(reason)
    } else {
        Unmapped::NotCohort(reason)
    }
}

/// The settings of `config`, other than its limits and whether it allows
/// single-message deletion, under which one entry of a prefix can leave on
/// its own: a work queue or interest retention removes an entry once it is
/// consumed, a rollup removes the entries before it, a per-message TTL lets
/// an entry expire alone, and a subject delete marker TTL has the server
/// write expiring markers where entries were removed.
fn entry_removing_settings(
    config: &StreamConfig,
) -> (RetentionPolicy, bool, bool, Option<Duration>) {
    (
        config.retention,
        config.allow_rollup,
        config.allow_message_ttl,
        config.subject_delete_marker_ttl,
    )
}

/// The age, message count, byte size and per-subject count limits of
/// `config`, any of which could remove one entry of a prefix. Zero or less
/// is no limit: the server reports a count or size it was not given as -1.
fn entry_removing_limits(config: &StreamConfig) -> (Option<Duration>, [Option<i64>; 3]) {
    let limit = |value: i64| (value > 0).then_some(value);
    (
        (!config.max_age.is_zero()).then_some(config.max_age),
        [
            limit(config.max_messages),
            limit(config.max_bytes),
            limit(config.max_messages_per_subject),
        ],
    )
}
