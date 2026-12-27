//! Session lifecycle and editing methods extracted from config/mod.rs for code health.
use super::*;
use crate::nats_admin::kv_bucket_missing;
use crate::nats_session_metadata::{ListedSession, SessionMetadataStore, SESSION_METADATA_BUCKET};
use std::time::Duration;

const REMOTE_SESSION_LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// Test-only budget seam: `HARNX_TEST_SESSION_LIST_TIMEOUT_MS` shrinks the
/// listing cutoff so e2e tests can prove the post-readiness budget fires
/// without multi-second sleeps. It changes the cutoff value, never the
/// boundary — managed-local acquisition stays outside the budget. Unused
/// in production (no variable set).
fn remote_session_list_timeout() -> Duration {
    crate::utils::test_env_duration_ms(
        "HARNX_TEST_SESSION_LIST_TIMEOUT_MS",
        REMOTE_SESSION_LIST_TIMEOUT,
    )
}

/// Test-only stall seam: `HARNX_TEST_SESSION_LIST_STALL_MS` sleeps inside the
/// budgeted listing future so e2e tests can deterministically exceed the
/// post-readiness budget. Unused in production (no variable set).
async fn session_list_test_stall() {
    crate::utils::test_env_sleep_ms("HARNX_TEST_SESSION_LIST_STALL_MS").await;
}

/// Convert canonical metadata joined with activity to `SessionMeta`.
///
/// This mapping is used by `list_remote_sessions_with_meta` to translate
/// NATS KV records into the picker/CLI-friendly `SessionMeta` format.
fn listed_session_to_meta(record: &ListedSession) -> SessionMeta {
    let modified = record
        .activity
        .as_ref()
        .map(|activity| activity.last_activity_at)
        .unwrap_or(record.metadata.created_at);
    SessionMeta {
        parent_session_id: record
            .metadata
            .parent
            .as_ref()
            .map(|parent| parent.session_id.clone()),
        id: record.metadata.session_id.clone(),
        session_id: Some(record.metadata.session_id.clone()),
        agent_name: record.metadata.agent.name().map(str::to_string),
        title: record.metadata.title.value.clone(),
        user_id: crate::nats_session_metadata::session_properties(&record.metadata)
            .unwrap_or_else(|_| {
                // Deserialization errors can include property values. Don't log identities.
                log::warn!(
                    "ignoring invalid retained session properties: session_id={}",
                    record.metadata.session_id
                );
                Default::default()
            })
            .text("user_id")
            .map(str::to_string),
        modified: Some(modified.into()),
        contexts: crate::nats_session_metadata::execution_contexts(&record.metadata)
            .unwrap_or_else(|error| {
                log::warn!(
                    "ignoring invalid retained execution context: session_id={} error={error:#}",
                    record.metadata.session_id
                );
                Vec::new()
            }),
        unread: record.unread,
    }
}

async fn session_metadata_store_for_listing(
    jetstream: &async_nats::jetstream::Context,
    cluster: &str,
) -> Result<SessionMetadataStore> {
    match jetstream.get_key_value(SESSION_METADATA_BUCKET).await {
        Ok(store) => Ok(SessionMetadataStore::from_store(
            store,
            jetstream.client().clone(),
        )),
        Err(error) if kv_bucket_missing(&error) && cluster == LOCAL_CLUSTER_KEY => {
            // The local worker is started lazily on the first activation, but the
            // picker lists sessions before activation. The frontend owns this local
            // topology, so initialize its prerequisite instead of reporting a
            // transient error that only starting a new session would clear.
            log::debug!(
                "Session metadata bucket '{}' not found for local sessions; initializing it",
                SESSION_METADATA_BUCKET
            );
            SessionMetadataStore::ensure(jetstream, 1)
                .await
                .context("Failed to initialize local session metadata")
        }
        Err(error) if kv_bucket_missing(&error) => {
            // A missing bucket does not prove that there are no sessions: transcript
            // streams may predate the hard protocol cut. Report discovery as
            // unavailable so remote clients do not mislabel that state as an
            // authoritative empty list.
            log::debug!(
                "Session metadata bucket '{}' not found for cluster '{}' (session discovery unavailable)",
                SESSION_METADATA_BUCKET,
                cluster
            );
            anyhow::bail!(
                "Session discovery is not available yet because canonical metadata for cluster '{cluster}' has not been initialized; try again shortly"
            );
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "Failed to access session metadata bucket '{}' for cluster '{cluster}'",
                SESSION_METADATA_BUCKET
            )
        }),
    }
}

