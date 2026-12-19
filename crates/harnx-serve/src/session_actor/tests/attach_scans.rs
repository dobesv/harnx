//! How many times one Web UI attach reads a session's log.

use super::*;
use crate::ag_ui::AgUiError;
use harnx_runtime::observer_replay::{replay_full_scan_count, replay_scan_count};

/// One promptless AG-UI attach as the route makes it: a guarded subscribe
/// through the registry, then the local output drained to its end. Returns
/// the transcript snapshot's messages and how many times the attach read the
/// log from the start. Advances past a cached cut read only what is new, and
/// aren't counted.
async fn attach(
    registry: &SessionRegistry,
    key: &SessionKey,
    authorized: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<serde_json::Value>, usize), AgUiError> {
    let before = replay_full_scan_count();
    let (handle, subscription) =
        crate::ag_ui::actor_calls::subscribe_current(registry, key, Some(authorized)).await?;
    let (output, guard) = crate::ag_ui_local::build(
        handle.clone(),
        subscription,
        crate::ag_ui_local::LocalRun {
            prompted: false,
            watched_message: None,
            features: crate::transcript_snapshot::SnapshotFeatures::WITH_HISTORY_REASONING,
            run_id: "run".into(),
            thread_id: "thread".into(),
        },
    )
    .await?;
    let frames = drain(output, guard).await;
    let scans = replay_full_scan_count() - before;
    let _ = handle.tx.send(SessionCommand::Unsubscribe).await;
    assert_eq!(
        frames.last().and_then(|frame| frame["type"].as_str()),
        Some("RUN_FINISHED"),
        "{frames:?}"
    );
    Ok((snapshot_messages(&frames), scans))
}

async fn drain(
    output: crate::sse_output::OutputStream,
    guard: crate::ag_ui::SharedLiveStreamGuard,
) -> Vec<serde_json::Value> {
    use http_body_util::BodyExt;
    let shutdown = crate::serve_shutdown::ServeShutdown::new(
        crate::serve_shutdown::StreamDrainConfig::new(
            Duration::from_millis(5),
            Duration::from_millis(5),
        )
        .unwrap(),
    );
    let response = crate::sse_output::response(
        crate::serve_shutdown::close_output_on_shutdown(output, guard, shutdown, "thread", "run"),
        "thread",
        (),
    )
    .unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(10), response.into_body().collect())
        .await
        .expect("attach output finishes")
        .unwrap()
        .to_bytes();
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect()
}

fn snapshot_messages(frames: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let snapshot = frames
        .iter()
        .find(|frame| frame["type"] == "MESSAGES_SNAPSHOT")
        .expect("attach writes a transcript snapshot");
    snapshot["messages"].as_array().unwrap().clone()
}

fn texts(messages: &[serde_json::Value]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect()
}

fn conversation(prefix: &str, count: usize) -> Vec<Message> {
    (0..count)
        .map(|index| {
            let role = match index % 2 {
                0 => harnx_core::message::MessageRole::User,
                _ => harnx_core::message::MessageRole::Assistant,
            };
            Message::new(
                role,
                harnx_core::message::MessageContent::Text(format!("{prefix} {index}")),
            )
        })
        .collect()
}

/// A config whose `plain` agent the tests attach to.
fn idle_agent() -> (TestConfigSandbox, Config) {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Stay idle.");
    let config = sandbox.config();
    (sandbox, config)
}

/// A seeded session with an actor warmed by one attach.
struct Warm {
    _sandbox: TestConfigSandbox,
    config: Config,
    session_id: String,
    key: SessionKey,
    incarnation: chrono::DateTime<chrono::Utc>,
    registry: SessionRegistry,
}

async fn warm_session(name: &str, messages: &[Message]) -> Option<Warm> {
    let (sandbox, config) = idle_agent();
    let session_id = format!("{name}-{}", uuid::Uuid::new_v4());
    let (key, incarnation) = seed(&config, &session_id, messages).await?;
    let registry = SessionRegistry::new(config.clone());
    let (attached, _) = attach(&registry, &key, incarnation).await.unwrap();
    assert_eq!(attached.len(), messages.len());
    Some(Warm {
        _sandbox: sandbox,
        config,
        session_id,
        key,
        incarnation,
        registry,
    })
}

/// Append `messages` without IDs, so the transcript shows generated ones,
/// and close the turn so the session stays idle.
async fn append_turn(config: &Config, session_id: &str, messages: &[Message]) {
    use harnx_core::session::SessionLogEntry;
    let jetstream = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let storage = harnx_core::session_identity::session_key(Some("plain"), session_id);
    let log =
        harnx_runtime::nats_session_log::NatsSessionLog::new(jetstream, storage).with_replicas(1);
    let mut through_seq = 0;
    for message in messages {
        let seq = log
            .append_event_async(&SessionLogEntry::Message {
                id: None,
                role: message.role,
                content: message.content.clone(),
                timestamp: None,
                fence_token: None,
            })
            .await
            .unwrap();
        if message.role.is_user() {
            through_seq = seq;
        }
    }
    log.append_event_async(&SessionLogEntry::TurnEnd {
        through_seq,
        fence_token: 1,
        timestamp: None,
        usage: None,
        context_tokens: None,
    })
    .await
    .unwrap();
}

