//! CAS update with a caller check before every publish.

use async_nats::jetstream::kv;
use bytes::Bytes;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

/// Pause before resending a write whose read-back found the revision
/// unchanged, so a briefly unreachable leader isn't hammered.
const RESEND_DELAY: Duration = Duration::from_millis(100);

/// Why [`update_checked`] did not commit: the caller's pre-publish check
/// refused, or the KV update itself failed.
#[derive(Debug)]
pub enum CheckedUpdateError<E> {
    Check(E),
    Update(kv::UpdateError),
}

/// [`super::update`] with a caller check run immediately before every publish,
/// including a resend after read-back found the revision unchanged. A
/// read-back that confirms the earlier write committed returns without
/// running the check or publishing again. The check narrows, but cannot
/// close, the window between authority and commit: KV has no cross-key CAS.
pub async fn update_checked<C, Fut, E>(
    store: &kv::Store,
    key: String,
    value: Bytes,
    revision: u64,
    mut before_publish: C,
) -> Result<u64, CheckedUpdateError<E>>
where
    C: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), E>>,
{
    let deadline = Instant::now() + crate::recovery::RECOVERY_TIMEOUT;
    let update_error = CheckedUpdateError::Update;
    loop {
        before_publish().await.map_err(CheckedUpdateError::Check)?;
        let result = timeout_at(deadline, store.update(&key, value.clone(), revision))
            .await
            .map_err(|error| {
                update_error(kv::UpdateError::with_source(
                    kv::UpdateErrorKind::TimedOut,
                    error,
                ))
            })?;
        match result {
            Ok(revision) => return Ok(revision),
            Err(error)
                if matches!(
                    error.kind(),
                    kv::UpdateErrorKind::TimedOut | kv::UpdateErrorKind::Other
                ) =>
            {
                let Some(entry) = read_back(store, &key, deadline)
                    .await
                    .map_err(update_error)?
                else {
                    return Err(update_error(error));
                };
                if confirms_update(&entry, &value, revision) {
                    return Ok(entry.revision);
                }
                if entry.revision != revision {
                    // Another writer advanced the record. It is unknown whether
                    // our update preceded it; do not report a conflict that
                    // invites recomputing and applying the logical mutation.
                    return Err(update_error(error));
                }
                if Instant::now() + RESEND_DELAY >= deadline {
                    // No time left for another publish and its read-back.
                    // Report what `timeout_at` would: a bare timeout. Chaining
                    // `error` would expose typed causes (e.g. a size rejection)
                    // that callers classify as durable, changing how an
                    // exhausted resend loop is handled.
                    return Err(update_error(kv::UpdateError::with_source(
                        kv::UpdateErrorKind::TimedOut,
                        format!("resend deadline reached; last attempt: {error}"),
                    )));
                }
                tokio::time::sleep(RESEND_DELAY).await;
            }
            Err(error) => return Err(update_error(error)),
        }
    }
}

/// Leader read of `key` after an ambiguous write: a follower may not have
/// applied the write whose ack was lost, and would report the old revision
/// as current.
async fn read_back(
    store: &kv::Store,
    key: &str,
    deadline: Instant,
) -> Result<Option<kv::Entry>, kv::UpdateError> {
    timeout_at(
        deadline,
        crate::recovery::read(|| crate::leader_reads::entry(store, key)),
    )
    .await
    .map_err(|error| kv::UpdateError::with_source(kv::UpdateErrorKind::TimedOut, error))?
    .map_err(|error| kv::UpdateError::with_source(kv::UpdateErrorKind::Other, format!("{error:#}")))
}

fn confirms_update(entry: &kv::Entry, value: &Bytes, previous_revision: u64) -> bool {
    entry.operation == kv::Operation::Put
        && entry.revision > previous_revision
        && entry.value == *value
}
