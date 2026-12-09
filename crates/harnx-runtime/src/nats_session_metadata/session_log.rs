//! Where a session's log lives, recorded in session metadata.
//!
//! The location sits in a reserved extension namespace rather than a typed
//! field of [`SessionMetadata`], which denies unknown fields: an older worker
//! must still read a session whose record carries it. A record without the
//! namespace is a legacy session whose log has its own stream.

use super::{SessionAgentSource, SessionMetadata};
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Context, Result};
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
    // A derived struct decoder also accepts a JSON array, field by position.
    let record: Value = serde_json::from_slice(record).context(DECODE_RECORD)?;
    if !record.is_object() {
        return Err(anyhow!("a session metadata record is a JSON object")).context(DECODE_RECORD);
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

fn decode_location(value: Option<&Value>) -> Result<Option<CohortLocation>> {
    let Some(value) = value else {
        return Ok(None);
    };
    CohortLocation::deserialize(value)
        .map(Some)
        .context("decode dev.harnx.session_log extension")
}

/// Stamp a freshly minted cohort location on a new record. Creation stays
/// infallible because `SessionInitializer::with_log_layout` has already
/// rejected agent names that cannot form a stream name, and a record's
/// storage key is a hex digest, always one subject token.
// qual:allow(complexity, error_handling) reason: "The only failures are an agent name with_log_layout already rejected and a storage key that is not one subject token, which a hex digest always is; serializing a struct of strings cannot fail; propagating would make SessionMetadata::new fallible for every caller."
pub(super) fn record_cohort_location(metadata: &mut SessionMetadata) {
    let location = CohortLocation::mint(
        metadata.agent.name(),
        &metadata.storage_key(),
        metadata.created_at,
    )
    .expect("with_log_layout validated the agent name, and the storage key is a hex digest");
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
    fn legacy_is_the_default_and_records_nothing() {
        let m = SessionMetadata::new(
            "s1",
            SessionInitializer::named("pantheon/atlas", Default::default()),
        );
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

    #[test]
    fn a_bad_agent_name_fails_when_the_layout_is_chosen() {
        assert!(SessionInitializer::named("bad.name", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)
            .is_err());
        assert!(SessionInitializer::named("bad.name", Default::default())
            .with_log_layout(SessionLogLayout::Legacy)
            .is_ok());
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

    #[test]
    fn a_malformed_location_is_an_error_not_legacy() {
        let mut m = cohort_metadata();
        m.extensions
            .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
        assert!(session_log_location(&m).is_err());
    }
}
