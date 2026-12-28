//! Tell a session's listeners that a worker has started running it.

use crate::nats_session_metadata::{session_listeners, SessionMetadata};
use crate::session_notices;
use async_nats::jetstream;
use futures_util::future::join_all;
use std::collections::BTreeSet;
use std::time::Duration;

/// How long one run's notices may take altogether.
const SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// Send one notice per listener in the background. Returns at once: a notice
/// that is slow or fails must never delay or fail the run.
pub(super) fn send_listener_notices(
    js: &jetstream::Context,
    replicas: usize,
    metadata: &SessionMetadata,
) {
    let storage_key = metadata.storage_key();
    let listeners = match session_listeners(metadata) {
        Ok(listeners) => listeners,
        Err(error) => {
            log::warn!("no session notices sent for '{storage_key}': {error:#}");
            return;
        }
    };
    if listeners.is_empty() {
        return;
    }
    let js = js.clone();
    // Deliberately not joined: shutdown must not wait for it, and a notice
    // lost then is acceptable.
    tokio::spawn(async move {
        let sending = publish_each(&js, replicas, &listeners, &storage_key);
        if tokio::time::timeout(SEND_TIMEOUT, sending).await.is_err() {
            log::warn!("timed out sending session notices for '{storage_key}'");
        }
    });
}

async fn publish_each(
    js: &jetstream::Context,
    replicas: usize,
    listeners: &BTreeSet<String>,
    storage_key: &str,
) {
    // All at once, so that one stalled notice can't use up the others' time.
    join_all(listeners.iter().map(|listener| async move {
        if let Err(error) = session_notices::publish(js, replicas, listener, storage_key).await {
            log::warn!(
                "failed to send a session notice to '{listener}' for '{storage_key}': {error:#}"
            );
        }
    }))
    .await;
}
