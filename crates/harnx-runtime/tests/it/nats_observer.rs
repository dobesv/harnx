//! Required real-broker observer cut/cursor tests. No capability skips.
//!
//! These run on legacy-layout sessions, one stream per session: they map that
//! stream's API subjects, delete and purge it, and count its sequences. The
//! cohort cases are in `cohort`.

mod attach;
mod cohort;

use crate::common::{self, NatsServerHandle};
use anyhow::{Context, Result};
use futures_util::StreamExt;
use harnx_core::{
    event::{AgentEvent, NoticeEvent},
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_event_sink::{events_subject, AdvisoryEnvelope, SessionObserver},
    nats_session_log::{
        stream_name_for_session, DurableObserver, NatsSessionLog, ObserverCursor,
        ObserverIdentityLost, SCAN_RECORD_LIMIT,
    },
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    session_log_layout::SessionLogLayout,
};
use std::time::Duration;

/// How long a test waits for a read it intercepts before it fails.
const INTERCEPT_BUDGET: Duration = Duration::from_secs(30);

async fn next_request(sub: &mut async_nats::Subscriber, what: &str) -> Result<async_nats::Message> {
    tokio::time::timeout(INTERCEPT_BUDGET, sub.next())
        .await
        .with_context(|| format!("timed out waiting for the {what}"))?
        .with_context(|| format!("missing {what}"))
}

struct Fixture {
    _server: NatsServerHandle,
    client: async_nats::Client,
    js: async_nats::jetstream::Context,
    store: SessionMetadataStore,
    metadata: SessionMetadata,
    log: NatsSessionLog,
}

impl Fixture {
    /// With `intercept`, a read's request to open its consumer on the
    /// session's stream goes to `observer.read.>` instead of the broker, and
    /// [`Self::forward`] passes it on.
    async fn new(intercept: bool) -> Result<Self> {
        let metadata = Self::metadata();
        let api = format!(
            "$JS.API.CONSUMER.CREATE.{}",
            stream_name_for_session(&metadata.storage_key())
        );
        let config = format!(
            "mappings: {{ \"{api}.>\": \"observer.read.>\", \"observer.passthrough.>\": \"{api}.>\" }}"
        );
        Self::configured(intercept.then_some(config)).await
    }

    fn metadata() -> SessionMetadata {
        SessionMetadata::new(
            "observer",
            SessionInitializer::named("agent", Default::default())
                .with_log_layout(SessionLogLayout::Legacy)
                .expect("choosing a layout cannot fail"),
        )
    }

    async fn configured(config: Option<String>) -> Result<Self> {
        harnx_core::require_nextest();
        let metadata = Self::metadata();
        let server = if let Some(config) = config {
            common::spawn_configured_nats_server(&config).await?
        } else {
            common::spawn_nats_server().await?
        }
        .context("required real nats-server unavailable")?;
        let client = async_nats::connect(server.url()).await?;
        let js = async_nats::jetstream::new(client.clone());
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        store.create(&metadata).await?;
        let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
        Ok(Self {
            _server: server,
            client,
            js,
            store,
            metadata,
            log,
        })
    }

    fn reader(&self) -> DurableObserver {
        DurableObserver::new(
            self.log.clone(),
            self.store.clone(),
            self.metadata.created_at,
        )
    }

