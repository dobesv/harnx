//! The observer path on cohort-layout sessions, against a real broker. A
//! cohort session's entries live under its own prefix of a shared stream, so
//! cuts are bounded by entry numbers and pinned to the location and
//! incarnation the metadata record names, never to the shared stream's
//! sequences.

use super::*;
use harnx_runtime::{
    nats_session_log::{ObservedLog, ObserverCut, ObserverIdentityLost},
    nats_session_metadata::{metadata_key, session_log_location, SESSION_LOG_NAMESPACE},
    session_log_layout::{CohortLocation, SessionLogLayout},
};

const AGENT: &str = "agent";

struct Cohort {
    server: NatsServerHandle,
    client: async_nats::Client,
    js: async_nats::jetstream::Context,
    store: SessionMetadataStore,
    metadata: SessionMetadata,
    location: CohortLocation,
    log: NatsSessionLog,
}

fn cohort_metadata(created_at: Option<chrono::DateTime<chrono::Utc>>) -> Result<SessionMetadata> {
    let mut metadata = SessionMetadata::new(
        uuid::Uuid::new_v4().to_string(),
        SessionInitializer::named(AGENT, Default::default())
            .with_log_layout(SessionLogLayout::Cohort)?,
    );
    if let Some(created_at) = created_at {
        // Two sessions created at one instant share a cohort stream, even
        // when the test runs across midnight. The location is minted from
        // the creation time, so mint it again.
        metadata.created_at = created_at;
        let location = CohortLocation::mint(Some(AGENT), &metadata.storage_key(), created_at)?;
        metadata.extensions.insert(
            SESSION_LOG_NAMESPACE.into(),
            serde_json::to_value(location)?,
        );
    }
    Ok(metadata)
}

impl Cohort {
    /// The location a session created again gets: the same stream and
    /// session token under a new incarnation.
    fn restarted(&self) -> Result<CohortLocation> {
        let restarted = CohortLocation::mint(
            Some(AGENT),
            &self.metadata.storage_key(),
            self.metadata.created_at,
        )?;
        assert_eq!(restarted.stream, self.location.stream);
        assert_ne!(restarted.prefix, self.location.prefix);
        Ok(restarted)
    }

    async fn new() -> Result<Self> {
        Self::configured(cohort_metadata(None)?, None).await
    }

    /// A broker that routes the cohort stream's MSG.GET requests to
    /// `observer.get`, so a test can hold, fail or forward each read.
    async fn intercepted() -> Result<Self> {
        let metadata = cohort_metadata(None)?;
        let location = session_log_location(&metadata)?.context("cohort record")?;
        let api = format!("$JS.API.STREAM.MSG.GET.{}", location.stream);
        let config = format!(
            "mappings: {{ \"{api}\": \"observer.get\", \"observer.passthrough\": \"{api}\" }}"
        );
        Self::configured(metadata, Some(config)).await
    }

    async fn configured(metadata: SessionMetadata, config: Option<String>) -> Result<Self> {
        harnx_core::require_nextest();
        let location = session_log_location(&metadata)?.context("cohort record")?;
        let server = match config {
            Some(config) => common::spawn_configured_nats_server(&config).await?,
            None => common::spawn_nats_server().await?,
        }
        .context("required real nats-server unavailable")?;
        let client = async_nats::connect(server.url()).await?;
        let js = async_nats::jetstream::new(client.clone());
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        store.create(&metadata).await?;
        let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
        Ok(Self {
            server,
            client,
            js,
            store,
            metadata,
            location,
            log,
        })
    }

    /// Another session of the same agent, created at the same instant, so its
    /// entries share this session's cohort stream.
    async fn neighbour(&self) -> Result<NatsSessionLog> {
        let metadata = cohort_metadata(Some(self.metadata.created_at))?;
        let location = session_log_location(&metadata)?.context("cohort record")?;
        assert_eq!(location.stream, self.location.stream);
        assert_ne!(location.prefix, self.location.prefix);
        self.store.create(&metadata).await?;
        Ok(NatsSessionLog::new_with_replicas(
            self.js.clone(),
            metadata.storage_key(),
            1,
        ))
    }

    fn reader(&self) -> DurableObserver {
        DurableObserver::new(
            self.log.clone(),
            self.store.clone(),
            self.metadata.created_at,
        )
    }

