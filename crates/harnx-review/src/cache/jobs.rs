// SPDX-License-Identifier: MIT OR Apache-2.0

//! Detached writer jobs and `503 preparing`.
//!
//! Every clone or fetch a request needs runs as a task the cache spawns. The task owns the
//! [`WriteLease`] from election to completion, so dropping the HTTP request or tool call that
//! asked for it never cancels the git work. Requests start or join a job, wait at most
//! `Limits::prepare_wait`, and then either revalidate under their read lease or answer
//! `Error::preparing()`.
//!
//! - In-process dedup: one job per repository and work (`Key`); later requests join it.
//! - Cross-process election: `try_elect` on the write lock. A writer elsewhere means `Busy`,
//!   which the waiting request polls until it can elect or its wait ends.
//! - Admission: at most `Limits::writer_jobs` jobs per process. Beyond that a request that
//!   needs a mutation gets `preparing` without electing.
//! - Failure backoff: a cold-clone operation that fails with a repository-wide error
//!   records it under the write lock in `.failures/<id>.json`, shared by every process on the
//!   root; a worker that would start a cold clone returns that error instead until the record
//!   is older than `Limits::failure_backoff`. Any other failure (a pin, a warm refresh, an
//!   identity or permission error) is kept in this process's memory for the same work only.
//!   A successful job deletes the shared record and its own work's memory record.

use super::{layout, Cache, WriteLease};
use crate::{
    error::{Error, Result},
    model::Repository,
    policy,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{watch, Semaphore};

/// What a writer job does. Jobs are idempotent: each rechecks its goal under the lease.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Work {
    /// Cold clone; nothing when the clone already exists.
    Clone,
    /// Head refresh, as `Cache::refresh_repository`.
    Refresh { force: bool, seen: Option<u64> },
    /// Fetch and publish one commit GitHub has proven belongs to the repository.
    Commit(String),
}

/// Jobs for the same key are deduplicated; a request joining a job revalidates its own needs.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Key {
    Clone,
    Refresh,
    Commit(String),
}

impl Work {
    fn key(&self) -> Key {
        match self {
            Self::Clone => Key::Clone,
            Self::Refresh { .. } => Key::Refresh,
            Self::Commit(id) => Key::Commit(id.clone()),
        }
    }
}

/// `None` until the job settles.
type Outcome = Option<Result<()>>;
type JobKey = (u64, Key);

pub(super) struct Jobs {
    running: Mutex<HashMap<JobKey, watch::Receiver<Outcome>>>,
    failures: Mutex<HashMap<JobKey, (Error, Instant)>>,
    permits: Arc<Semaphore>,
}

impl Jobs {
    pub(super) fn new(writer_jobs: usize) -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            permits: Arc::new(Semaphore::new(writer_jobs)),
        }
    }
}

pub(super) enum Started {
    /// This call started the job; the receiver settles when it finishes.
    New(watch::Receiver<Outcome>),
    /// The same work was already running in this process.
    Joined(watch::Receiver<Outcome>),
    /// A writer runs in another process, another job holds this repository here, or
    /// admission is full.
    Busy,
}

/// `.failures/<id>.json`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FailureRecord {
    code: String,
    message: String,
    /// Unix seconds.
    at: u64,
}

/// Failures that are about the repository itself, so every process on the root may answer
/// them. Credential, rate-limit and lock I/O errors are left out: they belong to one process.
/// So are lock contention and a generic git failure: both are usually transient, and a
/// host-wide record would fail every process for the whole backoff.
fn repository_failures() -> [Error; 5] {
    [
        Error::limit("repository disk limit exceeded"),
        Error::limit("repository branch inventory exceeds limit"),
        crate::git::git_timeout(),
        Error::upstream(),
        Error::unavailable(),
    ]
}

/// Lock contention means another writer or reader was busy, not that the work failed: the
/// caller should retry like any other `preparing` answer, and nothing is backed off.
fn contended(error: &Error) -> bool {
    error.code == super::locks::busy().code
        || (error.code == "resource_limit"
            && error.message == "cache full; active repositories cannot be evicted")
}

fn repository_failure(code: &str, message: &str) -> Option<Error> {
    repository_failures()
        .into_iter()
        .find(|error| error.code == code && error.message == message)
}

/// Removes the registry entry however the job ends, panics included.
struct Registration {
    cache: Arc<Cache>,
    key: JobKey,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut running) = self.cache.jobs.running.lock() {
            running.remove(&self.key);
        }
    }
}

