//! Deleting a cohort session: its recorded location is closed once the A2A
//! fence lets the deletion go ahead, the entries under its prefix are purged
//! from the shared stream, which stays for the other sessions in it, and the
//! record goes last.
//!
//! The races pause the real cascade at a broker request it makes anyway: a
//! `mappings` rule sends the request to a test subject, and a forwarder passes
//! it on through the domain's own API, letting the test act first when the
//! request is the one it waits for.
use super::*;
use crate::nats_session_log::cohort_test_support::{
    another_incarnation, create_record, new_id, put_record, record, store_entries,
    subscribe_registered, with_location, AGENT,
};
use crate::nats_session_log::{subject_for_session, NatsSessionLog};
use crate::nats_session_metadata::{activity_key, recorded_session_log_location, SessionMetadata};
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::jetstream::{self, kv};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use harnx_test_bins::{spawn_configured_nats_server, NatsServerHandle};
use std::future::Future;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex};

const DOMAIN: &str = "cascade";
const REDIRECTED: &str = "tests.redirected";
const WAIT: Duration = Duration::from_secs(60);

/// A broker request a test pauses the cascade at.
#[derive(Clone, Copy)]
enum PauseAt {
    /// The purge of the session's cohort prefix.
    Purge,
    /// The A2A fence's first read, which every deletion makes between
    /// reading the canonical record and closing the location it names.
    FenceRead,
}

/// A cohort session with three entries, a neighbour with three entries in
/// the same cohort stream, and no `SESSION_<hash>` stream for either.
struct Fixture {
    _server: NatsServerHandle,
    js: jetstream::Context,
    store: SessionMetadataStore,
    session: Session,
    neighbour: Session,
    pauses: Option<Mutex<mpsc::Receiver<oneshot::Sender<()>>>>,
}

struct Session {
    id: String,
    metadata: SessionMetadata,
    location: CohortLocation,
}

impl Session {
    /// A session created at `created_at`, so sessions created at one instant
    /// share a cohort stream even when the test runs across midnight.
    fn created_at(created_at: chrono::DateTime<chrono::Utc>) -> Self {
        let id = new_id();
        let mut metadata = record(AGENT, &id, SessionLogLayout::Cohort);
        metadata.created_at = created_at;
        let location =
            CohortLocation::mint(Some(AGENT), &metadata.storage_key(), created_at).unwrap();
        Self {
            metadata: with_location(&metadata, &location),
            id,
            location,
        }
    }

    fn key(&self) -> String {
        self.metadata.storage_key()
    }
}

impl Fixture {
    /// The fixture, pausing the cascade at each of `pauses` it reaches, in
    /// the order it reaches them.
    // qual:test_helper
    async fn start(pauses: &[PauseAt]) -> Option<Self> {
        let created_at = chrono::Utc::now();
        let session = Session::created_at(created_at);
        let neighbour = Session::created_at(created_at);
        let routes: Vec<_> = pauses
            .iter()
            .enumerate()
            .map(|(index, pause)| {
                let (api, pause_on) = match pause {
                    PauseAt::Purge => (
                        format!("STREAM.PURGE.{}", session.location.stream),
                        session.location.prefix.clone(),
                    ),
                    PauseAt::FenceRead => (
                        format!("STREAM.MSG.GET.KV_{SESSION_METADATA_BUCKET}"),
                        "a2a.registry.".to_string(),
                    ),
                };
                (api, pause_on, format!("{REDIRECTED}.{index}"))
            })
            .collect();
        let mut config = format!("jetstream: {{ domain: {DOMAIN} }}");
        if !routes.is_empty() {
            let mappings: Vec<_> = routes
                .iter()
                .map(|(api, _, redirected)| format!("\"$JS.API.{api}\": \"{redirected}\""))
                .collect();
            config.push_str(&format!("\nmappings: {{ {} }}", mappings.join(", ")));
        }
        let server = spawn_configured_nats_server(&config).await.unwrap()?;
        let mut js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
        js.set_timeout(WAIT);
        let pauses = if routes.is_empty() {
            None
        } else {
            let (paused, pauses) = mpsc::channel(1);
            for (api, pause_on, redirected) in routes {
                forward(js.client(), api, pause_on, redirected, paused.clone()).await;
            }
            Some(Mutex::new(pauses))
        };
        let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
        js.get_or_create_stream(session.location.stream_config(1).unwrap())
            .await
            .unwrap();
        for seeded in [&session, &neighbour] {
            create_record(&js, &seeded.metadata).await;
            store_entries(&js, &seeded.location, 1, 3).await;
        }
        Some(Self {
            _server: server,
            js,
            store,
            session,
            neighbour,
            pauses,
        })
    }

