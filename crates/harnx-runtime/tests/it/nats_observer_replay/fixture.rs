use crate::common::{self, NatsServerHandle};
use anyhow::{Context, Result};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::{stream_name_for_session, DurableObserver, NatsSessionLog, ObserverCut},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    observer_replay::ReplayPlan,
    session_log_layout::SessionLogLayout,
};

pub(super) struct Fixture {
    pub _server: NatsServerHandle,
    pub js: async_nats::jetstream::Context,
    pub log: NatsSessionLog,
    pub metadata: SessionMetadata,
    pub store: SessionMetadataStore,
}

impl Fixture {
    pub async fn new() -> Result<Self> {
        Self::configured(false).await
    }
    pub async fn configured(intercept: bool) -> Result<Self> {
        Self::with_layout(intercept, SessionLogLayout::Legacy).await
    }
    /// A session whose log uses `layout`. Interception maps only the legacy
    /// stream's MSG.GET subject.
    pub async fn with_layout(intercept: bool, layout: SessionLogLayout) -> Result<Self> {
        harnx_core::require_nextest();
        let metadata = SessionMetadata::new(
            "replay",
            SessionInitializer::named("agent", Default::default()).with_log_layout(layout)?,
        );
        let api = format!(
            "$JS.API.STREAM.MSG.GET.{}",
            stream_name_for_session(&metadata.storage_key())
        );
        let mappings = if intercept {
            format!("mappings: {{ \"{api}\": \"replay.get\", \"replay.passthrough\": \"{api}\" }}")
        } else {
            String::new()
        };
        let config = format!("max_payload: 32MB\n{mappings}");
        let server = common::spawn_configured_nats_server(&config)
            .await?
            .context("required real nats-server unavailable")?;
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        store.create(&metadata).await?;
        let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
        Ok(Self {
            _server: server,
            js,
            log,
            metadata,
            store,
        })
    }
    pub async fn append(&self, entries: &[SessionLogEntry]) -> Result<()> {
        for entry in entries {
            self.log.append_event_async(entry).await?;
        }
        Ok(())
    }
    pub async fn cut(&self) -> Result<ObserverCut> {
        DurableObserver::new(
            self.log.clone(),
            self.store.clone(),
            self.metadata.created_at,
        )
        .capture_cut()
        .await
    }
    pub async fn plan(&self) -> Result<ReplayPlan> {
        ReplayPlan::discover(self.cut().await?).await
    }
    pub async fn stream(&self) -> Result<async_nats::jetstream::stream::Stream> {
        Ok(self
            .js
            .get_stream(stream_name_for_session(&self.metadata.storage_key()))
            .await?)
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
pub(super) fn user(text: &str) -> SessionLogEntry {
    message(None, MessageRole::User, text)
}
pub(super) fn edit(from: usize, to: usize, entries: &[SessionLogEntry]) -> SessionLogEntry {
    SessionLogEntry::EditEntries {
        from,
        to,
        replacements: entries
            .iter()
            .map(|entry| serde_yaml::to_string(entry).unwrap())
            .collect(),
    }
}
pub(super) fn compress(text: &str) -> SessionLogEntry {
    SessionLogEntry::Compress {
        prompt: text.into(),
    }
}
pub(super) fn turn_end(through_seq: u64) -> SessionLogEntry {
    SessionLogEntry::TurnEnd {
        through_seq,
        fence_token: 1,
        timestamp: None,
        usage: None,
        context_tokens: None,
    }
}

pub(super) fn approval(id: &str, summary: &str) -> SessionLogEntry {
    SessionLogEntry::HitlApprovalRequested {
        tool_call_id: id.into(),
        summary: summary.into(),
        fence_token: 1,
    }
}