    async fn attach(&self) -> Result<SessionObserver> {
        SessionObserver::attach(
            self.js.clone(),
            &self.metadata.storage_key(),
            self.store.clone(),
            self.metadata.created_at,
        )
        .await
    }

    async fn append(&self, text: &str) -> Result<u64> {
        append(&self.log, text).await
    }

    /// Overwrite the record's stored location, as a writer moving or
    /// closing the log would.
    async fn put_location(&self, location: &CohortLocation) -> Result<()> {
        let mut changed = self.metadata.clone();
        changed.extensions.insert(
            SESSION_LOG_NAMESPACE.into(),
            serde_json::to_value(location)?,
        );
        self.store
            .kv_store()
            .put(
                metadata_key(&self.metadata.storage_key()),
                serde_json::to_vec(&changed)?.into(),
            )
            .await?;
        Ok(())
    }

    async fn advise(&self, after_seq: u64, text: &str) -> Result<()> {
        let envelope = AdvisoryEnvelope::new(
            after_seq,
            AgentEvent::Notice(NoticeEvent::Info(text.into())),
        );
        self.client
            .publish(
                events_subject(&self.metadata.storage_key()),
                envelope.to_bytes()?.into(),
            )
            .await?;
        self.client.flush().await?;
        Ok(())
    }

    /// Store entry `number` under this session's prefix as another
    /// incarnation's writer would, bypassing this process's writer.
    async fn publish_foreign(&self, number: u64) -> Result<()> {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(
            async_nats::header::NATS_MESSAGE_ID,
            format!("{}:another:foreign-{number}", self.metadata.storage_key()).as_str(),
        );
        self.js
            .publish_with_headers(
                self.location.entry_subject(number),
                headers,
                harnx_runtime::nats_session_log::serialize_entry(&SessionLogEntry::Clear)?.into(),
            )
            .await?
            .await?;
        Ok(())
    }

    async fn gate(&self) -> Result<async_nats::Subscriber> {
        let sub = self.client.subscribe("observer.get").await?;
        self.client.flush().await?;
        self.js.query_account().await?;
        Ok(sub)
    }

    /// Append while forwarding every gated read the append makes: a cohort
    /// append reads the prefix's tail.
    async fn append_gated(&self, gate: &mut async_nats::Subscriber, text: &str) -> Result<u64> {
        let append = append(&self.log, text);
        tokio::pin!(append);
        loop {
            tokio::select! {
                appended = &mut append => return appended,
                request = gate.next() => self.forward(request.context("gate closed")?).await?,
            }
        }
    }

    async fn forward(&self, message: async_nats::Message) -> Result<()> {
        let reply = self
            .client
            .request("observer.passthrough", message.payload)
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

async fn append(log: &NatsSessionLog, text: &str) -> Result<u64> {
    log.append_event_async(&SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    })
    .await
}

fn texts(window: &harnx_runtime::nats_session_log::LogWindow) -> Vec<(u64, String)> {
    window
        .entries
        .iter()
        .map(|(number, entry)| match entry {
            SessionLogEntry::Message { content, .. } => (*number, content.to_text()),
            other => panic!("unexpected entry {other:?}"),
        })
        .collect()
}

fn identity_lost(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<ObserverIdentityLost>())
}