    // qual:test_helper
    async fn delete(&self) -> Result<SessionDeleteResult> {
        delete_session_state(&self.js, None, &self.session.key(), StreamDeletion::First).await
    }

    /// The lease bucket, created empty, as a worker would have it.
    async fn lease_bucket(&self) -> kv::Store {
        crate::nats_lease::ensure_lease_bucket(&self.js, &NatsLeaseConfig::default())
            .await
            .unwrap()
    }

    /// What a session created again holds beside its record and log: a
    /// lease, and a metadata key of its own.
    // qual:test_helper
    async fn take_lease_and_mark_activity(&self, leases: &kv::Store) {
        let key = self.session.key();
        leases
            .put(
                NatsLeaseConfig::default().key_for_session(&key),
                "held".into(),
            )
            .await
            .unwrap();
        self.store
            .kv_store()
            .put(activity_key(&key), "active".into())
            .await
            .unwrap();
    }

    /// The lease and the metadata key [`Self::take_lease_and_mark_activity`]
    /// wrote are still there.
    // qual:test_helper
    async fn assert_lease_and_activity_kept(&self, leases: &kv::Store) {
        let key = self.session.key();
        let lease = leases
            .entry(NatsLeaseConfig::default().key_for_session(&key))
            .await
            .unwrap()
            .expect("the lease is there");
        assert_eq!(lease.operation, Operation::Put, "the lease is live");
        let activity = self
            .store
            .leader_entry(&activity_key(&key))
            .await
            .unwrap()
            .expect("the metadata key is there");
        assert_eq!(
            activity.operation,
            Operation::Put,
            "the metadata key is live"
        );
    }

    /// Run `cascade` until it makes the request the fixture pauses at, run
    /// `check`, then let the request through.
    // qual:test_helper
    async fn at_pause<R, T>(
        &self,
        cascade: impl Future<Output = Result<R>>,
        check: impl Future<Output = Result<T>>,
    ) -> Result<(R, T)> {
        let at_pause = async {
            let release = self.next_pause().await?;
            let value = check.await?;
            let _ = release.send(());
            Ok(value)
        };
        tokio::try_join!(cascade, at_pause)
    }

    /// Wait until the cascade makes the next request the fixture pauses at;
    /// sending on the sender, or dropping it, lets the request through.
    // qual:test_helper
    async fn next_pause(&self) -> Result<oneshot::Sender<()>> {
        let pauses = self.pauses.as_ref().expect("the fixture pauses somewhere");
        tokio::time::timeout(WAIT, pauses.lock().await.recv())
            .await?
            .context("the forwarder stopped")
    }

    /// The session's canonical record as the stream leader has it, a
    /// marker included.
    // qual:test_helper
    async fn record_entry(&self) -> Option<kv::Entry> {
        self.store
            .leader_entry(&metadata_key(&self.session.key()))
            .await
            .unwrap()
    }

    /// The live record's revision and the location it names.
    // qual:test_helper
    async fn recorded(&self) -> (u64, CohortLocation) {
        let entry = self.record_entry().await.expect("the record is there");
        assert_eq!(entry.operation, Operation::Put, "the record is live");
        let location = recorded_session_log_location(&entry.value, &self.session.key())
            .unwrap()
            .expect("the record names a cohort log");
        (entry.revision, location)
    }