impl Cache {
    /// Starts or joins the job for `work` and waits for it, at most `prepare_wait`. `Ok` means
    /// the job finished without error; the caller still revalidates its own requirements.
    pub(super) async fn prepare(&self, repo: &Repository, work: Work) -> Result<()> {
        let deadline = Instant::now() + self.config.limits.prepare_wait;
        let mut delay = Duration::from_millis(policy::LOCK_POLL_MIN_MILLIS);
        loop {
            match self.start(repo, work.clone())? {
                Started::New(outcome) | Started::Joined(outcome) => {
                    return settled(outcome, deadline).await
                }
                Started::Busy => (),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::preparing());
            }
            tokio::time::sleep(delay.min(left)).await;
            delay = (delay * 2).min(Duration::from_millis(policy::LOCK_POLL_MAX_MILLIS));
        }
    }

    /// Starts the job for `work` unless one runs already, without waiting. A failure still
    /// within its backoff window is returned instead of starting again.
    pub(super) fn start(&self, repo: &Repository, work: Work) -> Result<Started> {
        let key = (repo.id, work.key());
        let mut running = self.jobs.running.lock().map_err(|_| Error::internal())?;
        if let Some(outcome) = running.get(&key) {
            return Ok(Started::Joined(outcome.clone()));
        }
        self.recorded(&key)?;
        let clone = key.1 == Key::Clone;
        if clone {
            self.recorded_on_disk(repo.id)?;
        }
        let Ok(permit) = self.jobs.permits.clone().try_acquire_owned() else {
            return Ok(Started::Busy);
        };
        let Some(lease) = self.try_elect(repo.id)? else {
            return Ok(Started::Busy);
        };
        if clone {
            // Another process may have recorded its failure just before releasing the lock.
            self.recorded_on_disk(repo.id)?;
        }
        let cache = self.me.upgrade().ok_or_else(Error::internal)?;
        let (sender, outcome) = watch::channel(None);
        running.insert(key.clone(), outcome.clone());
        drop(running);
        let registration = Registration {
            cache: cache.clone(),
            key,
        };
        let repo = repo.clone();
        tokio::spawn(async move {
            let result = cache.run(&lease, &repo, &work).await;
            cache.settle(&lease, &registration.key, &result).await;
            sender.send_replace(Some(result));
            // Joiners now see the outcome; drop the registration, then the lease, last.
            drop(registration);
            drop(permit);
            drop(lease);
        });
        Ok(Started::New(outcome))
    }

    async fn run(&self, lease: &WriteLease, repo: &Repository, work: &Work) -> Result<()> {
        match work {
            Work::Clone => self.clone_repository(lease, repo).await,
            Work::Refresh { force, seen } => {
                self.refresh_repository(lease, repo, *force, *seen).await
            }
            Work::Commit(id) => self.fetch_commit(lease, repo, id).await,
        }
    }

    /// Records or clears failures while the job still holds the write lock.
    async fn settle(&self, lease: &WriteLease, key: &JobKey, result: &Result<()>) {
        let id = lease.repo_id();
        let Err(error) = result else {
            if let Ok(mut failures) = self.jobs.failures.lock() {
                failures.remove(key);
            }
            // The clone exists now, so any repository-wide record is stale.
            let _ = self.locks.clear_failure(id);
            return;
        };
        // Nobody may be waiting for a detached job, so its failure is logged here too.
        // Messages are fixed strings: they never carry credentials or URLs.
        eprintln!(
            "harnx-review writer job for repository {id} failed: {}: {}",
            error.code, error.message
        );
        // Root capacity is not a failed clone/pin. Surface permanent occupancy as a
        // terminal error, but allow immediate recovery after the operator removes it.
        if self.config.limits.failure_backoff.is_zero()
            || contended(error)
            || (error.code == super::disk::permanent_capacity().code
                && error.message == super::disk::permanent_capacity().message)
        {
            return;
        }
        if let Ok(mut failures) = self.jobs.failures.lock() {
            let backoff = self.config.limits.failure_backoff;
            failures.retain(|_, (_, at)| at.elapsed() < backoff);
            failures.insert(key.clone(), (error.clone(), Instant::now()));
        }
    }

    /// Only a failed cold-clone operation establishes that rebuilding current heads should
    /// back off. A warm pin or refresh can delete an oversized clone without proving that.
    pub(super) fn record_clone_failure(&self, id: u64, error: &Error) {
        if self.config.limits.failure_backoff.is_zero()
            || repository_failure(error.code, error.message).is_none()
        {
            return;
        }
        let record = FailureRecord {
            code: error.code.to_owned(),
            message: error.message.to_owned(),
            at: super::now(),
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = self.locks.write_failure(id, &bytes);
        }
    }

    /// A failure of the same work in this process, still within its backoff window.
    fn recorded(&self, key: &JobKey) -> Result<()> {
        let backoff = self.config.limits.failure_backoff;
        let mut failures = self.jobs.failures.lock().map_err(|_| Error::internal())?;
        failures.retain(|_, (_, at)| at.elapsed() < backoff);
        match failures.get(key) {
            Some((error, _)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// A repository-wide failure any process recorded, still within its backoff window.
    /// Unreadable or unknown records are ignored; the next successful job removes them.
    fn recorded_on_disk(&self, id: u64) -> Result<()> {
        let backoff = self.config.limits.failure_backoff.as_secs();
        if backoff == 0 {
            return Ok(());
        }
        let Some(bytes) = self.locks.read_failure(id)? else {
            return Ok(());
        };
        let Ok(record) = serde_json::from_slice::<FailureRecord>(&bytes) else {
            return Ok(());
        };
        if super::now().saturating_sub(record.at) >= backoff {
            return Ok(());
        }
        match repository_failure(&record.code, &record.message) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Starts whatever `repo` needs first, without waiting: a cold clone when it is absent,
    /// otherwise a head refresh when due. Errors are logged; the page's own requests report
    /// them to the user.
    pub async fn kick(&self, repo: &Repository) {
        let work = match layout::is_directory(&self.repo_path(repo.id)).await {
            Ok(true) => Work::Refresh {
                force: false,
                seen: None,
            },
            Ok(false) => Work::Clone,
            Err(_) => return,
        };
        if let Err(error) = self.start(repo, work) {
            eprintln!(
                "harnx-review could not start preparing repository {}: {}: {}",
                repo.id, error.code, error.message
            );
        }
    }
}

/// Waits for the job's outcome until `deadline`; still running then means `preparing`.
pub(super) async fn settled(
    mut outcome: watch::Receiver<Outcome>,
    deadline: Instant,
) -> Result<()> {
    let wait = outcome.wait_for(Option::is_some);
    match tokio::time::timeout_at(deadline.into(), wait).await {
        Err(_) => Err(Error::preparing()),
        // The task ended without reporting: it panicked or the runtime is shutting down.
        Ok(Err(_)) => Err(Error::internal()),
        Ok(Ok(value)) => value
            .clone()
            .unwrap_or_else(|| Err(Error::internal()))
            .map_err(|error| {
                if contended(&error) {
                    Error::preparing()
                } else {
                    error
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Limits;

    #[tokio::test]
    async fn distinct_commit_failures_expire_without_same_key_retry() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            failure_backoff: Duration::from_secs(600),
            ..Limits::default()
        };
        let cache = super::super::disk::tests::cache_with(&dir.path().join("cache"), limits).await;
        let live = (42, Key::Commit("live".into()));
        {
            let mut failures = cache.jobs.failures.lock().unwrap();
            for sha in 0..100 {
                failures.insert(
                    (42, Key::Commit(format!("{sha:040x}"))),
                    (
                        Error::unavailable(),
                        Instant::now() - Duration::from_secs(601),
                    ),
                );
            }
            failures.insert(live.clone(), (Error::unavailable(), Instant::now()));
        }
        // An unrelated request prunes every expired SHA while retaining live backoff.
        cache.recorded(&(43, Key::Clone)).unwrap();
        assert_eq!(cache.jobs.failures.lock().unwrap().len(), 1);
        assert_eq!(
            cache.recorded(&live).unwrap_err().code,
            "snapshot_unavailable"
        );
        std::fs::create_dir(cache.repo_path(44)).unwrap();
        let lease = cache.try_elect(44).unwrap().unwrap();
        let key = (44, Key::Commit("new".into()));
        cache.settle(&lease, &key, &Err(Error::unavailable())).await;
        assert_eq!(cache.jobs.failures.lock().unwrap().len(), 2);
        assert!(cache.recorded(&live).is_err());
        assert!(cache.recorded(&key).is_err());
    }

    /// A job that lost a lock race failed nobody: it answers the retryable `preparing`, and
    /// leaves neither a host-wide record nor an in-process backoff behind, even with backoff
    /// on.
    #[tokio::test]
    async fn contended_job_answers_preparing_without_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            failure_backoff: Duration::from_secs(600),
            ..Limits::default()
        };
        let cache = super::super::disk::tests::cache_with(&dir.path().join("cache"), limits).await;
        let lease = cache.try_elect(42).unwrap().unwrap();
        let key = (42, Key::Clone);
        cache
            .settle(&lease, &key, &Err(super::super::locks::busy()))
            .await;
        assert!(cache.locks.read_failure(42).unwrap().is_none());
        cache.recorded_on_disk(42).unwrap();
        cache.recorded(&key).unwrap();
        let (sender, outcome) = watch::channel(None);
        sender.send_replace(Some(Err(super::super::locks::busy())));
        let deadline = Instant::now() + Duration::from_secs(5);
        let error = settled(outcome, deadline).await.unwrap_err();
        assert_eq!(error.code, "preparing");
        assert_eq!(error.status, 503);
        assert_eq!(error.retry_after_seconds, Some(2));
    }
}