/// Create an idle session holding `messages`. Returns its key and incarnation.
async fn seed(
    config: &Config,
    session_id: &str,
    messages: &[Message],
) -> Option<(SessionKey, chrono::DateTime<chrono::Utc>)> {
    if !crate::test_support::seed_nats_session(
        config,
        crate::test_support::NatsSessionSeed {
            agent: "plain",
            session_id,
            messages: &[],
        },
    )
    .await
    {
        return None;
    }
    append_turn(config, session_id, messages).await;
    let jetstream = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let store = harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1)
        .await
        .unwrap();
    let storage = harnx_core::session_identity::session_key(Some("plain"), session_id);
    let created = store
        .get(&storage)
        .await
        .unwrap()
        .unwrap()
        .metadata
        .created_at;
    Some((key("plain", session_id), created))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_attach_scans_the_log_once() {
    let (_sandbox, config) = idle_agent();
    let session_id = format!("attach-scans-{}", uuid::Uuid::new_v4());
    let messages = conversation("seeded", 50);
    let Some((key, incarnation)) = seed(&config, &session_id, &messages).await else {
        return;
    };
    let registry = SessionRegistry::new(config);

    let (messages, cold) = attach(&registry, &key, incarnation).await.unwrap();
    assert_eq!(messages.len(), 50);
    assert_eq!(
        cold, 1,
        "a fresh actor's attach read the log from the start {cold} times"
    );

    let (messages, warm) = attach(&registry, &key, incarnation).await.unwrap();
    assert_eq!(messages.len(), 50);
    assert_eq!(
        warm, 0,
        "a warm actor's attach read the log from the start {warm} times"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_attach_after_recreation_shows_the_new_session() {
    let Some(warm) = warm_session("attach-recreated", &conversation("old", 6)).await else {
        return;
    };
    let Warm {
        config,
        session_id,
        key,
        incarnation,
        registry,
        ..
    } = &warm;

    harnx_runtime::nats_admin::delete_remote_session(
        config,
        LOCAL_CLUSTER_KEY,
        "plain",
        session_id,
    )
    .await
    .unwrap();
    let recreated = conversation("new", 2);
    let (_, new) = seed(config, session_id, &recreated).await.unwrap();
    assert_ne!(*incarnation, new);
    let expected: Vec<String> = recreated
        .iter()
        .map(|message| message.content.to_text())
        .collect();

    // The warm actor may refuse once while it retires; the next attach must
    // read the new session from scratch.
    let messages = match attach(registry, key, new).await {
        Ok((messages, _)) => messages,
        Err(AgUiError::Unavailable(_)) => attach(registry, key, new).await.unwrap().0,
        Err(error) => panic!("attach after recreation failed: {error:?}"),
    };
    assert_eq!(texts(&messages), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_attach_after_appends_matches_a_cold_load() {
    let Some(warm) = warm_session("attach-ids", &conversation("first", 4)).await else {
        return;
    };
    let Warm {
        config,
        session_id,
        key,
        incarnation,
        registry,
        ..
    } = &warm;

    // The warm actor advances its plan through these; a cold actor scans
    // them with everything else. ID-less rows get generated IDs either way.
    append_turn(config, session_id, &conversation("second", 2)).await;
    let (advanced, _) = attach(registry, key, *incarnation).await.unwrap();
    let cold = SessionRegistry::new(config.clone());
    let (loaded, _) = attach(&cold, key, *incarnation).await.unwrap();
    assert_eq!(advanced.len(), 6);
    assert_eq!(advanced, loaded);
}

/// An attach to a session whose last prompt is still waiting for its turn
/// follows that work. Following it reads only what came after the cut the
/// actor's refresh just read, through the follower's first plan too, so the
/// attach reads the log from the start once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_to_a_pending_prompt_reads_the_log_from_the_start_once() {
    use harnx_core::session::SessionLogEntry;
    let (_sandbox, config) = idle_agent();
    let session_id = format!("attach-pending-{}", uuid::Uuid::new_v4());
    let Some((key, incarnation)) = seed(&config, &session_id, &conversation("seeded", 20)).await
    else {
        return;
    };
    let jetstream = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let storage = harnx_core::session_identity::session_key(Some("plain"), &session_id);
    harnx_runtime::nats_session_log::NatsSessionLog::new(jetstream, storage)
        .with_replicas(1)
        .append_event_async(&SessionLogEntry::Message {
            id: Some("pending-prompt".into()),
            role: harnx_core::message::MessageRole::User,
            content: harnx_core::message::MessageContent::Text("still waiting".into()),
            timestamp: None,
            fence_token: None,
        })
        .await
        .unwrap();
    let registry = SessionRegistry::new(config);

    let before = replay_full_scan_count();
    let (handle, subscription) =
        crate::ag_ui::actor_calls::subscribe_current(&registry, &key, Some(incarnation))
            .await
            .unwrap();
    // The follower the attach started makes its first plan after the reply:
    // wait for that scan to begin.
    let replied = replay_scan_count();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while replay_scan_count() == replied {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the follower never read the log"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let full_scans = replay_full_scan_count() - before;
    let _ = handle.tx.send(SessionCommand::Unsubscribe).await;

    assert_eq!(subscription.observer_error, None);
    assert!(
        matches!(subscription.state, SessionState::Running { .. }),
        "the attach follows the pending prompt: {:?}",
        subscription.state
    );
    assert_eq!(
        full_scans, 1,
        "the attach read the log from the start {full_scans} times"
    );
}