    /// The session's location closed, and its record naming it, as a
    /// deletion interrupted after its close leaves them.
    // qual:test_helper
    fn closed(&self) -> (CohortLocation, SessionMetadata) {
        let closed = CohortLocation {
            closed: true,
            ..self.session.location.clone()
        };
        let record = with_location(&self.session.metadata, &closed);
        (closed, record)
    }

    // qual:test_helper
    async fn put(&self, metadata: &SessionMetadata) -> u64 {
        self.put_bytes(serde_json::to_vec(metadata).unwrap().into())
            .await
    }

    // qual:test_helper
    async fn put_bytes(&self, record: Bytes) -> u64 {
        self.store
            .kv_store()
            .put(metadata_key(&self.session.key()), record)
            .await
            .unwrap()
    }

    // qual:test_helper
    async fn entries_under(&self, location: &CohortLocation) -> usize {
        self.js
            .get_stream(&location.stream)
            .await
            .unwrap()
            .info_with_subjects(location.entries_filter())
            .await
            .unwrap()
            .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
            .await
            .unwrap()
    }

    /// The end state of a completed deletion: the record purged, the
    /// session's prefix empty, the neighbour and the cohort stream kept, and
    /// no stream of the session's own.
    // qual:test_helper
    async fn assert_deleted(&self, deleted: &SessionDeleteResult) {
        assert_eq!(deleted.canonical_metadata, CanonicalMetadataPurge::Purged);
        assert!(deleted.stream_deleted, "the prefix purge counts");
        let marker = self
            .record_entry()
            .await
            .expect("the purge leaves a marker");
        assert_ne!(marker.operation, Operation::Put);
        assert_eq!(self.entries_under(&self.session.location).await, 0);
        assert_eq!(self.entries_under(&self.neighbour.location).await, 3);
        assert!(self
            .js
            .get_stream(&self.session.location.stream)
            .await
            .is_ok());
        let error = self
            .js
            .get_stream(stream_name_for_session(&self.session.key()))
            .await
            .unwrap_err();
        assert!(stream_missing(&error.kind()), "{error:?}");
    }
}

/// Forward every request the broker maps to `redirected` to
/// `$JS.<domain>.API.<api>`, the API it was meant for. Before forwarding one
/// whose payload contains `pause_on`, hand the test a sender through
/// `pauses` and wait until it sends or drops it.
// qual:test_helper
async fn forward(
    client: async_nats::Client,
    api: String,
    pause_on: String,
    redirected: String,
    pauses: mpsc::Sender<oneshot::Sender<()>>,
) {
    let mut requests = subscribe_registered(&client, &redirected).await;
    tokio::spawn(async move {
        let target = format!("$JS.{DOMAIN}.API.{api}");
        while let Some(request) = requests.next().await {
            if contains(&request.payload, &pause_on) {
                let (release, released) = oneshot::channel();
                if pauses.send(release).await.is_ok() {
                    let _ = released.await;
                }
            }
            let Ok(reply) = client.request(target.clone(), request.payload).await else {
                return;
            };
            if let Some(reply_to) = request.reply {
                let _ = client.publish(reply_to, reply.payload).await;
            }
        }
    });
}

fn contains(payload: &[u8], text: &str) -> bool {
    payload
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

fn user(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_cohort_session_closes_purges_and_removes_its_record() -> Result<()> {
    let Some(fixture) = Fixture::start(&[]).await else {
        return Ok(());
    };
    let deleted = fixture.delete().await?;
    fixture.assert_deleted(&deleted).await;

    let again = fixture.delete().await?;
    assert_eq!(again.canonical_metadata, CanonicalMetadataPurge::Absent);
    assert!(!again.stream_deleted);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_record_is_closed_while_the_prefix_is_purged() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::Purge]).await else {
        return Ok(());
    };
    let (created, _) = fixture.recorded().await;
    let (deleted, ()) = fixture
        .at_pause(fixture.delete(), async {
            let (revision, location) = fixture.recorded().await;
            assert!(location.closed);
            assert!(revision > created);
            // A handle this process has never used reads the record afresh.
            let late = NatsSessionLog::for_agent(fixture.js.clone(), AGENT, &fixture.session.id);
            let error = late
                .append_fenced(&user("late"), 3, "late")
                .await
                .err()
                .context("an append to a closed location succeeded")?;
            assert!(format!("{error:#}").contains("deleted"), "{error:#}");
            let error = late
                .load_events_latest_required_async()
                .await
                .err()
                .context("a required read of a closed location succeeded")?;
            assert!(format!("{error:#}").contains("deleted"), "{error:#}");
            Ok(())
        })
        .await?;
    fixture.assert_deleted(&deleted).await;
    Ok(())
}

