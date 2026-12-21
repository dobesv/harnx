//! Naming for cohort session-log streams: one shared JetStream stream per agent
//! per UTC creation day, with one subject per log entry.
//!
//! Entry `n` of a session's log is `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>.<n>`.
//! The incarnation is minted with the location, so a session deleted and
//! created again on the same day writes under a prefix its earlier
//! incarnation never used: whatever the old prefix still holds, a read, a
//! tail or a consumer of the new one cannot see it.

use anyhow::{bail, Result};
use async_nats::jetstream::stream::{Config, RetentionPolicy, StorageType};
use chrono::{DateTime, Utc};
use std::time::Duration;

pub const COHORT_STREAM_PREFIX: &str = "SESSIONS_";
pub const INLINE_AGENT_LABEL: &str = "inline";
pub const AGENT_NAME_MAX_BYTES: usize = 100;

const SUBJECT_ROOT: &str = "slog";
const DUPLICATE_WINDOW: Duration = Duration::from_secs(120);
/// The length of `Uuid::simple`, which `mint` uses for the incarnation.
const INCARNATION_LEN: usize = 32;
/// The length of a cohort's date, `%Y%m%d`.
const DATE_LEN: usize = 8;
/// The tokens of a prefix that follow its cohort: storage key, incarnation.
const SESSION_TOKENS: usize = 2;

/// Which storage layout a session's log uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SessionLogLayout {
    #[default]
    Legacy,
    Cohort,
}

/// The oldest nats-server release whose stream enforces the per-prefix append
/// fence a cohort log relies on.
pub(crate) const COHORT_LOGS_MIN_SERVER: (u64, u64) = (2, 15);

/// Whether a nats-server reporting `version` enforces the per-prefix
/// append fence the cohort layout relies on: 2.15 or newer. A version
/// that can't be read counts as too old, since a legacy session always works.
pub(crate) fn cohort_logs_supported(version: &str) -> bool {
    crate::nats_local_server::parse_major_minor(version)
        .is_some_and(|major_minor| major_minor >= COHORT_LOGS_MIN_SERVER)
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

/// The stream `mint` gives a session, and the part of the prefix every
/// incarnation of the session shares. The storage key must be one subject
/// token: `stream_subjects` finds the cohort by counting tokens back from
/// the end of the prefix, so a key with a dot would give a filter that
/// misses every other session of the cohort, and a wildcard is no subject
/// an entry can be published to.
fn minted_names(
    agent: Option<&str>,
    storage_key: &str,
    created_at: DateTime<Utc>,
) -> Result<(String, String)> {
    if !is_storage_key_token(storage_key) {
        bail!("storage key {storage_key:?} is not one subject token of [A-Za-z0-9_-]");
    }
    let label = agent_label(agent)?;
    let date = created_at.format("%Y%m%d");
    Ok((
        format!("{COHORT_STREAM_PREFIX}{date}_{label}"),
        format!("{SUBJECT_ROOT}.{date}.{label}.{storage_key}"),
    ))
}

/// A storage key `mint` accepts: one subject token of `[A-Za-z0-9_-]`.
fn is_storage_key_token(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// An incarnation of the shape `mint` gives one: 32 lowercase hex digits.
fn is_minted_incarnation(incarnation: &str) -> bool {
    incarnation.len() == INCARNATION_LEN
        && incarnation
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a stream with `subject` among its subjects could hold entries of
/// a cohort session log: the subject's first token is the session logs' root
/// or a wildcard.
pub(crate) fn reaches_session_log_subjects(subject: &str) -> bool {
    matches!(subject.split('.').next(), Some(SUBJECT_ROOT | "*" | ">"))
}

/// The entry number a subject's last token names: digits only, from 1.
fn entry_number_token(token: &str) -> Option<u64> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok().filter(|n| *n >= 1)
}

/// The date and label a cohort stream's name carries, when `name` has the
/// shape `mint` gives a stream: `SESSIONS_<8 digits>_<label>`, the label of
/// `[a-z0-9_-]+`. The date is not checked against the calendar here.
fn stream_name_parts(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix(COHORT_STREAM_PREFIX)
        .and_then(|name| name.split_once('_'))
        .filter(|(date, label)| {
            date.len() == DATE_LEN
                && date.bytes().all(|b| b.is_ascii_digit())
                && !label.is_empty()
                && label.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                })
        })
}

