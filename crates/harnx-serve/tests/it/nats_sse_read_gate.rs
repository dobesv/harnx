//! Required production-route proof: wake-up attachment/follow fetch no history.
//! Missing broker is a failure, not a passing skip. The passive MSG.GET tap is
//! positively proved against the same nonempty stream before each HTTP attach.

use crate::{access_agents::Fixture, common};
use anyhow::{Context, Result};
use futures_util::{FutureExt, StreamExt};
use harnx_core::{
    event::{AgentEvent, NoticeEvent},
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_event_sink::{events_subject, AdvisoryEnvelope},
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore},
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

async fn proven_tap(
    js: &async_nats::jetstream::Context,
    stream: &async_nats::jetstream::stream::Stream,
    stream_name: &str,
) -> Result<async_nats::Subscriber> {
    let client = js.client();
    let mut tap = client
        .subscribe(format!("$JS.API.STREAM.MSG.GET.{stream_name}"))
        .await?;
    client.flush().await?;
    js.query_account().await?;
    // A regression to full materialized attachment must be observable by this tap.
    assert!(!stream.get_raw_message(1).await?.payload.is_empty());
    let control = tokio::time::timeout(Duration::from_secs(30), tap.next())
        .await?
        .context("MSG.GET tap positive control missing")?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&control.payload)?["seq"],
        1
    );
    js.query_account().await?;
    assert!(
        tap.next().now_or_never().is_none(),
        "one positive-control fetch expected"
    );

    Ok(tap)
}

async fn route_proof(tail: Tail) -> Result<()> {
    harnx_core::require_nextest();
    let server = common::spawn_nats_server()
        .await?
        .context("required real nats-server unavailable")?;
    let client = async_nats::connect(server.url()).await?;
    let js = async_nats::jetstream::new(client.clone());
    let store = SessionMetadataStore::ensure(&js, 1).await?;
    let metadata = SessionMetadata::new(
        "read-gate",
        SessionInitializer::named("allowed", Default::default()),
    );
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
    let stream_name = stream_name_for_session(&key);
    let stream = js.get_stream(&stream_name).await?;
    let mut tap = proven_tap(&js, &stream, &stream_name).await?;

    let gate = match tail {
        Tail::Intact => 3,
        Tail::Deleted => {
            assert!(stream.delete_message(3).await?);
            2
        }
        Tail::Purged => {
            stream.purge().await?;
            0
        }
    };
    store.bump_attention(&key, 10).await?;
    let fixture = Fixture::start_with_nats(None, server.url()).await?;
    let response = fixture
        .client
        .get(format!(
            "{}/v1/agents/allowed/sessions/read-gate/events",
            fixture.base
        ))
        .header("Accept", "text/event-stream")
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut sse = SseReader {
        response,
        pending: String::new(),
    };
    store.mark_read(&key).await?;
    assert!(sse.next().await?.starts_with("event: read-updated\n"));
    if gate > 0 {
        publish(&client, &key, gate - 1).await?;
    }
    publish(&client, &key, gate).await?;
    assert_eq!(
        sse.next().await?,
        format!("event: session-updated\ndata: {{\"after_seq\":{gate}}}\n\n")
    );
    // Wake-up coalescing is route-specific. It must not reject the first equal
    // stamp, nor let duplicate notifications obstruct read-state invalidations.
    publish(&client, &key, gate).await?;
    store.mark_unread(&key).await?;
    assert!(sse.next().await?.starts_with("event: read-updated\n"));
    let appended = log
        .append_event_async(&message(
            MessageRole::Assistant,
            "committed during follow".into(),
        ))
        .await?;
    publish(&client, &key, appended).await?;
    assert_eq!(
        sse.next().await?,
        format!("event: session-updated\ndata: {{\"after_seq\":{appended}}}\n\n")
    );
    // Cross a periodic metadata-only identity poll while keeping HTTP attached.
    tokio::time::sleep(Duration::from_secs(6)).await;
    js.query_account().await?;
    let mut fetches = 0;
    while tap.next().now_or_never().flatten().is_some() {
        fetches += 1;
    }
    assert_eq!(
        fetches, 0,
        "actual HTTP /events fetched transcript payloads"
    );
    // A known generation must fail the committed body, not retry into a
    // replacement stream or turn a failed attachment into successful EOF.
    js.delete_stream(&stream_name).await?;
    log.append_event_async(&SessionLogEntry::Clear).await?;
    publish(&client, &key, appended).await?;
    assert!(sse.pending.is_empty());
    let body = tokio::time::timeout(Duration::from_secs(30), sse.response.chunk()).await?;
    assert!(
        body.is_err(),
        "recreated session must fail HTTP body, got {body:?}"
    );
    eprintln!("real NATS HTTP proof ran: 3 seeded rows, 1 positive MSG.GET, 0 attach/follow MSG.GETs; retained gate {gate}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_nonempty_transcript_zero_gets_and_read_unread_gate() -> Result<()> {
    route_proof(Tail::Intact).await
}

#[tokio::test]
async fn http_deleted_tail_metadata_gate_zero_gets() -> Result<()> {
    route_proof(Tail::Deleted).await
}

#[tokio::test]
async fn http_purged_tail_metadata_gate_zero_gets() -> Result<()> {
    route_proof(Tail::Purged).await
}
