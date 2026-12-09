use super::*;
use anyhow::Context;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, DurableObserver, NatsSessionLog},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
};

pub(super) struct Fixture {
    pub _server: harnx_test_bins::NatsServerHandle,
    pub js: async_nats::jetstream::Context,
    pub log: NatsSessionLog,
    pub stream_name: String,
    pub observer: DurableObserver,
}
impl Fixture {
    pub async fn new(entries: &[SessionLogEntry]) -> Result<Self> {
        harnx_core::require_nextest();
        let server = harnx_test_bins::spawn_nats_server()
            .await?
            .context("T3 requires real nats-server; set NATS_SERVER_BIN")?;
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let metadata = SessionMetadata::new(
            "snapshot",
            SessionInitializer::named("agent", Default::default()),
        );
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