    async fn append(&self, text: &str) -> Result<u64> {
        self.log
            .append_event_async(&SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: MessageContent::Text(text.into()),
                timestamp: None,
                fence_token: None,
            })
            .await
    }

    async fn stream(&self) -> Result<async_nats::jetstream::stream::Stream> {
        Ok(self
            .js
            .get_stream(stream_name_for_session(&self.metadata.storage_key()))
            .await?)
    }

    async fn intercepted(&self) -> Result<async_nats::Subscriber> {
        let sub = self.client.subscribe("observer.read.>").await?;
        self.client.flush().await?;
        self.js.query_account().await?;
        Ok(sub)
    }

    async fn forward(&self, message: async_nats::Message) -> Result<()> {
        let consumer = message
            .subject
            .strip_prefix("observer.read.")
            .context("an intercepted read")?;
        let reply = self
            .client
            .request(format!("observer.passthrough.{consumer}"), message.payload)
            .await?;
        self.client
            .publish(
                message.reply.context("raw request reply missing")?,
                reply.payload,
            )
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn nats_observer_fixed_cut_and_later_tail_current_thread() -> Result<()> {
    fixed_cut_and_tail().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observer_fixed_cut_and_later_tail_multi_thread() -> Result<()> {
    fixed_cut_and_tail().await
}

async fn fixed_cut_and_tail() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    fixture.append("first").await?;
    let mut observer = SessionObserver::attach(
        fixture.js.clone(),
        &fixture.metadata.storage_key(),
        fixture.store.clone(),
        fixture.metadata.created_at,
    )
    .await?;
    let initial = observer.cut().clone();
    assert_eq!(initial.upper_sequence(), 1);
    let second = fixture.append("commit without advisory").await?;
    let mut cursor = ObserverCursor::default();
    assert_eq!(cursor.read_next(&initial).await?.entries.len(), 1);
    assert_eq!(cursor.scanned_through(), 1);
    let later = observer.capture_cut().await?;
    assert_eq!(later.upper_sequence(), second);
    assert_eq!(initial.upper_sequence(), 1, "initial cut is immutable");
    assert_eq!(cursor.read_next(&later).await?.entries[0].0, second);
    assert_eq!(cursor.last_read_sequence(), second);
    for text in ["equal one", "equal two"] {
        let envelope = AdvisoryEnvelope::new(1, AgentEvent::Notice(NoticeEvent::Info(text.into())));
        fixture
            .client
            .publish(
                events_subject(&fixture.metadata.storage_key()),
                envelope.to_bytes()?.into(),
            )
            .await?;
    }
    fixture.client.flush().await?;
    for _ in 0..2 {
        let envelope = tokio::time::timeout(Duration::from_secs(30), observer.next())
            .await??
            .context("observer closed")?;
        assert!(
            observer.should_render(&envelope),
            "discovery must not advance delivery fence; equality stays eligible"
        );
    }
    Ok(())
}

#[tokio::test]
async fn nats_observer_holes_purge_and_distinct_scanned_record_positions() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    for _ in 0..3 {
        fixture.append("retained").await?;
    }
    let mut reader = fixture.reader();
    let stream = fixture.stream().await?;
    stream.delete_message(3).await?;
    let cut = reader.capture_cut().await?;
    assert_eq!((cut.upper_sequence(), cut.retained_tail()), (3, 2));
    let mut cursor = ObserverCursor::default();
    let window = cursor.read_next(&cut).await?;
    assert_eq!(window.entries.len(), 2);
    assert!(window.scanned_bytes() > 0);
    assert_eq!(
        (cursor.scanned_through(), cursor.last_read_sequence()),
        (3, 2)
    );
    assert!(cursor.read_next(&cut).await?.entries.is_empty());
    assert!(
        cut.read_entry(3).await.is_err(),
        "referenced holes invalidate projection"
    );
    stream.purge().await?;
    let purged = reader.capture_cut().await?;
    assert_eq!((purged.upper_sequence(), purged.retained_tail()), (3, 0));
    let mut empty = ObserverCursor::default();
    assert!(empty.read_next(&purged).await?.entries.is_empty());
    assert_eq!(empty.scanned_through(), 3);
    assert_eq!(empty.last_read_sequence(), 0);
    fixture.append("after purge").await?;
    let next = reader.capture_cut().await?;
    assert_eq!(empty.read_next(&next).await?.entries[0].0, 4);
    Ok(())
}

/// A page reads entries, not sequences, so holes cost it nothing: one page
/// steps over more holes than a page holds entries.
#[tokio::test]
async fn nats_observer_steps_over_all_holes_in_one_page() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    for _ in 0..=SCAN_RECORD_LIMIT {
        fixture.append("will expire").await?;
    }
    fixture.stream().await?.purge().await?;
    let cut = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::default();
    let page = cursor.read_next(&cut).await?;
    assert!(page.entries.is_empty());
    assert!(!page.capped);
    assert_eq!(cursor.scanned_through(), SCAN_RECORD_LIMIT as u64 + 1);
    Ok(())
}

#[tokio::test]
async fn nats_observer_empty_stream_adoption_and_known_disappearance() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    let mut reader = fixture.reader();
    let absent = reader.capture_cut().await?;
    assert_eq!(absent.upper_sequence(), 0);
    assert!(absent.identity().log.is_none());
    fixture.append("first generation").await?;
    let adopted = reader.capture_cut().await?;
    assert!(adopted.identity().log.is_some());
    assert!(absent.read_window(0).await?.entries.is_empty());
    fixture
        .js
        .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
        .await?;
    assert!(reader.capture_cut().await.is_err());
    assert!(adopted.read_window(0).await.is_err());
    Ok(())
}

#[tokio::test]
async fn nats_observer_rejects_same_sequence_stream_recreation() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    fixture.append("old").await?;
    let mut reader = fixture.reader();
    let old = reader.capture_cut().await?;
    fixture
        .js
        .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
        .await?;
    assert_eq!(fixture.append("replacement").await?, 1);
    assert!(reader.capture_cut().await.is_err());
    assert!(old.read_entry(1).await.is_err());
    let replacement = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::after_cut(&old);
    assert!(
        cursor.read_next(&replacement).await.is_err(),
        "cursor cannot cross broker generations"
    );
    Ok(())
}

