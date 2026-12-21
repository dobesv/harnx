//! Compaction refresh marker fallback, with real NATS and injected read faults.
use super::*;
use crate::{
    ag_ui_remote_follow::fault_proxy::FaultProxy, session_actor_types::SessionKey,
    test_support::TestConfigSandbox,
};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    nats_event_sink::{JetstreamContext, SessionObserver},
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::SessionMetadataStore,
    observer_replay::ReplayPlan,
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    _sandbox: TestConfigSandbox,
    js: JetstreamContext,
    storage_key: String,
    log: NatsSessionLog,
    config: crate::Config,
    key: SessionKey,
}

impl Fixture {
    async fn new() -> Self {
        harnx_core::require_nextest();
        // The sandbox must exist first so broker discovery and the test share one state dir.
        let sandbox = TestConfigSandbox::new();
        assert!(
            crate::test_support::ensure_test_nats().await,
            "remote hydration refresh requires real NATS"
        );
        let key = SessionKey::local("plain", "remote-hydration-refresh");
        let (config, js) =
            crate::test_support::create_plain_nats_session(&sandbox, key.session()).await;
        let storage_key = key.storage_key();
        let log = NatsSessionLog::new(js.clone(), storage_key.clone()).with_replicas(1);
        Self {
            _sandbox: sandbox,
            js,
            storage_key,
            log,
            config,
            key,
        }
    }

    async fn append(&self, entry: SessionLogEntry) -> u64 {
        self.log.append_event_async(&entry).await.unwrap()
    }

    async fn message(&self, role: &str, id: &str, text: &str) -> u64 {
        self.append(
            serde_json::from_value(
                serde_json::json!({"type":"message","role":role,"id":id,"content":text}),
            )
            .unwrap(),
        )
        .await
    }

    /// Prepared source over everything committed now, read through `js`.
    async fn source(&self, js: &JetstreamContext) -> SnapshotSource {
        let store = SessionMetadataStore::ensure(&self.js, 1).await.unwrap();
        let created = store
            .get(&self.storage_key)
            .await
            .unwrap()
            .unwrap()
            .metadata
            .created_at;
        let observer = SessionObserver::attach(js.clone(), &self.storage_key, store, created)
            .await
            .unwrap();
        let replay = Arc::new(ReplayPlan::discover(observer.cut().clone()).await.unwrap());
        SnapshotSource::prepare(replay, true, false).await.unwrap()
    }
}

/// Fail raw reads of entry `sequence` once `reads_before_fault` of them have
/// passed. A legacy log reads it by stream sequence; a cohort log by its
/// entry subject, in the stream the record names.
async fn failing_reads_of(
    fixture: &Fixture,
    sequence: u64,
    reads: Arc<AtomicUsize>,
    reads_before_fault: Arc<AtomicUsize>,
) -> FaultProxy {
    let location = crate::test_support::recorded_log_location(&fixture.js, &fixture.storage_key)
        .await
        .unwrap();
    let (api, field, target) = match location {
        Some(location) => (
            format!("STREAM.MSG.GET.{}", location.stream),
            "last_by_subj",
            serde_json::Value::from(location.entry_subject(sequence)),
        ),
        None => (
            format!(
                "STREAM.MSG.GET.{}",
                stream_name_for_session(&fixture.storage_key)
            ),
            "seq",
            serde_json::Value::from(sequence),
        ),
    };
    FaultProxy::start(fixture.js.client().clone(), move |suffix, payload| {
        let is_target = suffix == api
            && serde_json::from_slice::<serde_json::Value>(payload)
                .is_ok_and(|request| request[field] == target);
        is_target
            && reads.fetch_add(1, Ordering::SeqCst) >= reads_before_fault.load(Ordering::SeqCst)
    })
    .await
}

