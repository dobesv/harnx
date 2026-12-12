use super::*;
use crate::test_support::{seed_nats_session, NatsSessionSeed, TestConfigSandbox};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
    tool::ToolCall,
};
use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};

async fn fixture() -> (TestConfigSandbox, Config, SessionKey, NatsSessionLog) {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Observe state.");
    let config = sandbox.config();
    let key = SessionKey::local("plain", uuid::Uuid::new_v4().to_string());
    assert!(
        seed_nats_session(
            &config,
            NatsSessionSeed {
                agent: "plain",
                session_id: key.session(),
                messages: &[]
            }
        )
        .await
    );
    let js = config
        .nats_jetstream(harnx_runtime::config::LOCAL_CLUSTER_KEY)
        .await
        .unwrap();
    let log = NatsSessionLog::new(js, key.storage_key()).with_replicas(1);
    (sandbox, config, key, log)
}

fn prompt(timestamp: Option<DateTime<Utc>>) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some("original".into()),
        role: MessageRole::User,
        content: MessageContent::Text("original payload".into()),
        timestamp,
        fence_token: None,
    }
}

#[tokio::test]
async fn lease_acquired_during_discovery_keeps_trailing_tool_pending() {
    let (_sandbox, config, key, log) = fixture().await;
    log.append_event_async(&prompt(None)).await.unwrap();
    log.append_event_async(&SessionLogEntry::ToolCalls {
        text: "working".into(),
        thought: None,
        calls: vec![ToolCall::new(
            "read".into(),
            serde_json::json!({}),
            Some("pending".into()),
            None,
        )],
        timestamp: None,
        fence_token: Some(1),
    })
    .await
    .unwrap();
    let (read, cut) = LocalRead::capture(&config, &key, None, None).await.unwrap();
    assert!(!read.lease);
    let replay = ReplayPlan::scan(cut).await.unwrap();
    let lease = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: read.js.clone(),
        session_id: &key.storage_key(),
        worker_id: "during-scan".into(),
        generation: 1,
        config: NatsLeaseConfig::default(),
        session_metadata: None,
    })
    .await
    .unwrap()
    .unwrap();
    let observer = read.finish(replay).await.unwrap();
    assert!(observer.worker_active);
    assert!(observer
        .materialize()
        .await
        .unwrap()
        .messages
        .iter()
        .all(|message| serde_json::to_value(message).unwrap()["role"] != "tool"));
    lease.release().await.unwrap();
    let observer = LocalObserver::load(&config, &key, None).await.unwrap();
    assert!(!observer.worker_active);
    assert!(observer
        .materialize()
        .await
        .unwrap()
        .messages
        .iter()
        .any(|message| serde_json::to_value(message).unwrap()["role"] == "tool"));
}

#[tokio::test]
async fn edited_prompt_age_traces_original_instead_of_new_edit_identity() {
    let (_sandbox, config, key, log) = fixture().await;
    let original_time = Utc::now() - chrono::Duration::hours(1);
    let seq = log
        .append_event_async(&prompt(Some(original_time)))
        .await
        .unwrap();
    let replacement = serde_json::to_string(&SessionLogEntry::Message {
        id: Some("replacement".into()),
        role: MessageRole::User,
        content: MessageContent::Text("edited".into()),
        timestamp: None,
        fence_token: None,
    })
    .unwrap();
    let edit = log
        .append_event_async(&SessionLogEntry::EditEntries {
            from: seq as usize,
            to: seq as usize,
            replacements: vec![replacement],
        })
        .await
        .unwrap();
    let observer = LocalObserver::load(&config, &key, None).await.unwrap();
    assert_eq!(observer.pending_prompt_seq, Some(edit));
    assert_eq!(observer.pending_prompt_admitted_at, Some(original_time));
    assert!(matches!(
        observer
            .state(std::time::Duration::from_secs(1))
            .await
            .unwrap(),
        crate::session_actor_types::SessionState::Stalled {
            reason: crate::session_actor_types::StallReason::Unclaimed,
            ..
        }
    ));
}

#[tokio::test]
async fn attention_repair_runs_before_projection_failure_and_respects_cut() {
    let (_sandbox, config, key, log) = fixture().await;
    log.append_event_async(&SessionLogEntry::Unknown)
        .await
        .unwrap();
    let first = log
        .append_event_async(&SessionLogEntry::TurnEnd {
            through_seq: 1,
            usage: None,
            context_tokens: None,
            fence_token: 1,
            timestamp: None,
        })
        .await
        .unwrap();
    let later = log
        .append_event_async(&SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "later".into(),
            summary: "later".into(),
            fence_token: 1,
        })
        .await
        .unwrap();
    let js = config
        .nats_jetstream(harnx_runtime::config::LOCAL_CLUSTER_KEY)
        .await
        .unwrap();
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let read = LocalObserver::load(&config, &key, Some(first))
        .await
        .unwrap();
    assert!(read.source().is_err());
    assert_eq!(
        store
            .get_read_state(&key.storage_key())
            .await
            .unwrap()
            .last_attention_seq,
        first
    );
    LocalObserver::load(&config, &key, None).await.unwrap();
    assert_eq!(
        store
            .get_read_state(&key.storage_key())
            .await
            .unwrap()
            .last_attention_seq,
        later
    );
}
