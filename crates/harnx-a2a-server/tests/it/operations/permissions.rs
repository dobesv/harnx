//! Restricted NATS permission verification for A2A Backend and Worker roles.
//!
//! Validates service permission boundaries using pinned NATS 2.15.3,
//! exercising positive operations (provisioning, scoped leases, reservations,
//! conditional event publishing, leader reads with consumer_count 0, and
//! coordinated session GC/event purge) alongside negative tests for forbidden subjects.

use crate::support::{Broker, DEADLINE};
use a2a_lf::{Message, Part, Role};
use anyhow::{Context, Result};
use async_nats::{
    header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_MESSAGE_ID, NATS_MESSAGE_TTL},
    jetstream::{
        self,
        consumer::{
            push::{Ordered, OrderedConfig},
            DeliverPolicy,
        },
    },
};
use chrono::Utc;
use futures::{StreamExt, TryStreamExt};
use harnx_a2a_server::{
    exports::{AgentCardMeta, Export},
    identity::Principal,
    store::{
        context::{ContextIdentity, ContextSnapshot},
        A2aStore, DedupeKey, FirstMessageReservation, TaskAllocation,
    },
};
use harnx_core::crypto::sha256;
use harnx_nats_common::leader_reads;
use harnx_runtime::{
    nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease},
    nats_session_metadata::{SessionMetadataStore, SESSION_METADATA_BUCKET},
    session_log_layout::{CohortLocation, CohortStream},
};
use std::time::Duration;

mod flow_control;
mod turns;

pub const TASK_STREAM_NAME: &str = "HARNX_A2A_TASK_EVENTS";

const NATS_CONFIG_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/it/operations/nats-permissions.conf"
);

fn load_permissions_config() -> String {
    std::fs::read_to_string(NATS_CONFIG_PATH)
        .expect("tests/it/operations/nats-permissions.conf must exist and be readable")
}

fn test_export() -> Export {
    Export {
        public_name: "test-agent".into(),
        agent: "test-agent".into(),
        cluster: Some("runner".into()),
        card_meta: AgentCardMeta {
            name: "test-agent".into(),
            description: String::new(),
            version: "1".into(),
            conversation_starters: vec![],
        },
        lookup_keys: vec![],
    }
}

async fn ensure_task_events_stream(
    js: &jetstream::Context,
    replicas: usize,
) -> Result<jetstream::stream::Stream> {
    harnx_runtime::a2a_events::ensure(js, replicas).await
}

#[tokio::test]
async fn pin_nats_server_version_and_capabilities() -> Result<()> {
    harnx_core::require_nextest();
    let config = load_permissions_config();
    let (_broker, _, client) = Broker::start_with_config(&config).await?;

    let info = client.server_info();
    assert_eq!(
        info.version, "2.15.3",
        "nats-server must be pinned to 2.15.3"
    );
    assert_eq!(
        info.max_payload, 1_048_576,
        "standard NATS 1MiB payload ceiling expected"
    );

    // The header names the workspace's async-nats sends.
    assert_eq!(NATS_MESSAGE_ID.to_string(), "Nats-Msg-Id");
    assert_eq!(
        NATS_EXPECTED_LAST_SUBJECT_SEQUENCE.to_string(),
        "Nats-Expected-Last-Subject-Sequence"
    );
    assert_eq!(NATS_MESSAGE_TTL.to_string(), "Nats-TTL");

    Ok(())
}

#[tokio::test]
async fn restricted_backend_permissions_positive_and_negative() -> Result<()> {
    harnx_core::require_nextest();
    tokio::time::timeout(DEADLINE, backend_permissions_flow())
        .await
        .context("backend permissions deadline")?
}

