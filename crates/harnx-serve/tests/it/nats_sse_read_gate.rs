//! Required production-route proof: following wake-ups fetches no history, and
//! attaching fetches no more than a cohort log's tail entry.
//! Missing broker is a failure, not a passing skip. The passive MSG.GET tap is
//! positively proved against the same nonempty stream before each HTTP attach.

use crate::{access_agents::Fixture, common};
use anyhow::{Context, Result};
use futures_util::{FutureExt, StreamExt};
use harnx_core::session_identity::session_key;
use harnx_core::{
    event::{AgentEvent, NoticeEvent},
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_admin::delete_remote_session,
    nats_event_sink::{events_subject, AdvisoryEnvelope},
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
    session_log_layout::{CohortLocation, SessionLogLayout},
};
use std::time::Duration;

struct SseReader {
    response: reqwest::Response,
    pending: String,
}

impl SseReader {
    async fn next(&mut self) -> Result<String> {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(end) = self.pending.find("\n\n") {
                    return Ok(self.pending.drain(..end + 2).collect());
                }
                let chunk = self.response.chunk().await?.context("SSE closed")?;
                self.pending.push_str(std::str::from_utf8(&chunk)?);
            }
        })
        .await?
    }
}

async fn publish(client: &async_nats::Client, key: &str, after_seq: u64) -> Result<()> {
    let envelope = AdvisoryEnvelope::new(
        after_seq,
        AgentEvent::Notice(NoticeEvent::Info("wake".into())),
    );
    client
        .publish(events_subject(key), envelope.to_bytes()?.into())
        .await?;
    client.flush().await?;
    Ok(())
}

fn message(role: MessageRole, text: String) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role,
        content: MessageContent::Text(text),
        timestamp: None,
        fence_token: None,
    }
}

#[derive(Clone, Copy)]
enum Tail {
    Intact,
    Deleted,
    Purged,
}

/// The session's log as its record places it: its own stream, or its
/// prefix of a shared cohort stream.
struct LogPlace {
    stream: async_nats::jetstream::stream::Stream,
    stream_name: String,
    location: Option<CohortLocation>,
}

impl LogPlace {
    async fn of(js: &async_nats::jetstream::Context, key: &str) -> Result<Self> {
        let location = harnx_serve::test_support::recorded_log_location(js, key).await?;
        let stream_name = location.as_ref().map_or_else(
            || stream_name_for_session(key),
            |location| location.stream.clone(),
        );
        Ok(Self {
            stream: js.get_stream(&stream_name).await?,
            stream_name,
            location,
        })
    }

    /// Read entry 1 the way the session's reader would, returning the field
    /// and value the tap must see in that request.
    async fn read_first_entry(&self) -> Result<(&'static str, serde_json::Value)> {
        let (raw, field, value) = match &self.location {
            Some(location) => {
                let subject = location.entry_subject(1);
                let raw = self
                    .stream
                    .get_last_raw_message_by_subject(&subject)
                    .await?;
                (raw, "last_by_subj", subject.into())
            }
            None => (self.stream.get_raw_message(1).await?, "seq", 1.into()),
        };
        assert!(!raw.payload.is_empty());
        Ok((field, value))
    }

    /// Remove entries from the end of the log; returns the tail left.
    async fn cut_tail(&self, tail: Tail) -> Result<u64> {
        Ok(match tail {
            Tail::Intact => 3,
            Tail::Deleted => {
                assert!(self.stream.delete_message(3).await?);
                2
            }
            // A cohort stream holds other sessions' logs too: purge only this one's.
            Tail::Purged => {
                match &self.location {
                    Some(location) => {
                        self.stream
                            .purge()
                            .filter(location.entries_filter())
                            .await?
                    }
                    None => self.stream.purge().await?,
                };
                0
            }
        })
    }
}

async fn proven_tap(
    js: &async_nats::jetstream::Context,
    log: &LogPlace,
) -> Result<async_nats::Subscriber> {
    let client = js.client();
    let mut tap = client
        .subscribe(format!("$JS.API.STREAM.MSG.GET.{}", log.stream_name))
        .await?;
    client.flush().await?;
    js.query_account().await?;
    // A regression to full materialized attachment must be observable by this tap.
    let (field, value) = log.read_first_entry().await?;
    let control = tokio::time::timeout(Duration::from_secs(30), tap.next())
        .await?
        .context("MSG.GET tap positive control missing")?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&control.payload)?[field],
        value
    );
    assert_eq!(
        drain(js, &mut tap).await?,
        0,
        "one positive-control fetch expected"
    );
    Ok(tap)
}

