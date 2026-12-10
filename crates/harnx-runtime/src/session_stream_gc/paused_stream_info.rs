//! A broker that pauses a sweep at the `STREAM.INFO` request for one
//! session's own `SESSION_` stream, a request both orphan sweeps make anyway
//! while they read a key's guards. A `mappings` rule sends the request to a
//! test subject, and a forwarder passes it on through the domain's own API
//! once the test has changed what it wants changed in between.

use crate::nats_session_log::cohort_test_support::subscribe_registered;
use crate::nats_session_log::stream_name_for_session;
use async_nats::jetstream;
use futures_util::StreamExt;
use harnx_test_bins::{spawn_configured_nats_server, NatsServerHandle};
use std::time::Duration;
use tokio::sync::oneshot;

const DOMAIN: &str = "sweep";
const REDIRECTED: &str = "tests.redirected";
/// How long a test waits for the pause, and the client for any reply.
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

/// A broker whose first `STREAM.INFO` request for `key`'s own `SESSION_`
/// stream pauses until the test sends the release it is handed. The test
/// must not inspect that stream itself before the sweep does, or its own
/// request is the one paused.
// qual:test_helper
pub(crate) async fn paused_at_own_stream_info(
    key: &str,
) -> Option<(
    NatsServerHandle,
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

/// Wait until the sweep is paused, make `change`, then let the paused
/// request through.
// qual:test_helper
pub(crate) async fn change_while_paused(
    pause: oneshot::Receiver<oneshot::Sender<()>>,
    change: impl std::future::Future<Output = ()>,
) {
    let release = tokio::time::timeout(WAIT, pause).await.unwrap().unwrap();
    change.await;
    let _ = release.send(());
}