impl Config {
    pub fn use_session(&mut self, session_name: Option<&str>) -> Result<()> {
        let name =
            session_name.context("new session IDs must be reserved asynchronously in NATS")?;
        let mut session = self::session::new(self, name, None)?;
        let mut new_session = false;
        if session.is_empty() {
            new_session = true;
            if let Some(LastMessage {
                input,
                output,
                continuous,
            }) = &self.last_message
            {
                if (*continuous && !output.is_empty()) && self.agent.is_some() == input.with_agent()
                {
                    let ans = Confirm::new(
                        "Start a session that incorporates the last question and answer?",
                    )
                    .with_default(false)
                    .prompt()?;
                    if ans {
                        crate::config::session::add_assistant_text(
                            &mut session,
                            input,
                            output,
                            None,
                        )?;
                    }
                }
            }
        }
        let previous = self.session.replace(session);
        if let Err(error) = self.init_agent_session_variables(new_session) {
            self.session = previous;
            return Err(error);
        }
        if previous.is_some() {
            self.discontinuous_last_message();
        }
        Ok(())
    }

    pub fn session_info(&self) -> Result<String> {
        if let Some(session) = &self.session {
            self::session::render(session)
        } else {
            bail!("No session")
        }
    }

    pub fn exit_session(&mut self) -> Result<()> {
        if self.session.take().is_some() {
            self.discontinuous_last_message();
        }
        Ok(())
    }

    pub fn set_tui_editor_hooks(
        &mut self,
        before: Option<Box<dyn FnMut() + Send + Sync>>,
        after: Option<Box<dyn FnMut() + Send + Sync>>,
    ) {
        self.tui_before_editor = before;
        self.tui_after_editor = after;
    }

    /// Install (or clear) the TUI's native tool-confirmation callback. See
    /// `Config::tui_confirm_tool_use`.
    pub fn set_tui_confirm_tool_use(
        &mut self,
        confirm: Option<std::sync::Arc<crate::tool::ConfirmToolUseFn>>,
    ) {
        self.tui_confirm_tool_use = confirm;
    }

    pub fn empty_session(&mut self) -> Result<()> {
        if let Some(session) = self.session.as_mut() {
            if let Some(agent) = self.agent.as_ref() {
                session.sync_agent(agent)?;
            }
            crate::config::session::clear_messages(session)?;
        } else {
            bail!("No session")
        }
        self.discontinuous_last_message();
        Ok(())
    }

    pub fn empty_session_after_persisted_clear(&mut self) -> Result<()> {
        let session = self.session.as_mut().context("No session")?;
        crate::config::session::clear_messages_after_persisted_clear(session);
        self.discontinuous_last_message();
        Ok(())
    }

    pub fn reset_session_after_persisted_clear(&mut self) -> Result<()> {
        // Capture current session name before exiting
        let old_session_name = self.session.as_ref().map(|s| s.id().to_string());

        // Discard the current session without saving
        if let Some(session) = self.session.take() {
            drop(session);
            self.discontinuous_last_message();
        }
        if let Some(agent) = self.agent.as_mut() {
            agent.exit_session();
        }

        // Re-create previous session after agent changes.
        let session_name = old_session_name;
        if let Some(name) = session_name {
            self.use_session(Some(&name))?;
        }
        Ok(())
    }

    /// List remote sessions for a specific NATS cluster.
    ///
    /// # Returns
    ///
    /// - `Ok(vec![])` when the session metadata bucket exists but is empty. The reserved local
    ///   cluster initializes a missing bucket because its worker starts only after selection.
    ///
    /// - `Err(...)` for actual fetch failures: connection refused, auth/permission denied,
    ///   network timeouts, or errors listing records from an existing bucket. The error
    ///   message includes the cluster name and root cause for user-facing diagnostics.
    ///
    /// This distinction allows callers to differentiate "no remote sessions" from
    /// "could not reach the cluster" — important for CLI error reporting and TUI visibility.
    pub async fn list_remote_sessions_with_meta(&self, cluster: &str) -> Result<Vec<SessionMeta>> {
        self.list_remote_sessions_with_abort(cluster, None).await
    }