async fn backend_permissions_flow() -> Result<()> {
    let Restricted {
        _broker,
        client,
        mut error_rx,
        js,
    } = Restricted::start("a2a_backend", "a2a_backend_test_password").await?;

    // 1. Positive: metadata ensure and task event stream provisioning
    let metadata = SessionMetadataStore::ensure(&js, 1).await?;
    let store = A2aStore::new(metadata.clone());
    let mut task_stream = ensure_task_events_stream(&js, 1).await?;

    assert!(
        error_rx.try_recv().is_err(),
        "unexpected permission error during stream/metadata ensure"
    );

    let storage_key = "backend_perm_session";
    let task_id = format!("{storage_key}.task-uuid-1");

    // 2. Positive: Scoped A2A lease acquisition (sessions/{storage}/a2a/lock)
    let lease = NatsSessionLease::acquire_scoped(
        NatsLeaseAcquireParams {
            jetstream: js.clone(),
            session_id: storage_key,
            worker_id: "a2a-backend-replica-1".into(),
            generation: 1,
            config: NatsLeaseConfig {
                ttl: Duration::from_secs(30),
                renew_interval: Duration::from_secs(10),
                replicas: 1,
                ..NatsLeaseConfig::default()
            },
            session_metadata: None,
        },
        "a2a",
    )
    .await?
    .context("scoped lease acquisition")?;

    assert_eq!(lease.key(), format!("sessions/{storage_key}/a2a/lock"));

    // 3. Positive: First-message reservation under a2a/first-messages/{hash}
    let dedupe_key = DedupeKey {
        cluster: "runner".into(),
        export: "test-agent".into(),
        owner: Some("alice".into()),
        message_id: "msg-perm-1".into(),
    };
    let allocation = TaskAllocation {
        local_id: storage_key.into(),
        storage_key: storage_key.into(),
        task_id: task_id.clone(),
        invocation_id: "inv-1".into(),
        prompt_id: "prompt-1".into(),
        closure_id: "closure-1".into(),
        created_at: Utc::now(),
    };
    let mut msg = Message::new(Role::User, vec![Part::text("hello")]);
    msg.message_id = "msg-perm-1".into();
    let reservation = FirstMessageReservation {
        identity: dedupe_key.clone(),
        fingerprint: "fp-1".into(),
        message: msg,
        allocation: allocation.clone(),
        principals: None,
    };

    let (winner, is_new) = store
        .reserve_first_message(&reservation, &lease)
        .await
        .context("reserve first message")?;
    assert!(is_new);
    assert_eq!(winner.allocation.task_id, task_id);

    // 4. Positive: Authoritative context claim and recovery registration
    let export = test_export();
    let principal = Principal::User("alice".into());
    store
        .register_recovery(&export, &principal, &allocation, Some(winner))
        .await
        .context("register recovery")?;

    let claim_write = store
        .prepare_context_claim(
            ContextIdentity {
                storage_key,
                local_id: storage_key,
            },
            &lease,
            "backend-claim-op",
        )
        .await
        .context("prepare context claim")?;
    let claimed_context: ContextSnapshot = store
        .commit_context(&claim_write)
        .await
        .context("commit context claim")?;
    assert_eq!(claimed_context.document.epoch, 1);

    // 5. Positive: Conditional task event publish to a2a.tasks.{storage}.{task_id}
    let subject = format!("a2a.tasks.{storage_key}.task-uuid-1");
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, "commit-event-1");
    headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
    let pub_ack = js
        .publish_with_headers(subject.clone(), headers, "{\"event\":\"Working\"}".into())
        .await?
        .await
        .context("task event publish")?;
    assert_eq!(pub_ack.sequence, 1);

    // 6. Invariant check: Reader inspection confirms consumer_count == 0
    let stream_info = task_stream.info().await?;
    assert_eq!(
        stream_info.state.consumer_count, 0,
        "independent leader readers must not accumulate server-side JetStream consumers"
    );

    // 7. Negative: Backend attempting to create work-queue consumers (forbidden for backend)
    assert!(
        error_rx.try_recv().is_err(),
        "no server error before negative consumer-create test"
    );
    expect_permissions_violation(
        &client,
        &mut error_rx,
        "$JS.API.CONSUMER.CREATE.WORK_NOTIFY_runner.workers",
        "{}",
    )
    .await?;

    // 8. Negative: Backend attempting to delete a stream
    expect_permissions_violation(
        &client,
        &mut error_rx,
        format!("$JS.API.STREAM.DELETE.{TASK_STREAM_NAME}"),
        "{}",
    )
    .await?;

    backend_cannot_do_the_workers_part(&client, &mut error_rx).await?;

    // 9. Negative: Backend attempting unapproved subject
    expect_permissions_violation(
        &client,
        &mut error_rx,
        "unapproved.arbitrary.subject",
        "denied",
    )
    .await?;

    lease.release().await?;
    Ok(())
}