/// Paused at the A2A fence's first read, which comes after the cascade read
/// the record and before it closes the location: no hook in the cascade is
/// needed, because every deletion makes that read, A2A state or not. Paused
/// again at the prefix purge, which comes after the close, to see the
/// changed record closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_changed_before_the_close_is_still_closed() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead, PauseAt::Purge]).await else {
        return Ok(());
    };
    let pauses = async {
        let release = fixture.next_pause().await?;
        let mut changed = fixture.session.metadata.clone();
        changed
            .extensions
            .insert("dev.harnx.unrelated".into(), serde_json::json!(true));
        let changed = fixture.put(&changed).await;
        let _ = release.send(());

        let release = fixture.next_pause().await?;
        let (revision, location) = fixture.recorded().await;
        assert_eq!(
            location,
            CohortLocation {
                closed: true,
                ..fixture.session.location.clone()
            }
        );
        assert!(revision > changed, "the close was written over the change");
        let _ = release.send(());
        Ok(changed)
    };
    let (deleted, changed) = tokio::try_join!(fixture.delete(), pauses)?;
    assert_eq!(deleted.canonical_metadata, CanonicalMetadataPurge::Purged);
    let marker = fixture.record_entry().await.expect("a marker");
    assert_ne!(marker.operation, Operation::Put);
    assert!(marker.revision > changed);
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_changed_after_the_close_survives_closed() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::Purge]).await else {
        return Ok(());
    };
    let (deleted, written) = fixture
        .at_pause(fixture.delete(), async {
            let closed = fixture.record_entry().await.expect("the record");
            Ok(fixture.put_bytes(closed.value).await)
        })
        .await?;
    assert_eq!(
        deleted.canonical_metadata,
        CanonicalMetadataPurge::RevisionChanged
    );
    let (revision, location) = fixture.recorded().await;
    assert_eq!(revision, written);
    assert!(location.closed);
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 0);

    // The retry finds the location closed already and purges the record the
    // test wrote, without writing it again first.
    let (retried, ()) = fixture
        .at_pause(fixture.delete(), async {
            assert_eq!(fixture.recorded().await.0, written);
            Ok(())
        })
        .await?;
    assert_eq!(retried.canonical_metadata, CanonicalMetadataPurge::Purged);
    let marker = fixture.record_entry().await.expect("a marker");
    assert_ne!(marker.operation, Operation::Put);
    Ok(())
}

/// Paused at the A2A fence's first read, as in
/// [`a_record_changed_before_the_close_is_still_closed`]. The session is
/// created again in another incarnation, which takes a lease and writes a
/// metadata key: the old deletion purges the old prefix and leaves every
/// part of the new session alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_mid_deletion_keeps_its_new_log() -> Result<()> {
    created_again_mid_deletion(false).await
}

/// [`a_session_created_again_mid_deletion_keeps_its_new_log`], over a record
/// a deletion interrupted after its close left closed. That close has
/// nothing to write, so no compare-and-swap shows the session created again
/// while the fence was taken: the deletion reads the record again to see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_over_a_closed_record_keeps_its_new_log() -> Result<()> {
    created_again_mid_deletion(true).await
}

