//! How many times one Web UI attach reads a session's log, and which other
//! JetStream requests it makes.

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

/// An idle seeded session and a registry to attach to it through.
struct Seeded {
    _sandbox: TestConfigSandbox,
    config: Config,
    session_id: String,
    key: SessionKey,
    incarnation: chrono::DateTime<chrono::Utc>,
    registry: SessionRegistry,
}

async fn seeded_session(name: &str, messages: &[Message]) -> Option<Seeded> {
    let (sandbox, config) = idle_agent();
    let session_id = format!("{name}-{}", uuid::Uuid::new_v4());
    let (key, incarnation) = seed(&config, &session_id, messages).await?;
    let registry = SessionRegistry::new(config.clone());
    Some(Seeded {
        _sandbox: sandbox,
        config,
        session_id,
        key,
        incarnation,
        registry,
    })
}

/// A seeded session with an actor warmed by one attach.
async fn warm_session(name: &str, messages: &[Message]) -> Option<Seeded> {
    let seeded = seeded_session(name, messages).await?;
    let (attached, _) = attach(&seeded.registry, &seeded.key, seeded.incarnation)
        .await
        .unwrap();
    assert_eq!(attached.len(), messages.len());
    Some(seeded)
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
    let Seeded {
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
    let Seeded {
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

/// The subjects of the JetStream API requests made while `operation` runs.
async fn api_requests<T>(
    config: &Config,
    operation: impl std::future::Future<Output = T>,
) -> (T, Vec<String>) {
    let client = config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
    let mut requests = client.subscribe("$JS.API.>").await.unwrap();
    client.flush().await.unwrap();
    let output = operation.await;
    // The broker handled every request above before this marker, so it
    // delivers them to this subscription first.
    let marker = "$JS.API.TEST.FINISHED";
    client.publish(marker, "".into()).await.unwrap();
    client.flush().await.unwrap();
    let mut subjects = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), requests.next())
            .await
            .unwrap()
            .unwrap();
        if message.subject.as_str() == marker {
            break;
        }
        subjects.push(message.subject.to_string());
    }
    (output, subjects)
}

/// Nothing is pending on an idle session, so the attach doesn't build the
/// control session activation recovery would use: no account info, no
/// metadata bucket creation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_attach_opens_no_control_session() {
    let Some(idle) = seeded_session("attach-idle", &conversation("seeded", 4)).await else {
        return;
    };

    let (attached, subjects) = api_requests(
        &idle.config,
        attach(&idle.registry, &idle.key, idle.incarnation),
    )
    .await;

    assert_eq!(attached.unwrap().0.len(), 4);
    let control: Vec<&String> = subjects
        .iter()
        .filter(|subject| {
            *subject == "$JS.API.INFO" || *subject == "$JS.API.STREAM.CREATE.KV_harnx_sessions"
        })
        .collect();
    assert!(
        control.is_empty(),
        "the attach opened a control session: {subjects:#?}"
    );
}

/// How many times `operation` reads the metadata record of `storage_key`.
async fn record_reads<T>(
    config: &Config,
    storage_key: &str,
    operation: impl std::future::Future<Output = T>,
) -> (T, usize) {
    let client = config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
    let subject = "$JS.API.STREAM.MSG.GET.KV_harnx_sessions";
    let mut gets = client.subscribe(subject).await.unwrap();
    client.flush().await.unwrap();
    let output = operation.await;
    // The broker handled every request above before this marker, so it
    // delivers them to this subscription first. The marker goes to the
    // API subject itself so it shares the subscription's ordering.
    client.publish(subject, "finished".into()).await.unwrap();
    client.flush().await.unwrap();
    let record = format!("{}/meta", storage_key);
    let mut reads = 0;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), gets.next())
            .await
            .unwrap()
            .unwrap();
        if message.payload.as_ref() == b"finished" {
            break;
        }
        let request: serde_json::Value = serde_json::from_slice(&message.payload).unwrap();
        let wanted = request["last_by_subj"].as_str().unwrap_or_default();
        reads += usize::from(wanted.ends_with(&record));
    }
    (output, reads)
}

/// A promptless attach as a Web UI makes it on a named cluster: remote
/// follow declines an idle session, then the local output writes the
/// snapshot.
async fn route_attach(
    registry: &SessionRegistry,
    config: &Config,
    key: &SessionKey,
    authorized: chrono::DateTime<chrono::Utc>,
) -> Vec<serde_json::Value> {
    let (handle, subscription) =
        crate::ag_ui::actor_calls::subscribe_current(registry, key, Some(authorized))
            .await
            .unwrap();
    let followed = crate::ag_ui_remote_follow::resolve_event_stream(
        crate::ag_ui_remote_follow::EventStreamParams {
            config,
            key,
            run_id: "run",
            thread_id: "thread",
            subscription: &subscription,
            features: crate::transcript_snapshot::SnapshotFeatures::WITH_HISTORY_REASONING,
            eligible: true,
        },
    )
    .await
    .unwrap();
    assert!(followed.is_none(), "an idle session is not followed");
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
    .await
    .unwrap();
    let frames = drain(output, guard).await;
    let _ = handle.tx.send(SessionCommand::Unsubscribe).await;
    snapshot_messages(&frames)
}

/// A cold idle attach reads the session's record where a check follows a
/// log read or authorizes a step: the actor's and remote follow's
/// authorizing reads, the check after each cut's tail read, the check after
/// each of the actor's two scan pages, the response's preflight, the check
/// after the snapshot rows, and the check after the token pass. A check with no log read since the one
/// before it is left out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_attach_reads_the_session_record_at_most_n_times() {
    let Some(idle) = seeded_session("attach-record", &conversation("seeded", 1_200)).await else {
        return;
    };
    let storage = harnx_core::session_identity::session_key(Some("plain"), &idle.session_id);

    let (messages, reads) = record_reads(
        &idle.config,
        &storage,
        route_attach(&idle.registry, &idle.config, &idle.key, idle.incarnation),
    )
    .await;

    assert_eq!(messages.len(), 1_200);
    assert!(reads > 0, "the attach's record reads went uncounted");
    assert!(reads <= 9, "{reads} session record reads");
}
