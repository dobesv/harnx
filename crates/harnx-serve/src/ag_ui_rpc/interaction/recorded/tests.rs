use super::*;
use crate::{local_observer::LocalObserver, test_support::TestConfigSandbox};
use harnx_runtime::{
    config::{Config, LOCAL_CLUSTER_KEY},
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{SessionMetadata, SessionMetadataStore},
    session_log_layout::{CohortLocation, SessionLogLayout},
    SessionInitializer,
};
use serde_json::json;
use std::time::Duration;
use tokio_stream::StreamExt;

struct Fixture {
    config: Config,
    key: SessionKey,
    log: NatsSessionLog,
}

impl Fixture {
    async fn new(sandbox: &TestConfigSandbox) -> Self {
        Self::create(sandbox, None).await
    }

    /// A session on the legacy layout, for tests that delete one message or
    /// the session's own stream under an unchanged record.
    async fn legacy(sandbox: &TestConfigSandbox) -> Self {
        Self::create(sandbox, Some(SessionLogLayout::Legacy)).await
    }

    async fn create(sandbox: &TestConfigSandbox, layout: Option<SessionLogLayout>) -> Self {
        assert!(
            crate::test_support::ensure_test_nats().await,
            "NATS required"
        );
        sandbox.write_agent("plain", "Read history.");
        let mut config = sandbox.config();
        config.use_agent_by_name("plain").unwrap();
        // qual:allow(dry, fragment) reason: "Independent broker fixtures keep session identity and configuration setup visible in each subsystem test."
        let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
        let key = SessionKey::local("plain", "recorded-answer");
        let mut initializer = SessionInitializer::from_config(&config).unwrap();
        if let Some(layout) = layout {
            initializer = initializer.with_log_layout(layout).unwrap();
        }
        SessionMetadataStore::ensure(&js, 1)
            .await
            .unwrap()
            .create(&SessionMetadata::new(key.session(), initializer))
            .await
            .unwrap();
        let log = NatsSessionLog::new(js, key.storage_key()).with_replicas(1);
        Self { config, key, log }
    }

    async fn append(&self, entry: &SessionLogEntry) -> u64 {
        self.log.append_event_async(entry).await.unwrap()
    }

    async fn read(&self) -> LocalObserver {
        LocalObserver::load(&self.config, &self.key, None)
            .await
            .unwrap()
    }
}

/// The entry number a raw read asks for: its stream sequence in a legacy
/// stream, or the number in the entry subject it names in a cohort stream.
/// `None` for a cohort tail read, which names the session's prefix with a
/// wildcard and stands in for the STREAM.INFO a legacy log reads its bounds
/// from.
fn requested_entry(location: Option<&CohortLocation>, request: &serde_json::Value) -> Option<u64> {
    let Some(location) = location else {
        return Some(
            request["seq"]
                .as_u64()
                .expect("a legacy read names a sequence"),
        );
    };
    let subject = request["last_by_subj"]
        .as_str()
        .expect("a cohort read names a subject");
    if subject == location.entries_filter() {
        return None;
    }
    Some(
        location
            .entry_number(subject)
            .expect("a cohort read names one of this session's entries"),
    )
}