/// The fetches the tap has seen since it was last drained.
async fn drain(
    js: &async_nats::jetstream::Context,
    tap: &mut async_nats::Subscriber,
) -> Result<usize> {
    // Our own round trip is answered after the broker delivered what it
    // routed to the tap before it.
    js.query_account().await?;
    let mut fetches = 0;
    while tap.next().now_or_never().flatten().is_some() {
        fetches += 1;
    }
    Ok(fetches)
}

/// The fetches it takes to learn where the log ends. A legacy log's bounds
/// come from STREAM.INFO alone. A cohort stream's info says nothing about
/// one session's prefix, so its tail entry is read once, by subject. Both
/// attaching and an append pay this; following does not.
fn tail_fetches(log: &LogPlace) -> usize {
    usize::from(log.location.is_some())
}

const SESSION: &str = "read-gate";

async fn seed(
    js: &async_nats::jetstream::Context,
    layout: Option<SessionLogLayout>,
) -> Result<Session> {
    let store = SessionMetadataStore::ensure(js, 1).await?;
    let mut initializer = SessionInitializer::named("allowed", Default::default());
    if let Some(layout) = layout {
        initializer = initializer.with_log_layout(layout)?;
    }
    let metadata = SessionMetadata::new(SESSION, initializer);
    store.create(&metadata).await?;
    let key = metadata.storage_key();
    let log = NatsSessionLog::new_with_replicas(js.clone(), &key, 1);
    for _ in 0..3 {
        log.append_event_async(&message(
            MessageRole::User,
            "nonempty transcript ".repeat(4096),
        ))
        .await?;
    }
    let place = LogPlace::of(js, &key).await?;
    Ok(Session {
        store,
        key,
        log,
        place,
    })
}

async fn attach(fixture: &Fixture) -> Result<SseReader> {
    let response = fixture
        .client
        .get(format!(
            "{}/v1/agents/allowed/sessions/{SESSION}/events",
            fixture.base
        ))
        .header("Accept", "text/event-stream")
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    Ok(SseReader {
        response,
        pending: String::new(),
    })
}

fn deletion_config(url: &str) -> harnx_runtime::config::Config {
    harnx_runtime::config::Config {
        nats_servers: vec![harnx_runtime::config::NatsServerConfig {
            user_id: None,
            name: "local".to_string(),
            url: url.to_string(),
            token: None,
            user: None,
            password: None,
            replicas: None,
            tls: None,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: vec![],
        }],
        ..Default::default()
    }
}

/// Replace the log behind the attached route's back and write to the
/// replacement. A legacy session's stream is deleted under its record, and
/// the append creates it again. A cohort session is deleted the way the
/// product deletes one, which closes its location, purges its entries and
/// removes its record, and is created again with a new record and location.
async fn replace_log(
    js: &async_nats::jetstream::Context,
    url: &str,
    log: &LogPlace,
    store: &SessionMetadataStore,
) -> Result<()> {
    if log.location.is_none() {
        js.delete_stream(&log.stream_name).await?;
    } else {
        delete_remote_session(&deletion_config(url), "local", "allowed", SESSION).await?;
        let initializer = SessionInitializer::named("allowed", Default::default());
        store
            .create(&SessionMetadata::new(SESSION, initializer))
            .await?;
    }
    let key = session_key(Some("allowed"), SESSION);
    NatsSessionLog::new_with_replicas(js.clone(), &key, 1)
        .append_event_async(&SessionLogEntry::Clear)
        .await?;
    Ok(())
}

/// The seeded session, its log's place and the test's writer.
struct Session {
    store: SessionMetadataStore,
    key: String,
    log: NatsSessionLog,
    place: LogPlace,
}