/// The backend neither lists streams nor deletes a cohort stream: only the
/// worker's sweeps do either. Nor may it use the work queue's consumer. The
/// grants for reading session logs cover any stream, so only the deny list
/// keeps it from taking or losing the workers' activations.
async fn backend_cannot_do_the_workers_part(
    client: &async_nats::Client,
    error_rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
) -> Result<()> {
    for subject in [
        "$JS.API.STREAM.LIST",
        "$JS.API.CONSUMER.MSG.NEXT.WORK_NOTIFY_runner.workers",
        "$JS.API.CONSUMER.DELETE.WORK_NOTIFY_runner.workers",
    ] {
        expect_permissions_violation(client, error_rx, subject, "{}").await?;
    }
    let location = CohortLocation::mint(Some("test-agent"), "backend_perm_session", Utc::now())?;
    expect_permissions_violation(
        client,
        error_rx,
        format!("$JS.API.STREAM.DELETE.{}", location.stream),
        "{}",
    )
    .await
}

/// A broker running this profile, and a client for one of its users with the
/// server errors the broker sends that client, such as permission violations.
struct Restricted {
    _broker: Broker,
    client: async_nats::Client,
    error_rx: tokio::sync::mpsc::UnboundedReceiver<String>,
    js: jetstream::Context,
}

impl Restricted {
    async fn start(user: &str, password: &str) -> Result<Self> {
        let config = load_permissions_config();
        let (_broker, url, _) = Broker::start_with_config(&config).await?;
        let (errors, error_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = async_nats::ConnectOptions::new()
            .user_and_password(user.into(), password.into())
            .event_callback(move |event| {
                let errors = errors.clone();
                async move {
                    if let async_nats::Event::ServerError(error) = event {
                        let _ = errors.send(error.to_string());
                    }
                }
            })
            .connect(&url)
            .await?;
        let js = jetstream::new(client.clone());
        Ok(Self {
            _broker,
            client,
            error_rx,
            js,
        })
    }
}

/// Publish to a forbidden subject and assert the broker answers with a
/// permissions-violation event for it.
async fn expect_permissions_violation(
    client: &async_nats::Client,
    error_rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    subject: impl Into<String>,
    payload: &'static str,
) -> Result<()> {
    let subject = subject.into();
    client.publish(subject.clone(), payload.into()).await?;
    client.flush().await?;
    let violation = tokio::time::timeout(Duration::from_secs(5), error_rx.recv())
        .await?
        .context("permissions violation event")?;
    // The server names the subject, so a violation left over from an
    // earlier step can't pass for this one.
    let expected = format!("Permissions Violation for Publish to \"{subject}\"");
    assert!(
        violation.contains(&expected),
        "expected {expected:?} for {payload}, got: {violation}"
    );
    Ok(())
}

#[tokio::test]
async fn restricted_worker_permissions_positive_and_negative() -> Result<()> {
    harnx_core::require_nextest();
    tokio::time::timeout(DEADLINE, worker_permissions_flow())
        .await
        .context("worker permissions deadline")?
}

async fn worker_permissions_flow() -> Result<()> {
    let Restricted {
        _broker,
        client,
        mut error_rx,
        js,
    } = Restricted::start("worker", "worker_test_password").await?;
    let storage_key = "worker_perm_session";

    // 1. Positive: Worker execution lease acquisition (sessions/{storage}/lock)
    let lease = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: js.clone(),
        session_id: storage_key,
        worker_id: "worker-instance-1".into(),
        generation: 1,
        config: NatsLeaseConfig {
            ttl: Duration::from_secs(30),
            renew_interval: Duration::from_secs(10),
            replicas: 1,
            ..NatsLeaseConfig::default()
        },
        session_metadata: None,
    })
    .await?
    .context("worker lease acquisition")?;

    assert_eq!(lease.key(), format!("sessions/{storage_key}/lock"));

    // 2. Positive: Publish session transcript event to sessions.{storage}.log
    let transcript_subject = format!("sessions.{storage_key}.log");
    let pub_ack = client.publish(transcript_subject, "entry".into()).await;
    assert!(
        pub_ack.is_ok(),
        "worker must be allowed to publish transcript"
    );
    client.flush().await?;

    assert!(
        error_rx.try_recv().is_err(),
        "unexpected permission error during positive worker operations"
    );

    // 3. Negative: Worker attempting to publish directly to A2A task events (a2a.tasks.>)
    expect_permissions_violation(
        &client,
        &mut error_rx,
        format!("a2a.tasks.{storage_key}.task-uuid-1"),
        "denied",
    )
    .await?;

    lease.release().await?;
    Ok(())
}

