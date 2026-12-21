//! Where a session's log lives, recorded in session metadata.
//!
//! The location sits in a reserved extension namespace rather than a typed
//! field of [`SessionMetadata`], which denies unknown fields: an older worker
//! must still read a session whose record carries it. A record without the
//! namespace is a legacy session whose log has its own stream.

use super::{SessionAgentSource, SessionMetadata};
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// Reserved metadata namespace holding a session's [`CohortLocation`].
pub const SESSION_LOG_NAMESPACE: &str = "dev.harnx.session_log";

/// The cohort location recorded for a session; `None` for a legacy session.
/// A location `CohortLocation::mint` could not have produced for this
/// record is an error, never a legacy answer.
pub fn session_log_location(metadata: &SessionMetadata) -> Result<Option<CohortLocation>> {
    let Some(location) = decode_location(metadata.extensions.get(SESSION_LOG_NAMESPACE))? else {
        return Ok(None);
    };
    location.check_minted_for(
        metadata.agent.name(),
        &metadata.storage_key(),
        metadata.created_at,
    )?;
    Ok(Some(location))
}

const DECODE_RECORD: &str = "decode the session metadata record";

/// [`session_log_location`] read straight from the stored record of the
/// session `storage_key` names, decoding nothing else in it unless it
/// carries a location: a record with a field this release doesn't know still
/// says where its log is. A record that isn't a JSON object, a location that
/// can't be decoded, and a location minted for another session are errors.
pub(crate) fn recorded_session_log_location(
    record: &[u8],
    storage_key: &str,
) -> Result<Option<CohortLocation>> {
    location_in_record(&parse_record(record)?, storage_key)
}

/// The location a stored record names, and the record with that location
/// closed, to write in its place.
pub(crate) struct RecordedLog {
    /// The location as stored, `closed` included.
    pub location: CohortLocation,
    /// The stored record with the location marked closed; `None` when it
    /// already was.
    pub closed_record: Option<Bytes>,
}

/// The location [`recorded_session_log_location`] reads from `record`, and
/// the record with only that location's `closed` set: fields this release
/// does not know, inside the location or out, are written back as they
/// were, so closing a location never drops what a newer release stored.
/// `Ok(None)` for a legacy record; errors as
/// [`recorded_session_log_location`] does.
pub(crate) fn recorded_log_to_close(
    record: &[u8],
    storage_key: &str,
) -> Result<Option<RecordedLog>> {
    let mut stored = parse_record(record)?;
    let Some(location) = location_in_record(&stored, storage_key)? else {
        return Ok(None);
    };
    if location.closed {
        return Ok(Some(RecordedLog {
            location,
            closed_record: None,
        }));
    }
    // `decode_location` has already refused a location that is not an
    // object; the check stays so a change there can't make this panic.
    let recorded = stored
        .get_mut("extensions")
        .and_then(|extensions| extensions.get_mut(SESSION_LOG_NAMESPACE))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("the recorded session log location is not a JSON object"))?;
    recorded.insert("closed".into(), Value::Bool(true));
    let closed_record = serde_json::to_vec(&stored).context("encode the closed session record")?;
    Ok(Some(RecordedLog {
        location,
        closed_record: Some(closed_record.into()),
    }))
}

/// A stored record, which must be a JSON object: a derived struct decoder
/// also accepts a JSON array, field by position.
fn parse_record(record: &[u8]) -> Result<Value> {
    let record: Value = serde_json::from_slice(record).context(DECODE_RECORD)?;
    if !record.is_object() {
        return Err(anyhow!("a session metadata record is a JSON object")).context(DECODE_RECORD);
    }
    Ok(record)
}