/// The session, its record first closed when `closed_first`, created again
/// in another incarnation while the deletion is paused at the A2A fence's
/// first read.
// qual:test_helper
async fn created_again_mid_deletion(closed_first: bool) -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    if closed_first {
        fixture.put(&fixture.closed().1).await;
    }
    let leases = fixture.lease_bucket().await;
    let new = another_incarnation(&fixture.session.location);
    let key = fixture.session.key();
    let deletion = delete_session_state(
        &fixture.js,
        Some(leases.clone()),
        &key,
        StreamDeletion::First,
    );
    let (deleted, written) = fixture
        .at_pause(deletion, async {
            let written = fixture
                .put(&with_location(&fixture.session.metadata, &new))
                .await;
            store_entries(&fixture.js, &new, 1, 2).await;
            fixture.take_lease_and_mark_activity(&leases).await;
            Ok(written)
        })
        .await?;
    assert_eq!(
        deleted.canonical_metadata,
        CanonicalMetadataPurge::RevisionChanged
    );
    assert!(deleted.stream_deleted, "the old prefix was purged");
    assert!(!deleted.lease_deleted);
    assert_eq!(fixture.recorded().await, (written, new.clone()));
    assert_eq!(fixture.entries_under(&new).await, 2);
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 0);
    fixture.assert_lease_and_activity_kept(&leases).await;
    Ok(())
}

/// [`a_session_created_again_mid_deletion_keeps_its_new_log`], created
/// again as a legacy session with a stream of its own, and deleted as the
/// orphan sweep does, its transcript last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_as_legacy_mid_deletion_keeps_its_stream() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    let leases = fixture.lease_bucket().await;
    let key = fixture.session.key();
    let legacy = record(AGENT, &fixture.session.id, SessionLogLayout::Legacy);
    assert_eq!(legacy.storage_key(), key);
    let deletion = delete_session_state(
        &fixture.js,
        Some(leases.clone()),
        &key,
        StreamDeletion::Last,
    );
    let (deleted, written) = fixture
        .at_pause(deletion, async {
            let written = fixture.put(&legacy).await;
            fixture
                .js
                .create_stream(jetstream::stream::Config {
                    name: stream_name_for_session(&key),
                    subjects: vec![subject_for_session(&key)],
                    ..Default::default()
                })
                .await?;
            fixture
                .js
                .publish(subject_for_session(&key), "entry".into())
                .await?
                .await?;
            fixture.take_lease_and_mark_activity(&leases).await;
            Ok(written)
        })
        .await?;
    assert_eq!(
        deleted.canonical_metadata,
        CanonicalMetadataPurge::RevisionChanged
    );
    assert!(deleted.stream_deleted, "the old prefix was purged");
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 0);
    let entry = fixture.record_entry().await.expect("the new record");
    assert_eq!((entry.operation, entry.revision), (Operation::Put, written));
    assert_eq!(recorded_session_log_location(&entry.value, &key)?, None);
    let mut stream = fixture.js.get_stream(stream_name_for_session(&key)).await?;
    assert_eq!(stream.info().await?.state.messages, 1);
    fixture.assert_lease_and_activity_kept(&leases).await;
    Ok(())
}

/// The manual cleanup chose the session by the record it listed. A record
/// written again before the close, even naming the same location, may be a
/// session that became active again, so the cleanup fails rather than
/// close it, and picks the session up again on a later pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_guarded_deletion_fails_when_the_record_changes_before_the_close() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    let leases = fixture.lease_bucket().await;
    fixture.take_lease_and_mark_activity(&leases).await;
    let key = fixture.session.key();
    let (listed, _) = fixture.recorded().await;
    let begin = async { Ok(GuardedSessionDeletion::begin(&fixture.js, &key, listed).await) };
    let (begun, written) = fixture
        .at_pause(begin, async {
            Ok(fixture.put(&fixture.session.metadata).await)
        })
        .await?;
    let error = match begun {
        Ok(GuardedSessionDeletion::Started(_)) => {
            panic!("the cleanup went on with a record it did not list")
        }
        Ok(GuardedSessionDeletion::RevisionChanged { .. }) => {
            panic!("the revision had not changed yet when the cleanup read it")
        }
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("changed while the cleanup was closing its log"),
        "{error:#}"
    );
    let (revision, location) = fixture.recorded().await;
    assert_eq!(revision, written);
    assert!(!location.closed);
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 3);
    fixture.assert_lease_and_activity_kept(&leases).await;
    Ok(())
}