/// A cohort stream, known by its name alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CohortStream {
    pub name: String,
    pub date: chrono::NaiveDate,
    pub label: String,
}

impl CohortStream {
    /// The stream `name` names, if `mint` could have given a session that
    /// name: its date must also be a real calendar date.
    pub fn parse(name: &str) -> Option<Self> {
        let (date, label) = stream_name_parts(name)?;
        let date = chrono::NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
        Some(Self {
            name: name.to_owned(),
            date,
            label: label.to_owned(),
        })
    }

    /// `slog.<yyyymmdd>.<label>`, the subjects' common start.
    fn cohort(&self) -> String {
        format!(
            "{SUBJECT_ROOT}.{}.{}",
            self.date.format("%Y%m%d"),
            self.label
        )
    }

    /// The filter that matches entry 1 of every prefix in the stream.
    pub fn first_entries_filter(&self) -> String {
        format!("{}.*.*.1", self.cohort())
    }

    /// The subjects the stream is created with: every entry of every prefix
    /// in its cohort, as [`CohortLocation::stream_subjects`] gives them.
    pub fn subjects(&self) -> String {
        format!("{}.*.*.*", self.cohort())
    }

    /// The configuration the stream is created with, as
    /// [`CohortLocation::stream_config`] gives it.
    pub fn stream_config(&self, replicas: usize) -> Config {
        cohort_stream_config(self.name.clone(), &self.cohort(), self.subjects(), replicas)
    }

    /// The open location whose entry `subject` is: a subject of this
    /// stream's cohort, `<cohort>.<storage key>.<incarnation>.<n>`, whose
    /// storage key and incarnation have the shapes `mint` gives them and
    /// whose `n` is an entry number. Any other subject has none.
    pub fn location_of(&self, subject: &str) -> Option<CohortLocation> {
        let cohort = self.cohort();
        let rest = subject.strip_prefix(cohort.as_str())?.strip_prefix('.')?;
        let mut tokens = rest.split('.');
        let (key, incarnation, number) = (tokens.next()?, tokens.next()?, tokens.next()?);
        let shaped = tokens.next().is_none()
            && is_storage_key_token(key)
            && is_minted_incarnation(incarnation)
            && entry_number_token(number).is_some();
        shaped.then(|| CohortLocation {
            stream: self.name.clone(),
            prefix: format!("{cohort}.{key}.{incarnation}"),
            incarnation: incarnation.to_owned(),
            closed: false,
        })
    }
}

impl CohortLocation {
    pub fn mint(agent: Option<&str>, storage_key: &str, created_at: DateTime<Utc>) -> Result<Self> {
        let (stream, session) = minted_names(agent, storage_key, created_at)?;
        let incarnation = uuid::Uuid::new_v4().simple().to_string();
        Ok(Self {
            stream,
            prefix: format!("{session}.{incarnation}"),
            incarnation,
            closed: false,
        })
    }

    /// Refuse this location unless `mint` could have given the session
    /// these names: the stream and prefix carry the label of the session's
    /// agent and the UTC date it was created, and the prefix is the
    /// session's own followed by this location's incarnation, which has the
    /// shape `mint` gives it: 32 lowercase hex digits. Any other incarnation
    /// could make the prefix's filter match every incarnation's subjects
    /// (`*`) or none (`a.b`), and a prefix without its own incarnation could
    /// hold another incarnation's entries. `closed` may differ.
    pub fn check_minted_for(
        &self,
        agent: Option<&str>,
        storage_key: &str,
        created_at: DateTime<Utc>,
    ) -> std::result::Result<(), ForeignLocation> {
        let own_prefix = |session: &str| {
            self.prefix
                .strip_prefix(session)
                .and_then(|rest| rest.strip_prefix('.'))
                == Some(self.incarnation.as_str())
        };
        let minted_incarnation = is_minted_incarnation(&self.incarnation);
        match minted_names(agent, storage_key, created_at) {
            Ok((stream, session))
                if minted_incarnation && stream == self.stream && own_prefix(&session) =>
            {
                Ok(())
            }
            _ => Err(ForeignLocation {
                storage_key: storage_key.to_owned(),
                stream: self.stream.clone(),
                prefix: self.prefix.clone(),
            }),
        }
    }