/// [`recorded_session_log_location`] of a record already parsed.
fn location_in_record(record: &Value, storage_key: &str) -> Result<Option<CohortLocation>> {
    /// The parts of a [`SessionMetadata`] record a location is checked
    /// against; every other field is ignored.
    #[derive(Deserialize)]
    struct StoredRecord {
        #[serde(default)]
        extensions: BTreeMap<String, Value>,
        #[serde(default)]
        agent: Value,
        #[serde(default)]
        created_at: Value,
    }
    let stored = StoredRecord::deserialize(record).context(DECODE_RECORD)?;
    let Some(location) = decode_location(stored.extensions.get(SESSION_LOG_NAMESPACE))? else {
        return Ok(None);
    };
    let agent = SessionAgentSource::deserialize(stored.agent)
        .context("decode the agent of a session metadata record with a log location")?;
    let created_at = DateTime::<Utc>::deserialize(stored.created_at)
        .context("decode the creation time of a session metadata record with a log location")?;
    location.check_minted_for(agent.name(), storage_key, created_at)?;
    Ok(Some(location))
}

/// The location stored in the namespace, which must be a JSON object: a
/// derived struct decoder also accepts a JSON array, field by position,
/// which has no place for a field a later release adds, nor for the flag
/// that closes the location. Every reader and the deletion cascade decode
/// it here, so they agree on which locations can be read.
fn decode_location(value: Option<&Value>) -> Result<Option<CohortLocation>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let decoded = if value.is_object() {
        CohortLocation::deserialize(value).map_err(anyhow::Error::from)
    } else {
        Err(anyhow!("a session log location is a JSON object"))
    };
    decoded
        .map(Some)
        .context("decode dev.harnx.session_log extension")
}

