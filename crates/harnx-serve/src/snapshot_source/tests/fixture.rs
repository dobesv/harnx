use super::*;
use anyhow::Context;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_admin::delete_remote_session,
    nats_session_log::{stream_name_for_session, DurableObserver, NatsSessionLog},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    session_log_layout::SessionLogLayout,
};

const AGENT: &str = "agent";
const SESSION: &str = "snapshot";

pub(super) struct Fixture {
    pub _server: harnx_test_bins::NatsServerHandle,
    pub js: async_nats::jetstream::Context,
    pub log: NatsSessionLog,
    /// The session's own stream, which only a session from
    /// [`Fixture::legacy`] has.
    pub stream_name: String,
    pub observer: DurableObserver,
}
impl Fixture {
    pub async fn new(entries: &[SessionLogEntry]) -> Result<Self> {
        Self::create(entries, None).await
    }

    /// A session on the legacy layout, for tests that delete one message
    /// from the middle of the log or the session's own stream. A cohort
    /// stream refuses deleting one message.
    pub async fn legacy(entries: &[SessionLogEntry]) -> Result<Self> {
        Self::create(entries, Some(SessionLogLayout::Legacy)).await
    }

    async fn create(entries: &[SessionLogEntry], layout: Option<SessionLogLayout>) -> Result<Self> {
        harnx_core::require_nextest();
        let server = harnx_test_bins::spawn_nats_server()
            .await?
            .context("T3 requires real nats-server; set NATS_SERVER_BIN")?;
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let mut initializer = SessionInitializer::named(AGENT, Default::default());
        if let Some(layout) = layout {
            initializer = initializer.with_log_layout(layout)?;
        }
        let metadata = SessionMetadata::new(SESSION, initializer);
        store.create(&metadata).await?;
        let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
        for entry in entries {
            log.append_event_async(entry).await?;
        }
        let observer = DurableObserver::new(log.clone(), store, metadata.created_at);
        let stream_name = stream_name_for_session(&metadata.storage_key());
        Ok(Self {
            _server: server,
            js,
            log,
            observer,
            stream_name,
        })
    }
    pub async fn source(&mut self, pending: bool) -> Result<SnapshotSource> {
        SnapshotSource::prepare(
            Arc::new(ReplayPlan::discover(self.observer.capture_cut().await?).await?),
            pending,
            false,
        )
        .await
    }
    /// Delete the session the way the product does, whatever its layout.
    pub async fn delete_session(&self) -> Result<()> {
        let config = harnx_runtime::config::Config {
            nats_servers: vec![harnx_runtime::config::NatsServerConfig {
                user_id: None,
                name: "local".to_string(),
                url: self._server.url().to_string(),
                token: None,
                user: None,
                password: None,
                replicas: None,
                tls: None,
                tls_cert: None,
                tls_key: None,
                tls_ca: None,
                ignore_discovered_servers: None,
                agents: vec![],
            }],
            ..Default::default()
        };
        delete_remote_session(&config, "local", AGENT, SESSION).await?;
        Ok(())
    }

    pub async fn delete(&self, seq: u64) -> Result<()> {
        self.js
            .get_stream(&self.stream_name)
            .await?
            .delete_message(seq)
            .await?;
        Ok(())
    }
}

pub(super) fn message(id: Option<&str>, role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: id.map(str::to_owned),
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}
pub(super) fn entry(value: Value) -> SessionLogEntry {
    serde_json::from_value(value).unwrap()
}
pub(super) fn calls(id: &str) -> SessionLogEntry {
    entry(
        serde_json::json!({"type":"tool_calls", "text":"<think>\ninspect 雪\n</think>\ncall", "calls":[{"name":"read", "arguments":{"path":"quoted \" \\ \n🦀"}, "id":id}]}),
    )
}
pub(super) fn results(id: &str) -> SessionLogEntry {
    entry(
        serde_json::json!({"type":"tool_results", "results":[{"name":"read", "id":id, "output":{"text":"done \"雪\""}}]}),
    )
}
pub(super) fn raw(entries: &[SessionLogEntry]) -> Vec<(u64, SessionLogEntry)> {
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| (i as u64 + 1, e.clone()))
        .collect()
}
