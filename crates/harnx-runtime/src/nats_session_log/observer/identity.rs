//! What an observer pins: the session incarnation and its log generation.

use crate::session_log_layout::CohortLocation;
use chrono::{DateTime, Utc};

/// Confirmed loss of an observer's authorized session identity, not a read outage.
/// Callers must discard cached state rather than retry into a new incarnation.
#[derive(Debug)]
pub enum ObserverIdentityLost {
    SessionMissing,
    SessionChanged,
    StreamChanged,
}

impl std::fmt::Display for ObserverIdentityLost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionMissing => formatter.write_str("Not Found"),
            Self::SessionChanged => formatter.write_str("Observer session incarnation changed"),
            Self::StreamChanged => {
                formatter.write_str("Observer stream disappeared or incarnation changed")
            }
        }
    }
}

impl std::error::Error for ObserverIdentityLost {}

/// The log generation an observer reads, pinned once it is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservedLog {
    /// The session's own stream, told apart from a re-created one by its
    /// broker creation time.
    Legacy {
        stream_created_at: time::OffsetDateTime,
    },
    /// The session's prefix in a shared cohort stream. The prefix ends in
    /// the incarnation, so a session created again is another prefix.
    Cohort {
        stream: String,
        prefix: String,
        incarnation: String,
    },
}

impl From<CohortLocation> for ObservedLog {
    fn from(location: CohortLocation) -> Self {
        let CohortLocation {
            stream,
            prefix,
            incarnation,
            ..
        } = location;
        Self::Cohort {
            stream,
            prefix,
            incarnation,
        }
    }
}

impl ObservedLog {
    /// Whether this pins `location`'s stream, prefix and incarnation.
    pub(super) fn pins(&self, location: &CohortLocation) -> bool {
        matches!(
            self,
            Self::Cohort { stream, prefix, incarnation }
                if *stream == location.stream
                    && *prefix == location.prefix
                    && *incarnation == location.incarnation
        )
    }

    /// The cohort location this pins, `None` for a legacy stream.
    pub(super) fn cohort_location(&self) -> Option<CohortLocation> {
        match self {
            Self::Cohort {
                stream,
                prefix,
                incarnation,
            } => Some(CohortLocation {
                stream: stream.clone(),
                prefix: prefix.clone(),
                incarnation: incarnation.clone(),
                closed: false,
            }),
            Self::Legacy { .. } => None,
        }
    }

    /// Stable text naming this generation, for derived identifiers. A legacy
    /// stream keeps the creation time's own text.
    pub fn seed(&self) -> String {
        match self {
            Self::Legacy { stream_created_at } => stream_created_at.to_string(),
            Self::Cohort {
                stream,
                prefix,
                incarnation,
            } => format!("cohort:{stream}:{prefix}:{incarnation}"),
        }
    }
}

/// Identity authorized at attachment, independent of mutable KV revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserverIdentity {
    pub storage_key: String,
    pub metadata_created_at: DateTime<Utc>,
    /// `None` until a capture finds the log: a legacy stream that doesn't
    /// exist yet. A cohort cut pins its location even while it is empty.
    pub log: Option<ObservedLog>,
}

impl ObserverIdentity {
    /// Whether `later` is this same session incarnation, reading the same
    /// log once one was pinned. Only an initially absent log may be adopted.
    pub fn admits(&self, later: &Self) -> bool {
        self.storage_key == later.storage_key
            && self.metadata_created_at == later.metadata_created_at
            && (self.log.is_none() || self.log == later.log)
    }
}
