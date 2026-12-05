//! Naming for cohort session-log streams: one shared JetStream stream per agent
//! per UTC creation day, with one subject per log entry.

use anyhow::{bail, Result};
use async_nats::jetstream::stream::{Config, RetentionPolicy, StorageType};
use chrono::{DateTime, Utc};
use std::time::Duration;

pub const COHORT_STREAM_PREFIX: &str = "SESSIONS_";
pub const INLINE_AGENT_LABEL: &str = "inline";
pub const AGENT_NAME_MAX_BYTES: usize = 100;

const SUBJECT_ROOT: &str = "slog";
const DUPLICATE_WINDOW: Duration = Duration::from_secs(120);

/// Which storage layout a session's log uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SessionLogLayout {
    #[default]
    Legacy,
    Cohort,
}

/// Lowercased agent name with `/` as `__`; `inline` for `None`.
pub fn agent_label(agent: Option<&str>) -> Result<String> {
    let Some(name) = agent else {
        return Ok(INLINE_AGENT_LABEL.to_string());
    };
    if name.is_empty() {
        bail!("agent name cannot be empty");
    }
    if name.len() > AGENT_NAME_MAX_BYTES {
        bail!("agent name is longer than {AGENT_NAME_MAX_BYTES} bytes");
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/'))
    {
        bail!("agent name {name:?} contains characters outside [A-Za-z0-9_/-]");
    }
    Ok(name.to_ascii_lowercase().replace('/', "__"))
}

/// Where one session's log lives inside a cohort stream.
///
/// Unknown fields are tolerated on read so a later release can add one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CohortLocation {
    pub stream: String,
    pub prefix: String,
    pub incarnation: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
}

/// A stored location that `mint` could not have produced for the session
/// it was read for. A client could write any extension in an earlier
/// release, so a record can name another session's log; following it would
/// read and append there.
#[derive(Debug)]
pub struct ForeignLocation {
    pub storage_key: String,
    pub stream: String,
    pub prefix: String,
}

// qual:allow(dry, boilerplate) reason: "One fixed sentence names the session and the refused location in logs; derive_more is not a workspace dependency."
impl std::fmt::Display for ForeignLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the stored log location of session '{}' (stream '{}', prefix '{}') does not belong to it",
            self.storage_key, self.stream, self.prefix
        )
    }
}

impl std::error::Error for ForeignLocation {}

/// The stream and prefix `mint` gives a session.
fn minted_names(
    agent: Option<&str>,
    storage_key: &str,
    created_at: DateTime<Utc>,
) -> Result<(String, String)> {
    let label = agent_label(agent)?;
    let date = created_at.format("%Y%m%d");
    Ok((
        format!("{COHORT_STREAM_PREFIX}{date}_{label}"),
        format!("{SUBJECT_ROOT}.{date}.{label}.{storage_key}"),
    ))
}

impl CohortLocation {
    pub fn mint(agent: Option<&str>, storage_key: &str, created_at: DateTime<Utc>) -> Result<Self> {
        let (stream, prefix) = minted_names(agent, storage_key, created_at)?;
        Ok(Self {
            stream,
            prefix,
            incarnation: uuid::Uuid::new_v4().simple().to_string(),
            closed: false,
        })
    }

    /// Refuse this location unless `mint` gives the session these names:
    /// the prefix ends in `storage_key`, and the stream and prefix carry the
    /// label of the session's agent and the UTC date it was created. The
    /// incarnation and `closed` may differ.
    pub fn check_minted_for(
        &self,
        agent: Option<&str>,
        storage_key: &str,
        created_at: DateTime<Utc>,
    ) -> std::result::Result<(), ForeignLocation> {
        match minted_names(agent, storage_key, created_at) {
            Ok((stream, prefix)) if stream == self.stream && prefix == self.prefix => Ok(()),
            _ => Err(ForeignLocation {
                storage_key: storage_key.to_owned(),
                stream: self.stream.clone(),
                prefix: self.prefix.clone(),
            }),
        }
    }

    /// The subject filter that covers every session in the stream.
    pub fn stream_subjects(&self) -> String {
        let cohort = self.prefix.rsplit_once('.').map_or("", |(c, _)| c);
        format!("{cohort}.*.*")
    }

    pub fn entries_filter(&self) -> String {
        format!("{}.*", self.prefix)
    }

    pub fn entry_subject(&self, number: u64) -> String {
        format!("{}.{number}", self.prefix)
    }

    /// The entry number in `subject`, or `None` if it is outside this session's prefix.
    pub fn entry_number(&self, subject: &str) -> Option<u64> {
        let tail = subject.strip_prefix(&self.prefix)?.strip_prefix('.')?;
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        tail.parse().ok().filter(|n| *n >= 1)
    }

    pub fn message_id(&self, storage_key: &str, caller_id: &str) -> String {
        format!("{storage_key}:{}:{caller_id}", self.incarnation)
    }