/// A deletion interrupted after its close leaves the record closed, and the
/// manual cleanup may list that record. Its close has nothing to write, so
/// no compare-and-swap shows a record written while the fence was taken:
/// the cleanup reads the record again and fails when it changed, before the
/// transcript or anything else of the session is removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_guarded_deletion_fails_when_a_closed_record_changes_before_the_close() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    let leases = fixture.lease_bucket().await;
    fixture.take_lease_and_mark_activity(&leases).await;
    let key = fixture.session.key();
    let (closed, closed_record) = fixture.closed();
    let listed = fixture.put(&closed_record).await;
    let begin = async { Ok(GuardedSessionDeletion::begin(&fixture.js, &key, listed).await) };
    // A read here would wait behind the paused one.
    let (begun, written) = fixture
        .at_pause(begin, async { Ok(fixture.put(&closed_record).await) })
        .await?;
    let error = match begun {
        Ok(GuardedSessionDeletion::Started(_)) => {
            panic!("the cleanup went on with a record it did not list")
        }
        Ok(GuardedSessionDeletion::RevisionChanged { .. }) => {
            panic!("the revision had not changed yet when the cleanup read it")
        }
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("changed while the cleanup was closing its log"),
        "{error:#}"
    );
    assert_eq!(fixture.recorded().await, (written, closed));
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 3);
    fixture.assert_lease_and_activity_kept(&leases).await;
    Ok(())
}

/// An entry that fails after the A2A fence was taken releases the fence
/// before it returns, so a retry started at once is not refused for it. A
/// dropped fence releases its lease only from a task it spawns, which this
/// single-threaded runtime runs no sooner than the read below is sent.
#[tokio::test]
async fn a_guarded_entry_that_fails_after_the_fence_releases_it() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    let leases = fixture.lease_bucket().await;
    let key = fixture.session.key();
    fixture
        .store
        .kv_store()
        .put(
            format!("sessions/{key}/a2a/context"),
            serde_json::to_vec(&serde_json::json!({"state": {"active": null}}))?.into(),
        )
        .await?;
    let (listed, _) = fixture.recorded().await;
    let begin = async { Ok(GuardedSessionDeletion::begin(&fixture.js, &key, listed).await) };
    let (begun, _) = fixture
        .at_pause(begin, async {
            Ok(fixture.put(&fixture.session.metadata).await)
        })
        .await?;
    let Err(error) = begun else {
        panic!("the cleanup went on with a record it did not list")
    };
    let fence = leases
        .entry(NatsLeaseConfig::default().key_for_scope(&key, "a2a")?)
        .await?;
    assert!(
        fence
            .as_ref()
            .is_none_or(|fence| fence.operation != Operation::Put),
        "the A2A fence is still held: {fence:?}"
    );
    assert!(
        error.chain().any(|cause| cause.is::<EntryFailedPartway>()),
        "{error:#}"
    );
    assert!(
        error.chain().any(|cause| cause.is::<ChangedDuringClose>()),
        "{error:#}"
    );
    Ok(())
}

