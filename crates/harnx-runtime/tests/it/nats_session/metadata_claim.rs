use super::{require_nextest, storage_key};
use crate::common::{spawn_configured_nats_server, NatsServerHandle};
use anyhow::{Context, Result};
use async_nats::jetstream::{
    self,
    context::GetStreamErrorKind,
    stream::{self, LastRawMessageErrorKind},
    ErrorCode,
};
use futures_util::{StreamExt, TryStreamExt};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
    user_principals::{self, UserPrincipals},
};
use harnx_runtime::{
    nats_session::{create_or_read_session_metadata, SessionMetadataClaim},
    nats_session_log::{stream_name_for_session, subject_for_session, NatsSessionLog},
    nats_session_metadata::{
        activity_key, metadata_key, session_log_location, session_properties, user_principals,
        MetadataRecord, SessionInitializer, SessionMetadata, SessionMetadataStore,
        SESSION_METADATA_BUCKET,
    },
    session_log_layout::{CohortLocation, SessionLogLayout},
    NatsSession, NatsSessionConfig, SessionActivationRoute,
};
use std::time::Duration;

const SESSION_ID: &str = "client-chosen";
const REDIRECT: &str = "tests.session_claim_request";
const TIMEOUT: Duration = Duration::from_secs(20);

struct ClaimFixture {
    _server: NatsServerHandle,
    store: SessionMetadataStore,
    js: jetstream::Context,
    key: String,
    stream_name: String,
}

impl ClaimFixture {
    // qual:test_helper
    async fn start(redirect: Option<&str>) -> Result<Option<Self>> {
        require_nextest();
        let mut config = "jetstream: { domain: claim }\n".to_string();
        if let Some(api) = redirect {
            config.push_str(&format!(
                "mappings: {{ \"$JS.API.{api}\": \"{REDIRECT}\" }}"
            ));
        }
        let Some(server) = spawn_configured_nats_server(&config).await? else {
            return Ok(None);
        };
        let client = async_nats::connect(server.url()).await?;
        let mut js = jetstream::new(client.clone());
        js.set_timeout(TIMEOUT);
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let key = storage_key(SESSION_ID);
        eprintln!("running against NATS {}", client.server_info().version);
        Ok(Some(Self {
            _server: server,
            store,
            js: jetstream::with_domain(client, "claim"),
            stream_name: stream_name_for_session(&key),
            key,
        }))
    }

    // qual:test_helper
    async fn claim(&self, owner: &str) -> Result<SessionMetadataClaim> {
        create_or_read_session_metadata(&self.store, SESSION_ID, &initializer(owner)).await
    }

    // qual:test_helper
    async fn seed_winner(&self) -> Result<u64> {
        let metadata = SessionMetadata::new(SESSION_ID, initializer("alice"));
        self.store.create(&metadata).await?.context("seed winner")
    }

    // qual:test_helper
    async fn seed_empty_stream(&self) -> Result<()> {
        self.store
            .jetstream()
            .create_stream(stream::Config {
                name: self.stream_name.clone(),
                subjects: vec![subject_for_session(&self.key)],
                ..Default::default()
            })
            .await?;
        Ok(())
    }

    // qual:test_helper
    async fn assert_stream_missing(&self) -> Result<()> {
        let error = self.js.get_stream(&self.stream_name).await.unwrap_err();
        assert!(matches!(error.kind(), GetStreamErrorKind::JetStream(e)
            if e.kind() == ErrorCode::STREAM_NOT_FOUND));
        Ok(())
    }
}

/// Pause a JetStream request via a broker subject mapping, without adding a
/// race hook to the public API.
struct Redirect<'a> {
    client: async_nats::Client,
    api: &'a str,
    requests: async_nats::Subscriber,
}

impl<'a> Redirect<'a> {
    // qual:test_helper
    async fn start(client: async_nats::Client, api: &'a str) -> Result<Self> {
        let requests = client.subscribe(REDIRECT).await?;
        client.flush().await?;
        Ok(Self {
            client,
            api,
            requests,
        })
    }

