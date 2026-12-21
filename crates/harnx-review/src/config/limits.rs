// SPDX-License-Identifier: MIT OR Apache-2.0

//! Resource limits of one service process.

use std::time::Duration;

use anyhow::bail;

use crate::policy;

#[derive(Clone, Debug)]
pub struct Limits {
    pub git_timeout: Duration,
    pub git_processes: usize,
    pub git_output_bytes: usize,
    pub max_file_bytes: usize,
    pub max_files: usize,
    pub max_tree_files: usize,
    pub max_worktree_bytes: u64,
    pub max_repo_bytes: u64,
    pub max_cache_bytes: u64,
    pub max_repositories: usize,
    pub cache_idle_ttl: Duration,
    pub fetch_interval: Duration,
    /// Deadline of one cold clone or warm fetch, enforced by a supervisor that outlives the
    /// service. Not a CLI option; tests shorten it.
    pub fetch_timeout: Duration,
    /// How long a request waits on a writer job before answering 503 `preparing`. Not a CLI
    /// option; tests lengthen it to keep blocking behaviour or shorten it to observe `preparing`.
    pub prepare_wait: Duration,
    /// Detached writer jobs one process runs at once. Not a CLI option.
    pub writer_jobs: usize,
    /// How long a failed clone answers its recorded error instead of being retried. Not a CLI
    /// option; tests set it to zero.
    pub failure_backoff: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            git_timeout: Duration::from_secs(policy::GIT_TIMEOUT_SECONDS),
            git_processes: policy::GIT_PROCESSES,
            git_output_bytes: policy::GIT_OUTPUT_BYTES,
            max_file_bytes: policy::RENDER_FILE_BYTES,
            max_files: policy::COMPARE_FILES,
            max_tree_files: policy::TREE_FILES,
            max_worktree_bytes: policy::WORKTREE_BYTES,
            max_repo_bytes: policy::REPOSITORY_BYTES,
            max_cache_bytes: policy::CACHE_BYTES,
            max_repositories: policy::CACHE_REPOSITORIES,
            cache_idle_ttl: Duration::from_secs(policy::CACHE_IDLE_SECONDS),
            fetch_interval: Duration::from_secs(policy::FETCH_INTERVAL_SECONDS),
            fetch_timeout: Duration::from_secs(policy::FETCH_TIMEOUT_SECONDS),
            prepare_wait: Duration::from_millis(policy::PREPARE_WAIT_MILLIS),
            writer_jobs: policy::WRITER_JOBS,
            failure_backoff: Duration::from_secs(policy::PREPARE_FAILURE_BACKOFF_SECONDS),
        }
    }
}

impl Limits {
    pub fn validate(&self) -> anyhow::Result<()> {
        let zero_counts = [
            self.git_processes,
            self.git_output_bytes,
            self.max_file_bytes,
            self.max_files,
            self.max_tree_files,
            self.max_repositories,
            self.writer_jobs,
        ]
        .contains(&0);
        let zero_storage = [self.max_worktree_bytes, self.max_repo_bytes].contains(&0);
        if zero_counts
            || zero_storage
            || self.max_cache_bytes < self.max_repo_bytes
            || self.git_timeout.is_zero()
            || self.fetch_timeout.is_zero()
            || self.cache_idle_ttl.is_zero()
        {
            bail!("resource limits must be positive; cache size must cover repository size");
        }
        Ok(())
    }
}