    /// Wait for managed-local readiness outside the listing budget.
    pub async fn list_remote_sessions_with_abort(
        &self,
        cluster: &str,
        abort: Option<&AbortSignal>,
    ) -> Result<Vec<SessionMeta>> {
        let prepared = self.prepare_managed_local(cluster, abort).await?;
        let client = prepared.map(|(_, client)| client);
        tokio::time::timeout(
            remote_session_list_timeout(),
            self.list_remote_sessions_with_meta_inner(cluster, client),
        )
        .await
        .with_context(|| {
            format!(
                "Timed out listing sessions from NATS cluster '{cluster}' after {}s",
                REMOTE_SESSION_LIST_TIMEOUT.as_secs()
            )
        })?
    }

    async fn list_remote_sessions_with_meta_inner(
        &self,
        cluster: &str,
        prepared: Option<async_nats::Client>,
    ) -> Result<Vec<SessionMeta>> {
        // Inside the listing budget: only the test stall seam runs before the
        // KV round trips, so a stalled listing proves the budget enforces.
        session_list_test_stall().await;
        let jetstream = match prepared {
            Some(client) => async_nats::jetstream::new(client),
            None => self.nats_jetstream(cluster).await.with_context(|| {
                format!("Failed to connect to NATS cluster '{cluster}' for session enumeration")
            })?,
        };

        let metadata_store = session_metadata_store_for_listing(&jetstream, cluster).await?;
        let records = match metadata_store.list().await {
            Ok(records) => records,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to list session metadata records for cluster '{cluster}'")
                });
            }
        };

        let metas: Vec<SessionMeta> = records
            .into_iter()
            .map(|record| listed_session_to_meta(&record))
            .collect();

        Ok(metas)
    }

    pub fn is_compacting_session(&self) -> bool {
        self.session
            .as_ref()
            .map(|v| v.compressing())
            .unwrap_or_default()
    }

    /// Whether `pending` holds for the active session, for loops that poll
    /// until its compaction or title generation is done.
    ///
    /// A held config guard reads as still pending instead of being waited
    /// on. The holder may be one of those maintenance tasks partway through
    /// a NATS round trip, and a poller only wants to know whether to sleep.
    pub(crate) fn session_maintenance_pending(
        config: &GlobalConfig,
        pending: impl FnOnce(&Session) -> bool,
    ) -> bool {
        config
            .try_read()
            .is_none_or(|guard| guard.session.as_ref().is_some_and(pending))
    }
}

#[cfg(test)]
mod tests_remote_sessions {
    use super::*;
    use crate::nats_session_metadata::{SessionActivity, SessionInitializer, SessionMetadata};
    use chrono::{TimeZone, Utc};
    use std::time::UNIX_EPOCH;

    #[test]
    fn canonical_metadata_maps_to_session_meta() {
        let mut metadata = SessionMetadata::new(
            "test-session-123",
            SessionInitializer::named("hephaestus", Default::default()),
        );
        metadata.title.value = Some("Canonical title".to_string());
        metadata.parent = Some(crate::nats_session_metadata::ParentLink {
            session_id: "parent-session".to_string(),
            tool_call_id: "call".to_string(),
        });
        let record = ListedSession {
            metadata,
            metadata_revision: 7,
            activity: Some(SessionActivity {
                first_activation_at: None,
                last_activity_at: Utc.timestamp_opt(1_719_531_234, 0).unwrap(),
            }),
            unread: true,
        };

        let meta = listed_session_to_meta(&record);

        assert_eq!(meta.id, "test-session-123");
        assert_eq!(meta.session_id.as_deref(), Some("test-session-123"));
        assert_eq!(meta.agent_name.as_deref(), Some("hephaestus"));
        assert_eq!(meta.title.as_deref(), Some("Canonical title"));
        assert_eq!(meta.parent_session_id.as_deref(), Some("parent-session"));
        assert!(meta.modified.is_some());
        let modified = meta.modified.unwrap();
        assert_eq!(
            modified.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_719_531_234_u64
        );
        assert!(meta.unread);
    }
}