#[tokio::test]
async fn nats_observer_cohort_attach_and_follow_current_thread() -> Result<()> {
    attach_and_follow().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observer_cohort_attach_and_follow_multi_thread() -> Result<()> {
    attach_and_follow().await
}

/// Attach pins the record's location and bounds its cut by entry numbers;
/// later entries, including ones interleaved with a neighbour's in the same
/// stream, are discovered by later cuts, and advisories stay renderable.
async fn attach_and_follow() -> Result<()> {
    let fixture = Cohort::new().await?;
    let neighbour = fixture.neighbour().await?;
    append(&neighbour, "neighbour one").await?;
    fixture.append("first").await?;
    append(&neighbour, "neighbour two").await?;
    let mut observer = fixture.attach().await?;
    let initial = observer.cut().clone();
    assert_eq!(
        initial.upper_sequence(),
        1,
        "entry numbers, not stream sequences"
    );
    assert_eq!(initial.retained_tail(), 1);
    assert_eq!(
        initial.identity().log,
        Some(ObservedLog::Cohort {
            stream: fixture.location.stream.clone(),
            prefix: fixture.location.prefix.clone(),
            incarnation: fixture.location.incarnation.clone(),
        })
    );
    assert!(
        fixture
            .js
            .get_stream(stream_name_for_session(&fixture.metadata.storage_key()))
            .await
            .is_err(),
        "observing a cohort session never creates a stream of its own"
    );

    let second = fixture.append("second").await?;
    append(&neighbour, "neighbour three").await?;
    assert_eq!(second, 2);
    let mut cursor = ObserverCursor::default();
    assert_eq!(
        texts(&cursor.read_next(&initial).await?),
        [(1, "first".to_string())]
    );
    assert_eq!(cursor.scanned_through(), 1);
    assert!(cursor.read_next(&initial).await?.entries.is_empty());

    fixture.advise(2, "after second").await?;
    let envelope = tokio::time::timeout(Duration::from_secs(30), observer.next())
        .await??
        .context("observer closed")?;
    assert!(observer.should_render(&envelope));
    assert_eq!(envelope.after_seq, 2);

    let later = observer.capture_cut().await?;
    assert_eq!(later.upper_sequence(), 2);
    assert_eq!(initial.upper_sequence(), 1, "initial cut is immutable");
    assert_eq!(
        texts(&cursor.read_next(&later).await?),
        [(2, "second".to_string())]
    );
    assert_eq!(
        (cursor.scanned_through(), cursor.last_read_sequence()),
        (2, 2)
    );
    assert!(matches!(
        later.read_entry(1).await?,
        SessionLogEntry::Message { .. }
    ));
    assert!(later.read_entry(3).await.is_err(), "outside the cut");
    Ok(())
}

/// A cohort session with no entries yet, in a stream no session has created,
/// attaches with an empty cut that still pins its location; the first entry
/// shows up in a later cut.
#[tokio::test]
async fn nats_observer_cohort_empty_session_attaches_and_follows_first_entry() -> Result<()> {
    let fixture = Cohort::new().await?;
    assert!(fixture
        .js
        .get_stream(&fixture.location.stream)
        .await
        .is_err());
    let mut observer = fixture.attach().await?;
    let empty = observer.cut().clone();
    assert_eq!((empty.upper_sequence(), empty.retained_tail()), (0, 0));
    assert!(matches!(
        empty.identity().log,
        Some(ObservedLog::Cohort { .. })
    ));
    let mut cursor = ObserverCursor::after_cut(&empty);
    assert!(cursor.read_next(&empty).await?.entries.is_empty());

    fixture.append("first").await?;
    fixture.advise(1, "first committed").await?;
    let envelope = tokio::time::timeout(Duration::from_secs(30), observer.next())
        .await??
        .context("observer closed")?;
    assert!(observer.should_render(&envelope));
    let next = observer.capture_cut().await?;
    assert_eq!(next.upper_sequence(), 1);
    assert_eq!(
        texts(&cursor.read_next(&next).await?),
        [(1, "first".to_string())]
    );
    assert!(
        empty.read_window(0).await?.entries.is_empty(),
        "cut stays empty"
    );
    Ok(())
}

/// Pages stop at the record cap however many entries the cut covers, and
/// the cursor resumes exactly after the last entry read, skipping a
/// neighbour's entries in between.
#[tokio::test]
async fn nats_observer_cohort_pages_are_capped_and_resume_exactly() -> Result<()> {
    let fixture = Cohort::new().await?;
    let neighbour = fixture.neighbour().await?;
    let total = SCAN_RECORD_LIMIT as u64 + 3;
    for number in 1..=total {
        fixture.append(&format!("entry {number}")).await?;
        if number % 100 == 0 {
            append(&neighbour, "neighbour").await?;
        }
    }
    let cut = fixture.reader().capture_cut().await?;
    assert_eq!(cut.upper_sequence(), total);
    let mut cursor = ObserverCursor::default();
    let page = cursor.read_next(&cut).await?;
    assert!(page.capped);
    assert_eq!(page.entries.len(), SCAN_RECORD_LIMIT);
    assert_eq!(page.entries[0].0, 1);
    assert_eq!(cursor.scanned_through(), SCAN_RECORD_LIMIT as u64);
    drop(page);
    let page = cursor.read_next(&cut).await?;
    assert!(!page.capped);
    assert_eq!(
        texts(&page),
        (SCAN_RECORD_LIMIT as u64 + 1..=total)
            .map(|number| (number, format!("entry {number}")))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        (cursor.scanned_through(), cursor.last_read_sequence()),
        (total, total)
    );
    Ok(())
}

/// An entry that does not decode fails the page it is on: the entries read
/// before it on that page are discarded and the cursor does not move, so
/// the next read meets the same entry again rather than skipping it. A
/// cohort stream refuses deleting the entry, so unlike on a stream of the
/// session's own, the log can't be repaired under the cursor.
#[tokio::test]
async fn cohort_decode_error_discards_partial_page_and_does_not_advance() -> Result<()> {
    let fixture = Cohort::new().await?;
    fixture.append("valid first row").await?;
    fixture
        .js
        .publish(fixture.location.entry_subject(2), "invalid: [yaml".into())
        .await?
        .await?;
    let cut = fixture.reader().capture_cut().await?;
    assert_eq!(cut.upper_sequence(), 2);
    let mut cursor = ObserverCursor::default();
    for attempt in 1..=2 {
        assert!(cursor.read_next(&cut).await.is_err(), "read {attempt}");
        assert_eq!(
            cursor,
            ObserverCursor::default(),
            "read {attempt}: partial success must not advance either cursor"
        );
    }
    Ok(())
}

/// One record larger than the scan's byte budget is still read, alone on
/// its page, rather than waiting for credit it can never get; the next page
/// resumes after it.
#[tokio::test]
async fn cohort_byte_accounting_allows_one_largest_record_not_full_history() -> Result<()> {
    use harnx_runtime::nats_session_log::{serialize_entry, SCAN_BYTE_LIMIT};
    let fixture = Cohort::configured(
        cohort_metadata(None)?,
        Some("max_payload: 16777216\n".into()),
    )
    .await?;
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
    assert_eq!(texts(&page), [(2, "next page".to_string())]);
    assert!(page.scanned_bytes() < 1024);
    assert!(!page.capped);
    assert_eq!(cursor.scanned_through(), 2);
    Ok(())
}

/// A record naming another incarnation (the session created again, under the
/// prefix that incarnation gets) or a closed location (the transcript
/// deleted) invalidates every cut and read of the pinned one; the cursor
/// cannot cross into it.
#[tokio::test]
async fn nats_observer_cohort_rejects_incarnation_change_and_closed_location() -> Result<()> {
    let fixture = Cohort::new().await?;
    fixture.append("old").await?;
    let mut reader = fixture.reader();
    let old = reader.capture_cut().await?;

    // A session created again keeps its stream and gets a new incarnation,
    // which is the last token of its prefix.
    let restarted = fixture.restarted()?;
    fixture.put_location(&restarted).await?;
    for error in [
        reader.capture_cut().await.err(),
        old.read_window(0).await.err(),
        old.read_entry(1).await.err(),
        old.validate().await.err(),
        reader.clone().refresh_identity().await.err(),
    ] {
        let error = error.context("read crossed into another incarnation")?;
        assert!(identity_lost(&error), "{error:#}");
    }
    // Deleting the session purges the old incarnation's entries.
    fixture
        .js
        .get_stream(&fixture.location.stream)
        .await?
        .purge()
        .filter(fixture.location.entries_filter())
        .await?;
    let replacement = fixture.reader().capture_cut().await?;
    assert_eq!(replacement.upper_sequence(), 0);
    let mut cursor = ObserverCursor::after_cut(&old);
    assert!(
        cursor.read_next(&replacement).await.is_err(),
        "cursor cannot cross incarnations"
    );

    let mut closed = fixture.location.clone();
    closed.closed = true;
    fixture.put_location(&closed).await?;
    let error = match fixture.reader().capture_cut().await {
        Ok(_) => anyhow::bail!("observer captured a deleted transcript"),
        Err(error) => error,
    };
    assert!(identity_lost(&error), "{error:#}");
    Ok(())
}

/// An advisory that arrives after the record names another incarnation, or
/// closes the location, is not handed to the follower: `next` fails with the
/// stream's identity lost and keeps the advisory, which it delivers once the
/// record names the pinned location again.
#[tokio::test]
async fn nats_observer_cohort_next_rejects_incarnation_change_and_closed_location() -> Result<()> {
    let fixture = Cohort::new().await?;
    fixture.append("one").await?;
    let mut observer = fixture.attach().await?;
    async fn next(observer: &mut SessionObserver) -> Result<Result<Option<AdvisoryEnvelope>>> {
        Ok(tokio::time::timeout(Duration::from_secs(30), observer.next()).await?)
    }
    fixture.advise(1, "before").await?;
    let envelope = next(&mut observer).await??.context("observer closed")?;
    assert_eq!(envelope.after_seq, 1);

    let restarted = fixture.restarted()?;
    let mut closed = fixture.location.clone();
    closed.closed = true;
    for (changed, when) in [(restarted, "restarted"), (closed, "closed")] {
        fixture.put_location(&changed).await?;
        fixture.advise(1, when).await?;
        let error = match next(&mut observer).await? {
            Ok(envelope) => anyhow::bail!("{when}: delivered {envelope:?}"),
            Err(error) => error,
        };
        assert!(stream_changed(&error), "{when}: {error:#}");
        fixture.put_location(&fixture.location).await?;
        let envelope = next(&mut observer).await??.context("observer closed")?;
        assert!(
            matches!(
                &envelope.event,
                AgentEvent::Notice(NoticeEvent::Info(text)) if text == when
            ),
            "{when}: the held advisory comes next, got {envelope:?}"
        );
    }
    Ok(())
}

/// Deleting a cohort session closes its record's location, purges its prefix
/// and then purges the record. A cut captured before the deletion loses its
/// identity at the close and stays lost once the record is gone: a read never
/// answers with an empty log as if the session were still there.
#[tokio::test]
async fn nats_observer_cohort_loses_identity_when_the_session_is_deleted() -> Result<()> {
    let fixture = Cohort::new().await?;
    fixture.append("one").await?;
    let mut reader = fixture.reader();
    let cut = reader.capture_cut().await?;
    assert_eq!(cut.upper_sequence(), 1);

    async fn assert_identity_lost(
        reader: &DurableObserver,
        cut: &ObserverCut,
        when: &str,
    ) -> Result<()> {
        let errors = [
            ("capture_cut", reader.clone().capture_cut().await.err()),
            ("read_window", cut.read_window(0).await.err()),
            ("read_entry", cut.read_entry(1).await.err()),
            ("validate", cut.validate().await.err()),
            (
                "refresh_identity",
                reader.clone().refresh_identity().await.err(),
            ),
        ];
        for (call, error) in errors {
            let error = error.with_context(|| format!("{call} succeeded {when}"))?;
            assert!(identity_lost(&error), "{call} {when}: {error:#}");
        }
        Ok(())
    }

    let mut closed = fixture.location.clone();
    closed.closed = true;
    fixture.put_location(&closed).await?;
    assert_identity_lost(&reader, &cut, "with the record's location closed").await?;
    fixture.put_location(&fixture.location).await?;
    cut.validate()
        .await
        .context("the cut is valid again once the location reopens")?;

    let config = crate::worker::local_nats_config(crate::worker::NatsServerSpec {
        name: "local",
        url: fixture.server.url(),
        token: None,
    });
    let deleted = harnx_runtime::nats_admin::delete_remote_session(
        &config,
        "local",
        AGENT,
        &fixture.metadata.session_id,
    )
    .await?;
    assert!(deleted.stream_deleted, "the prefix's entry was purged");
    assert_eq!(
        deleted.canonical_metadata,
        harnx_runtime::nats_admin::CanonicalMetadataPurge::Purged
    );
    assert!(fixture
        .store
        .get(&fixture.metadata.storage_key())
        .await?
        .is_none());
    assert_identity_lost(&reader, &cut, "after the session was deleted").await?;
    Ok(())
}

/// An entry under the pinned prefix that carries another incarnation's
/// message id is refused whole: the page exposes none of its rows and the
/// cursor does not move. No append through a session's location stores one,
/// since each incarnation has its own prefix; the check guards against
/// anything else that writes there.
#[tokio::test]
async fn nats_observer_cohort_rejects_entries_of_another_incarnation() -> Result<()> {
    let fixture = Cohort::new().await?;
    fixture.append("ours").await?;
    fixture.publish_foreign(2).await?;
    let cut = fixture.reader().capture_cut().await;
    let error = match cut {
        Ok(_) => anyhow::bail!("a foreign tail was accepted as this log's"),
        Err(error) => error,
    };
    assert!(identity_lost(&error), "{error:#}");

    // A cut captured before the prefix was purged and written again by
    // something else refuses those rows when a read walks into them, even
    // though their numbers fall inside the cut.
    let fixture = Cohort::new().await?;
    fixture.append("ours").await?;
    fixture.append("ours too").await?;
    let cut = fixture.reader().capture_cut().await?;
    fixture
        .js
        .get_stream(&fixture.location.stream)
        .await?
        .purge()
        .filter(fixture.location.entries_filter())
        .await?;
    for number in 1..=2 {
        fixture.publish_foreign(number).await?;
    }
    let mut cursor = ObserverCursor::default();
    let error = cursor
        .read_next(&cut)
        .await
        .err()
        .context("a page took a foreign entry")?;
    assert!(identity_lost(&error), "{error:#}");
    assert_eq!(cursor, ObserverCursor::default());
    let error = cut
        .read_entry(2)
        .await
        .err()
        .context("foreign entry read")?;
    assert!(identity_lost(&error), "{error:#}");
    Ok(())
}

fn stream_changed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::StreamChanged)
        )
    })
}