/// Each restricted role creates a cohort stream, publishes entry 1 of a session log to it with an
/// ack, and reads it back from the stream.
#[tokio::test]
async fn restricted_roles_can_append_to_a_cohort_session_log() -> Result<()> {
    harnx_core::require_nextest();
    for (user, password) in [
        ("a2a_backend", "a2a_backend_test_password"),
        ("worker", "worker_test_password"),
    ] {
        tokio::time::timeout(DEADLINE, cohort_session_log_flow(user, password))
            .await
            .with_context(|| format!("{user} cohort session log deadline"))??;
    }
    Ok(())
}

async fn cohort_session_log_flow(user: &str, password: &str) -> Result<()> {
    let config = load_permissions_config();
    let (_broker, url, _) = Broker::start_with_config(&config).await?;
    let client = async_nats::ConnectOptions::new()
        .user_and_password(user.into(), password.into())
        .connect(&url)
        .await?;
    let js = jetstream::new(client);

    let location = CohortLocation::mint(Some("test-agent"), "cohort_perm_session", Utc::now())?;
    js.create_stream(location.stream_config(1)?)
        .await
        .with_context(|| format!("{user} creates the cohort stream"))?;

    let subject = format!("{}.1", location.prefix);
    js.publish(subject.clone(), "entry".into())
        .await
        .with_context(|| format!("{user} publishes to {subject}"))?
        .await
        .with_context(|| format!("{user} gets an ack for {subject}"))?;

    let stream = js.get_stream(&location.stream).await?;
    let message = stream.get_last_raw_message_by_subject(&subject).await?;
    assert_eq!(message.payload.as_ref(), b"entry");
    Ok(())
}

/// The worker's part in removing cohort session logs from a stream two
/// sessions share: the stream listing both hourly sweeps make, a purge of one
/// session's entries that leaves the other's, a follower on the session left,
/// and deleting the stream once it is empty.
#[tokio::test]
async fn restricted_worker_can_list_purge_follow_and_delete_cohort_streams() -> Result<()> {
    harnx_core::require_nextest();
    tokio::time::timeout(DEADLINE, worker_cohort_stream_flow())
        .await
        .context("worker cohort stream deadline")?
}

async fn worker_cohort_stream_flow() -> Result<()> {
    let Restricted {
        _broker,
        client,
        mut error_rx,
        js,
    } = Restricted::start("worker", "worker_test_password").await?;
    SessionMetadataStore::ensure(&js, 1).await?;

    let created_at = Utc::now();
    let target = CohortLocation::mint(Some("test-agent"), "cohort_gc_target", created_at)?;
    let sibling = CohortLocation::mint(Some("test-agent"), "cohort_gc_sibling", created_at)?;
    assert_eq!(
        target.stream, sibling.stream,
        "one cohort stream holds both"
    );
    let stream = js.create_stream(target.stream_config(1)?).await?;
    append_cohort_entries(&js, &target, 2).await?;
    append_cohort_entries(&js, &sibling, 1).await?;

    let first_entries = sweep_listing(&js).await?;
    assert!(
        first_entries.contains(&target.entry_subject(1))
            && first_entries.contains(&sibling.entry_subject(1)),
        "the listing finds both sessions' logs: {first_entries:?}"
    );

    // Removing one session's log, as the cohort purge does: by its entries' filter.
    let purged = stream.purge().filter(target.entries_filter()).await?;
    assert_eq!(purged.purged, 2, "the target's two entries are purged");
    assert!(stream
        .get_last_raw_message_by_subject(&target.entry_subject(1))
        .await
        .is_err());
    let follower = follow(
        &client,
        &stream,
        sibling.entries_filter(),
        DeliverPolicy::All,
    )
    .await?;
    let first = &collect_within(follower, 1).await?[0];
    assert_eq!(
        first.subject.as_str(),
        sibling.entry_subject(1),
        "the sibling's entry is left"
    );

    stream.purge().filter(sibling.entries_filter()).await?;
    js.delete_stream(&target.stream)
        .await
        .context("worker deletes the empty cohort stream")?;
    assert!(
        error_rx.try_recv().is_err(),
        "unexpected permission error in the worker's cohort operations"
    );
    Ok(())
}