/// A scan's pages are checked after they are read, so a session deleted
/// before the first page is found by the read itself. It still reads as
/// missing, not as a changed stream: a never-attached reader recovers from
/// the first and retires on the second.
#[tokio::test]
async fn nats_observer_page_after_session_deletion_reads_as_missing() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    fixture.append("deleted with its session").await?;
    let cut = fixture.reader().capture_cut().await?;
    fixture
        .store
        .purge_session_prefix(&fixture.metadata.storage_key())
        .await?;
    fixture
        .js
        .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
        .await?;

    let error = ObserverCursor::default()
        .read_next(&cut)
        .await
        .expect_err("the session is gone");
    assert!(
        matches!(
            error.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::SessionMissing)
        ),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn nats_observer_metadata_change_rejects_reads_and_first_adoption() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    let mut reader = fixture.reader();
    let old = reader.capture_cut().await?;
    // Replacing the metadata document's creation identity simulates delete /
    // recreate while retaining the same storage key and physical sequence.
    let mut changed = fixture.metadata.clone();
    changed.created_at += chrono::Duration::seconds(1);
    fixture
        .store
        .kv_store()
        .put(
            harnx_runtime::nats_session_metadata::metadata_key(&fixture.metadata.storage_key()),
            serde_json::to_vec(&changed)?.into(),
        )
        .await?;
    fixture.append("new identity").await?;
    assert!(reader.capture_cut().await.is_err());
    assert!(old.validate().await.is_err());
    Ok(())
}

#[tokio::test]
async fn nats_observer_read_error_and_cancel_do_not_advance_or_spawn_work() -> Result<()> {
    let fixture = Fixture::new(true).await?;
    fixture.append("one").await?;
    let mut sub = fixture.intercepted().await?;
    let cut = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::default();
    let initial = cursor.clone();
    let respond = async {
        let request = next_request(&mut sub, "intercepted fetch").await?;
        fixture
            .client
            .publish(
                request.reply.context("missing reply")?,
                r#"{"error":{"code":503,"err_code":10008,"description":"injected read failure"}}"#
                    .into(),
            )
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    let (read, reply) = tokio::join!(cursor.read_next(&cut), respond);
    reply?;
    assert!(read.is_err(), "read failures are not confirmed holes");
    assert_eq!(cursor, initial);
    {
        let read = cursor.read_next(&cut);
        tokio::pin!(read);
        tokio::select! {
            _ = &mut read => anyhow::bail!("read completed before intercepted reply"),
            request = next_request(&mut sub, "request the cancelled read starts") => { request?; }
        }
        // Drop the pending future with its staged page. No spawned producer can
        // continue reading after the caller disconnects/cancels.
    }
    assert_eq!(cursor, initial);
    assert!(tokio::time::timeout(Duration::from_millis(100), sub.next())
        .await
        .is_err());
    let (read, reply) = tokio::join!(cursor.read_next(&cut), async {
        fixture
            .forward(next_request(&mut sub, "retry request").await?)
            .await
    });
    reply?;
    assert_eq!(read?.entries.len(), 1);
    assert_eq!(cursor.scanned_through(), 1);
    Ok(())
}

#[tokio::test]
async fn nats_observer_recreation_during_fetch_rejects_staged_batch() -> Result<()> {
    let fixture = Fixture::new(true).await?;
    fixture.append("old payload").await?;
    let mut sub = fixture.intercepted().await?;
    let cut = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::default();
    let (read, swapped) = tokio::join!(cursor.read_next(&cut), async {
        let request = next_request(&mut sub, "intercepted request").await?;
        fixture
            .js
            .delete_stream(stream_name_for_session(&fixture.metadata.storage_key()))
            .await?;
        assert_eq!(fixture.append("new payload at same sequence").await?, 1);
        fixture.forward(request).await
    });
    swapped?;
    assert!(
        read.is_err(),
        "replacement payload must not escape post-read validation"
    );
    assert_eq!(cursor, ObserverCursor::default());
    Ok(())
}

#[tokio::test]
async fn nats_observer_decode_error_discards_partial_page_and_retry_keeps_holes() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    fixture.append("valid first row").await?;
    fixture
        .js
        .publish(
            harnx_runtime::nats_session_log::subject_for_session(&fixture.metadata.storage_key()),
            "invalid: [yaml".into(),
        )
        .await?
        .await?;
    let cut = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::default();
    assert!(cursor.read_next(&cut).await.is_err());
    assert_eq!(
        cursor,
        ObserverCursor::default(),
        "partial success must not advance either cursor"
    );
    fixture.stream().await?.delete_message(2).await?;
    let page = cursor.read_next(&cut).await?;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(
        (cursor.scanned_through(), cursor.last_read_sequence()),
        (2, 1)
    );
    Ok(())
}

