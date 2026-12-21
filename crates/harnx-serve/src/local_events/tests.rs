use super::*;
use crate::{
    test_support::{
        create_legacy_session, ensure_test_nats, seed_nats_session, NatsSessionSeed,
        TestConfigSandbox,
    },
    transcript_snapshot::SnapshotFeatures,
    Config,
};
use anyhow::Result;
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{config::LOCAL_CLUSTER_KEY, nats_session_log::NatsSessionLog};
use serde_json::{json, Value};

struct Fixture {
    _sandbox: TestConfigSandbox,
    config: Config,
    key: SessionKey,
    log: NatsSessionLog,
}

impl Fixture {
    async fn new(entries: &[SessionLogEntry]) -> Result<Self> {
        Self::create(entries, false).await
    }

    /// A session on the legacy layout, for tests that delete one message
    /// from the middle of the log, which a cohort stream refuses.
    async fn legacy(entries: &[SessionLogEntry]) -> Result<Self> {
        Self::create(entries, true).await
    }

    async fn create(entries: &[SessionLogEntry], legacy: bool) -> Result<Self> {
        harnx_core::require_nextest();
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "Observe legacy control tickets.");
        let config = sandbox.config();
        let key = SessionKey::local("plain", uuid::Uuid::new_v4().to_string());
        if legacy {
            assert!(
                ensure_test_nats().await,
                "legacy adapter coverage requires nats-server"
            );
            create_legacy_session(&config, "plain", key.session()).await?;
        } else {
            let seed = NatsSessionSeed {
                agent: "plain",
                session_id: key.session(),
                messages: &[],
            };
            assert!(
                seed_nats_session(&config, seed).await,
                "legacy adapter coverage requires nats-server"
            );
        }
        let log = NatsSessionLog::new(
            config.nats_jetstream(LOCAL_CLUSTER_KEY).await?,
            key.storage_key(),
        )
        .with_replicas(1);
        for entry in entries {
            log.append_event_async(entry).await?;
        }
        Ok(Self {
            _sandbox: sandbox,
            config,
            key,
            log,
        })
    }

    async fn observer(&self) -> Result<Arc<LocalObserver>> {
        Ok(Arc::new(
            LocalObserver::load(&self.config, &self.key, None).await?,
        ))
    }

    async fn delete(&self, sequence: u64) -> Result<()> {
        let js = self.config.nats_jetstream(LOCAL_CLUSTER_KEY).await?;
        let stream = js
            .get_stream(harnx_runtime::nats_session_log::stream_name_for_session(
                &self.key.storage_key(),
            ))
            .await?;
        assert!(stream.delete_message(sequence).await?);
        Ok(())
    }
}

fn entry(value: Value) -> SessionLogEntry {
    serde_json::from_value(value).unwrap()
}

fn image_message() -> SessionLogEntry {
    entry(json!({
        "type":"message", "id":"legacy-image", "role":"user",
        "content":[
            {"type":"text", "text":"Look at this image"},
            {"type":"image_url", "image_url":{"url":"cid:media:legacy-image"}},
            {"type":"image_url", "image_url":{"url":"https://example.com/image.png"}}
        ]
    }))
}

fn interaction_entries() -> Vec<SessionLogEntry> {
    let mut entries = vec![entry(json!({
        "type":"tool_calls", "text":"", "calls":[{
            "id":"interactive", "name":"read", "arguments":{}
        }], "fence_token":1
    }))];
    for id in ["first", "second"] {
        entries.push(entry(json!({
            "type":"interaction_requested", "tool_round_seq":1,
            "tool_call_id":"interactive", "interaction_id":id,
            "producer":"middleware", "step_path":[], "key":"confirm",
            "kind":"confirm", "payload":{"message":"Run this tool?"},
            "summary":"Run this tool?", "chain_version":"v1", "checkpoint":"checkpoint",
            "fence_token":1
        })));
    }
    entries
}

fn ready(pending: &[&str]) -> SessionLogEntry {
    entry(json!({
        "type":"suspension_ready", "tool_round_seq":1,
        "pending":pending, "fence_token":1
    }))
}

async fn convert(ticket: LocalEvent) -> Vec<Value> {
    ticket
        .legacy_events(SnapshotFeatures::default())
        .await
        .into_iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .collect()
}

#[tokio::test]
async fn nats_legacy_attachments_emit_persisted_message_companion() -> Result<()> {
    let fixture = Fixture::new(&[image_message()]).await?;
    let events = convert(LocalEvent::Attachments(fixture.observer().await?)).await;
    assert_eq!(
        events,
        vec![json!({
            "type":"CUSTOM", "name":"message_attachments",
            "value":{
                "messageId":crate::ag_ui_sync::wire_message_id("legacy-image"),
                "attachments":[{"partIndex":1,"cid":"cid:media:legacy-image","kind":"image"}]
            }
        })]
    );
    Ok(())
}

#[tokio::test]
async fn nats_legacy_attachments_text_only_emits_nothing() -> Result<()> {
    let fixture = Fixture::new(&[entry(json!({
        "type":"message", "id":"text-only", "role":"user", "content":"No image"
    }))])
    .await?;
    let read = fixture.observer().await?;
    assert!(!read.materialize().await?.messages.is_empty());
    assert!(convert(LocalEvent::Attachments(read)).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn nats_legacy_attachments_missing_record_emits_nothing() -> Result<()> {
    let fixture = Fixture::legacy(&[image_message()]).await?;
    let read = fixture.observer().await?;
    fixture.delete(1).await?;
    assert!(read.materialize().await.is_err());
    assert!(read.materialize_entries().await.is_err());
    assert!(convert(LocalEvent::Attachments(read)).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn nats_legacy_interaction_emits_first_manifest_request_and_pending_count() -> Result<()> {
    let mut entries = interaction_entries();
    entries.push(ready(&["second", "first"]));
    let fixture = Fixture::new(&entries).await?;
    let events = convert(LocalEvent::Interaction(fixture.observer().await?)).await;
    assert_eq!(
        events,
        vec![json!({
            "type":"CUSTOM", "name":"pending_interaction",
            "value":{
                "interaction_id":"second", "request_seq":3,
                "tool_call_id":"interactive", "kind":"confirm",
                "message":"Run this tool?", "pending_count":1
            }
        })]
    );
    Ok(())
}

#[tokio::test]
async fn nats_legacy_interaction_without_manifest_emits_nothing() -> Result<()> {
    let fixture = Fixture::new(&interaction_entries()).await?;
    let read = fixture.observer().await?;
    assert!(read.pending_event().await?.is_none());
    assert!(convert(LocalEvent::Interaction(read)).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn nats_legacy_interaction_empty_manifest_emits_null_to_clear_card() -> Result<()> {
    let fixture = Fixture::new(&interaction_entries()).await?;
    fixture.log.append_event_async(&ready(&[])).await?;
    let events = convert(LocalEvent::Interaction(fixture.observer().await?)).await;
    assert_eq!(
        events,
        vec![json!({"type":"CUSTOM", "name":"pending_interaction", "value":null})]
    );
    Ok(())
}

#[tokio::test]
async fn nats_legacy_interaction_missing_request_emits_nothing_not_null() -> Result<()> {
    let mut entries = interaction_entries();
    entries.push(ready(&["second", "first"]));
    let fixture = Fixture::legacy(&entries).await?;
    let read = fixture.observer().await?;
    assert!(read.pending_event().await?.is_some());
    fixture.delete(3).await?;
    assert!(read.pending_event().await.is_err());
    assert!(convert(LocalEvent::Interaction(read)).await.is_empty());
    Ok(())
}
