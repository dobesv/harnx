//! The result report of `harnx delete orphan-streams`.

use super::grace_secs_to_hours;
use harnx_runtime::cohort_stream_gc::CohortCleanupStats;
use harnx_runtime::session_stream_gc::{OrphanCleanupReport, OrphanStreamCleanupStats};

/// Result report for `harnx delete orphan-streams`. The cohort block is left
/// out when the cluster has no `SESSIONS_` stream, so such a cluster reports
/// exactly what it did before cohort streams existed.
pub fn render_cleanup_report(
    report: impl Into<OrphanCleanupReport>,
    cluster: &str,
    grace_secs: u64,
    max_deletions: usize,
) -> String {
    let report = report.into();
    let mut out = render_stream_cleanup(&report.streams, cluster, grace_secs, max_deletions);
    if report.cohort.streams > 0 {
        render_cohort_cleanup(&mut out, &report.cohort, cluster);
    }
    out
}

/// The `SESSION_` sweep's counters and notes.
fn render_stream_cleanup(
    stats: &OrphanStreamCleanupStats,
    cluster: &str,
    grace_secs: u64,
    max_deletions: usize,
) -> String {
    let mut out = format!(
        "Orphan session stream cleanup on cluster '{cluster}' \
         (grace={}h, max={max_deletions}): streams={} idle={} deleted={} \
         skipped_recent={} skipped_active={} skipped_metadata={} deferred={} \
         unmapped={} errors={}\n",
        grace_secs_to_hours(grace_secs),
        stats.streams,
        stats.idle,
        stats.deleted,
        stats.skipped_recent,
        stats.skipped_active,
        stats.skipped_metadata,
        stats.deferred,
        stats.unmapped,
        stats.errors
    );
    if stats.unmapped > 0 {
        out.push_str(&format!(
            "Unmappable streams are reported and never deleted automatically; see \
             'harnx list orphan-streams --cluster {cluster}'.\n"
        ));
    }
    if stats.deferred > 0 {
        out.push_str(&format!(
            "{} candidates were beyond this run's batch limit and are deferred to the next \
             pass; re-run the command until the backlog clears, or pass a larger --max.\n",
            stats.deferred
        ));
    }
    out
}

/// The cohort prefix sweep's counters, with the same notes as the stream
/// sweep's for what it left unmapped or deferred, and one for what an
/// incomplete listing kept. That counter is printed only when there is one,
/// so the line reads as it always has otherwise.
fn render_cohort_cleanup(out: &mut String, stats: &CohortCleanupStats, cluster: &str) {
    let kept_unlisted = match stats.kept_unlisted {
        0 => String::new(),
        count => format!(" kept_unlisted={count}"),
    };
    out.push_str(&format!(
        "Cohort session log cleanup on cluster '{cluster}': streams={} prefixes={} \
         idle_orphans={} purged={} entries_purged={} sessions_deleted={} streams_deleted={} \
         skipped_recent={} skipped_active={} skipped_metadata={} deferred={}{kept_unlisted} \
         unmapped={} errors={}\n",
        stats.streams,
        stats.prefixes,
        stats.idle_orphans,
        stats.purged,
        stats.entries_purged,
        stats.sessions_deleted,
        stats.streams_deleted,
        stats.skipped_recent,
        stats.skipped_active,
        stats.skipped_metadata,
        stats.deferred,
        stats.unmapped,
        stats.errors
    ));
    if stats.unmapped > 0 {
        out.push_str(&format!(
            "Unmappable cohort streams and subjects are reported and never purged; see \
             'harnx list orphan-streams --cluster {cluster}'.\n"
        ));
    }
    if stats.deferred > 0 {
        out.push_str(&format!(
            "{} cohort prefixes were beyond this run's batch limit and are deferred to the \
             next pass.\n",
            stats.deferred
        ));
    }
    if stats.kept_unlisted > 0 {
        out.push_str(&format!(
            "{} cohort prefixes whose session has no record are kept: a SESSIONS_ stream could \
             not be read as a cohort stream or listed, so they wait until it can be; see \
             'harnx list orphan-streams --cluster {cluster}'.\n",
            stats.kept_unlisted
        ));
    }
}