fn upper(source: &SnapshotSource) -> u64 {
    source.projection().replay().cut().upper_sequence()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_refresh_marker_read_failure_without_previous_source_is_an_error() {
    let fixture = Fixture::new().await;
    fixture.message("user", "A", "watched prompt").await;
    fixture.message("assistant", "old", "old transcript").await;
    let compaction = fixture
        .append(SessionLogEntry::Compress {
            prompt: "marker-summary".into(),
        })
        .await;
    let reads = Arc::new(AtomicUsize::new(0));
    let before_fault = Arc::new(AtomicUsize::new(usize::MAX));
    let proxy = failing_reads_of(&fixture, compaction, reads.clone(), before_fault.clone()).await;
    // Candidate preparation reads the marker successfully, then it vanishes.
    let candidate = fixture.source(&proxy.context).await;
    assert!(
        reads.load(Ordering::SeqCst) > 0,
        "proxy must see marker reads"
    );
    before_fault.store(reads.load(Ordering::SeqCst), Ordering::SeqCst);
    let error = refresh(Ok(candidate), None, compaction)
        .await
        .err()
        .expect("with nothing to fall back on, the marker failure must surface");
    assert!(
        format!("{error:#}").contains("injected jetstream failure"),
        "{error:#}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_refresh_marker_read_failure_falls_back_to_previous_cut_and_marker() {
    let fixture = Fixture::new().await;
    fixture.message("user", "A", "watched prompt").await;
    fixture.message("assistant", "old", "old transcript").await;
    let previous = fixture.source(&fixture.js).await;
    assert_eq!(upper(&previous), 2);
    let compaction = fixture
        .append(SessionLogEntry::Compress {
            prompt: "marker-summary".into(),
        })
        .await;
    assert_eq!(compaction, 3);
    let reads = Arc::new(AtomicUsize::new(0));
    let before_fault = Arc::new(AtomicUsize::new(usize::MAX));
    let proxy = failing_reads_of(&fixture, compaction, reads.clone(), before_fault.clone()).await;
    let candidate = fixture.source(&proxy.context).await;

    // Healthy run: the candidate wins, and its marker is read once for the
    // candidate preflight and once for the returned marker.
    reads.store(0, Ordering::SeqCst);
    let (source, marker) = refresh(Ok(candidate.clone()), Some(&previous), compaction)
        .await
        .unwrap();
    assert_eq!(upper(&source), compaction);
    assert_eq!(marker.expect("candidate marker").compaction_seq, compaction);
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // The candidate passes preflight, then its marker read fails. The previous
    // validated cut and its (absent) marker replace it; nothing newer is used.
    reads.store(0, Ordering::SeqCst);
    before_fault.store(1, Ordering::SeqCst);
    let (source, marker) = refresh(Ok(candidate), Some(&previous), compaction)
        .await
        .expect("marker failure with a previous cut must fall back, not fail");
    assert_eq!(upper(&source), 2, "fallback keeps the previous cut");
    assert!(marker.is_none(), "previous cut has no compaction marker");
    assert!(reads.load(Ordering::SeqCst) >= 2);
}

#[tokio::test]
async fn runtime_notes_guarded_empty_projection_fallback_has_complete_encoded_unit_nats() {
    use crate::{
        sse_output::{self, OutputBudget},
        transcript_snapshot::{
            tests::runtime_units::{assert_closes, assert_unit, decode_chunks, open_guard},
            HistorySnapshot, SnapshotFeatures,
        },
    };
    use http_body_util::BodyExt;
    let fixture = Fixture::new().await;
    fixture
        .message("user", "runtime-note-v1-hidden-by-failure", "future note")
        .await;
    let source = fixture.source(&fixture.js).await;
    let read = LocalObserver::from_replay(
        source.projection().replay().clone(),
        Default::default(),
        false,
        None,
        Some(anyhow::anyhow!("injected projection error")),
    )
    .await
    .unwrap();
    assert!(
        read.source().is_err(),
        "must exercise empty fallback, not normal source"
    );
    let features = SnapshotFeatures::WITH_RUNTIME_NOTES;
    let run = Run {
        config: fixture.config.clone(),
        key: fixture.key.clone(),
        run_id: "run".into(),
        thread_id: "thread".into(),
        features,
    };
    let guard = Arc::new(Mutex::new(open_guard()));
    let delivered_guard = guard.clone();
    let output = sse_output::produce(
        OutputBudget {
            chunk_bytes: 7,
            queue_slots: 2,
        },
        move |writer| async move { hydrate(&writer, &read, &run, Some(delivered_guard), false).await },
    );
    let output = crate::serve_shutdown::close_output_on_shutdown(
        output,
        guard.clone(),
        Default::default(),
        "thread",
        "run",
    );
    let response = sse_output::response(output, "thread", ()).unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let events = decode_chunks(&bytes);
    assert_closes(&events);
    let end = events
        .iter()
        .position(|event| event["name"] == "history_runtime_notes")
        .unwrap();
    assert_unit(&events[..=end], &HistorySnapshot::default(), features);
    assert!(events[end + 1..]
        .iter()
        .any(|event| event["name"] == "session_history_warning"));
    assert!(guard.lock().unwrap().finalize_open_lifecycles().is_empty());
}