/// A prefix purged under an unchanged record, empty or written again by
/// this incarnation's own writer, holds none of the entries a cut captured
/// before the purge promised. A page whose walk runs out before the cut's
/// upper bound, and a referenced entry that is gone, both lose the stream's
/// identity; neither reads as a hole or an empty log.
#[tokio::test]
async fn nats_observer_cohort_purged_prefix_loses_the_streams_identity() -> Result<()> {
    let fixture = Cohort::new().await?;
    for text in ["one", "two", "three"] {
        fixture.append(text).await?;
    }
    let cut = fixture.reader().capture_cut().await?;
    assert_eq!(cut.upper_sequence(), 3);
    let purge = || async {
        fixture
            .js
            .get_stream(&fixture.location.stream)
            .await?
            .purge()
            .filter(fixture.location.entries_filter())
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    assert_eq!(cut.read_window(0).await?.entries.len(), 3);
    let mut cursor = ObserverCursor::default();
    purge().await?;

    async fn assert_stream_changed(
        cut: &ObserverCut,
        cursor: &mut ObserverCursor,
        when: &str,
    ) -> Result<()> {
        let before = cursor.clone();
        let errors = [
            ("read_next", cursor.read_next(cut).await.err()),
            ("read_window after 2", cut.read_window(2).await.err()),
            ("read_entry 3", cut.read_entry(3).await.err()),
        ];
        for (call, error) in errors {
            let error = error.with_context(|| format!("{call} succeeded {when}"))?;
            assert!(stream_changed(&error), "{call} {when}: {error:#}");
        }
        assert_eq!(*cursor, before, "a failed page moved the cursor {when}");
        cut.validate()
            .await
            .with_context(|| format!("the record itself is unchanged {when}"))?;
        Ok(())
    }

    assert_stream_changed(&cut, &mut cursor, "with the prefix empty").await?;
    let error = cut
        .read_entry(1)
        .await
        .err()
        .context("read a purged entry")?;
    assert!(stream_changed(&error), "{error:#}");
    // The writer starts the purged prefix over at entry 1 under the same
    // incarnation, so the rows carry this session's own message ids.
    assert_eq!(fixture.append("again").await?, 1);
    assert_stream_changed(&cut, &mut cursor, "with entry 1 written again").await?;
    // Entries 1 and 2 exist again, but the walk still stops short of 3.
    assert_eq!(fixture.append("again too").await?, 2);
    assert_stream_changed(&cut, &mut cursor, "with entries 1 and 2 written again").await?;
    assert_eq!(cursor, ObserverCursor::default());
    Ok(())
}

/// Entries are numbered without gaps, so an entry removed from the middle
/// of a prefix under an unchanged record loses the stream's identity for any
/// page that should hold it: the page neither skips the hole nor ends early
/// as if the log ended there. A page after the hole still reads, until the
/// cut's last entry goes too.
#[tokio::test]
async fn nats_observer_cohort_page_over_a_removed_entry_loses_the_streams_identity() -> Result<()> {
    let fixture = Cohort::new().await?;
    for text in ["one", "two", "three", "four"] {
        fixture.append(text).await?;
    }
    let cut = fixture.reader().capture_cut().await?;
    fixture
        .js
        .get_stream(&fixture.location.stream)
        .await?
        .purge()
        .filter(fixture.location.entry_subject(2))
        .await?;
    // Pages that start before the hole and at it.
    for after in [0, 1] {
        let error = cut
            .read_window(after)
            .await
            .err()
            .with_context(|| format!("a page after {after} skipped the removed entry"))?;
        assert!(stream_changed(&error), "after {after}: {error:#}");
    }
    let mut cursor = ObserverCursor::default();
    let error = cursor.read_next(&cut).await.err().context("read_next")?;
    assert!(stream_changed(&error), "{error:#}");
    assert_eq!(cursor, ObserverCursor::default());
    assert_eq!(
        texts(&cut.read_window(2).await?),
        [(3, "three".into()), (4, "four".into())]
    );
    // The cut's last entry removed while the log goes on past it: the walk
    // meets entry 5 and ends, but the page still lacks entry 4.
    fixture.append("five").await?;
    fixture
        .js
        .get_stream(&fixture.location.stream)
        .await?
        .purge()
        .filter(fixture.location.entry_subject(4))
        .await?;
    let error = cut
        .read_window(2)
        .await
        .err()
        .context("a page lacking the cut's last entry")?;
    assert!(stream_changed(&error), "{error:#}");
    cut.validate().await?;
    Ok(())
}

/// A referenced entry, or a page's entries, missing because the record
/// changed report the record's change, not the stream's: the record says
/// more about why the entries are gone.
#[tokio::test]
async fn nats_observer_cohort_missing_entries_report_a_changed_record_first() -> Result<()> {
    for read_page in [false, true] {
        let fixture = Cohort::intercepted().await?;
        let mut sub = fixture.gate().await?;
        fixture.append_gated(&mut sub, "one").await?;
        let mut reader = fixture.reader();
        let (cut, forwarded) = tokio::join!(reader.capture_cut(), async {
            fixture
                .forward(next_request(&mut sub, "tail read").await?)
                .await
        });
        forwarded?;
        let cut: ObserverCut = cut?;
        fixture
            .js
            .get_stream(&fixture.location.stream)
            .await?
            .purge()
            .filter(fixture.location.entries_filter())
            .await?;
        // Both reads check the record before they read the prefix; delete
        // the record while the first prefix read is held, so only a check
        // after the miss sees it.
        let read = async {
            match read_page {
                true => cut.read_window(0).await.map(drop),
                false => cut.read_entry(1).await.map(drop),
            }
        };
        let error = read_deleting_the_record(&fixture, &mut sub, read)
            .await?
            .err()
            .with_context(|| format!("page {read_page}: read purged entries"))?;
        assert!(
            error.chain().any(|cause| matches!(
                cause.downcast_ref::<ObserverIdentityLost>(),
                Some(ObserverIdentityLost::SessionMissing)
            )),
            "page {read_page}: {error:#}"
        );
    }
    Ok(())
}

/// A page that finds a number missing reports a changed record first even
/// when the entry after the gap belongs to another incarnation: the gap,
/// not the foreign entry, decides why the page failed.
#[tokio::test]
async fn nats_observer_cohort_gap_before_a_foreign_entry_reports_a_changed_record_first(
) -> Result<()> {
    let fixture = Cohort::intercepted().await?;
    let mut sub = fixture.gate().await?;
    for text in ["one", "two", "three"] {
        fixture.append_gated(&mut sub, text).await?;
    }
    let mut reader = fixture.reader();
    let (cut, forwarded) = tokio::join!(reader.capture_cut(), async {
        fixture
            .forward(next_request(&mut sub, "tail read").await?)
            .await
    });
    forwarded?;
    let cut: ObserverCut = cut?;
    assert_eq!(cut.upper_sequence(), 3);
    let stream = fixture.js.get_stream(&fixture.location.stream).await?;
    for number in [2, 3] {
        stream
            .purge()
            .filter(fixture.location.entry_subject(number))
            .await?;
    }
    fixture.publish_foreign(3).await?;

    let read = async { cut.read_window(0).await.map(drop) };
    let error = read_deleting_the_record(&fixture, &mut sub, read)
        .await?
        .err()
        .context("a page read past a gap")?;
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::SessionMissing)
        )),
        "{error:#}"
    );
    Ok(())
}