/// The requests both hourly sweeps make to find session logs: the stream
/// listing `list_orphan_session_streams` makes (`$JS.API.STREAM.LIST`), then
/// each cohort stream's first-entry subjects, the leader read its prefix
/// listing makes. The product function is not called: it opens its own
/// connection, whose permission errors this test couldn't see.
async fn sweep_listing(js: &jetstream::Context) -> Result<Vec<String>> {
    let names: Vec<String> = js
        .streams()
        .map_ok(|info| info.config.name)
        .try_collect()
        .await
        .context("worker lists the streams")?;
    let mut first_entries = Vec::new();
    for stream in names.iter().filter_map(|name| CohortStream::parse(name)) {
        let subjects =
            leader_reads::subjects(js, &stream.name, &stream.first_entries_filter()).await?;
        first_entries.extend(subjects.into_keys());
    }
    Ok(first_entries)
}

/// Entries 1 to `count` of `location`'s log, each acknowledged.
async fn append_cohort_entries(
    js: &jetstream::Context,
    location: &CohortLocation,
    count: u64,
) -> Result<()> {
    for number in 1..=count {
        js.publish(location.entry_subject(number), "entry".into())
            .await?
            .await?;
    }
    Ok(())
}

/// An ordered push consumer on `stream`'s messages on `filter_subject`: the
/// consumer the session log's follower creates, on a legacy session's own
/// stream or, filtered to the session's entries, on a shared cohort stream.
async fn follow(
    client: &async_nats::Client,
    stream: &jetstream::stream::Stream,
    filter_subject: String,
    deliver_policy: DeliverPolicy,
) -> Result<Ordered> {
    stream
        .create_consumer(OrderedConfig {
            deliver_subject: client.new_inbox(),
            filter_subject,
            deliver_policy,
            ..Default::default()
        })
        .await
        .context("create a follower")?
        .messages()
        .await
        .context("start the follower")
}

/// The first `count` items `stream` yields, waiting at most 30 seconds for
/// all of them.
async fn collect_within<S, T, E>(mut stream: S, count: usize) -> Result<Vec<T>>
where
    S: futures::Stream<Item = std::result::Result<T, E>> + Unpin,
    E: std::error::Error + Send + Sync + 'static,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut received = Vec::with_capacity(count);
    while received.len() < count {
        let next = tokio::time::timeout_at(deadline, stream.next())
            .await
            .with_context(|| format!("{} of {count} arrived in 30 s", received.len()))?
            .with_context(|| format!("the stream ended after {} of {count}", received.len()))?;
        received.push(next?);
    }
    Ok(received)
}

#[tokio::test]
async fn restricted_worker_can_purge_session_resources_and_preserve_sibling() -> Result<()> {
    harnx_core::require_nextest();
    tokio::time::timeout(DEADLINE, gc_and_purge_flow())
        .await
        .context("coordinated GC deadline")?
}

