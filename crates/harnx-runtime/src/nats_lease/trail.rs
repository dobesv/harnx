//! Telling, from two reads of a session's lease key, whether a lease came and
//! went in between.
//!
//! A read of the current holder can't tell a session nobody ever took from
//! one a worker took and lost: both read as no holder. The broker keeps more.
//! Every write to the key raises its revision, and the marker that replaces a
//! released, reclaimed or expired lease is such a write. A marker that is
//! newer than an earlier marker, or than an empty key, therefore means a
//! lease was written between them. Comparing revisions rather than times
//! needs no agreement between clocks, and an earlier turn's marker is never
//! newer than itself.
//!
//! Deleting a session is the one exception, since it writes a marker over
//! whatever the key holds. That leaves no turn to follow either way.
use super::{LeaseRecord, NatsLeaseConfig};
use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv};
use std::sync::Arc;
use std::time::Duration;
use tokio::time;

/// How long a turn waits for its baseline. The baseline only sharpens how a
/// lost worker is reported, so a slow lease bucket must not hold up the turn.
const BASELINE_TIMEOUT: Duration = Duration::from_secs(2);

/// What one read of a lease key found.
pub(crate) enum LeaseSighting {
    Held { revision: u64, record: LeaseRecord },
    Free { marker: Option<u64> },
}

/// Read a session's lease key once, keeping the revision of what is on it.
pub(crate) async fn sight_lease(
    bucket: &kv::Store,
    config: &NatsLeaseConfig,
    session_id: &str,
) -> Result<LeaseSighting> {
    let key = config.key_for_session(session_id);
    let entry = harnx_metrics::time_nats_operation("lease_get", bucket.entry(&key))
        .await
        .map_err(anyhow::Error::from)
        .with_context(|| format!("Failed to read NATS lease for session '{session_id}'"))?;
    let Some(entry) = entry else {
        return Ok(LeaseSighting::Free { marker: None });
    };
    if entry.operation != kv::Operation::Put {
        return Ok(LeaseSighting::Free {
            marker: Some(entry.revision),
        });
    }
    let record = serde_json::from_slice(&entry.value).with_context(|| {
        format!("Failed to decode NATS lease record for session '{session_id}'")
    })?;
    Ok(LeaseSighting::Held {
        revision: entry.revision,
        record,
    })
}

/// The newest state of a lease key a follower knows of.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LeaseTrail {
    revision: u64,
    held: bool,
}

impl LeaseTrail {
    /// A key nothing has been written to.
    const EMPTY: Self = Self {
        revision: 0,
        held: false,
    };

    pub(crate) fn is_held(&self) -> bool {
        self.held
    }

    /// Take in a later read. `true` means a lease was taken and lost since the
    /// last one without any read seeing it held.
    ///
    /// The marker that ends a lease already known to be held proves nothing
    /// new. A read older than the trail comes from a replica that lags behind
    /// it and is ignored.
    pub(crate) fn holder_passed(&mut self, sighting: &LeaseSighting) -> bool {
        let (revision, held) = match sighting {
            LeaseSighting::Held { revision, .. } => (*revision, true),
            LeaseSighting::Free {
                marker: Some(revision),
            } => (*revision, false),
            LeaseSighting::Free { marker: None } => return false,
        };
        if revision <= self.revision {
            return false;
        }
        let passed = !held && !self.held;
        *self = Self { revision, held };
        passed
    }
}

/// A session's lease key as it stood before a turn's activation was published,
/// with the bucket handle opened to read it.
#[derive(Debug, Clone, Default)]
pub(crate) struct LeaseBaseline {
    pub(crate) bucket: Option<kv::Store>,
    /// `None` when the key couldn't be read. Nothing can be concluded from
    /// later markers then.
    pub(crate) trail: Option<LeaseTrail>,
}

impl LeaseBaseline {
    pub(crate) async fn read(
        jetstream: &jetstream::Context,
        config: &NatsLeaseConfig,
        session_id: &str,
    ) -> Self {
        let read = time::timeout(
            BASELINE_TIMEOUT,
            Self::try_read(jetstream, config, session_id),
        );
        read.await
            .unwrap_or_else(|elapsed| Err(elapsed.into()))
            .unwrap_or_else(|error| {
                log::debug!("no lease baseline for session '{session_id}': {error:#}");
                Self::default()
            })
    }

    async fn try_read(
        jetstream: &jetstream::Context,
        config: &NatsLeaseConfig,
        session_id: &str,
    ) -> Result<Self> {
        let opened = harnx_metrics::time_nats_operation(
            "kv_bucket_open",
            jetstream.get_key_value(&config.bucket),
        );
        let bucket = match opened.await {
            Ok(bucket) => bucket,
            // The first worker to take a lease on this cluster creates it.
            Err(error) if crate::nats_admin::kv_bucket_missing(&error) => {
                return Ok(Self {
                    bucket: None,
                    trail: Some(LeaseTrail::EMPTY),
                });
            }
            Err(error) => return Err(error.into()),
        };
        // Only the leader's answer will do. A lagging replica could miss an
        // earlier turn's marker, which would then look like this turn's.
        let entry = harnx_metrics::time_nats_operation(
            "lease_get",
            harnx_nats_common::leader_reads::entry(&bucket, &config.key_for_session(session_id)),
        )
        .await?;
        let trail = entry.map_or(LeaseTrail::EMPTY, |entry| LeaseTrail {
            revision: entry.revision,
            held: entry.operation == kv::Operation::Put,
        });
        Ok(Self {
            bucket: Some(bucket),
            trail: Some(trail),
        })
    }
}

/// The baseline an admission read, for the first follower of its prompt. A
/// later follower publishes a new activation and reads its own: what happened
/// before that says nothing about whether a worker took it.
#[derive(Debug, Clone, Default)]
pub(crate) struct AdmissionBaseline(Arc<parking_lot::Mutex<Option<LeaseBaseline>>>);

impl AdmissionBaseline {
    pub(crate) fn new(baseline: LeaseBaseline) -> Self {
        Self(Arc::new(parking_lot::Mutex::new(Some(baseline))))
    }

    pub(crate) fn take(&self) -> Option<LeaseBaseline> {
        self.0.lock().take()
    }
}
