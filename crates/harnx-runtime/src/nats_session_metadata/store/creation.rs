//! The layout a new session's first record gets on this broker, and the
//! patch its creator rewrites that record with.

use super::mutation::PatchGuard;
use super::{MetadataRecord, SessionInitializer, SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::{
    agent_label, cohort_logs_supported, SessionLogLayout, COHORT_LOGS_MIN_SERVER,
};
use anyhow::Result;
use harnx_core::cid_url::SessionRef;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once the process has warned that its server is too old for cohort
/// logs. Process-wide, so creating many sessions logs it once.
static OLD_SERVER_WARNED: AtomicBool = AtomicBool::new(false);

impl SessionMetadataStore {
    /// [`Self::patch_if`], answering the record as stored after the write,
    /// at its new revision, when the closure applied its patch, and `None`
    /// when it left the record alone. A creator that finds the key's own
    /// stream after writing a cohort record makes that record legacy with
    /// it, and returns the record as stored without reading it again.
    pub(crate) async fn patch_if_stored<F>(
        &self,
        session_id: &str,
        mut patch: F,
    ) -> Result<Option<MetadataRecord>>
    where
        F: FnMut(&mut SessionMetadata) -> Result<bool>,
    {
        let mut applied = false;
        let record = self
            .patch_guarded_if_changed(session_id, PatchGuard::default(), |metadata| {
                applied = patch(metadata)?;
                Ok(applied)
            })
            .await?;
        Ok(applied.then_some(record))
    }

    /// The initializer a new session's first record is built from on this
    /// broker. A request for the cohort layout becomes the legacy layout,
    /// with one warning per process, when the connected server is too old;
    /// otherwise it is refused when the agent's name can't form a stream name.
    /// Either layout is refused when the name can't form a `SessionRef`.
    pub(crate) fn creation_initializer(
        &self,
        initializer: &SessionInitializer,
    ) -> Result<SessionInitializer> {
        let requested = initializer.log_layout();
        let version = self.client.server_info().version;
        let layout = creation_layout(requested, &version, initializer.agent_name())?;
        if layout != requested {
            warn_old_server_once(&version);
        }
        initializer.clone().with_log_layout(layout)
    }
}

/// A new session refused because its agent's name can't form a `SessionRef`
/// or a cohort stream's label. Typed so that a caller retrying failures that
/// may pass, such as a broker still starting, can return this one at once:
/// every attempt is refused the same way.
#[derive(Debug)]
pub(crate) struct UnnamableAgent {
    agent: String,
    reason: String,
}

impl std::fmt::Display for UnnamableAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { agent, reason } = self;
        write!(f, "cannot create a session for agent '{agent}': {reason}")
    }
}

impl std::error::Error for UnnamableAgent {}

/// The layout a session asking for `requested` is created with, on a server
/// reporting `server_version`, for `agent`. A legacy session's stream name
/// doesn't carry the agent's, so only `SessionRef` limits the name there.
fn creation_layout(
    requested: SessionLogLayout,
    server_version: &str,
    agent: Option<&str>,
) -> Result<SessionLogLayout> {
    let refused = |reason: anyhow::Error| UnnamableAgent {
        agent: agent.unwrap_or_default().to_owned(),
        reason: reason.to_string(),
    };
    if requested == SessionLogLayout::Legacy || !cohort_logs_supported(server_version) {
        SessionRef::validate_agent(agent).map_err(refused)?;
        return Ok(SessionLogLayout::Legacy);
    }
    agent_label(agent).map_err(refused)?;
    Ok(SessionLogLayout::Cohort)
}

fn warn_old_server_once(version: &str) {
    if OLD_SERVER_WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    let (major, minor) = COHORT_LOGS_MIN_SERVER;
    log::warn!(
        "nats-server {version:?} is older than {major}.{minor}, so new sessions keep a \
         stream of their own instead of sharing their agent's stream for the day; \
         a later harnx release requires nats-server {major}.{minor} or newer"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_log::cohort_test_support::broker;

    fn long_name() -> String {
        "a".repeat(101)
    }

    #[test]
    fn an_old_server_creates_legacy_sessions_for_any_usable_name() {
        let cohort = SessionLogLayout::Cohort;
        assert_eq!(
            creation_layout(cohort, "2.14.9", Some("alpha")).unwrap(),
            SessionLogLayout::Legacy
        );
        assert_eq!(
            creation_layout(cohort, "2.14.9", Some(&long_name())).unwrap(),
            SessionLogLayout::Legacy
        );
        let error = creation_layout(cohort, "2.14.9", Some("a.b")).unwrap_err();
        assert!(error.is::<UnnamableAgent>(), "{error}");
        assert!(error.to_string().contains("'a.b'"), "{error}");
        let error = creation_layout(cohort, "2.15.3", Some(&long_name())).unwrap_err();
        assert!(error.to_string().contains(&long_name()), "{error}");
        assert_eq!(
            creation_layout(cohort, "2.15.3", None).unwrap(),
            SessionLogLayout::Cohort
        );
    }

    #[tokio::test]
    async fn nats_creation_initializer_keeps_cohort_and_refuses_a_bad_name() -> Result<()> {
        harnx_core::require_nextest();
        let Some((_server, js)) = broker().await else {
            return Ok(());
        };
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let cohort = |agent: &str| {
            SessionInitializer::named(agent, Default::default())
                .with_log_layout(SessionLogLayout::Cohort)
        };

        let resolved = store.creation_initializer(&cohort("alpha")?)?;
        assert_eq!(resolved.log_layout(), SessionLogLayout::Cohort);

        let error = store
            .creation_initializer(&cohort(&long_name())?)
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains(&long_name()), "{message}");
        assert!(message.contains("longer than 100 bytes"), "{message}");

        let legacy = SessionInitializer::named(long_name(), Default::default())
            .with_log_layout(SessionLogLayout::Legacy)?;
        assert_eq!(store.creation_initializer(&legacy)?, legacy);
        Ok(())
    }
}