    pub fn stream_config(&self, replicas: usize) -> Config {
        let cohort = self.prefix.rsplit_once('.').map_or("", |(c, _)| c);
        Config {
            name: self.stream.clone(),
            description: Some(format!("Session logs for cohort {cohort}")),
            subjects: vec![self.stream_subjects()],
            retention: RetentionPolicy::Limits,
            storage: StorageType::File,
            duplicate_window: DUPLICATE_WINDOW,
            num_replicas: replicas,
            max_age: Duration::ZERO,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_lowercases_and_replaces_the_package_separator() {
        assert_eq!(
            agent_label(Some("pantheon/atlas")).unwrap(),
            "pantheon__atlas"
        );
        assert_eq!(agent_label(Some("Alpha")).unwrap(), "alpha");
        assert_eq!(agent_label(None).unwrap(), "inline");
    }

    #[test]
    fn label_rejects_names_outside_the_allowed_set() {
        for bad in [
            "",
            "a.b",
            "a b",
            "a@b",
            "a:b",
            "a*b",
            "naïve",
            &"a".repeat(101),
        ] {
            assert!(agent_label(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(agent_label(Some(&"a".repeat(100))).is_ok());
    }

    #[test]
    fn mint_builds_the_stream_and_prefix_from_agent_and_utc_date() {
        let at = "2026-12-03T23:59:59Z".parse().unwrap();
        let loc = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        assert_eq!(loc.stream, "SESSIONS_20261203_pantheon__atlas");
        assert_eq!(loc.prefix, "slog.20261203.pantheon__atlas.abc123");
        assert_eq!(loc.stream_subjects(), "slog.20261203.pantheon__atlas.*.*");
        assert_eq!(
            loc.entries_filter(),
            "slog.20261203.pantheon__atlas.abc123.*"
        );
        assert_eq!(
            loc.entry_subject(7),
            "slog.20261203.pantheon__atlas.abc123.7"
        );
        assert!(!loc.incarnation.is_empty() && !loc.closed);
        assert_ne!(
            loc.incarnation,
            CohortLocation::mint(Some("pantheon/atlas"), "abc123", at)
                .unwrap()
                .incarnation
        );
    }

    #[test]
    fn entry_number_accepts_only_this_prefix() {
        let loc =
            CohortLocation::mint(Some("a"), "k1", "2026-12-03T00:00:00Z".parse().unwrap()).unwrap();
        assert_eq!(loc.entry_number("slog.20261203.a.k1.42"), Some(42));
        for other in [
            "slog.20261203.a.k2.42",
            "slog.20261203.a.k1.x",
            "slog.20261203.a.k1.0",
            "slog.20261203.a.k1.42.1",
            "slog.20261203.a.k1",
        ] {
            assert_eq!(loc.entry_number(other), None, "{other}");
        }
    }

    #[test]
    fn message_id_carries_key_and_incarnation() {
        let mut loc =
            CohortLocation::mint(Some("a"), "k1", "2026-12-03T00:00:00Z".parse().unwrap()).unwrap();
        loc.incarnation = "inc".into();
        assert_eq!(
            loc.message_id("k1", "prompt-stop:5"),
            "k1:inc:prompt-stop:5"
        );
    }

    #[test]
    fn stream_config_matches_the_spec() {
        let loc = CohortLocation::mint(
            Some("pantheon/atlas"),
            "abc123",
            "2026-12-03T10:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let cfg = loc.stream_config(3);
        assert_eq!(cfg.name, loc.stream);
        assert_eq!(cfg.subjects, vec![loc.stream_subjects()]);
        assert_eq!(cfg.retention, RetentionPolicy::Limits);
        assert_eq!(cfg.storage, StorageType::File);
        assert_eq!(cfg.duplicate_window, Duration::from_secs(120));
        assert_eq!(cfg.num_replicas, 3);
        assert_eq!(cfg.max_age, Duration::ZERO);
        let description = cfg.description.unwrap();
        assert!(description.contains("pantheon__atlas") && description.contains("20261203"));
    }

    #[test]
    fn only_the_names_mint_gives_the_session_are_accepted() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        let check = |loc: &CohortLocation| loc.check_minted_for(Some("pantheon/atlas"), "k1", at);
        assert!(check(&minted).is_ok());
        let mut closed = minted.clone();
        closed.closed = true;
        closed.incarnation = "another".into();
        assert!(check(&closed).is_ok(), "incarnation and closed may differ");

        let other_session = CohortLocation::mint(Some("pantheon/atlas"), "k2", at).unwrap();
        let error = check(&other_session).unwrap_err();
        assert!(error.to_string().contains("'k1'"), "{error}");
        assert!(
            error.to_string().contains("does not belong to it"),
            "{error}"
        );

        let mut other_stream = minted.clone();
        other_stream.stream = "SESSIONS_20261203_other".into();
        assert!(
            check(&other_stream).is_err(),
            "the stream must match the prefix"
        );
        let mut other_day = minted.clone();
        other_day.prefix = "slog.20261202.pantheon__atlas.k1".into();
        assert!(check(&other_day).is_err(), "the date must match the stream");

        let next_day = "2026-12-04T10:00:00Z".parse().unwrap();
        assert!(minted
            .check_minted_for(Some("pantheon/atlas"), "k1", next_day)
            .is_err());
        assert!(minted.check_minted_for(Some("other"), "k1", at).is_err());
        assert!(minted.check_minted_for(Some("bad.name"), "k1", at).is_err());
        let mut wildcard = minted.clone();
        wildcard.prefix = "slog.20261203.pantheon__atlas.*".into();
        assert!(check(&wildcard).is_err());
    }

    #[test]
    fn location_ignores_unknown_fields_and_omits_closed_when_false() {
        let loc: CohortLocation =
            serde_json::from_str(r#"{"stream":"s","prefix":"p","incarnation":"i","future":1}"#)
                .unwrap();
        assert!(!loc.closed);
        assert!(!serde_json::to_string(&loc).unwrap().contains("closed"));
    }
}