#[tokio::test]
async fn nats_observer_byte_accounting_allows_one_largest_record_not_full_history() -> Result<()> {
    use harnx_runtime::nats_session_log::{serialize_entry, SCAN_BYTE_LIMIT};
    let fixture = Fixture::configured(Some("max_payload: 16777216\n".into())).await?;
    let body = "x".repeat(SCAN_BYTE_LIMIT + 1024);
    fixture.append(&body).await?;
    fixture.append("next page").await?;
    let cut = fixture.reader().capture_cut().await?;
    let mut cursor = ObserverCursor::default();
    let page = cursor.read_next(&cut).await?;
    assert!(page.capped);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(
        page.scanned_bytes(),
        serialize_entry(&page.entries[0].1)?.len()
    );
    assert!(
        page.scanned_bytes() > SCAN_BYTE_LIMIT,
        "one oversized record cannot wait for impossible credit"
    );
    drop(page);
    let page = cursor.read_next(&cut).await?;
    assert_eq!(page.entries.len(), 1);
    assert!(page.scanned_bytes() < 1024);
    assert!(!page.capped);
    assert_eq!(cursor.scanned_through(), 2);
    Ok(())
}

#[tokio::test]
async fn nats_observer_subscribes_before_cut_and_catches_append_during_attachment() -> Result<()> {
    let metadata = Fixture::metadata();
    let name = stream_name_for_session(&metadata.storage_key());
    let api = format!("$JS.API.STREAM.INFO.{name}");
    let config = format!(
        "mappings: {{ \"{api}\": \"observer.info\", \"observer.info.passthrough\": \"{api}\" }}"
    );
    let fixture = Fixture::configured(Some(config)).await?;
    let subject = harnx_runtime::nats_session_log::subject_for_session(&metadata.storage_key());
    fixture
        .js
        .create_stream(async_nats::jetstream::stream::Config {
            name,
            subjects: vec![subject.clone()],
            ..Default::default()
        })
        .await?;
    let payload = harnx_runtime::nats_session_log::serialize_entry(&SessionLogEntry::Clear)?;
    fixture
        .js
        .publish(subject.clone(), payload.clone().into())
        .await?
        .await?;
    let mut requests = fixture.client.subscribe("observer.info").await?;
    fixture.client.flush().await?;
    fixture.js.query_account().await?;
    // An independent responder owns the INFO gate. Keep forwarding after the
    // first request; only that first request commits a row and advisory before
    // allowing attachment's cut discovery to proceed.
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let fixture_ref = &fixture;
    let serve = async move {
        tokio::pin!(stopped);
        let mut first = true;
        loop {
            let request = tokio::select! {
                _ = &mut stopped => break,
                request = requests.next() => request.context("INFO gate closed")?,
            };
            if first {
                first = false;
                assert_eq!(
                    fixture_ref
                        .js
                        .publish(subject.clone(), payload.clone().into())
                        .await?
                        .await?
                        .sequence,
                    2
                );
                let envelope = AdvisoryEnvelope::new(
                    2,
                    AgentEvent::Notice(NoticeEvent::Info("during attach".into())),
                );
                fixture_ref
                    .client
                    .publish(
                        events_subject(&metadata.storage_key()),
                        envelope.to_bytes()?.into(),
                    )
                    .await?;
            }
            let response = fixture_ref
                .client
                .request("observer.info.passthrough", request.payload)
                .await?;
            fixture_ref
                .client
                .publish(
                    request.reply.context("missing INFO reply")?,
                    response.payload,
                )
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let attach_and_consume = async {
        let mut observer = SessionObserver::attach(
            fixture.js.clone(),
            &fixture.metadata.storage_key(),
            fixture.store.clone(),
            fixture.metadata.created_at,
        )
        .await?;
        let initial = observer.cut().clone();
        assert_eq!(initial.upper_sequence(), 2);
        let mut cursor = ObserverCursor::default();
        let page = cursor.read_next(&initial).await?;
        assert_eq!(
            page.entries.iter().map(|entry| entry.0).collect::<Vec<_>>(),
            [1, 2]
        );
        let envelope = observer
            .next()
            .await?
            .context("attach lost buffered advisory")?;
        assert!(observer.should_render(&envelope));
        assert_eq!(envelope.after_seq, 2);
        assert!(cursor
            .read_next(&observer.capture_cut().await?)
            .await?
            .entries
            .is_empty());
        let _ = stop.send(());
        Ok::<_, anyhow::Error>(())
    };
    let (result, served) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(attach_and_consume, serve)
    })
    .await?;
    result?;
    served?;
    Ok(())
}
