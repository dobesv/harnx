//! Shared bucket setup for the KV buckets this crate owns.

use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv};

/// Create `bucket`, or reconcile an existing one: at least `replicas`
/// replicas, and per-message TTLs so the markers its deletes leave expire.
/// `label` names the bucket in log and error messages.
pub(crate) async fn ensure_marker_bucket(
    jetstream: &jetstream::Context,
    bucket: &str,
    label: &str,
    replicas: usize,
) -> Result<kv::Store> {
    match jetstream.get_key_value(bucket).await {
        Ok(store) => {
            if let Err(error) = harnx_nats_common::registry::reconcile_bucket(
                jetstream,
                bucket,
                replicas,
                harnx_nats_common::markers::allow_expiring_markers,
            )
            .await
            {
                log::warn!("could not reconcile config for {label} bucket: {error:#}");
            }
            if store.stream.cached_info().config.allow_message_ttl {
                return Ok(store);
            }
            // Reopen so the store's cached config shows the TTLs the
            // reconcile may just have allowed.
            Ok(jetstream.get_key_value(bucket).await.unwrap_or(store))
        }
        Err(error) if error.kind() == jetstream::context::KeyValueErrorKind::GetBucket => {
            let created = jetstream
                .create_key_value(kv::Config {
                    bucket: bucket.to_string(),
                    storage: jetstream::stream::StorageType::File,
                    num_replicas: replicas,
                    limit_markers: Some(harnx_nats_common::markers::EXPIRY_MARKER_TTL),
                    ..Default::default()
                })
                .await;
            match created {
                Ok(store) => Ok(store),
                Err(_) => jetstream
                    .get_key_value(bucket)
                    .await
                    .with_context(|| format!("failed to create or open {label} bucket")),
            }
        }
        Err(error) => Err(error).with_context(|| format!("failed to get {label} bucket")),
    }
}
