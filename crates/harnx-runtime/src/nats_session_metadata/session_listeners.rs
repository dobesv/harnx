use super::{store::PatchGuard, MetadataRecord, SessionMetadata, SessionMetadataStore};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;

/// Reserved metadata namespace naming who is told when a worker runs the session.
pub const SESSION_LISTENERS_NAMESPACE: &str = "dev.harnx.session_listeners";
const SESSION_LISTENERS_VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionListeners {
    version: u32,
    names: BTreeSet<String>,
}

/// A name is used as one NATS subject token, so dots, wildcards and spaces
/// are refused.
pub fn validate_listener_name(name: &str) -> Result<()> {
    anyhow::ensure!(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid session listener name '{name}'"
    );
    Ok(())
}

pub fn session_listeners(metadata: &SessionMetadata) -> Result<BTreeSet<String>> {
    let Some(value) = metadata.extensions.get(SESSION_LISTENERS_NAMESPACE) else {
        return Ok(BTreeSet::new());
    };
    decode(value).context("decode dev.harnx.session_listeners session extension")
}

fn decode(value: &serde_json::Value) -> Result<BTreeSet<String>> {
    let listeners = SessionListeners::deserialize(value)?;
    anyhow::ensure!(
        listeners.version == SESSION_LISTENERS_VERSION,
        "unsupported session listeners version {}",
        listeners.version
    );
    for name in &listeners.names {
        validate_listener_name(name)?;
    }
    Ok(listeners.names)
}

/// Write `names` to the listener extension, dropping the extension once there
/// are none.
pub(super) fn store_listeners(metadata: &mut SessionMetadata, names: BTreeSet<String>) {
    if names.is_empty() {
        metadata.extensions.remove(SESSION_LISTENERS_NAMESPACE);
        return;
    }
    metadata.extensions.insert(
        SESSION_LISTENERS_NAMESPACE.to_string(),
        json!({"version": SESSION_LISTENERS_VERSION, "names": names}),
    );
}

impl SessionMetadataStore {
    /// Have `name` told when a worker starts running this existing session.
    /// Adding it again changes nothing. A run already going may not be
    /// announced, so send the first notice yourself with
    /// [`session_notices::publish`](crate::session_notices::publish).
    // qual:api — frontends call this to be told when the session runs.
    pub async fn add_session_listener(
        &self,
        storage_key: &str,
        name: &str,
    ) -> Result<MetadataRecord> {
        validate_listener_name(name)?;
        self.change_session_listeners(storage_key, |names| names.insert(name.to_string()))
            .await
    }

    // qual:api — the counterpart of add_session_listener.
    pub async fn remove_session_listener(
        &self,
        storage_key: &str,
        name: &str,
    ) -> Result<MetadataRecord> {
        self.change_session_listeners(storage_key, |names| names.remove(name))
            .await
    }

    /// `change` reports whether it altered the set; nothing is written when
    /// it did not.
    async fn change_session_listeners(
        &self,
        storage_key: &str,
        change: impl Fn(&mut BTreeSet<String>) -> bool,
    ) -> Result<MetadataRecord> {
        self.patch_guarded_if_changed(storage_key, PatchGuard::default(), |metadata| {
            let mut names = session_listeners(metadata)?;
            let changed = change(&mut names);
            if changed {
                store_listeners(metadata, names);
            }
            Ok(changed)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_log::cohort_test_support::{broker, new_id, record};
    use crate::nats_session_metadata::{
        RedactedSessionMetadata, SessionInitializer, SessionMetadata, SessionMetadataStore,
    };
    use crate::nats_test_common::NatsServerHandle;
    use crate::session_log_layout::SessionLogLayout;
    use std::collections::BTreeSet;

    /// A new session on its own broker, or `None` without `nats-server`.
    async fn session() -> Option<(NatsServerHandle, SessionMetadataStore, String)> {
        let (server, js) = broker().await?;
        let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
        let metadata = record("a", &new_id(), SessionLogLayout::Cohort);
        store.create(&metadata).await.unwrap().unwrap();
        Some((server, store, metadata.storage_key()))
    }

    #[test]
    fn a_listener_given_at_creation_is_in_the_first_record() {
        let init = SessionInitializer::named("a", Default::default())
            .with_listener("slack")
            .unwrap();
        let metadata = SessionMetadata::new("s", init);
        assert_eq!(
            session_listeners(&metadata).unwrap(),
            BTreeSet::from(["slack".to_string()])
        );
        assert_eq!(
            metadata.extensions[SESSION_LISTENERS_NAMESPACE],
            json!({"version": 1, "names": ["slack"]})
        );
    }

    #[test]
    fn a_session_has_no_listeners_by_default() {
        let metadata =
            SessionMetadata::new("s", SessionInitializer::named("a", Default::default()));
        assert!(session_listeners(&metadata).unwrap().is_empty());
        assert!(!metadata
            .extensions
            .contains_key(SESSION_LISTENERS_NAMESPACE));
    }

    #[test]
    fn listener_names_are_one_subject_token() {
        for bad in ["", "a.b", "a b", "*", ">", &"x".repeat(65)] {
            assert!(validate_listener_name(bad).is_err(), "{bad}");
            assert!(SessionInitializer::named("a", Default::default())
                .with_listener(bad)
                .is_err());
        }
        validate_listener_name("slack-gateway_1").unwrap();
        validate_listener_name(&"x".repeat(64)).unwrap();
    }

    #[test]
    fn a_stored_listener_list_that_cannot_be_trusted_is_an_error() {
        for bad in [
            json!({"version": 2, "names": ["slack"]}),
            json!({"version": 1, "names": ["a.b"]}),
            json!({"version": 1, "names": "slack"}),
        ] {
            let mut metadata =
                SessionMetadata::new("s", SessionInitializer::named("a", Default::default()));
            metadata
                .extensions
                .insert(SESSION_LISTENERS_NAMESPACE.to_string(), bad);
            let error = session_listeners(&metadata).unwrap_err();
            assert!(
                format!("{error:#}").contains(SESSION_LISTENERS_NAMESPACE),
                "{error:#}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn listeners_are_added_once_and_removed() {
        let Some((_server, store, key)) = session().await else {
            return;
        };
        let first = store.add_session_listener(&key, "slack").await.unwrap();
        let again = store.add_session_listener(&key, "slack").await.unwrap();
        assert_eq!(first.revision, again.revision);
        let record = store.add_session_listener(&key, "other").await.unwrap();
        assert_eq!(session_listeners(&record.metadata).unwrap().len(), 2);
        assert!(store.add_session_listener(&key, "a.b").await.is_err());
        store.remove_session_listener(&key, "slack").await.unwrap();
        let record = store.remove_session_listener(&key, "other").await.unwrap();
        assert!(!record
            .metadata
            .extensions
            .contains_key(SESSION_LISTENERS_NAMESPACE));
        let again = store.remove_session_listener(&key, "other").await.unwrap();
        assert_eq!(record.revision, again.revision);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clients_cannot_write_or_see_listeners() {
        let Some((_server, store, key)) = session().await else {
            return;
        };
        let record = store.add_session_listener(&key, "slack").await.unwrap();
        let error = store
            .replace_extension(&key, SESSION_LISTENERS_NAMESPACE, json!({}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("reserved"), "{error:#}");
        let redacted = serde_json::to_value(RedactedSessionMetadata::new(record, None)).unwrap();
        assert!(redacted["extensions"]
            .get(SESSION_LISTENERS_NAMESPACE)
            .is_none());
    }
}
