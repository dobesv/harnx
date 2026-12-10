//! Payload-free wake-up feed. No replay, lease sampling, or attention repair.

use super::{
    ensure_frontend_nats_owner, AgentSessionRef, Bytes, Config, Context, Duration, Result,
};
use futures_util::{stream, Stream, StreamExt};
use harnx_runtime::nats_event_sink::SessionObserver;
use serde_json::json;

const IDENTITY_POLL_PERIOD: Duration = Duration::from_secs(5);

pub(crate) async fn attach(
    config: &Config,
    target: AgentSessionRef<'_>,
) -> Result<(SessionObserver, async_nats::Subscriber)> {
    ensure_frontend_nats_owner(target.cluster).await?;
    let jetstream = crate::serve_nats_jetstream(config, target.cluster).await?;
    let store =
        harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1).await?;
    let incarnation = store
        .get_for_agent(target.session, target.agent)
        .await?
        .context("Not Found")?
        .metadata
        .created_at;
    let storage_key = harnx_core::session_identity::session_key(Some(target.agent), target.session);
    // Both subscriptions precede the cut's STREAM.INFO on the same connection.
    let read_sub = jetstream
        .client()
        .subscribe(harnx_runtime::nats_session_metadata::read_invalidation_subject(&storage_key))
        .await?;
    let observer = SessionObserver::attach(jetstream, &storage_key, store, incarnation).await?;
    Ok((observer, read_sub))
}

pub(crate) fn updates(
    observer: SessionObserver,
    read_sub: async_nats::Subscriber,
) -> impl Stream<Item = std::io::Result<Bytes>> {
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + IDENTITY_POLL_PERIOD,
        IDENTITY_POLL_PERIOD,
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    stream::try_unfold(
        (observer, read_sub, None, ticker, 0_u8),
        |(mut observer, mut read_sub, mut last_notified_seq, mut ticker, mut ticks)| async move {
            loop {
                let event = tokio::select! {
                    result = observer.next() => {
                        let Some(envelope) = result.map_err(std::io::Error::other)? else {
                            return Ok(None);
                        };
                        if !observer.should_render(&envelope)
                            || last_notified_seq == Some(envelope.after_seq)
                        {
                            continue;
                        }
                        last_notified_seq = Some(envelope.after_seq);
                        let data = json!({ "after_seq": envelope.after_seq });
                        Bytes::from(format!("event: session-updated\ndata: {data}\n\n"))
                    }
                    Some(_) = read_sub.next() => {
                        observer.validate().await.map_err(std::io::Error::other)?;
                        Bytes::from_static(b"event: read-updated\ndata: {}\n\n")
                    }
                    _ = ticker.tick() => {
                        // The tick only needs to notice a session that is
                        // gone or was created again. A cut would read a
                        // cohort session's newest entry on every tick of
                        // every idle client.
                        observer
                            .refresh_identity()
                            .await
                            .map_err(std::io::Error::other)?;
                        ticks = (ticks + 1) % 3;
                        if ticks != 0 {
                            continue;
                        }
                        Bytes::from_static(b": keep-alive\n\n")
                    }
                };
                return Ok(Some((
                    event,
                    (observer, read_sub, last_notified_seq, ticker, ticks),
                )));
            }
        },
    )
}
