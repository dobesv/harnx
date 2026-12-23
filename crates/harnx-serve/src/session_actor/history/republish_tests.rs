//! Attach-time activation recovery acts only on a plan read for that attach.

use super::*;
use crate::test_support::TestConfigSandbox;
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    nats_lease::NatsLeaseConfig,
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    nats_worker::notify_subject,
};

/// An unguarded subscribe, answered by the actor itself.
async fn subscribe(actor: &mut SessionActor) -> SubscribeResult {
    let (reply, response) = tokio::sync::oneshot::channel();
    let sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(sleep);
    actor.answer_subscribe(reply, &mut sleep, None).await;
    response.await.unwrap()
}

/// Activations that reached `activations` by the time the broker answers a
/// round trip on the same connection.
async fn received(client: &async_nats::Client, activations: &mut async_nats::Subscriber) -> usize {
    use futures_util::StreamExt;
    client.flush().await.unwrap();
    let mut count = 0;
    while tokio::time::timeout(Duration::from_millis(200), activations.next())
        .await
        .is_ok()
    {
        count += 1;
    }
    count
}

/// An actor for a session whose cancelled turn left a tool call open. Every
/// attach that reads its log republishes the wind-up activation.
struct Interrupted {
    actor: SessionActor,
    js: async_nats::jetstream::Context,
    client: async_nats::Client,
    activations: async_nats::Subscriber,
    _sandbox: TestConfigSandbox,
    _nats: harnx_test_bins::NatsServerHandle,
}

async fn interrupted_session() -> Interrupted {
    harnx_core::require_nextest();
    let nats = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("requires real NATS");
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Wind up.");
    sandbox.write_nats_server("r2", &format!("url: {}\n", nats.url()));
    let config = sandbox.config();
    let js = config.nats_jetstream("r2").await.unwrap();
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store
        .create(&SessionMetadata::new(
            "interrupted",
            SessionInitializer::named("plain", Default::default()),
        ))
        .await
        .unwrap();
    let key = SessionKey::new(ResolvedAgentTarget::new("plain", "r2"), "interrupted");
    let log = NatsSessionLog::new(js.clone(), key.storage_key()).with_replicas(1);
    for entry in [
        SessionLogEntry::Message {
            id: Some("prompt".into()),
            role: harnx_core::message::MessageRole::User,
            content: harnx_core::message::MessageContent::Text("work".into()),
            timestamp: None,
            fence_token: None,
        },
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![harnx_core::tool::ToolCall::new(
                "slow_tool".into(),
                serde_json::json!({}),
                Some("open-call".into()),
                None,
            )],
            timestamp: None,
            fence_token: Some(1),
        },
        SessionLogEntry::Cancel {
            fence_token: 1,
            cancellation_id: None,
            requested_by: None,
            timestamp: None,
        },
    ] {
        log.append_event_async(&entry).await.unwrap();
    }
    let registry = SessionRegistry::new(config.clone());
    let (actor, handle) = make_session_actor(
        key.clone(),
        registry.map.clone(),
        Duration::from_secs(30),
        SessionActorConfig {
            base_config: config.clone(),
            call_fn: None,
            local_worker: Arc::new(Mutex::new(None)),
        },
    );
    registry.map.insert(key, handle);

    let client = config.nats_client("r2").await.unwrap();
    let activations = client.subscribe(notify_subject("r2")).await.unwrap();
    client.flush().await.unwrap();
    Interrupted {
        actor,
        js,
        client,
        activations,
        _sandbox: sandbox,
        _nats: nats,
    }
}

/// A request authorized for another incarnation is refused before the attach
/// takes a subscription, follows the session's work or recovers its turn.
#[tokio::test]
async fn guarded_subscribe_for_another_incarnation_starts_no_recovery() {
    let mut f = interrupted_session().await;
    let (reply, response) = tokio::sync::oneshot::channel();
    let sleep = tokio::time::sleep(Duration::from_secs(60));
    tokio::pin!(sleep);
    let stale = chrono::DateTime::UNIX_EPOCH;
    f.actor
        .answer_subscribe(reply, &mut sleep, Some(stale))
        .await;
    assert!(response.await.is_err());
    assert_eq!(f.actor.subscribers, 0);
    assert!(f.actor.observer.is_none());
    assert!(f.actor.active_run.is_none());
    assert_eq!(received(&f.client, &mut f.activations).await, 0);

    // The same session does recover for a request that may attach.
    subscribe(&mut f.actor).await;
    assert_eq!(received(&f.client, &mut f.activations).await, 1);
}

#[tokio::test]
async fn failed_refresh_on_unguarded_subscribe_does_not_republish_from_the_cached_plan() {
    let Interrupted {
        mut actor,
        js,
        client,
        mut activations,
        _sandbox,
        _nats,
    } = interrupted_session().await;
    actor.refresh_history_snapshot().await;
    assert!(actor.observer.is_some());

    // An undecodable lease record fails the refresh without proving the
    // session is gone, so the actor keeps its cached observer and answers.
    let leases = NatsLeaseConfig::default();
    let bucket = match js.get_key_value(&leases.bucket).await {
        Ok(bucket) => bucket,
        Err(_) => js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: leases.bucket.clone(),
                ..Default::default()
            })
            .await
            .unwrap(),
    };
    let lease_key = leases.key_for_session(&actor.key.storage_key());
    bucket.put(&lease_key, "garbage".into()).await.unwrap();
    let stale = subscribe(&mut actor).await;
    assert!(stale.observer.is_some());
    assert!(!actor.history_warnings.is_empty());
    assert_eq!(received(&client, &mut activations).await, 0);

    // Once the refresh reads the log again, the same attach republishes.
    bucket.delete(&lease_key).await.unwrap();
    subscribe(&mut actor).await;
    assert_eq!(received(&client, &mut activations).await, 1);
}