async fn gc_and_purge_flow() -> Result<()> {
    let config = load_permissions_config();
    let (_broker, url, _) = Broker::start_with_config(&config).await?;

    // Backend client for initial provisioning and A2A resource creation
    let backend_client = async_nats::ConnectOptions::new()
        .user_and_password("a2a_backend".into(), "a2a_backend_test_password".into())
        .connect(&url)
        .await?;
    let backend_js = jetstream::new(backend_client.clone());

    // Worker client for running GC / purging
    let worker_client = async_nats::ConnectOptions::new()
        .user_and_password("worker".into(), "worker_test_password".into())
        .connect(&url)
        .await?;
    let worker_js = jetstream::new(worker_client.clone());

    let metadata = SessionMetadataStore::ensure(&backend_js, 1).await?;
    let _store = A2aStore::new(metadata.clone());
    let mut task_stream = ensure_task_events_stream(&backend_js, 1).await?;

    let kv_sessions = backend_js.get_key_value(SESSION_METADATA_BUCKET).await?;
    let kv_leases = backend_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "harnx_leases".into(),
            history: 1,
            num_replicas: 1,
            ..Default::default()
        })
        .await?;

    // Setup Target Session
    let target = "gc_target_session";
    let target_hash = sha256(target);
    kv_sessions
        .put(format!("sessions/{target}/a2a/context"), "{}".into())
        .await?;
    kv_sessions
        .put(format!("sessions/{target}/a2a/index"), "{}".into())
        .await?;
    kv_sessions
        .put(format!("a2a.registry.{target_hash}"), "{}".into())
        .await?;
    kv_sessions
        .put(format!("a2a/first-messages/{target_hash}"), "{}".into())
        .await?;
    kv_leases
        .put(format!("sessions/{target}/a2a/lock"), "{}".into())
        .await?;
    kv_leases
        .put(format!("sessions/{target}/lock"), "{}".into())
        .await?;

    let mut h1 = async_nats::HeaderMap::new();
    h1.insert(NATS_MESSAGE_ID, "target-event-1");
    h1.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
    backend_js
        .publish_with_headers(
            format!("a2a.tasks.{target}.task-1"),
            h1,
            "{\"status\":\"Working\"}".into(),
        )
        .await?
        .await?;

    // Setup Sibling Session to ensure isolation
    let sibling = "gc_sibling_session";
    let sibling_hash = sha256(sibling);
    kv_sessions
        .put(format!("sessions/{sibling}/a2a/context"), "{}".into())
        .await?;
    kv_sessions
        .put(format!("a2a.registry.{sibling_hash}"), "{}".into())
        .await?;
    kv_leases
        .put(format!("sessions/{sibling}/a2a/lock"), "{}".into())
        .await?;

    let mut h2 = async_nats::HeaderMap::new();
    h2.insert(NATS_MESSAGE_ID, "sibling-event-1");
    h2.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
    backend_js
        .publish_with_headers(
            format!("a2a.tasks.{sibling}.task-2"),
            h2,
            "{\"status\":\"Working\"}".into(),
        )
        .await?
        .await?;

    // --- Coordinated Garbage Collection Sequence ---
    // 1. Worker / admin purges session metadata prefix
    let purged = metadata.purge_session_prefix(target).await?;
    assert!(purged >= 2, "purged session-prefixed keys");

    // 2. Coordinated purge of global A2A keys associated with target session
    kv_sessions
        .delete(format!("a2a.registry.{target_hash}"))
        .await?;
    kv_sessions
        .delete(format!("a2a/first-messages/{target_hash}"))
        .await?;

    // 3. Purge target leases (both worker execution and A2A scoped lease)
    kv_leases.delete(format!("sessions/{target}/lock")).await?;
    kv_leases
        .delete(format!("sessions/{target}/a2a/lock"))
        .await?;

    // 4. Worker purges task event subject from HARNX_A2A_TASK_EVENTS
    let worker_task_stream = worker_js.get_stream(TASK_STREAM_NAME).await?;
    worker_task_stream
        .purge()
        .filter(format!("a2a.tasks.{target}.>"))
        .await
        .context("worker purges task event stream for target")?;

    // --- Invariant Verification ---
    // Target resources completely eliminated
    assert!(kv_sessions
        .get(format!("sessions/{target}/a2a/context"))
        .await?
        .is_none());
    assert!(kv_sessions
        .get(format!("sessions/{target}/a2a/index"))
        .await?
        .is_none());
    assert!(kv_sessions
        .get(format!("a2a.registry.{target_hash}"))
        .await?
        .is_none());
    assert!(kv_sessions
        .get(format!("a2a/first-messages/{target_hash}"))
        .await?
        .is_none());
    assert!(kv_leases
        .get(format!("sessions/{target}/lock"))
        .await?
        .is_none());
    assert!(kv_leases
        .get(format!("sessions/{target}/a2a/lock"))
        .await?
        .is_none());
    assert!(task_stream
        .get_last_raw_message_by_subject(&format!("a2a.tasks.{target}.task-1"))
        .await
        .is_err());

    // Sibling resources untouched
    assert!(kv_sessions
        .get(format!("sessions/{sibling}/a2a/context"))
        .await?
        .is_some());
    assert!(kv_sessions
        .get(format!("a2a.registry.{sibling_hash}"))
        .await?
        .is_some());
    assert!(kv_leases
        .get(format!("sessions/{sibling}/a2a/lock"))
        .await?
        .is_some());
    assert!(task_stream
        .get_last_raw_message_by_subject(&format!("a2a.tasks.{sibling}.task-2"))
        .await
        .is_ok());

    // Stream consumer count must remain 0
    let info = task_stream.info().await?;
    assert_eq!(info.state.consumer_count, 0);

    Ok(())
}
