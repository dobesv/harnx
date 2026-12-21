use crate::common::{self, NatsServerHandle};
use anyhow::{Context, Result};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_log::{
        stream_name_for_session, DurableObserver, NatsSessionLog, ObserverCut, FORWARD_BATCH_BYTES,
        FORWARD_BATCH_MESSAGES,
    },
    nats_session_metadata::{
        session_log_location, SessionInitializer, SessionMetadata, SessionMetadataStore,
        SESSION_LOG_NAMESPACE,
    },
    observer_replay::{ReplayPlan, SourceReader},
    session_log_layout::{CohortLocation, SessionLogLayout},
};

/// `reader` holds the one decoded record it just read, and no more than one
/// read-ahead batch besides.
pub(super) fn assert_holds_one_record(reader: &SourceReader) {
    let held = reader.cached_record_count();
    let batch = FORWARD_BATCH_MESSAGES.unsigned_abs() as usize;
    assert!((1..=1 + batch).contains(&held), "{held} records held");
    let bytes = reader.read_ahead_bytes();
    assert!(
        bytes <= FORWARD_BATCH_BYTES,
        "the read-ahead holds {bytes} bytes"
    );
}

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
    /// A session whose log uses `layout`. Interception routes the MSG.GET
    /// requests of the stream holding the session's log to `replay.get`: the
    /// session's own stream, or the shared stream its cohort location names.
    pub async fn with_layout(intercept: bool, layout: SessionLogLayout) -> Result<Self> {
        harnx_core::require_nextest();
        let metadata = SessionMetadata::new(
            "replay",
            SessionInitializer::named("agent", Default::default()).with_log_layout(layout)?,
        );
        let api = format!("$JS.API.STREAM.MSG.GET.{}", log_stream(&metadata)?);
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
    /// The stream holding the session's log: its own stream, or the shared
    /// one its cohort location names. Its sequences are stream sequences,
    /// which a cohort session's entry numbers are not.
    pub async fn stream(&self) -> Result<async_nats::jetstream::stream::Stream> {
        Ok(self.js.get_stream(log_stream(&self.metadata)?).await?)
    }
    /// The cohort location the session's record names.
    pub fn location(&self) -> Result<CohortLocation> {
        session_log_location(&self.metadata)?.context("not a cohort session")
    }
    /// The log of another cohort session created at the same instant, so its
    /// entries interleave with this session's in one shared stream.
    pub async fn neighbour(&self) -> Result<NatsSessionLog> {
        let ours = self.location()?;
        let mut metadata = SessionMetadata::new(
            "neighbour",
            SessionInitializer::named("agent", Default::default())
                .with_log_layout(SessionLogLayout::Cohort)?,
        );
        // The location is minted from the creation time, so mint it again.
        metadata.created_at = self.metadata.created_at;
        let location =
            CohortLocation::mint(Some("agent"), &metadata.storage_key(), metadata.created_at)?;
        assert_eq!(location.stream, ours.stream);
        assert_ne!(location.prefix, ours.prefix);
        metadata.extensions.insert(
            SESSION_LOG_NAMESPACE.into(),
            serde_json::to_value(location)?,
        );
        self.store.create(&metadata).await?;
        Ok(NatsSessionLog::new_with_replicas(
            self.js.clone(),
            metadata.storage_key(),
            1,
        ))
    }
}

pub(super) fn log_stream(metadata: &SessionMetadata) -> Result<String> {
    Ok(match session_log_location(metadata)? {
        Some(location) => location.stream,
        None => stream_name_for_session(&metadata.storage_key()),
    })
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
