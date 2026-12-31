// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding the sessions that threads followed lately.

use super::Records;
use anyhow::{anyhow, Context, Result};
use async_nats::jetstream::{
    consumer::{pull::OrderedConfig, DeliverPolicy},
    kv,
};
use futures_util::StreamExt;
use harnx_nats_common::markers;
use std::{
    collections::BTreeSet,
    time::{Duration, SystemTime},
};

const LIMIT: Duration = Duration::from_secs(60);

impl Records {
    /// The storage keys of the sessions with a sync record written within this time.
    pub async fn recent_storage_keys(&self, within: Duration) -> Result<BTreeSet<String>> {
        tokio::time::timeout(LIMIT, self.latest_keys(within))
            .await
            .context("listing the latest sync records took too long")?
    }

    /// The server finds the first record by its time, so older ones aren't read.
    async fn latest_keys(&self, within: Duration) -> Result<BTreeSet<String>> {
        let prefix = format!("{}sync.", self.store.prefix);
        let config = OrderedConfig {
            filter_subject: format!("{prefix}>"),
            deliver_policy: since(within),
            headers_only: true,
            ..Default::default()
        };
        let consumer = self.store.stream.create_consumer(config).await?;
        let mut left = consumer.cached_info().num_pending;
        let mut records = consumer.messages().await?;
        let mut keys = BTreeSet::new();
        while left > 0 {
            let record = records.next().await.context("the list ended early")??;
            left = record.info().map_err(|error| anyhow!(error))?.pending;
            let key = record.subject.strip_prefix(prefix.as_str());
            let session = key.and_then(|key| key.split('.').next());
            if markers::operation(record.headers.as_ref()) == kv::Operation::Put {
                keys.extend(session.map(str::to_owned));
            }
        }
        Ok(keys)
    }
}

fn since(age: Duration) -> DeliverPolicy {
    let start = SystemTime::now().checked_sub(age);
    start.map_or(DeliverPolicy::All, |start| DeliverPolicy::ByStartTime {
        start_time: start.into(),
    })
}
