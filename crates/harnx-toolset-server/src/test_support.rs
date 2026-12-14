//! Opt-in integration-test seams. Not enabled by normal server builds.
use harnx_core::execution_context::ExecutionContextObservation;
use std::{sync::OnceLock, time::SystemTime};

static PROVENANCE_TIME: OnceLock<SystemTime> = OnceLock::new();

/// Fix the dispatch provenance clock for one nextest test process.
///
/// Call before starting the server. Only time is replaced: dispatch still strips
/// supplied provenance, attests route identity, validates the observation and
/// enforces the final serialized budget. Requires nextest's process isolation.
// qual:test_helper
pub fn set_provenance_time(time: SystemTime) {
    harnx_core::require_nextest();
    assert!(
        PROVENANCE_TIME.set(time).is_ok(),
        "provenance clock already set"
    );
}

pub(crate) fn apply_provenance_time(observation: &mut ExecutionContextObservation) {
    if let (Some(time), Some(provenance)) = (PROVENANCE_TIME.get(), &mut observation.provenance) {
        provenance.worker_received_at = (*time).into();
    }
}