    // qual:test_helper
    async fn receive(&mut self) -> Result<async_nats::Message> {
        tokio::time::timeout(TIMEOUT, self.requests.next())
            .await?
            .context("missing redirected JetStream request")
    }

    /// Forward around the mapping. The test decides when the original
    /// requester gets the broker's response.
    // qual:test_helper
    async fn broker_reply(&self, request: &async_nats::Message) -> Result<bytes::Bytes> {
        let reply = self
            .client
            .request(
                format!("$JS.claim.API.{}", self.api),
                request.payload.clone(),
            )
            .await?;
        Ok(reply.payload)
    }

    // qual:test_helper
    async fn respond(&self, request: async_nats::Message, payload: bytes::Bytes) -> Result<()> {
        self.client
            .publish(request.reply.context("missing reply subject")?, payload)
            .await?;
        Ok(())
    }
}

// qual:test_helper
async fn start_with_redirect(api: &str) -> Result<Option<(ClaimFixture, Redirect<'_>)>> {
    let Some(fixture) = ClaimFixture::start(Some(api)).await? else {
        return Ok(None);
    };
    let requests = Redirect::start(fixture.js.client(), api).await?;
    Ok(Some((fixture, requests)))
}

fn stream_info_api() -> String {
    format!(
        "STREAM.INFO.{}",
        stream_name_for_session(&storage_key(SESSION_ID))
    )
}

fn principals(owner: &str) -> UserPrincipals {
    user_principals::from_resolved(Some(owner), None, &[format!("{owner}-team")], &[])
}

fn initializer(owner: &str) -> SessionInitializer {
    SessionInitializer::named("test-agent", Default::default())
        .with_user_id(owner)
        .with_user_principals(&principals(owner))
}

// qual:test_helper
fn assert_owner(record: &MetadataRecord, owner: &str) -> Result<()> {
    let properties = session_properties(&record.metadata)?;
    assert_eq!(properties.text("user_id"), Some(owner));
    assert_eq!(user_principals(&record.metadata), principals(owner));
    Ok(())
}

#[tokio::test]
async fn claims_absent_id_with_request_identity() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let SessionMetadataClaim::Created(record) = fixture.claim("alice").await? else {
        panic!("a fresh ID must be created");
    };
    assert_owner(&record, "alice")?;
    assert_eq!(record.metadata.session_id, SESSION_ID);
    let persisted = fixture.store.get(&fixture.key).await?.unwrap();
    assert_eq!(persisted.metadata, record.metadata);
    assert_eq!(persisted.revision, record.revision);
    assert!(fixture.store.get_activity(&fixture.key).await?.is_some());
    fixture.assert_stream_missing().await
}

#[tokio::test]
async fn returns_existing_without_repairing_activity() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let revision = fixture.seed_winner().await?;
    fixture
        .store
        .kv_store()
        .purge(activity_key(&fixture.key))
        .await?;

    let SessionMetadataClaim::Existing(record) = fixture.claim("bob").await? else {
        panic!("the existing owner must win even without a transcript");
    };
    assert_owner(&record, "alice")?;
    assert_eq!(record.revision, revision);
    assert_eq!(
        fixture.store.get(&fixture.key).await?.unwrap().revision,
        revision
    );
    assert!(fixture.store.get_activity(&fixture.key).await?.is_none());
    fixture.assert_stream_missing().await
}