/// Stamp a freshly minted cohort location on a new record, or nothing when
/// the agent's name can't form a stream name. A first record is stored only
/// when built from `SessionMetadataStore::creation_initializer`'s answer,
/// which has already refused such a name; the sub-agent path also builds a
/// throwaway record from an unresolved initializer to check extension
/// limits, which must not panic. A record's storage key is a hex digest,
/// always one subject token.
// qual:allow(complexity, error_handling) reason: "Serializing a struct of strings cannot fail; propagating would make SessionMetadata::new fallible for every caller."
pub(super) fn record_cohort_location(metadata: &mut SessionMetadata) {
    let Ok(location) = CohortLocation::mint(
        metadata.agent.name(),
        &metadata.storage_key(),
        metadata.created_at,
    ) else {
        return;
    };
    metadata.extensions.insert(
        SESSION_LOG_NAMESPACE.to_string(),
        serde_json::to_value(&location).expect("cohort location is JSON-serializable"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_metadata::SessionInitializer;
    use crate::session_log_layout::SessionLogLayout;

    #[test]
    fn cohort_is_the_default_and_records_a_location() {
        let m = SessionMetadata::new("s1", SessionInitializer::named("alpha", Default::default()));
        let loc = session_log_location(&m).unwrap().unwrap();
        assert_eq!(
            loc.stream,
            format!("SESSIONS_{}_alpha", m.created_at.format("%Y%m%d"))
        );
    }

    #[test]
    fn a_legacy_request_records_nothing() {
        let init = SessionInitializer::named("pantheon/atlas", Default::default())
            .with_log_layout(SessionLogLayout::Legacy)
            .unwrap();
        let m = SessionMetadata::new("s1", init);
        assert!(!m.extensions.contains_key(SESSION_LOG_NAMESPACE));
        assert_eq!(session_log_location(&m).unwrap(), None);
    }

    #[test]
    fn cohort_layout_records_a_location_matching_the_record() {
        let init = SessionInitializer::named("pantheon/atlas", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)
            .unwrap();
        let m = SessionMetadata::new("s1", init);
        let loc = session_log_location(&m).unwrap().unwrap();
        assert_eq!(
            loc.stream,
            format!("SESSIONS_{}_pantheon__atlas", m.created_at.format("%Y%m%d"))
        );
        assert!(loc
            .prefix
            .ends_with(&format!(".{}.{}", m.storage_key(), loc.incarnation)));
    }

    #[test]
    fn inline_sessions_use_the_inline_label() {
        let init = SessionInitializer::inline("", Default::default(), Default::default())
            .with_log_layout(SessionLogLayout::Cohort)
            .unwrap();
        let loc = session_log_location(&SessionMetadata::new("s1", init))
            .unwrap()
            .unwrap();
        assert!(loc.stream.ends_with("_inline"));
    }

    /// The name is checked where a session's first record is created, not
    /// when the layout is asked for: a record is also built from an
    /// unresolved initializer to check extension limits, and must not panic.
    #[test]
    fn a_name_that_cannot_form_a_stream_name_records_no_location() {
        for name in ["a".repeat(101), "bad.name".to_string()] {
            let init = SessionInitializer::named(name.as_str(), Default::default())
                .with_log_layout(SessionLogLayout::Cohort)
                .unwrap();
            assert_eq!(init.log_layout(), SessionLogLayout::Cohort);
            let m = SessionMetadata::new("s1", init);
            assert!(!m.extensions.contains_key(SESSION_LOG_NAMESPACE), "{name}");
            assert_eq!(session_log_location(&m).unwrap(), None);
        }
    }

    fn cohort_metadata() -> SessionMetadata {
        let init = SessionInitializer::named("alpha", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)
            .unwrap();
        SessionMetadata::new("s1", init)
    }

    #[test]
    fn an_unknown_field_in_the_location_is_tolerated() {
        let mut m = cohort_metadata();
        let expected = session_log_location(&m).unwrap().unwrap();
        m.extensions
            .get_mut(SESSION_LOG_NAMESPACE)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("future".into(), 1.into());
        let encoded = serde_json::to_string(&m).unwrap();
        let decoded: SessionMetadata = serde_json::from_str(&encoded).unwrap();
        assert_eq!(session_log_location(&decoded).unwrap(), Some(expected));
    }

    #[test]
    fn only_a_json_object_is_a_record() {
        for record in ["[{}]", "[]", "\"text\"", "1"] {
            let error = recorded_session_log_location(record.as_bytes(), "k").unwrap_err();
            assert!(
                format!("{error:#}").contains("decode the session metadata record"),
                "{record}: {error:#}"
            );
        }
        assert_eq!(recorded_session_log_location(b"{}", "k").unwrap(), None);
    }

    #[test]
    fn a_location_minted_for_another_session_is_an_error() {
        let m = cohort_metadata();
        let other = SessionMetadata::new(
            "s2",
            SessionInitializer::named("alpha", Default::default())
                .with_log_layout(SessionLogLayout::Cohort)
                .unwrap(),
        );
        let mut forged = m.clone();
        forged.extensions.insert(
            SESSION_LOG_NAMESPACE.into(),
            other.extensions[SESSION_LOG_NAMESPACE].clone(),
        );
        let error = session_log_location(&forged).unwrap_err();
        assert!(
            error.to_string().contains("does not belong to it"),
            "{error}"
        );
        let stored = serde_json::to_vec(&forged).unwrap();
        let error = recorded_session_log_location(&stored, &m.storage_key()).unwrap_err();
        assert!(
            format!("{error:#}").contains("does not belong to it"),
            "{error:#}"
        );
        let stored = serde_json::to_vec(&m).unwrap();
        assert_eq!(
            recorded_session_log_location(&stored, &m.storage_key()).unwrap(),
            session_log_location(&m).unwrap()
        );
    }

    /// `m` as stored, with a top-level field and a location field this
    /// release does not know.
    fn stored_with_unknown_fields(m: &SessionMetadata) -> Value {
        let mut stored = serde_json::to_value(m).unwrap();
        stored["future"] = serde_json::json!({"a": 1});
        stored["extensions"][SESSION_LOG_NAMESPACE]["later"] = "x".into();
        stored
    }

    #[test]
    fn a_recorded_location_is_closed_and_nothing_else_changes() {
        let m = cohort_metadata();
        let key = m.storage_key();
        let stored = stored_with_unknown_fields(&m);
        let record = serde_json::to_vec(&stored).unwrap();

        let recorded = recorded_log_to_close(&record, &key).unwrap().unwrap();
        assert!(!recorded.location.closed);
        assert_eq!(
            recorded.location,
            session_log_location(&m).unwrap().unwrap()
        );

        let closed = recorded.closed_record.expect("an open location is closed");
        let mut expected = stored.clone();
        expected["extensions"][SESSION_LOG_NAMESPACE]["closed"] = true.into();
        let written: Value = serde_json::from_slice(&closed).unwrap();
        assert_eq!(written, expected);
        // Map equality ignores order; the serialized text does not.
        assert_eq!(written.to_string(), expected.to_string());

        let reread = recorded_session_log_location(&closed, &key)
            .unwrap()
            .unwrap();
        assert_eq!(
            reread,
            CohortLocation {
                closed: true,
                ..recorded.location
            }
        );
    }

    #[test]
    fn a_closed_record_is_not_written_again() {
        let m = cohort_metadata();
        let key = m.storage_key();
        let record = serde_json::to_vec(&stored_with_unknown_fields(&m)).unwrap();
        let closed = recorded_log_to_close(&record, &key)
            .unwrap()
            .unwrap()
            .closed_record
            .unwrap();

        let again = recorded_log_to_close(&closed, &key).unwrap().unwrap();
        assert!(again.closed_record.is_none());
        assert!(again.location.closed);
    }

    #[test]
    fn a_legacy_record_has_no_log_to_close() {
        let init = SessionInitializer::named("alpha", Default::default())
            .with_log_layout(SessionLogLayout::Legacy)
            .unwrap();
        let legacy = SessionMetadata::new("s1", init);
        let record = serde_json::to_vec(&legacy).unwrap();
        assert!(recorded_log_to_close(&record, &legacy.storage_key())
            .unwrap()
            .is_none());
        assert!(recorded_log_to_close(b"{}", "k").unwrap().is_none());
    }

    #[test]
    fn a_location_that_cannot_be_read_is_an_error() {
        let m = cohort_metadata();
        let key = m.storage_key();
        assert!(recorded_log_to_close(b"[]", &key).is_err());

        let mut string_location = m.clone();
        string_location
            .extensions
            .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
        let record = serde_json::to_vec(&string_location).unwrap();
        assert!(recorded_log_to_close(&record, &key).is_err());

        let other =
            SessionMetadata::new("s2", SessionInitializer::named("alpha", Default::default()));
        assert_ne!(other.storage_key(), key);
        let record = serde_json::to_vec(&m).unwrap();
        assert!(recorded_log_to_close(&record, &other.storage_key()).is_err());
    }

    /// `m`'s stored record with its location written as a JSON array, field
    /// by position, which a derived struct decoder would accept.
    fn stored_with_array_location(m: &SessionMetadata, closed: bool) -> Vec<u8> {
        let location = session_log_location(m).unwrap().unwrap();
        let mut stored = serde_json::to_value(m).unwrap();
        stored["extensions"][SESSION_LOG_NAMESPACE] = serde_json::json!([
            location.stream,
            location.prefix,
            location.incarnation,
            closed
        ]);
        serde_json::to_vec(&stored).unwrap()
    }

    #[test]
    fn a_location_written_as_an_array_cannot_be_read() {
        let m = cohort_metadata();
        let key = m.storage_key();
        for closed in [false, true] {
            let record = stored_with_array_location(&m, closed);
            let decoded: SessionMetadata = serde_json::from_slice(&record).unwrap();
            for error in [
                session_log_location(&decoded).unwrap_err(),
                recorded_session_log_location(&record, &key).unwrap_err(),
                recorded_log_to_close(&record, &key).err().unwrap(),
            ] {
                assert!(
                    format!("{error:#}").contains("decode dev.harnx.session_log extension"),
                    "closed={closed}: {error:#}"
                );
            }
        }
    }

    #[test]
    fn a_malformed_location_is_an_error_not_legacy() {
        let mut m = cohort_metadata();
        m.extensions
            .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
        assert!(session_log_location(&m).is_err());
    }
}