/// Follow the attached route through wake-ups and read-state changes,
/// fetching no transcript entry. Returns the entry the test appended.
async fn follow(
    client: &async_nats::Client,
    tap: &mut async_nats::Subscriber,
    session: &Session,
    sse: &mut SseReader,
    gate: u64,
) -> Result<u64> {
    let Session {
        store,
        key,
        log,
        place,
    } = session;
    let js = async_nats::jetstream::new(client.clone());
    if gate > 0 {
        publish(client, key, gate - 1).await?;
    }
    publish(client, key, gate).await?;
    assert_eq!(
        sse.next().await?,
        format!("event: session-updated\ndata: {{\"after_seq\":{gate}}}\n\n")
    );
    // Wake-up coalescing is route-specific. It must not reject the first equal
    // stamp, nor let duplicate notifications obstruct read-state invalidations.
    publish(client, key, gate).await?;
    store.mark_unread(key).await?;
    assert!(sse.next().await?.starts_with("event: read-updated\n"));
    assert_eq!(
        drain(&js, tap).await?,
        0,
        "follow fetched transcript payloads"
    );
    let committed = message(MessageRole::Assistant, "committed during follow".into());
    let appended = log.append_event_async(&committed).await?;
    // The test's own append, not the route.
    assert_eq!(
        drain(&js, tap).await?,
        tail_fetches(place),
        "fetches of the test's append"
    );
    publish(client, key, appended).await?;
    assert_eq!(
        sse.next().await?,
        format!("event: session-updated\ndata: {{\"after_seq\":{appended}}}\n\n")
    );
    // Cross a periodic metadata-only identity poll while keeping HTTP attached.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let followed = drain(&js, tap).await?;
    assert_eq!(
        followed, 0,
        "actual HTTP /events fetched transcript payloads"
    );
    Ok(appended)
}

/// Attach HTTP `/events` to a session whose tail is `tail`, follow it, then
/// replace its log. Attaching fetches only what [`tail_fetches`] counts,
/// nothing on a stream of the session's own and the tail entry on a cohort
/// log, and following fetches no transcript entry on either layout.
async fn route_proof(tail: Tail, layout: Option<SessionLogLayout>) -> Result<()> {
    harnx_core::require_nextest();
    let server = common::spawn_nats_server()
        .await?
        .context("required real nats-server unavailable")?;
    let client = async_nats::connect(server.url()).await?;
    let js = async_nats::jetstream::new(client.clone());
    let session = seed(&js, layout).await?;
    let Session {
        store, key, place, ..
    } = &session;
    let mut tap = proven_tap(&js, place).await?;
    let gate = place.cut_tail(tail).await?;
    store.bump_attention(key, 10).await?;
    let fixture = Fixture::start_with_nats(None, server.url()).await?;
    let mut sse = attach(&fixture).await?;
    store.mark_read(key).await?;
    assert!(sse.next().await?.starts_with("event: read-updated\n"));
    let attached = drain(&js, &mut tap).await?;
    assert_eq!(attached, tail_fetches(place), "fetches while attaching");
    let appended = follow(&client, &mut tap, &session, &mut sse, gate).await?;
    // A known generation must fail the committed body, not retry into a
    // replacement log or turn a failed attachment into successful EOF.
    replace_log(&js, server.url(), place, store).await?;
    publish(&client, key, appended).await?;
    assert!(sse.pending.is_empty());
    let body = tokio::time::timeout(Duration::from_secs(30), sse.response.chunk()).await?;
    assert!(
        body.is_err(),
        "recreated session must fail HTTP body, got {body:?}"
    );
    eprintln!("real NATS HTTP proof ran: 3 seeded rows, 1 positive MSG.GET, {attached} attach and 0 follow MSG.GETs; retained gate {gate}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_nonempty_transcript_follow_gets_nothing_and_read_unread_gate() -> Result<()> {
    route_proof(Tail::Intact, None).await
}

#[tokio::test]
async fn http_deleted_tail_metadata_gate_follow_gets_nothing() -> Result<()> {
    // A cohort stream refuses deleting one message: only a session's own
    // stream can lose its tail entry alone.
    route_proof(Tail::Deleted, Some(SessionLogLayout::Legacy)).await
}

#[tokio::test]
async fn http_purged_tail_metadata_gate_follow_gets_nothing() -> Result<()> {
    route_proof(Tail::Purged, None).await
}