#[tokio::test]
async fn rejects_empty_and_nonempty_orphan_streams() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    fixture.seed_empty_stream().await?;
    for message_count in [0, 1] {
        if message_count == 1 {
            // Not a transcript entry: the orphan check must not read or
            // deserialize any messages to decide whether the stream exists.
            fixture
                .js
                .publish(subject_for_session(&fixture.key), "not a log entry".into())
                .await?
                .await?;
        }
        let before = fixture.js.get_stream(&fixture.stream_name).await?;
        let outcome = fixture.claim("bob").await?;
        assert!(
            matches!(outcome, SessionMetadataClaim::Orphaned),
            "{outcome:?}"
        );
        assert!(fixture.store.get(&fixture.key).await?.is_none());
        assert!(fixture.store.get_activity(&fixture.key).await?.is_none());
        let after = fixture.js.get_stream(&fixture.stream_name).await?;
        assert_eq!(after.cached_info().state.messages, message_count);
        assert_eq!(
            after.cached_info().state.last_sequence,
            before.cached_info().state.last_sequence
        );
        assert_eq!(after.cached_info().created, before.cached_info().created);
    }
    Ok(())
}

#[tokio::test]
async fn rereads_metadata_after_observing_a_transcript() -> Result<()> {
    let api = stream_info_api();
    let Some((fixture, mut requests)) = start_with_redirect(&api).await? else {
        return Ok(());
    };
    let claim = fixture.claim("bob");
    tokio::pin!(claim);
    let request = tokio::select! {
        outcome = &mut claim => panic!("the claim never looked at the stream: {outcome:?}"),
        request = requests.receive() => request?,
    };
    let revision = fixture.seed_winner().await?;
    fixture.seed_empty_stream().await?;
    let reply = requests.broker_reply(&request).await?;
    requests.respond(request, reply).await?;
    // A cohort claim that finds a stream of its own falls back to the legacy
    // probe, which looks at the stream again: later lookups pass straight
    // through to the broker.
    let outcome = loop {
        tokio::select! {
            outcome = &mut claim => break outcome?,
            request = requests.receive() => {
                let request = request?;
                let reply = requests.broker_reply(&request).await?;
                requests.respond(request, reply).await?;
            }
        }
    };
    let SessionMetadataClaim::Existing(record) = outcome else {
        panic!("the winner's stream was mistaken for an orphan: {outcome:?}");
    };
    assert_owner(&record, "alice")?;
    assert_eq!(record.revision, revision);
    Ok(())
}

#[tokio::test]
async fn concurrent_claims_agree_on_the_owner() -> Result<()> {
    let api = stream_info_api();
    let Some((fixture, mut requests)) = start_with_redirect(&api).await? else {
        return Ok(());
    };
    let race = async {
        // All three initial leader reads must see absence before any caller
        // attempts a create, forcing the losing callers through the collision.
        let pending = [
            requests.receive().await?,
            requests.receive().await?,
            requests.receive().await?,
        ];
        for request in pending {
            let reply = requests.broker_reply(&request).await?;
            requests.respond(request, reply).await?;
        }
        Ok(())
    };
    let (alice, bob, carol, ()) = tokio::try_join!(
        fixture.claim("alice"),
        fixture.claim("bob"),
        fixture.claim("carol"),
        race
    )?;
    let winner = fixture.store.get(&fixture.key).await?.unwrap();
    let outcomes = [(alice, "alice"), (bob, "bob"), (carol, "carol")];
    let mut created = 0;
    for (outcome, contender) in outcomes {
        let record = match outcome {
            SessionMetadataClaim::Created(record) => {
                created += 1;
                assert_owner(&record, contender)?;
                record
            }
            SessionMetadataClaim::Existing(record) => record,
            other => panic!("unexpected claim outcome: {other:?}"),
        };
        assert_eq!(record.revision, winner.revision);
        assert_eq!(record.metadata, winner.metadata);
    }
    assert_eq!(created, 1);
    fixture.assert_stream_missing().await
}

#[tokio::test]
async fn reports_vanished_collision_winner() -> Result<()> {
    let api = format!("STREAM.MSG.GET.KV_{SESSION_METADATA_BUCKET}");
    let Some((fixture, mut requests)) = start_with_redirect(&api).await? else {
        return Ok(());
    };
    let race = async {
        let initial_read = requests.receive().await?;
        let absent = requests.broker_reply(&initial_read).await?;
        fixture.seed_winner().await?;
        requests.respond(initial_read, absent).await?;

        let read_back = requests.receive().await?;
        fixture
            .store
            .kv_store()
            .purge(metadata_key(&fixture.key))
            .await?;
        let purged = requests.broker_reply(&read_back).await?;
        requests.respond(read_back, purged).await
    };
    let (outcome, ()) = tokio::try_join!(fixture.claim("bob"), race)?;
    assert!(
        matches!(outcome, SessionMetadataClaim::Vanished),
        "{outcome:?}"
    );
    fixture.assert_stream_missing().await
}