    /// The subject filter that covers every incarnation of every session in
    /// the stream: storage key, incarnation and entry number.
    pub fn stream_subjects(&self) -> Result<String> {
        Ok(format!("{}.*.*.*", self.cohort()?))
    }

    /// The cohort the stream is named for, `slog.<yyyymmdd>.<label>`, which
    /// must be the prefix without its storage key and incarnation. The
    /// stream's subject filter is built from this, never from the prefix
    /// alone: a prefix a token short would name a cohort one level up, and a
    /// stream created with that filter would take every agent's entries of
    /// the day. `check_minted_for` refuses such a location when a record is
    /// read; this refuses it wherever else one comes from.
    fn cohort(&self) -> Result<String> {
        let named = stream_name_parts(&self.stream)
            .map(|(date, label)| format!("{SUBJECT_ROOT}.{date}.{label}"));
        match named {
            Some(cohort) if self.cohort_of_prefix() == Some(cohort.as_str()) => Ok(cohort),
            _ => bail!(
                "session log prefix '{}' is not in the cohort that stream '{}' is named for",
                self.prefix,
                self.stream
            ),
        }
    }

    /// The prefix without its storage key and incarnation.
    fn cohort_of_prefix(&self) -> Option<&str> {
        self.prefix
            .rsplitn(SESSION_TOKENS + 1, '.')
            .nth(SESSION_TOKENS)
    }

    pub fn entries_filter(&self) -> String {
        format!("{}.*", self.prefix)
    }

    pub fn entry_subject(&self, number: u64) -> String {
        format!("{}.{number}", self.prefix)
    }

    /// The entry number in `subject`, or `None` if it is outside this session's prefix.
    pub fn entry_number(&self, subject: &str) -> Option<u64> {
        entry_number_token(subject.strip_prefix(&self.prefix)?.strip_prefix('.')?)
    }

    /// The storage key in the prefix: the token before the incarnation.
    /// `None` when the prefix does not end in this location's incarnation,
    /// or the incarnation is not one subject token.
    pub fn storage_key(&self) -> Option<&str> {
        if self.incarnation.is_empty() || self.incarnation.contains('.') {
            return None;
        }
        let session = self
            .prefix
            .strip_suffix(self.incarnation.as_str())?
            .strip_suffix('.')?;
        let (_, key) = session.rsplit_once('.')?;
        Some(key).filter(|key| !key.is_empty())
    }

    pub fn message_id(&self, storage_key: &str, caller_id: &str) -> String {
        format!("{storage_key}:{}:{caller_id}", self.incarnation)
    }

    /// The configuration the cohort stream is created with; an error for a
    /// location whose prefix is outside the stream's cohort.
    pub fn stream_config(&self, replicas: usize) -> Result<Config> {
        Ok(cohort_stream_config(
            self.stream.clone(),
            &self.cohort()?,
            self.stream_subjects()?,
            replicas,
        ))
    }
}