/// Run `read`, deleting the session's record once its first gated request
/// arrives and forwarding every gated request until it finishes.
async fn read_deleting_the_record(
    fixture: &Cohort,
    gate: &mut async_nats::Subscriber,
    read: impl std::future::Future<Output = Result<()>>,
) -> Result<Result<()>> {
    tokio::pin!(read);
    let mut deleted = false;
    loop {
        tokio::select! {
            result = &mut read => {
                anyhow::ensure!(deleted, "the read made no gated request");
                return Ok(result);
            }
            request = gate.next() => {
                if !std::mem::replace(&mut deleted, true) {
                    fixture
                        .store
                        .kv_store()
                        .purge(metadata_key(&fixture.metadata.storage_key()))
                        .await?;
                }
                fixture.forward(request.context("gate closed")?).await?;
            }
        }
    }
}

/// A failed read leaves the cursor where it was, and a cancelled one stops
/// at once: dropping it leaves no request in flight.
#[tokio::test]
async fn nats_observer_cohort_read_error_and_cancel_do_not_advance() -> Result<()> {
    let fixture = Cohort::intercepted().await?;
    let mut sub = fixture.gate().await?;
    fixture.append_gated(&mut sub, "one").await?;
    // Capturing the cut reads the prefix's tail through the gate.
    let mut reader = fixture.reader();
    let (cut, forwarded) = tokio::join!(reader.capture_cut(), async {
        fixture
            .forward(next_request(&mut sub, "tail read").await?)
            .await
    });
    forwarded?;
    let cut: ObserverCut = cut?;
    let mut cursor = ObserverCursor::default();
    let initial = cursor.clone();
    // Not an outage the cohort leader read retries (cluster or stream
    // unavailable): one failed request fails the read.
    let (read, reply) = tokio::join!(cursor.read_next(&cut), async {
        let request = next_request(&mut sub, "intercepted read").await?;
        fixture
            .client
            .publish(
                request.reply.context("missing reply")?,
                r#"{"error":{"code":500,"err_code":10999,"description":"injected read failure"}}"#
                    .into(),
            )
            .await?;
        Ok::<_, anyhow::Error>(())
    });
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
    }
    assert_eq!(cursor, initial);
    assert!(tokio::time::timeout(Duration::from_millis(100), sub.next())
        .await
        .is_err());
    let (read, forwarded) = tokio::join!(cursor.read_next(&cut), async {
        fixture
            .forward(next_request(&mut sub, "retry request").await?)
            .await
    });
    forwarded?;
    assert_eq!(texts(&read?), [(1, "one".to_string())]);
    assert_eq!(cursor.scanned_through(), 1);
    Ok(())
}