#[tokio::test]
async fn propagates_transcript_probe_broker_error() -> Result<()> {
    let api = stream_info_api();
    let Some((fixture, mut requests)) = start_with_redirect(&api).await? else {
        return Ok(());
    };
    let fail_probe = async {
        let request = requests.receive().await?;
        // NATS accepted the request, but JetStream cannot answer it. This must
        // not be interpreted like the authoritative stream-not-found response.
        let unavailable = r#"{"error":{"code":503,"err_code":10008,"description":"JetStream cluster not available"}}"#;
        requests.respond(request, unavailable.into()).await
    };
    let (outcome, sent) = tokio::join!(fixture.claim("bob"), fail_probe);
    sent?;
    let error = outcome.expect_err("broker failure must be an error");
    let broker = error
        .downcast_ref::<jetstream::context::GetStreamError>()
        .unwrap();
    assert!(matches!(broker.kind(), GetStreamErrorKind::JetStream(e)
        if e.kind() == ErrorCode::CLUSTER_NOT_AVAILABLE));
    assert!(fixture.store.get(&fixture.key).await?.is_none());
    assert!(fixture.store.get_activity(&fixture.key).await?.is_none());
    fixture.assert_stream_missing().await
}

fn cohort_initializer(agent: &str) -> Result<SessionInitializer> {
    SessionInitializer::named(agent, Default::default()).with_log_layout(SessionLogLayout::Cohort)
}

/// Create a cohort session the way production does, write one entry, then
/// remove its record: the entries are left under a prefix no record names.
/// Returns the session's storage key and the location the entry is under.
// qual:test_helper
async fn orphan_cohort_entries(
    store: &SessionMetadataStore,
    agent: &str,
) -> Result<(String, CohortLocation)> {
    let metadata = SessionMetadata::new(SESSION_ID, cohort_initializer(agent)?);
    let key = metadata.storage_key();
    let location = session_log_location(&metadata)?.context("a cohort record has a location")?;
    store
        .create(&metadata)
        .await?
        .context("create the cohort session's record")?;
    let log = NatsSessionLog::new_with_replicas(store.jetstream().clone(), &key, 1);
    log.ensure_log_async().await?;
    assert_eq!(log.append_event_async(&first_entry()).await?, 1);
    store.kv_store().purge(metadata_key(&key)).await?;
    assert!(store.get(&key).await?.is_none());
    Ok((key, location))
}

