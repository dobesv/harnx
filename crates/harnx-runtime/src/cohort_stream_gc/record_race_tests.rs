//! A record created, or a lease taken, for an orphan key while the guarded
//! purge reads its other guards. The purge is paused at a broker request it makes anyway,
//! the info request for the key's own `SESSION_` stream: a `mappings` rule
//! sends it to a test subject, and a forwarder passes it on through the
//! domain's own API once the test has written the record.

use super::*;
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_log::stream_name_for_session;
use crate::nats_session_metadata::SessionMetadataStore;
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream;
use futures_util::{StreamExt, TryStreamExt};
use harnx_test_bins::spawn_configured_nats_server;
use std::time::Duration;
use tokio::sync::oneshot;

const DOMAIN: &str = "sweep";
const REDIRECTED: &str = "tests.redirected";
const WAIT: Duration = Duration::from_secs(60);

/// Forward every request the broker maps to [`REDIRECTED`] to
/// `$JS.<domain>.API.<api>`. Before forwarding the first, say so through
/// `paused` and wait until the test sends or drops the release.
// qual:test_helper
async fn forward_after_pause(
    client: async_nats::Client,
    api: String,
    paused: oneshot::Sender<oneshot::Sender<()>>,
) {
    let mut requests = subscribe_registered(&client, REDIRECTED).await;
    tokio::spawn(async move {
        let target = format!("$JS.{DOMAIN}.API.{api}");
        let mut paused = Some(paused);
        while let Some(request) = requests.next().await {
            if let Some(paused) = paused.take() {
                let (release, released) = oneshot::channel();
                if paused.send(release).is_ok() {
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

// qual:test_helper
async fn entries_under(js: &jetstream::Context, location: &CohortLocation) -> usize {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .info_with_subjects(location.entries_filter())
        .await
        .unwrap()
        .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
        .await
        .unwrap()
}

/// A broker whose `STREAM.INFO` request for `key`'s own `SESSION_` stream
/// pauses until the test sends the release it is handed.
// qual:test_helper
async fn paused_at_own_stream_info(
    key: &str,
) -> Option<(
    harnx_test_bins::NatsServerHandle,
    jetstream::Context,
    oneshot::Receiver<oneshot::Sender<()>>,
)> {
    let own_stream_info = format!("STREAM.INFO.{}", stream_name_for_session(key));
    let config = format!(
        "jetstream: {{ domain: {DOMAIN} }}\nmappings: {{ \"$JS.API.{own_stream_info}\": \
         \"{REDIRECTED}\" }}"
    );
    let server = spawn_configured_nats_server(&config).await.unwrap()?;
    let mut js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    js.set_timeout(WAIT);
    let (paused, pause) = oneshot::channel();
    forward_after_pause(js.client(), own_stream_info, paused).await;
    Some((server, js, pause))
}

/// A window past the default retention, so an entry written now is idle.
fn idle_window() -> OrphanStreamCleanupWindow {
    OrphanStreamCleanupWindow {
        now_unix_secs: chrono::Utc::now().timestamp().unsigned_abs() + 2 * 24 * 60 * 60,
        idle_secs: 24 * 60 * 60,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_created_while_the_guards_are_read_keeps_the_session() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let key = metadata.storage_key();
    let Some((_server, js, pause)) = paused_at_own_stream_info(&key).await else {
        return;
    };
    let (metadata, location) = store_session(&js, metadata, 2).await;
    purge_record(&js, &key).await;
    let metadata_store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let ctx = StreamGcContext::from_parts(js.clone(), metadata_store, None);
    let window = idle_window();

    // The owner read finds no record; the session is created again before
    // the own-stream guard is answered.
    let create_again = async {
        let release = tokio::time::timeout(WAIT, pause).await.unwrap().unwrap();
        put_record(&js, &metadata).await;
        let _ = release.send(());
    };
    let (purged, ()) = tokio::join!(
        purge_orphan_prefix_guarded(&ctx, &location, Siblings::Listed(&[]), window),
        create_again
    );

    assert_eq!(purged.unwrap(), GuardedPrefixPurge::Named);
    assert_eq!(entries_under(&js, &location).await, 2);
    assert!(ctx.metadata_present(&key).await.unwrap());
}

/// The lease is read after the key's other logs, so a lease taken while
/// they are read keeps the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_taken_while_the_other_logs_are_read_keeps_the_session() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let key = metadata.storage_key();
    let Some((_server, js, pause)) = paused_at_own_stream_info(&key).await else {
        return;
    };
    let (_, location) = store_session(&js, metadata, 2).await;
    purge_record(&js, &key).await;
    let leases = js
        .create_key_value(jetstream::kv::Config {
            bucket: "harnx_leases".into(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    let metadata_store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let ctx = StreamGcContext::from_parts(js.clone(), metadata_store, Some(leases.clone()));

    let take_lease = async {
        let release = tokio::time::timeout(WAIT, pause).await.unwrap().unwrap();
        let lease = crate::nats_lease::NatsLeaseConfig::default().key_for_session(&key);
        leases.put(lease, "held".into()).await.unwrap();
        let _ = release.send(());
    };
    let (purged, ()) = tokio::join!(
        purge_orphan_prefix_guarded(&ctx, &location, Siblings::Listed(&[]), idle_window()),
        take_lease
    );

    assert_eq!(purged.unwrap(), GuardedPrefixPurge::Active);
    assert_eq!(entries_under(&js, &location).await, 2);
}
