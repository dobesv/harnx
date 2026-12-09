use super::store::CheckpointStore;
use anyhow::{Context, Result};
use harnx_nats_common::leader_reads;

impl CheckpointStore {
    /// Every key `pattern` matches, including keys already purged, as the
    /// stream leader lists them.
    pub async fn keys(&self, pattern: &str) -> Result<Vec<String>> {
        let prefix = self.kv.prefix.as_str();
        let subjects = leader_reads::subjects(
            &self.js,
            &self.kv.stream_name,
            &format!("{prefix}{pattern}"),
        )
        .await
        .context("list interaction checkpoint keys")?;
        Ok(subjects
            .into_keys()
            .filter_map(|subject| subject.strip_prefix(prefix).map(str::to_owned))
            .collect())
    }

    /// Per-key cleanup for completed rounds; session deletion uses `purge_session` to remove subjects physically.
    pub async fn purge_prefix(&self, prefix: &str) -> Result<()> {
        for key in self.keys(&format!("{prefix}>")).await? {
            let entry =
                leader_reads::retry_transient(|| leader_reads::entry(&self.kv, &key)).await?;
            if entry.is_some_and(|e| e.operation == async_nats::jetstream::kv::Operation::Put) {
                self.kv.purge(&key).await?;
            }
        }
        Ok(())
    }

    /// Physically remove every message under the session's prefix, leaving
    /// no per-key purge markers. Session deletion only; one stream purge request
    /// means deletion can retry the operation if it fails.
    pub async fn purge_session(&self, session_storage_key: &str) -> Result<()> {
        let subject = format!(
            "{}{}>",
            self.kv.prefix,
            super::records::session_prefix(session_storage_key)
        );
        self.kv
            .stream
            .purge()
            .filter(subject)
            .await
            .map(|_| ())
            .context("purge interaction checkpoint session prefix")
    }

    /// How many live checkpoint records `session_storage_key` holds, for
    /// read-only storage stats. The key listing keeps purge markers left by
    /// per-key cleanup, so only entries whose latest revision is a Put count.
    pub async fn live_session_record_count(&self, session_storage_key: &str) -> Result<usize> {
        let pattern = format!("{}>", super::records::session_prefix(session_storage_key));
        let mut count = 0;
        for key in self.keys(&pattern).await? {
            let live = leader_reads::retry_transient(|| leader_reads::entry(&self.kv, &key))
                .await?
                .is_some_and(|entry| entry.operation == async_nats::jetstream::kv::Operation::Put);
            if live {
                count += 1;
            }
        }
        Ok(count)
    }
}
