// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::model::ReviewTarget;
use std::time::Duration;

pub(crate) const RETENTION_SECONDS: u64 = 30 * 86400;
pub(super) const MAX_RETENTION_SECONDS: u64 = 365 * 86400;
pub(super) const RECONCILE_SECONDS: u64 = 15;
pub(super) const RECHECK_SECONDS: u64 = 30;
/// Upper bound for [`ReviewPolicy::auth_interval`]: an open event stream reauthorizes its viewer
/// at least this often, and before grant or token expiry.
pub(super) const AUTH_RECHECK_SECONDS: u64 = 30;
pub(super) const STREAM_LIMIT: usize = 128;
pub(super) const MAX_STREAM_LIMIT: usize = 1024;
pub(super) const CAS_ATTEMPTS: usize = 16;
pub(super) const WATCH_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const WATCH_INACTIVE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, clap::Args)]
pub struct ReviewOptions {
    /// Inactive review/viewed retention; identical policy is required on all replicas.
    #[arg(long, env = "HARNX_REVIEW_RETENTION_SECONDS", default_value_t = RETENTION_SECONDS)]
    pub review_retention_seconds: u64,
    /// Bound concurrent authenticated event streams per replica, independently of HTTP requests.
    #[arg(long, env = "HARNX_REVIEW_STREAM_LIMIT", default_value_t = STREAM_LIMIT)]
    pub review_stream_limit: usize,
}
impl ReviewOptions {
    pub fn policy(&self) -> ReviewPolicy {
        ReviewPolicy {
            retention: Duration::from_secs(self.review_retention_seconds),
            max_streams: self.review_stream_limit,
            ..Default::default()
        }
    }
}
/// Which kinds of review use the submission rules, and so store a ledger. It decides how records
/// are created and whether old ones are upgraded; a record that has a ledger keeps it whatever
/// this says. Not an operator option.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SubmissionReviews {
    #[default]
    None,
    Plans,
    All,
}
impl SubmissionReviews {
    pub(super) fn covers_target(self, target: &ReviewTarget) -> bool {
        match self {
            Self::None => false,
            Self::Plans => matches!(target, ReviewTarget::Plan { .. }),
            Self::All => true,
        }
    }
}
#[derive(Clone)]
pub struct ReviewPolicy {
    pub retention: Duration,
    pub reconcile_interval: Duration,
    pub auth_interval: Duration,
    pub max_streams: usize,
    pub submission_reviews: SubmissionReviews,
}
impl Default for ReviewPolicy {
    fn default() -> Self {
        Self {
            retention: Duration::from_secs(RETENTION_SECONDS),
            reconcile_interval: Duration::from_secs(RECONCILE_SECONDS),
            auth_interval: Duration::from_secs(RECHECK_SECONDS),
            max_streams: STREAM_LIMIT,
            submission_reviews: SubmissionReviews::None,
        }
    }
}
impl ReviewPolicy {
    /// Event streams must reauthorize no later than this interval, in either access mode.
    pub const MAX_AUTH_INTERVAL: Duration = Duration::from_secs(AUTH_RECHECK_SECONDS);
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        let valid_retention = !self.retention.is_zero()
            && self.retention <= Duration::from_secs(MAX_RETENTION_SECONDS);
        let valid_reconcile = !self.reconcile_interval.is_zero()
            && self.reconcile_interval <= Duration::from_secs(RECHECK_SECONDS);
        let valid_auth =
            !self.auth_interval.is_zero() && self.auth_interval <= Self::MAX_AUTH_INTERVAL;
        let valid_streams = (1..=MAX_STREAM_LIMIT).contains(&self.max_streams);
        anyhow::ensure!(valid_retention, "invalid review retention");
        anyhow::ensure!(valid_reconcile, "invalid review reconcile interval");
        anyhow::ensure!(valid_auth, "invalid review auth interval");
        anyhow::ensure!(valid_streams, "invalid review stream limit");
        Ok(())
    }
}