/// The newest message stored under `location`'s prefix, read from the
/// stream itself; `None` when the prefix or its stream holds nothing.
// qual:test_helper
async fn stored_under(
    js: &jetstream::Context,
    location: &CohortLocation,
) -> Result<Option<jetstream::message::StreamMessage>> {
    let stream = match js.get_stream(&location.stream).await {
        Ok(stream) => stream,
        Err(error)
            if matches!(error.kind(), GetStreamErrorKind::JetStream(e)
                if e.kind() == ErrorCode::STREAM_NOT_FOUND) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    match stream
        .get_last_raw_message_by_subject(&location.entries_filter())
        .await
    {
        Ok(message) => Ok(Some(message)),
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[tokio::test]
async fn a_cohort_session_created_again_starts_empty() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let agent = "re-created-agent";
    let (key, first) = orphan_cohort_entries(&fixture.store, agent).await?;

    let outcome =
        create_or_read_session_metadata(&fixture.store, SESSION_ID, &cohort_initializer(agent)?)
            .await?;
    let SessionMetadataClaim::Created(record) = outcome else {
        panic!("entries no record names must not block a new incarnation: {outcome:?}");
    };
    assert_eq!(record.metadata.storage_key(), key);
    let second = session_log_location(&record.metadata)?
        .context("a cohort claim records the new session's location")?;
    assert_ne!(second.prefix, first.prefix);
    // This process's location cache still names the first incarnation, so a
    // handle here would read it; the stream shows what each prefix holds.
    assert!(stored_under(&fixture.js, &second).await?.is_none());
    let kept = stored_under(&fixture.js, &first)
        .await?
        .context("the first incarnation's entry is left where it was")?;
    assert_eq!(kept.subject.as_str(), first.entry_subject(1));
    Ok(())
}

#[tokio::test]
async fn a_legacy_claim_ignores_orphaned_cohort_entries() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let agent = "legacy-agent";
    let (key, _) = orphan_cohort_entries(&fixture.store, agent).await?;

    let legacy = SessionInitializer::named(agent, Default::default())
        .with_log_layout(SessionLogLayout::Legacy)?;
    let outcome = create_or_read_session_metadata(&fixture.store, SESSION_ID, &legacy).await?;
    let SessionMetadataClaim::Created(record) = outcome else {
        panic!("a legacy session has no cohort prefix to find entries under: {outcome:?}");
    };
    assert_eq!(record.metadata.storage_key(), key);
    assert!(session_log_location(&record.metadata)?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_cohort_claim_creates_only_the_record() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let initializer = cohort_initializer("fresh-agent")?;
    let outcome = create_or_read_session_metadata(&fixture.store, SESSION_ID, &initializer).await?;
    let SessionMetadataClaim::Created(record) = outcome else {
        panic!("a cohort claim of a new session creates its record: {outcome:?}");
    };
    let location =
        session_log_location(&record.metadata)?.context("a cohort claim records its location")?;
    let persisted = fixture
        .store
        .get(&record.metadata.storage_key())
        .await?
        .context("the claim created a record")?;
    assert_eq!(persisted.metadata, record.metadata);
    // The claim writes only the record; the log's stream is made when the
    // log is opened.
    assert!(fixture.js.get_stream(&location.stream).await.is_err());
    Ok(())
}

/// Open the session by its explicit id, as a frontend does, through the
/// claim that reads the transcript before it creates the record.
// qual:test_helper
async fn open_session(fixture: &ClaimFixture, initializer: SessionInitializer) -> Result<()> {
    let jetstream = fixture.store.jetstream().clone();
    let config = NatsSessionConfig {
        cluster: "test".to_string(),
        initializer,
        session_id: Some(SESSION_ID.to_string()),
        activation_route: SessionActivationRoute::ClusterShared,
    };
    NatsSession::new(
        config,
        jetstream.client(),
        jetstream,
        harnx_runtime::utils::create_abort_signal(),
    )
    .await
    .map(drop)
}

/// The first entry of a session log, for tests that write one.
fn first_entry() -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some("first".to_string()),
        role: MessageRole::User,
        content: MessageContent::Text("hello".to_string()),
        timestamp: None,
        fence_token: None,
    }
}

/// The names of the cohort streams on the broker.
// qual:test_helper
async fn cohort_stream_names(js: &jetstream::Context) -> Result<Vec<String>> {
    Ok(js
        .stream_names()
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .filter(|name| name.starts_with("SESSIONS_"))
        .collect())
}

