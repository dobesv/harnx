//! Whether a `SESSIONS_` stream is read as a cohort stream. A prefix is
//! found by its entry 1, which is sound only while nothing removes one entry
//! of a prefix on its own, so a stream is read as one only with the settings
//! a cohort stream is created with.

use crate::session_log_layout::CohortStream;
use async_nats::jetstream::stream::{Config as StreamConfig, RetentionPolicy};
use std::time::Duration;

/// Why a `SESSIONS_` stream is not read as a cohort stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unmapped {
    /// Its name or its subjects are not a cohort stream's.
    NotCohort(String),
    /// It has a cohort stream's name and subjects, and settings under which
    /// one entry of a prefix can leave on its own.
    Settings(String),
}

impl Unmapped {
    pub(crate) fn reason(&self) -> &str {
        match self {
            Unmapped::NotCohort(reason) | Unmapped::Settings(reason) => reason,
        }
    }
}

/// The cohort stream `config` describes, when its name parses, its
/// subjects are exactly the ones a cohort stream is created with, and it
/// has the limits, retention, rollup and message TTL settings one is
/// created with. `Err` says why it can't be read as one.
pub(crate) fn mapped_stream(config: &StreamConfig) -> std::result::Result<CohortStream, Unmapped> {
    let stream = CohortStream::parse(&config.name).ok_or_else(|| {
        Unmapped::NotCohort("the name is not one a cohort session's log is given".to_string())
    })?;
    let expected = stream.subjects();
    if config.subjects != [expected.as_str()] {
        return Err(Unmapped::NotCohort(format!(
            "the stream's subjects are {:?}, not [\"{expected}\"]",
            config.subjects
        )));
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
    Ok(stream)
}

/// The settings of `config` other than its limits under which one entry of
/// a prefix can leave on its own: a work queue or interest retention removes
/// an entry once it is consumed, a rollup removes the entries before it, a
/// per-message TTL lets an entry expire alone, and a subject delete marker
/// TTL has the server write expiring markers where entries were removed.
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