/// The configuration of stream `name`, holding the logs of `cohort` under
/// `subjects`. Limits retention and no age, count, size or per-subject
/// limit, rollup, per-message TTL or subject delete marker TTL: listing a
/// stream's prefixes by their entry 1 relies on nothing removing one entry
/// of a prefix on its own, and the sweep leaves out a stream whose settings
/// differ from these.
fn cohort_stream_config(name: String, cohort: &str, subjects: String, replicas: usize) -> Config {
    Config {
        name,
        description: Some(format!("Session logs for cohort {cohort}")),
        subjects: vec![subjects],
        retention: RetentionPolicy::Limits,
        storage: StorageType::File,
        duplicate_window: DUPLICATE_WINDOW,
        num_replicas: replicas,
        max_age: Duration::ZERO,
        // Readers treat a missing entry number in the middle of a log as
        // corruption, so the server refuses to delete one message. Deleting a
        // session is a filtered purge of its prefix, which stays allowed.
        // NATS lets this be turned on for an existing stream but never off.
        // It is set at creation so no cohort stream is ever without it.
        deny_delete: true,
        deny_purge: false,
        ..Default::default()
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
    fn cohort_logs_need_nats_server_2_15_or_newer() {
        for supported in ["2.15.3", "v2.15.0", "2.16.0-preview.1", "3.0.0"] {
            assert!(cohort_logs_supported(supported), "{supported:?}");
        }
        for unsupported in ["2.14.9", "2.11.6", "", "dev"] {
            assert!(!cohort_logs_supported(unsupported), "{unsupported:?}");
        }
    }

    #[test]
    fn mint_builds_the_stream_and_prefix_from_agent_and_utc_date() {
        let at = "2026-12-03T23:59:59Z".parse().unwrap();
        let loc = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        assert_eq!(loc.stream, "SESSIONS_20261203_pantheon__atlas");
        let prefix = format!("slog.20261203.pantheon__atlas.abc123.{}", loc.incarnation);
        assert_eq!(loc.prefix, prefix);
        assert_eq!(
            loc.stream_subjects().unwrap(),
            "slog.20261203.pantheon__atlas.*.*.*"
        );
        assert_eq!(loc.entries_filter(), format!("{prefix}.*"));
        assert_eq!(loc.entry_subject(7), format!("{prefix}.7"));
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
        let inc = &loc.incarnation;
        assert_eq!(
            loc.entry_number(&format!("slog.20261203.a.k1.{inc}.42")),
            Some(42)
        );
        for other in [
            format!("slog.20261203.a.k2.{inc}.42"),
            format!("slog.20261203.a.k1.{inc}.x"),
            format!("slog.20261203.a.k1.{inc}.0"),
            format!("slog.20261203.a.k1.{inc}.42.1"),
            format!("slog.20261203.a.k1.{inc}"),
        ] {
            assert_eq!(loc.entry_number(&other), None, "{other}");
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
        let cfg = loc.stream_config(3).unwrap();
        assert_eq!(cfg.name, loc.stream);
        assert_eq!(cfg.subjects, vec![loc.stream_subjects().unwrap()]);
        assert_eq!(cfg.retention, RetentionPolicy::Limits);
        assert_eq!(cfg.storage, StorageType::File);
        assert_eq!(cfg.duplicate_window, Duration::from_secs(120));
        assert_eq!(cfg.num_replicas, 3);
        assert_eq!(cfg.max_age, Duration::ZERO);
        let description = cfg.description.unwrap();
        assert!(description.contains("pantheon__atlas") && description.contains("20261203"));
    }

    #[test]
    fn a_cohort_stream_denies_single_message_deletion_and_allows_purge() {
        let loc = CohortLocation::mint(
            Some("pantheon/atlas"),
            "abc123",
            "2026-12-03T10:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let config = loc.stream_config(1).unwrap();
        assert!(config.deny_delete);
        assert!(!config.deny_purge);
    }

    #[test]
    fn only_the_names_mint_gives_the_session_are_accepted() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        let check = |loc: &CohortLocation| loc.check_minted_for(Some("pantheon/atlas"), "k1", at);
        assert!(check(&minted).is_ok());
        let mut closed = minted.clone();
        closed.closed = true;
        assert!(check(&closed).is_ok(), "closed may differ");
        let mut another = minted.clone();
        another.incarnation = "0123456789abcdef0123456789abcdef".into();
        another.prefix = "slog.20261203.pantheon__atlas.k1.0123456789abcdef0123456789abcdef".into();
        assert!(
            check(&another).is_ok(),
            "any incarnation goes with the prefix that ends in it"
        );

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
        other_day.prefix = format!("slog.20261202.pantheon__atlas.k1.{}", minted.incarnation);
        assert!(check(&other_day).is_err(), "the date must match the stream");

        let next_day = "2026-12-04T10:00:00Z".parse().unwrap();
        assert!(minted
            .check_minted_for(Some("pantheon/atlas"), "k1", next_day)
            .is_err());
        assert!(minted.check_minted_for(Some("other"), "k1", at).is_err());
        assert!(minted.check_minted_for(Some("bad.name"), "k1", at).is_err());
        let mut wildcard = minted.clone();
        wildcard.prefix = format!("slog.20261203.pantheon__atlas.*.{}", minted.incarnation);
        assert!(check(&wildcard).is_err());
    }

    #[test]
    fn mint_puts_the_incarnation_at_the_end_of_the_prefix() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let loc = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        assert_eq!(
            loc.prefix,
            format!("slog.20261203.pantheon__atlas.abc123.{}", loc.incarnation)
        );
        assert_eq!(loc.incarnation.len(), 32);
        let again = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        assert_ne!(loc.prefix, again.prefix);
        assert_eq!(loc.stream, again.stream);
    }

    #[test]
    fn stream_subjects_cover_every_incarnation_of_every_session() {
        let loc = CohortLocation::mint(
            Some("pantheon/atlas"),
            "abc123",
            "2026-12-03T10:00:00Z".parse().unwrap(),
        )
        .unwrap();
        assert_eq!(
            loc.stream_subjects().unwrap(),
            "slog.20261203.pantheon__atlas.*.*.*"
        );
    }

    /// No stream is configured from a location whose prefix is outside the
    /// cohort its stream is named for, whatever built the location: a
    /// filter taken from such a prefix could cover other agents' sessions.
    #[test]
    fn a_stream_is_configured_only_for_the_cohort_it_is_named_for() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        let inc = &minted.incarnation;
        for prefix in [
            // A token short: its filter would be every agent's of the day.
            format!("slog.20261203.abc123.{inc}"),
            format!("slog.abc123.{inc}"),
            format!("abc123.{inc}"),
            inc.clone(),
            String::new(),
            // A token long, another agent, another day, a wildcard label.
            format!("slog.20261203.pantheon__atlas.extra.abc123.{inc}"),
            format!("slog.20261203.other.abc123.{inc}"),
            format!("slog.20261202.pantheon__atlas.abc123.{inc}"),
            format!("slog.20261203.*.abc123.{inc}"),
            format!("other.20261203.pantheon__atlas.abc123.{inc}"),
        ] {
            let mut loc = minted.clone();
            loc.prefix = prefix.clone();
            assert!(loc.stream_config(1).is_err(), "{prefix:?}");
            assert!(loc.stream_subjects().is_err(), "{prefix:?}");
        }
        for (stream, prefix) in [
            (
                "SESSIONS_20261203_*",
                format!("slog.20261203.*.abc123.{inc}"),
            ),
            (
                "SESSIONS_20261203_a.b",
                format!("slog.20261203.a.b.abc123.{inc}"),
            ),
            ("SESSIONS_20261203_", format!("slog.20261203..abc123.{inc}")),
            ("SESSIONS_2026_x", format!("slog.2026.x.abc123.{inc}")),
            ("OTHER_20261203_x", format!("slog.20261203.x.abc123.{inc}")),
        ] {
            let mut loc = minted.clone();
            loc.stream = stream.into();
            loc.prefix = prefix;
            assert!(loc.stream_config(1).is_err(), "{stream:?}");
        }
    }

    #[test]
    fn a_location_whose_prefix_names_another_incarnation_is_foreign() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        let other = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        let check = |loc: &CohortLocation| loc.check_minted_for(Some("pantheon/atlas"), "k1", at);

        let mut new_incarnation_old_prefix = minted.clone();
        new_incarnation_old_prefix.incarnation = other.incarnation.clone();
        let error = check(&new_incarnation_old_prefix).unwrap_err();
        assert!(
            error.to_string().contains("does not belong to it"),
            "{error}"
        );

        let mut old_incarnation_new_prefix = minted.clone();
        old_incarnation_new_prefix.prefix = other.prefix.clone();
        assert!(check(&old_incarnation_new_prefix).is_err());
    }

    #[test]
    fn a_location_of_the_old_shape_is_foreign() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let mut old_shape = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        old_shape.prefix = "slog.20261203.pantheon__atlas.k1".into();
        assert!(old_shape
            .check_minted_for(Some("pantheon/atlas"), "k1", at)
            .is_err());
    }

    #[test]
    fn a_location_with_an_incarnation_that_is_not_one_token_is_foreign() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        for incarnation in ["a.b", "*", ">", "", "ABC"] {
            let mut loc = minted.clone();
            loc.incarnation = incarnation.into();
            loc.prefix = format!("slog.20261203.pantheon__atlas.k1.{incarnation}");
            assert!(
                loc.check_minted_for(Some("pantheon/atlas"), "k1", at)
                    .is_err(),
                "{incarnation:?}"
            );
        }
    }

    #[test]
    fn a_location_with_an_incarnation_mint_could_not_produce_is_foreign() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        let hex = "0123456789abcdef0123456789abcdef";
        for incarnation in [
            hex[..31].to_string(),
            format!("{hex}0"),
            format!("{}A", &hex[..31]),
            format!("{}g", &hex[..31]),
        ] {
            let mut loc = minted.clone();
            loc.incarnation = incarnation.clone();
            loc.prefix = format!("slog.20261203.pantheon__atlas.k1.{incarnation}");
            assert!(
                loc.check_minted_for(Some("pantheon/atlas"), "k1", at)
                    .is_err(),
                "{incarnation:?}"
            );
        }
    }

    #[test]
    fn a_storage_key_that_is_not_one_subject_token_is_refused() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        for key in ["a.b", "*", ">", ""] {
            assert!(
                CohortLocation::mint(Some("pantheon/atlas"), key, at).is_err(),
                "mint {key:?}"
            );
            let mut loc = minted.clone();
            loc.prefix = format!("slog.20261203.pantheon__atlas.{key}.{}", minted.incarnation);
            assert!(
                loc.check_minted_for(Some("pantheon/atlas"), key, at)
                    .is_err(),
                "check {key:?}"
            );
        }
    }

    #[test]
    fn a_prefix_with_an_extra_token_before_its_incarnation_is_foreign() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let mut loc = CohortLocation::mint(Some("pantheon/atlas"), "k1", at).unwrap();
        loc.prefix = format!("slog.20261203.pantheon__atlas.k1.extra.{}", loc.incarnation);
        assert!(loc
            .check_minted_for(Some("pantheon/atlas"), "k1", at)
            .is_err());
    }

    #[test]
    fn entry_number_reads_only_this_incarnation_s_subjects() {
        let at = "2026-12-03T00:00:00Z".parse().unwrap();
        let loc = CohortLocation::mint(Some("a"), "k1", at).unwrap();
        let other = CohortLocation::mint(Some("a"), "k1", at).unwrap();
        assert_eq!(loc.entry_number(&loc.entry_subject(3)), Some(3));
        assert_eq!(loc.entry_number(&other.entry_subject(3)), None);
        assert_eq!(loc.entry_number("slog.20261203.a.k1.3"), None);
    }

    #[test]
    fn a_cohort_stream_name_parses_into_its_date_and_label() {
        let stream = CohortStream::parse("SESSIONS_20261203_pkg__agent").unwrap();
        assert_eq!(stream.name, "SESSIONS_20261203_pkg__agent");
        assert_eq!(
            stream.date,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap()
        );
        assert_eq!(stream.label, "pkg__agent");
        assert_eq!(
            stream.first_entries_filter(),
            "slog.20261203.pkg__agent.*.*.1"
        );
        assert_eq!(stream.subjects(), "slog.20261203.pkg__agent.*.*.*");
    }

    #[test]
    fn a_parsed_stream_has_the_subjects_its_sessions_create_it_with() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        let stream = CohortStream::parse(&minted.stream).unwrap();
        assert_eq!(stream.subjects(), minted.stream_subjects().unwrap());
    }

    #[test]
    fn names_that_mint_could_not_give_do_not_parse() {
        for name in [
            "SESSION_abc",
            "SESSIONS_2026123_x",
            "SESSIONS_20261340_x",
            "SESSIONS_20261203_",
            "SESSIONS_20261203_Up",
            "SESSIONS_20261203_a.b",
            "SESSIONS_20261203_*",
            "OTHER_20261203_x",
        ] {
            assert!(CohortStream::parse(name).is_none(), "{name:?}");
        }
    }

    #[test]
    fn a_first_entry_subject_gives_the_location_mint_gave() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "abc-1_2", at).unwrap();
        let stream = CohortStream::parse(&minted.stream).unwrap();
        assert_eq!(
            stream.location_of(&minted.entry_subject(1)),
            Some(minted.clone())
        );
        assert_eq!(stream.location_of(&minted.entry_subject(42)), Some(minted));
    }

    #[test]
    fn subjects_outside_the_cohort_or_misshapen_give_no_location() {
        let stream = CohortStream::parse("SESSIONS_20261203_a").unwrap();
        let inc = "0123456789abcdef0123456789abcdef";
        for subject in [
            format!("slog.20261202.a.k1.{inc}.1"),
            format!("slog.20261203.b.k1.{inc}.1"),
            format!("other.20261203.a.k1.{inc}.1"),
            format!("slog.20261203.a.k1.{}.1", &inc[..31]),
            format!("slog.20261203.a.k1.{}.1", inc.to_uppercase()),
            format!("slog.20261203.a.k1.extra.{inc}.1"),
            format!("slog.20261203.a.k1.{inc}.1.2"),
            format!("slog.20261203.a.k1.{inc}.x"),
            format!("slog.20261203.a.k1.{inc}.0"),
            format!("slog.20261203.a.k1.{inc}."),
            format!("slog.20261203.a.k1.{inc}"),
            format!("slog.20261203.a.*.{inc}.1"),
            format!("slog.20261203.a..{inc}.1"),
        ] {
            assert_eq!(stream.location_of(&subject), None, "{subject}");
        }
    }

    #[test]
    fn a_location_knows_its_storage_key() {
        let at = "2026-12-03T10:00:00Z".parse().unwrap();
        let minted = CohortLocation::mint(Some("pantheon/atlas"), "abc123", at).unwrap();
        assert_eq!(minted.storage_key(), Some("abc123"));
        let mut elsewhere = minted.clone();
        elsewhere.prefix = "slog.20261203.pantheon__atlas.abc123.other".into();
        assert_eq!(
            elsewhere.storage_key(),
            None,
            "the prefix must end in the location's incarnation"
        );
    }

    /// An empty incarnation would take the incarnation token for the key,
    /// and one with a dot spans two tokens of the prefix.
    #[test]
    fn a_location_whose_incarnation_is_not_one_token_has_no_storage_key() {
        for (prefix, incarnation) in [
            ("slog.20261203.pantheon__atlas.abc123.inc.", ""),
            ("slog.20261203.pantheon__atlas.abc123.inc.x", "inc.x"),
        ] {
            let location = CohortLocation {
                stream: "SESSIONS_20261203_pantheon__atlas".into(),
                prefix: prefix.into(),
                incarnation: incarnation.into(),
                closed: false,
            };
            assert_eq!(location.storage_key(), None, "{incarnation:?}");
        }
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