/// A cohort session never shares its key with a `SESSION_<hash>` stream,
/// even an empty one: every operation that looks at that stream first would
/// take the session for a legacy one. Reading a name before creating it
/// leaves such an empty stream, so a cohort request there makes a legacy
/// session under the legacy rules instead of refusing the name.
#[tokio::test]
async fn a_claim_over_an_empty_session_stream_creates_a_legacy_session() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    fixture.seed_empty_stream().await?;
    // This claim's legacy rule refuses any stream of the key's own.
    let outcome = create_or_read_session_metadata(
        &fixture.store,
        SESSION_ID,
        &cohort_initializer("test-agent")?,
    )
    .await?;
    assert!(
        matches!(outcome, SessionMetadataClaim::Orphaned),
        "{outcome:?}"
    );
    assert!(fixture.store.get(&fixture.key).await?.is_none());

    // Opening a session adopts an empty stream of its own.
    open_session(&fixture, cohort_initializer("test-agent")?).await?;
    let record = fixture
        .store
        .get(&fixture.key)
        .await?
        .context("the claim created a record")?;
    assert!(session_log_location(&record.metadata)?.is_none());
    let log = NatsSessionLog::new_with_replicas(fixture.store.jetstream().clone(), &fixture.key, 1);
    assert_eq!(log.append_event_async(&first_entry()).await?, 1);
    let stream = fixture.js.get_stream(&fixture.stream_name).await?;
    assert_eq!(stream.cached_info().state.messages, 1);
    let cohort_streams = cohort_stream_names(&fixture.js).await?;
    assert!(cohort_streams.is_empty(), "{cohort_streams:?}");

    // The record now exists, so a later open reads it whatever layout it
    // asks for, and the session stays legacy.
    open_session(&fixture, initializer("alice")).await?;
    let reopened = fixture.store.get(&fixture.key).await?.context("record")?;
    assert_eq!(reopened.revision, record.revision);
    Ok(())
}

/// A stream of the key's own that holds entries, with no record naming it,
/// is refused for a cohort request just as for a legacy one.
#[tokio::test]
async fn a_cohort_claim_over_session_stream_entries_is_refused() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    NatsSessionLog::new_with_replicas(fixture.store.jetstream().clone(), &fixture.key, 1)
        .append_event_async(&first_entry())
        .await?;

    let error = open_session(&fixture, cohort_initializer("test-agent")?)
        .await
        .expect_err("entries no record names must block the claim");
    assert!(
        format!("{error:#}").contains("no canonical metadata"),
        "{error:#}"
    );
    assert!(fixture.store.get(&fixture.key).await?.is_none());
    let cohort_streams = cohort_stream_names(&fixture.js).await?;
    assert!(cohort_streams.is_empty(), "{cohort_streams:?}");
    Ok(())
}

/// The layout an initializer asks for is for a new record only: a session
/// that exists as legacy opens as legacy, even for an agent whose name
/// can't form a stream name.
#[tokio::test]
async fn a_cohort_request_for_an_existing_legacy_session_reads_it() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    for agent in ["test-agent".to_string(), "a".repeat(101)] {
        let legacy = SessionMetadata::new(
            SESSION_ID,
            SessionInitializer::named(agent.as_str(), Default::default())
                .with_log_layout(SessionLogLayout::Legacy)?,
        );
        let revision = fixture.store.create(&legacy).await?.context("seed")?;
        let outcome = create_or_read_session_metadata(
            &fixture.store,
            SESSION_ID,
            &cohort_initializer(&agent)?,
        )
        .await?;
        let SessionMetadataClaim::Existing(record) = outcome else {
            panic!("an existing legacy session must be read: {outcome:?}");
        };
        assert_eq!(record.revision, revision);
        assert!(session_log_location(&record.metadata)?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn a_cohort_claim_for_an_agent_without_a_stream_name_is_refused() -> Result<()> {
    let Some(fixture) = ClaimFixture::start(None).await? else {
        return Ok(());
    };
    let agent = "a".repeat(101);
    let initializer = cohort_initializer(&agent)?;
    let error = create_or_read_session_metadata(&fixture.store, SESSION_ID, &initializer)
        .await
        .expect_err("an agent name that can't form a stream name must be refused");
    assert!(format!("{error:#}").contains(&agent), "{error:#}");
    let key = initializer.session_key(SESSION_ID);
    assert!(fixture
        .store
        .kv_store()
        .entry(metadata_key(&key))
        .await?
        .is_none());
    Ok(())
}

mod observed;