/// A closed record that another deletion removed while the fence was taken:
/// the deletion reads it again, finds nothing, and goes on, as every step is
/// safe to repeat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_record_removed_mid_deletion_lets_the_deletion_go_on() -> Result<()> {
    let Some(fixture) = Fixture::start(&[PauseAt::FenceRead]).await else {
        return Ok(());
    };
    fixture.put(&fixture.closed().1).await;
    let leases = fixture.lease_bucket().await;
    fixture.take_lease_and_mark_activity(&leases).await;
    let key = fixture.session.key();
    let deletion = delete_session_state(
        &fixture.js,
        Some(leases.clone()),
        &key,
        StreamDeletion::First,
    );
    let (deleted, ()) = fixture
        .at_pause(deletion, async {
            fixture.store.kv_store().purge(metadata_key(&key)).await?;
            Ok(())
        })
        .await?;
    assert_eq!(
        deleted.canonical_metadata,
        CanonicalMetadataPurge::RevisionChanged
    );
    assert!(deleted.stream_deleted, "the prefix was purged");
    assert!(deleted.lease_deleted);
    assert_eq!(fixture.entries_under(&fixture.session.location).await, 0);
    let activity = fixture.store.leader_entry(&activity_key(&key)).await?;
    assert!(activity.is_none_or(|entry| entry.operation != Operation::Put));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_a2a_fence_closes_nothing() -> Result<()> {
    let Some(fixture) = Fixture::start(&[]).await else {
        return Ok(());
    };
    let key = fixture.session.key();
    fixture
        .store
        .kv_store()
        .put(
            format!("sessions/{key}/a2a/context"),
            serde_json::to_vec(&serde_json::json!({
                "state": {"active": {"stop_confirmed": false}}
            }))?
            .into(),
        )
        .await?;
    let before = fixture.recorded().await;

    let error = fixture.delete().await.expect_err("the fence refuses");
    assert!(
        error
            .chain()
            .any(|cause| cause.downcast_ref::<a2a::FenceRefused>().is_some()),
        "{error:#}"
    );
    assert_eq!(fixture.recorded().await, before);
    assert!(!before.1.closed);
    let log = NatsSessionLog::for_agent(fixture.js.clone(), AGENT, &fixture.session.id);
    assert_eq!(log.append_event_async(&user("after")).await?, 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_location_does_not_block_deletion() -> Result<()> {
    let Some(fixture) = Fixture::start(&[]).await else {
        return Ok(());
    };
    put_record(
        &fixture.js,
        &with_location(&fixture.session.metadata, &fixture.neighbour.location),
    )
    .await;

    let deleted = fixture.delete().await?;
    assert_eq!(deleted.canonical_metadata, CanonicalMetadataPurge::Purged);
    assert_eq!(fixture.entries_under(&fixture.neighbour.location).await, 3);
    let marker = fixture.record_entry().await.expect("a marker");
    assert_ne!(marker.operation, Operation::Put);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_the_close_leaves_a_closed_record_to_retry() -> Result<()> {
    let Some(fixture) = Fixture::start(&[]).await else {
        return Ok(());
    };
    // The plans cleanup rejects a document it can't decode as UTF-8, which
    // fails the deletion after the close and the transcript.
    let plans = harnx_blob_store::plans::ensure_plans_bucket(&fixture.js, 1).await?;
    let plan_key = format!("plan/{}/test/index.md", fixture.session.key());
    plans.put(&plan_key, vec![0xff].into()).await?;

    let error = fixture.delete().await.expect_err("plan cleanup fails");
    assert!(
        error.downcast_ref::<std::string::FromUtf8Error>().is_some(),
        "{error:#}"
    );
    let (_, location) = fixture.recorded().await;
    assert!(location.closed);

    plans.put(&plan_key, "# Valid document".into()).await?;
    let retried = fixture.delete().await?;
    assert_eq!(retried.canonical_metadata, CanonicalMetadataPurge::Purged);
    let marker = fixture.record_entry().await.expect("a marker");
    assert_ne!(marker.operation, Operation::Put);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_guarded_deletion_deletes_a_cohort_log_the_same_way() -> Result<()> {
    let Some(fixture) = Fixture::start(&[]).await else {
        return Ok(());
    };
    let key = fixture.session.key();
    let (listed, _) = fixture.recorded().await;
    let current = fixture.put(&fixture.session.metadata).await;
    match GuardedSessionDeletion::begin(&fixture.js, &key, listed).await? {
        GuardedSessionDeletion::RevisionChanged { missing } => assert!(!missing),
        GuardedSessionDeletion::Started(_) => panic!("a stale revision started the cascade"),
    }
    let (revision, location) = fixture.recorded().await;
    assert_eq!(revision, current);
    assert!(!location.closed);

    let started = GuardedSessionDeletion::begin(&fixture.js, &key, current).await?;
    let deleted = started.finish(&fixture.js, None, &key).await?;
    fixture.assert_deleted(&deleted).await;
    Ok(())
}
