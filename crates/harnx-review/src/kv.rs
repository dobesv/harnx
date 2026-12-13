// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared bounded, history-one bucket policy for standalone review and auth records.

use async_nats::jetstream::{self, kv};
use harnx_nats_common::markers::EXPIRY_MARKER_TTL;
use std::time::Duration;

pub(crate) struct ReviewKvPolicy {
    pub ttl: Duration,
    pub record_bytes: usize,
    pub bucket_bytes: i64,
    pub replicas: usize,
}
pub(crate) async fn open_review_bucket(
    js: &jetstream::Context,
    name: &str,
    policy: ReviewKvPolicy,
) -> anyhow::Result<kv::Store> {
    let config = kv::Config {
        bucket: name.into(),
        history: 1,
        max_age: policy.ttl,
        max_bytes: policy.bucket_bytes,
        max_value_size: policy.record_bytes as i32,
        num_replicas: policy.replicas,
        limit_markers: Some(EXPIRY_MARKER_TTL),
        ..Default::default()
    };
    let kv = match js.create_key_value(config).await {
        Ok(kv) => kv,
        Err(_) => js
            .get_key_value(name)
            .await
            .map_err(|_| anyhow::anyhow!("review KV bucket unavailable"))?,
    };
    let mut stream = kv.stream.clone();
    let actual = &stream.info().await?.config;
    anyhow::ensure!(
        actual.max_age == policy.ttl
            && actual.max_messages_per_subject == 1
            && actual.max_bytes == policy.bucket_bytes
            && actual.max_message_size == policy.record_bytes as i32
            && actual.num_replicas == policy.replicas
            && actual.allow_message_ttl
            && actual.subject_delete_marker_ttl == Some(EXPIRY_MARKER_TTL),
        "incompatible review KV bucket policy"
    );
    Ok(kv)
}