/// The advisory subscription exists before the cut's tail read: an entry
/// and advisory committed while attach waits on that read are both seen.
#[tokio::test]
async fn nats_observer_cohort_subscribes_before_cut() -> Result<()> {
    let fixture = Cohort::intercepted().await?;
    let mut requests = fixture.gate().await?;
    fixture.append_gated(&mut requests, "first").await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let fixture_ref = &fixture;
    let serve = async move {
        tokio::pin!(stopped);
        let mut first = true;
        loop {
            let request = tokio::select! {
                _ = &mut stopped => break,
                request = requests.next() => request.context("gate closed")?,
            };
            if first {
                first = false;
                // Committed while attach waits on its tail read; the append's
                // own reads pass through the gate too.
                assert_eq!(
                    fixture_ref
                        .append_gated(&mut requests, "during attach")
                        .await?,
                    2
                );
                fixture_ref.advise(2, "during attach").await?;
            }
            fixture_ref.forward(request).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let attach_and_consume = async {
        let mut observer = fixture.attach().await?;
        let initial = observer.cut().clone();
        let mut cursor = ObserverCursor::default();
        let page = cursor.read_next(&initial).await?;
        let envelope = observer
            .next()
            .await?
            .context("attach lost buffered advisory")?;
        assert_eq!(envelope.after_seq, 2);
        // The held tail read answers after the append, so the cut covers it.
        assert_eq!(initial.upper_sequence(), 2);
        assert_eq!(
            texts(&page),
            [(1, "first".to_string()), (2, "during attach".to_string())]
        );
        assert!(observer.should_render(&envelope));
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