fn answer(id: &str, seq: u64, note: &str) -> SessionLogEntry {
    SessionLogEntry::InteractionResponse {
        request_seq: seq,
        interaction_id: id.into(),
        tool_call_id: "tool".into(),
        response: InteractionResponse {
            action: "submit".into(),
            data: json!({"selected": ["one", "two"], "nested": {"enabled": true}})
                .as_object()
                .unwrap()
                .clone(),
            note: Some(note.into()),
        },
        fence_token: 1,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_query_keeps_single_pass_first_answer_and_refetches_only_matching_payloads() {
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::new(&sandbox).await;
    let marker = "recorded-query-history-payload-".repeat(2048);
    for index in 0..32 {
        fixture
            .append(&SessionLogEntry::Message {
                id: Some(format!("history-{index}")),
                role: harnx_core::message::MessageRole::Assistant,
                content: harnx_core::message::MessageContent::Text(marker.clone()),
                timestamp: None,
                fence_token: Some(1),
            })
            .await;
    }
    fixture.append(&answer("other", 3, "other answer")).await;
    fixture
        .append(&answer("target", 99, "wrong generation"))
        .await;
    let edited = fixture.append(&answer("target", 3, "original")).await;
    fixture.append(&answer("target", 3, "duplicate")).await;
    fixture
        .append(&SessionLogEntry::EditEntries {
            from: edited as usize,
            to: edited as usize,
            replacements: vec![
                serde_json::to_string(&answer("target", 3, "edited exact answer")).unwrap(),
            ],
        })
        .await;
    let read = fixture.read().await;
    read.source().unwrap();
    let replay = &read.replay;
    let metadata_before = serde_json::to_string(replay.metadata()).unwrap();
    assert!(!metadata_before.contains("recorded-query-history-payload"));
    assert!(!metadata_before.contains("edited exact answer"));
    assert!(metadata_before.len() < marker.len());
    // Materialization is only the differential oracle, never the query input.
    let entries = fixture.log.load_events_latest_async().await.unwrap();
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries).unwrap();
    let expected = effective
        .into_iter()
        .find_map(|(_, row)| matching_response(row, "target", 3))
        .unwrap();
    assert_eq!(expected.note.as_deref(), Some("edited exact answer"));
    let client = fixture.config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
    let js = fixture
        .config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .unwrap();
    let location = crate::test_support::recorded_log_location(&js, &fixture.key.storage_key())
        .await
        .unwrap();
    let stream = location.as_ref().map_or_else(
        || stream_name_for_session(&fixture.key.storage_key()),
        |location| location.stream.clone(),
    );
    let subject = format!("$JS.API.STREAM.MSG.GET.{stream}");
    let mut gets = client.subscribe(subject.clone()).await.unwrap();
    client.flush().await.unwrap();
    assert_eq!(
        from_replay(replay, "target", 3).await.unwrap(),
        Some(expected)
    );
    // Same connection orders this marker after every query refetch. No sleeps
    // or sampling window: consume every GET until the explicit boundary.
    client
        .publish(subject, "query-finished".into())
        .await
        .unwrap();
    client.flush().await.unwrap();
    let mut sequences = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), gets.next())
            .await
            .unwrap()
            .unwrap();
        if message.payload.as_ref() == b"query-finished" {
            break;
        }
        let request = serde_json::from_slice::<serde_json::Value>(&message.payload).unwrap();
        sequences.extend(requested_entry(location.as_ref(), &request));
    }
    assert_eq!(
        sequences,
        [34, 37],
        "only same-ID candidates through first exact answer are fetched"
    );
    assert_eq!(
        serde_json::to_string(replay.metadata()).unwrap(),
        metadata_before
    );
    assert_eq!(
        response(&fixture.config, &fixture.key, "target", 3, None)
            .await
            .unwrap()
            .unwrap()
            .note
            .as_deref(),
        Some("edited exact answer")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_query_missing_source_and_recreated_incarnation_fail_instead_of_omitting_answer() {
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::legacy(&sandbox).await;
    let seq = fixture.append(&answer("target", 3, "durable answer")).await;
    let read = fixture.read().await;
    let js = fixture
        .config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .unwrap();
    let stream_name = stream_name_for_session(&fixture.key.storage_key());
    let stream = js.get_stream(&stream_name).await.unwrap();
    stream.delete_message(seq).await.unwrap();
    assert!(from_replay(&read.replay, "target", 3)
        .await
        .unwrap_err()
        .to_string()
        .contains("missing"));
    js.delete_stream(&stream_name).await.unwrap();
    fixture
        .append(&answer("target", 3, "new incarnation"))
        .await;
    assert!(from_replay(&read.replay, "target", 3).await.is_err());
    assert!(from_replay(&read.replay, "absent", 3).await.is_err());
    let wrong_agent = SessionKey::local("other-agent", fixture.key.session());
    assert!(response(&fixture.config, &wrong_agent, "target", 3, None)
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_query_does_not_reapply_nested_edits_or_scope_to_a_live_round() {
    let sandbox = TestConfigSandbox::new();
    let fixture = Fixture::new(&sandbox).await;
    fixture
        .append(&answer("target", 3, "first logical answer"))
        .await;
    fixture.append(&answer("target", 3, "duplicate")).await;
    fixture
        .append(&SessionLogEntry::EditEntries {
            from: 2,
            to: 2,
            replacements: vec![serde_json::to_string(&SessionLogEntry::EditEntries {
                from: 1,
                to: 1,
                replacements: Vec::new(),
            })
            .unwrap()],
        })
        .await;
    fixture
        .append(&SessionLogEntry::TurnEnd {
            through_seq: 3,
            fence_token: 1,
            timestamp: None,
            usage: None,
            context_tokens: None,
        })
        .await;
    let entries = fixture.log.load_events_latest_async().await.unwrap();
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries).unwrap();
    let twice = harnx_core::session_reconstruct::apply_log_mutations_nats(&effective).unwrap();
    assert!(!twice
        .into_iter()
        .any(|(_, row)| matching_response(row, "target", 3).is_some()));
    let expected = effective
        .into_iter()
        .find_map(|(_, row)| matching_response(row, "target", 3));
    assert!(expected.is_some());
    assert_eq!(
        response(&fixture.config, &fixture.key, "target", 3, None)
            .await
            .unwrap(),
        expected
    );
}
