//! `answer_surface_action` routes through the actor's observer cut and answers
//! on the caller's channel without blocking the mailbox.

use super::*;
use crate::{
    session_actor::{make_session_actor, SessionActorConfig, SessionKey, SessionRegistry},
    session_actor_types::ResolvedAgentTarget,
    test_support::TestConfigSandbox,
};
use futures::StreamExt;
use harnx_core::interaction::InteractionResponse;
use harnx_runtime::{
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    surfaces::SurfaceActionReply,
    ControlCommand,
};
use std::{sync::Arc, time::Duration};

struct Fixture {
    actor: SessionActor,
    store: SessionMetadataStore,
    js: async_nats::jetstream::Context,
    _sandbox: TestConfigSandbox,
    _nats: harnx_test_bins::NatsServerHandle,
}

async fn fixture() -> Fixture {
    harnx_core::require_nextest();
    let nats = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("surface action routing requires real NATS");
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Route surface actions.");
    sandbox.write_nats_server("sa", &format!("url: {}\n", nats.url()));
    let config = sandbox.config();
    let js = config.nats_jetstream("sa").await.unwrap();
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store
        .create(&SessionMetadata::new(
            "surface-session",
            SessionInitializer::named("plain", Default::default()),
        ))
        .await
        .unwrap();
    let key = SessionKey::new(ResolvedAgentTarget::new("plain", "sa"), "surface-session");
    NatsSessionLog::new(js.clone(), key.storage_key())
        .with_replicas(1)
        .append_event_async(&harnx_core::session::SessionLogEntry::Message {
            id: Some("first".into()),
            role: harnx_core::message::MessageRole::User,
            content: harnx_core::message::MessageContent::Text("hello".into()),
            timestamp: None,
            fence_token: None,
        })
        .await
        .unwrap();
    let registry = SessionRegistry::new(config.clone());
    let (mut actor, handle) = make_session_actor(
        key.clone(),
        registry.map.clone(),
        Duration::from_secs(30),
        SessionActorConfig {
            base_config: config,
            call_fn: None,
            local_worker: Arc::new(tokio::sync::Mutex::new(None)),
        },
    );
    registry.map.insert(key, handle);
    actor.refresh_history_snapshot().await;
    assert!(actor.observer.is_some(), "actor attached an observer cut");
    Fixture {
        actor,
        store,
        js,
        _sandbox: sandbox,
        _nats: nats,
    }
}

fn submission() -> SurfaceActionSubmission {
    SurfaceActionSubmission {
        surface_id: "deploy-panel".into(),
        publish_seq: 3,
        response: InteractionResponse {
            action: "deploy".into(),
            data: serde_json::from_value(serde_json::json!({"env": "prod"})).unwrap(),
            note: None,
        },
        user_message: None,
    }
}

#[tokio::test]
async fn nats_surface_action_is_routed_to_the_worker_and_its_outcome_returned() {
    let f = fixture().await;
    let storage_key = f.actor.key.storage_key();
    let client = f.js.client();
    let mut control = client
        .subscribe(harnx_runtime::nats_worker::control_subject(&storage_key))
        .await
        .unwrap();
    client.flush().await.unwrap();
    let worker_client = client.clone();
    let worker = tokio::spawn(async move {
        let message = control.next().await.expect("control command");
        let ControlCommand::SurfaceAction { submission } =
            ControlCommand::from_bytes(&message.payload).unwrap()
        else {
            panic!("expected a surface action command");
        };
        let reply = SurfaceActionReply {
            outcome: SurfaceActionOutcome::Conflicting,
            turn_text: None,
        };
        worker_client
            .publish(
                message.reply.expect("reply inbox"),
                serde_json::to_vec(&reply).unwrap().into(),
            )
            .await
            .unwrap();
        submission
    });

    let (reply, outcome) = tokio::sync::oneshot::channel();
    f.actor.answer_surface_action(submission(), reply);
    // The actor hands the work to a task: the call returned before any answer.
    let outcome = tokio::time::timeout(Duration::from_secs(20), outcome)
        .await
        .expect("surface action answers")
        .expect("reply channel kept open");
    assert_eq!(outcome, Ok(SurfaceActionOutcome::Conflicting));
    assert_eq!(
        worker.await.unwrap(),
        submission(),
        "submission forwarded intact"
    );
}

#[tokio::test]
async fn nats_surface_action_after_identity_loss_reports_the_error_as_text() {
    let f = fixture().await;
    f.store
        .purge_session_prefix(&f.actor.key.storage_key())
        .await
        .unwrap();
    let (reply, outcome) = tokio::sync::oneshot::channel();
    f.actor.answer_surface_action(submission(), reply);
    let error = tokio::time::timeout(Duration::from_secs(20), outcome)
        .await
        .expect("surface action answers")
        .expect("reply channel kept open")
        .expect_err("a cut for a purged session cannot route actions");
    // The route's failure arrives as the same text the cut validation reports.
    let expected = f
        .actor
        .observer
        .as_ref()
        .unwrap()
        .replay
        .cut()
        .validate()
        .await
        .unwrap_err();
    assert!(error.contains(&format!("{expected:#}")), "{error}");
}
