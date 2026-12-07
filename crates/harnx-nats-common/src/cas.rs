//! Resolve ambiguous KV acknowledgements without applying a mutation twice.

use async_nats::jetstream::kv;
use bytes::Bytes;

mod checked;

pub use checked::{update_checked, CheckedUpdateError};

pub async fn update(
    store: &kv::Store,
    key: String,
    value: Bytes,
    revision: u64,
) -> Result<u64, kv::UpdateError> {
    update_checked(store, key, value, revision, || {
        std::future::ready(Ok::<(), std::convert::Infallible>(()))
    })
    .await
    .map_err(|error| match error {
        CheckedUpdateError::Update(error) => error,
        CheckedUpdateError::Check(never) => match never {},
    })
}
