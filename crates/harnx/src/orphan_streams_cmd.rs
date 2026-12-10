//! Commands and report rendering for `harnx list/delete orphan-streams` (GH #2650).
//!
//! Pure grace and batch helpers keep `cleanup_remote_sessions_days: 0` and
//! `--grace-hours 0` from turning "GC disabled" into "delete every orphan
//! immediately". Unit tests cover these bounds without connecting to NATS.

use crate::cli::{DeleteOrphanStreamsArgs, ListOrphanStreamsArgs};
use crate::config::WorkingMode;
use crate::init_frontend_config;
use crate::main_runtime::CommandInterrupt;
use anyhow::{bail, ensure, Result};
use harnx_core::abort::wait_abort_signal;
use harnx_runtime::cohort_stream_orphans::{
    CohortOrphanInventory, EmptyOldStream, OrphanPrefixKind, OrphanPrefixReport,
};
use harnx_runtime::session_stream_orphans::OrphanStreamInventory;

mod cleanup_report;
pub use cleanup_report::render_cleanup_report;

fn wall_clock_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub async fn run_list_orphan_streams_command(args: &ListOrphanStreamsArgs) -> Result<()> {
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    let inventory =
        harnx_runtime::session_stream_orphans::list_orphan_session_streams(&config, &args.cluster)
            .await?;
    print!(
        "{}",
        render_orphan_inventory(&inventory, &args.cluster, wall_clock_secs())
    );
    Ok(())
}

pub(crate) async fn run_orphan_stream_delete_command(
    args: &DeleteOrphanStreamsArgs,
    interrupt: &CommandInterrupt,
) -> Result<()> {
    let config = init_frontend_config(WorkingMode::Cmd, true).await?;
    // Grace and batch bounds are validated (positivity enforced) before any
    // lease is taken or any stream is read; the pass re-validates defensively.
    let grace_secs = resolve_grace_secs(args.grace_hours, config.cleanup_remote_sessions_days)?;
    let max_deletions = resolve_max_deletions(args.max)?;
    let options = harnx_runtime::session_stream_gc::OrphanStreamCleanupOptions {
        idle_secs: grace_secs,
        max_deletions,
    };

    // Hold the same leader lease as the hourly session-metadata GC, so the
    // CLI cannot run a concurrent orphan batch against the same streams. No
    // epoch-hour dedup marker: the operator asked for this pass explicitly.
    let lease =
        harnx_runtime::remote_session_cleanup::acquire_session_gc_lease(&config, &args.cluster)
            .await?;
    let Some(lease) = lease else {
        anyhow::bail!(
            "the session metadata GC lease on cluster '{}' is held by another pass \
             (worker or CLI); retry when it completes",
            args.cluster
        );
    };

    // After admission, keep the lease release on the awaited exit path.
    let abort = interrupt.handle_in_command();
    let cleanup = tokio::select! {
        result = harnx_runtime::session_stream_gc::cleanup_orphan_sessions(
            &config, &args.cluster, wall_clock_secs(), &options,
        ) => result,
        _ = wait_abort_signal(abort) => Err(anyhow::anyhow!("interrupted by user")),
    };
    if let Err(error) = lease.release().await {
        log::warn!(
            "orphan stream cleanup lease release failed: cluster='{}' err={error:#}",
            args.cluster
        );
    }
    let report = cleanup?;

    print!(
        "{}",
        render_cleanup_report(report, &args.cluster, grace_secs, max_deletions)
    );
    Ok(())
}

const SECONDS_PER_HOUR: u64 = 60 * 60;
const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;

/// Resolve the orphan grace period, in seconds: how long a stream must have
/// gone without a write before it is deleted.
///
/// An explicit `--grace-hours` wins over the configured retention
/// (`cleanup_remote_sessions_days`). `Some(0)` retention means "GC disabled"
/// everywhere else in the product, so it never silently becomes a zero-hour
/// grace window here: an operator on a disabled-GC cluster must pass
/// `--grace-hours` with a deliberate positive value instead. Zero hours is
/// rejected outright — "delete every orphan right now, however recently it
/// was written" is exactly the batch the grace period exists to prevent.
pub fn resolve_grace_secs(grace_hours: Option<u64>, retention_days: Option<u64>) -> Result<u64> {
    if let Some(hours) = grace_hours {
        ensure!(
            hours > 0,
            "--grace-hours must be positive; 0 would delete every orphan stream \
             immediately, however recently it was written"
        );
        return Ok(hours.saturating_mul(SECONDS_PER_HOUR));
    }
    match retention_days {
        Some(days) if days > 0 => Ok(days.saturating_mul(SECONDS_PER_DAY)),
        // Retention absent or explicitly disabled: require an explicit grace.
        _ => bail!(
            "no orphan grace period configured: pass --grace-hours <n> or set \
             cleanup_remote_sessions_days to a positive value (0 disables the session GC \
             entirely and provides no grace window)"
        ),
    }
}

/// The grace period in whole hours, for report headers.
pub fn grace_secs_to_hours(grace_secs: u64) -> u64 {
    grace_secs / SECONDS_PER_HOUR
}

/// Bound the per-run deletion batch. Zero is rejected: it is not "delete
/// everything", but it is also not a bound, and the batch cap is the only
/// thing spreading a bad-inventory blast radius across hourly passes.
/// Deliberately unbounded above: `--max` is the documented incident-recovery
/// dial, and an arbitrary ceiling would just surprise an operator mid-fire.
pub fn resolve_max_deletions(max: usize) -> Result<usize> {
    ensure!(
        max > 0,
        "--max must be positive; 0 is not a valid deletion batch"
    );
    Ok(max)
}

/// `94205` -> `"1d 2h"`. Coarse on purpose: the numbers are diagnostic.
pub fn format_age_secs(age_secs: u64) -> String {
    let days = age_secs / SECONDS_PER_DAY;
    let hours = (age_secs % SECONDS_PER_DAY) / SECONDS_PER_HOUR;
    let minutes = (age_secs % SECONDS_PER_HOUR) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// Unix seconds -> RFC 3339 (UTC, second precision), falling back to the raw
/// number for values `chrono` cannot represent.
pub fn format_unix_secs(secs: u64) -> String {
    match chrono::DateTime::from_timestamp(secs as i64, 0) {
        Some(time) => time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        None => secs.to_string(),
    }
}

/// The `SESSION_` section of the dry-run report.
fn render_legacy_inventory(
    out: &mut String,
    inventory: &OrphanStreamInventory,
    cluster: &str,
    now_unix_secs: u64,
) {
    out.push_str(&format!(
        "SESSION_ streams with no session metadata on cluster '{cluster}' \
         (dry run, nothing is deleted):\n"
    ));
    if inventory.orphans.is_empty() && inventory.unmapped.is_empty() {
        out.push_str("  none\n");
        return;
    }
    for orphan in &inventory.orphans {
        out.push_str(&format!("{}\n", orphan.stream_name));
        out.push_str(&format!("  storage key:    {}\n", orphan.storage_key));
        out.push_str(&format!(
            "  created:        {} (age {})\n",
            format_unix_secs(orphan.created_unix_secs),
            format_age_secs(now_unix_secs.saturating_sub(orphan.created_unix_secs))
        ));
        out.push_str(&format!("  messages:       {}\n", orphan.messages));
        out.push_str(&format!("  bytes:          {}\n", orphan.bytes));
        out.push_str(&format!(
            "  last message:   {}\n",
            orphan
                .last_message_unix_secs
                .map(format_unix_secs)
                .as_deref()
                .unwrap_or("(none)")
        ));
        push_guard_lines(
            out,
            orphan.session_lease_present,
            orphan.a2a_lease_present,
            orphan.a2a_unresolved_tasks,
        );
    }
    if !inventory.unmapped.is_empty() {
        out.push_str(
            "\nSESSION_ streams that cannot be mapped to a session key \
             (kept for manual review):\n",
        );
        for unmapped in &inventory.unmapped {
            out.push_str(&format!("  {}\n", unmapped.stream_name));
            out.push_str(&format!("    subjects: {}\n", unmapped.subjects.join(", ")));
            out.push_str(&format!("    reason:   {}\n", unmapped.reason));
        }
    }
}

/// Dry-run report for `harnx list orphan-streams`. The cohort section is
/// left out when the cluster has no `SESSIONS_` stream, so such a cluster
/// reports exactly what it did before cohort streams existed.
pub fn render_orphan_inventory(
    inventory: &OrphanStreamInventory,
    cluster: &str,
    now_unix_secs: u64,
) -> String {
    let mut out = String::new();
    render_legacy_inventory(&mut out, inventory, cluster, now_unix_secs);
    if !inventory.cohort.is_empty() {
        render_cohort_inventory(&mut out, &inventory.cohort, cluster, now_unix_secs);
    }
    out
}

fn render_cohort_inventory(
    out: &mut String,
    cohort: &CohortOrphanInventory,
    cluster: &str,
    now_unix_secs: u64,
) {
    out.push_str(&format!(
        "\nCohort session logs that no session record names on cluster '{cluster}' \
         (dry run, nothing is deleted):\n"
    ));
    let empty_streams: Vec<_> = cohort
        .streams
        .iter()
        .filter(|stream| stream.messages == 0)
        .collect();
    if cohort.orphans.is_empty() && empty_streams.is_empty() && cohort.unmapped.is_empty() {
        out.push_str("  none\n");
        return;
    }
    for orphan in &cohort.orphans {
        render_orphan_prefix(out, orphan, now_unix_secs);
    }
    for stream in empty_streams {
        let note = match stream.empty_old {
            None => "",
            Some(EmptyOldStream::Eligible) => ", eligible for removal",
            Some(EmptyOldStream::NamedByRecord) => ", kept: a session record names it",
        };
        out.push_str(&format!("{}: empty{note}\n", stream.stream_name));
    }
    if !cohort.unmapped.is_empty() {
        out.push_str(
            "\nCohort streams and subjects that cannot be mapped to a session \
             (kept for manual review):\n",
        );
        for unmapped in &cohort.unmapped {
            out.push_str(&format!("  {}\n", unmapped.stream_name));
            if let Some(subject) = &unmapped.subject {
                out.push_str(&format!("    subject:  {subject}\n"));
            }
            out.push_str(&format!("    reason:   {}\n", unmapped.reason));
        }
    }
}

/// One orphan prefix. The guard lines describe the orphan session only when
/// no record has the key: a superseded prefix's key belongs to a live
/// session, whose leases say nothing about the prefix.
fn render_orphan_prefix(out: &mut String, orphan: &OrphanPrefixReport, now_unix_secs: u64) {
    let kind = match orphan.kind {
        OrphanPrefixKind::NoRecord => "no session record",
        OrphanPrefixKind::Superseded => "session created again",
    };
    out.push_str(&format!("{}\n", orphan.prefix));
    out.push_str(&format!("  storage key:    {}\n", orphan.storage_key));
    out.push_str(&format!("  kind:           {kind}\n"));
    out.push_str(&format!("  entries:        {}\n", orphan.entries));
    out.push_str(&format!(
        "  last write:     {} (age {})\n",
        format_unix_secs(orphan.last_write_unix_secs),
        format_age_secs(now_unix_secs.saturating_sub(orphan.last_write_unix_secs))
    ));
    if orphan.kind == OrphanPrefixKind::NoRecord {
        push_guard_lines(
            out,
            orphan.session_lease_present,
            orphan.a2a_lease_present,
            orphan.a2a_unresolved_tasks,
        );
    }
}

fn push_guard_lines(out: &mut String, session_lease: bool, a2a_lease: bool, a2a_unresolved: bool) {
    out.push_str(&format!(
        "  session lease:  {}\n",
        yes_no(session_lease, "present", "no")
    ));
    out.push_str(&format!(
        "  a2a lease:      {}\n",
        yes_no(a2a_lease, "present", "no")
    ));
    out.push_str(&format!(
        "  a2a unresolved: {}\n",
        yes_no(a2a_unresolved, "yes", "no")
    ));
}

fn yes_no<'a>(flag: bool, yes: &'a str, no: &'a str) -> &'a str {
    if flag {
        yes
    } else {
        no
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_runtime::cohort_stream_gc::CohortCleanupStats;
    use harnx_runtime::cohort_stream_orphans::{CohortStreamReport, UnmappedCohortReport};
    use harnx_runtime::session_stream_gc::DEFAULT_MAX_ORPHAN_DELETIONS_PER_RUN;
    use harnx_runtime::session_stream_gc::{OrphanCleanupReport, OrphanStreamCleanupStats};
    use harnx_runtime::session_stream_orphans::{OrphanStreamReport, UnmappedStreamReport};

    fn assert_contains_all(text: &str, fragments: &[&str]) {
        for fragment in fragments {
            assert!(text.contains(fragment), "missing {fragment:?} in {text:?}");
        }
    }

    #[test]
    fn explicit_grace_hours_win_and_must_be_positive() {
        assert_eq!(resolve_grace_secs(Some(48), Some(1)).unwrap(), 48 * 3_600);
        assert_eq!(resolve_grace_secs(Some(48), None).unwrap(), 48 * 3_600);
        let rejected = resolve_grace_secs(Some(0), None).unwrap_err();
        assert!(
            rejected
                .to_string()
                .contains("--grace-hours must be positive"),
            "zero hours must be rejected, got: {rejected:#}"
        );
    }

    #[test]
    fn zero_retention_is_disabled_not_zero_grace() {
        // The GC-disabled sentinel must not become a zero-hour grace window.
        let rejected = resolve_grace_secs(None, Some(0)).unwrap_err();
        assert!(rejected.to_string().contains("no orphan grace period"));
        assert_eq!(
            resolve_grace_secs(None, Some(3)).unwrap(),
            3 * SECONDS_PER_DAY
        );
        assert_eq!(resolve_grace_secs(None, Some(1)).unwrap(), SECONDS_PER_DAY);
    }

    #[test]
    fn missing_grace_is_an_error() {
        assert!(resolve_grace_secs(None, None).is_err());
    }

    #[test]
    fn explicit_grace_overrides_disabled_retention() {
        // Operator on a disabled-GC cluster can still run a scoped cleanup.
        assert_eq!(resolve_grace_secs(Some(6), Some(0)).unwrap(), 6 * 3_600);
    }

    #[test]
    fn max_deletions_must_be_positive() {
        assert_eq!(resolve_max_deletions(2).unwrap(), 2);
        assert!(resolve_max_deletions(0).is_err());
        assert_eq!(
            resolve_max_deletions(DEFAULT_MAX_ORPHAN_DELETIONS_PER_RUN).unwrap(),
            DEFAULT_MAX_ORPHAN_DELETIONS_PER_RUN
        );
    }

    #[test]
    fn age_formatting() {
        // Days swallow the minutes.
        for (secs, expected) in [(0, "0m"), (600, "10m"), (7_500, "2h 5m"), (94_200, "1d 2h")] {
            assert_eq!(format_age_secs(secs), expected, "age {secs}");
        }
    }

    #[test]
    fn unix_seconds_formatting() {
        assert_eq!(format_unix_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs(1_736_000_000).as_str(),
            "2025-01-04T14:13:20Z"
        );
        // Out-of-range values fall back to the raw number rather than panic.
        // i64::MAX is a valid `as i64` cast that chrono cannot map to a year.
        assert_eq!(format_unix_secs(i64::MAX as u64), i64::MAX.to_string());
    }

    fn report(key: &str) -> OrphanStreamReport {
        OrphanStreamReport {
            stream_name: format!("SESSION_{key}"),
            storage_key: key.to_string(),
            created_unix_secs: 1_736_000_000,
            messages: 0,
            bytes: 0,
            last_message_unix_secs: None,
            session_lease_present: false,
            a2a_lease_present: false,
            a2a_unresolved_tasks: false,
        }
    }

    #[test]
    fn empty_inventory_renders_none() {
        let inventory = OrphanStreamInventory::default();
        let text = render_orphan_inventory(&inventory, "prod", 0);
        assert!(text.contains("dry run, nothing is deleted"));
        assert!(text.contains("  none"));
        assert!(!text.contains("manual review"));
    }

    #[test]
    fn inventory_renders_orphans_and_unmapped() {
        let inventory = OrphanStreamInventory {
            orphans: vec![
                report("alpha"),
                OrphanStreamReport {
                    session_lease_present: true,
                    a2a_unresolved_tasks: true,
                    ..report("beta")
                },
            ],
            unmapped: vec![UnmappedStreamReport {
                stream_name: "SESSION_unmappable".into(),
                subjects: vec!["not.a.session.subject".into()],
                reason: "no subject".into(),
            }],
            cohort: Default::default(),
        };
        let text = render_orphan_inventory(&inventory, "prod", 1_736_086_400);
        assert_contains_all(
            &text,
            &[
                "SESSION_alpha",
                "storage key:    alpha",
                "last message:   (none)",
                "session lease:  present",
                "a2a unresolved: yes",
                "SESSION_unmappable",
                "reason:   no subject",
            ],
        );
    }

    #[test]
    fn an_inventory_without_cohort_streams_renders_as_before() {
        assert_eq!(
            render_orphan_inventory(&OrphanStreamInventory::default(), "prod", 0),
            "SESSION_ streams with no session metadata on cluster 'prod' \
             (dry run, nothing is deleted):\n  none\n"
        );
        let inventory = OrphanStreamInventory {
            orphans: vec![report("alpha")],
            unmapped: vec![UnmappedStreamReport {
                stream_name: "SESSION_unmappable".into(),
                subjects: vec!["not.a.session.subject".into()],
                reason: "no subject".into(),
            }],
            ..Default::default()
        };
        assert_eq!(
            render_orphan_inventory(&inventory, "prod", 1_736_086_400),
            "SESSION_ streams with no session metadata on cluster 'prod' \
             (dry run, nothing is deleted):\n\
             SESSION_alpha\n\
             \x20 storage key:    alpha\n\
             \x20 created:        2025-01-04T14:13:20Z (age 1d 0h)\n\
             \x20 messages:       0\n\
             \x20 bytes:          0\n\
             \x20 last message:   (none)\n\
             \x20 session lease:  no\n\
             \x20 a2a lease:      no\n\
             \x20 a2a unresolved: no\n\
             \n\
             SESSION_ streams that cannot be mapped to a session key (kept for manual review):\n\
             \x20 SESSION_unmappable\n\
             \x20   subjects: not.a.session.subject\n\
             \x20   reason:   no subject\n"
        );
    }

    const PREFIX: &str = "slog.20261203.athena.k1.0123456789abcdef0123456789abcdef";

    fn cohort_stream(name: &str, messages: u64) -> CohortStreamReport {
        CohortStreamReport {
            stream_name: name.into(),
            date: chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
            messages,
            bytes: messages * 100,
            prefixes: usize::from(messages > 0),
            empty_old: None,
        }
    }

    fn prefix_report(kind: OrphanPrefixKind) -> OrphanPrefixReport {
        OrphanPrefixReport {
            stream_name: "SESSIONS_20261203_athena".into(),
            prefix: PREFIX.into(),
            storage_key: "k1".into(),
            incarnation: "0123456789abcdef0123456789abcdef".into(),
            kind,
            entries: 3,
            last_write_unix_secs: 1_736_000_000,
            session_lease_present: true,
            a2a_lease_present: false,
            a2a_unresolved_tasks: true,
        }
    }

    fn with_cohort(cohort: CohortOrphanInventory) -> OrphanStreamInventory {
        OrphanStreamInventory {
            cohort,
            ..Default::default()
        }
    }

    #[test]
    fn cohort_orphans_render_in_their_own_section() {
        let inventory = with_cohort(CohortOrphanInventory {
            streams: vec![
                cohort_stream("SESSIONS_20261203_athena", 3),
                cohort_stream("SESSIONS_20261202_athena", 0),
            ],
            orphans: vec![prefix_report(OrphanPrefixKind::NoRecord)],
            unmapped: vec![
                UnmappedCohortReport {
                    stream_name: "SESSIONS_20261203_handmade".into(),
                    subject: None,
                    reason: "foreign subjects".into(),
                },
                UnmappedCohortReport {
                    stream_name: "SESSIONS_20261203_athena".into(),
                    subject: Some("slog.20261203.athena.k2.bad.1".into()),
                    reason: "not a prefix".into(),
                },
            ],
        });

        let text = render_orphan_inventory(&inventory, "prod", 1_736_086_400);

        assert_eq!(
            text,
            "SESSION_ streams with no session metadata on cluster 'prod' \
             (dry run, nothing is deleted):\n  none\n\
             \n\
             Cohort session logs that no session record names on cluster 'prod' \
             (dry run, nothing is deleted):\n\
             slog.20261203.athena.k1.0123456789abcdef0123456789abcdef\n\
             \x20 storage key:    k1\n\
             \x20 kind:           no session record\n\
             \x20 entries:        3\n\
             \x20 last write:     2025-01-04T14:13:20Z (age 1d 0h)\n\
             \x20 session lease:  present\n\
             \x20 a2a lease:      no\n\
             \x20 a2a unresolved: yes\n\
             SESSIONS_20261202_athena: empty\n\
             \n\
             Cohort streams and subjects that cannot be mapped to a session \
             (kept for manual review):\n\
             \x20 SESSIONS_20261203_handmade\n\
             \x20   reason:   foreign subjects\n\
             \x20 SESSIONS_20261203_athena\n\
             \x20   subject:  slog.20261203.athena.k2.bad.1\n\
             \x20   reason:   not a prefix\n"
        );
    }

    #[test]
    fn an_old_empty_stream_is_reported_as_eligible_or_kept() {
        let empty_old = |name: &str, empty_old| CohortStreamReport {
            empty_old,
            ..cohort_stream(name, 0)
        };
        let inventory = with_cohort(CohortOrphanInventory {
            streams: vec![
                empty_old("SESSIONS_20261204_athena", None),
                empty_old("SESSIONS_20261203_athena", Some(EmptyOldStream::Eligible)),
                empty_old(
                    "SESSIONS_20261202_athena",
                    Some(EmptyOldStream::NamedByRecord),
                ),
            ],
            ..Default::default()
        });

        let text = render_orphan_inventory(&inventory, "prod", 0);

        assert!(
            text.ends_with(
                "(dry run, nothing is deleted):\n\
                 SESSIONS_20261204_athena: empty\n\
                 SESSIONS_20261203_athena: empty, eligible for removal\n\
                 SESSIONS_20261202_athena: empty, kept: a session record names it\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_superseded_prefix_renders_without_guard_lines() {
        let inventory = with_cohort(CohortOrphanInventory {
            streams: vec![cohort_stream("SESSIONS_20261203_athena", 3)],
            orphans: vec![prefix_report(OrphanPrefixKind::Superseded)],
            unmapped: Vec::new(),
        });

        let text = render_orphan_inventory(&inventory, "prod", 1_736_086_400);

        assert!(
            text.ends_with(
                "slog.20261203.athena.k1.0123456789abcdef0123456789abcdef\n\
                 \x20 storage key:    k1\n\
                 \x20 kind:           session created again\n\
                 \x20 entries:        3\n\
                 \x20 last write:     2025-01-04T14:13:20Z (age 1d 0h)\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_cohort_section_with_nothing_to_report_renders_none() {
        let inventory = with_cohort(CohortOrphanInventory {
            streams: vec![cohort_stream("SESSIONS_20261203_athena", 3)],
            ..Default::default()
        });

        let text = render_orphan_inventory(&inventory, "prod", 0);

        assert!(
            text.ends_with(
                "Cohort session logs that no session record names on cluster 'prod' \
                 (dry run, nothing is deleted):\n  none\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn cleanup_report_counts_every_field() {
        let stats = OrphanStreamCleanupStats {
            streams: 20,
            idle: 15,
            deleted: 5,
            skipped_recent: 2,
            skipped_active: 3,
            skipped_metadata: 1,
            deferred: 3,
            unmapped: 0,
            errors: 0,
        };
        let text = render_cleanup_report(&stats, "prod", 48 * 3_600, 5);
        assert_contains_all(
            &text,
            &[
                "streams=20",
                "idle=15",
                "deleted=5",
                "deferred=3",
                "grace=48h",
                "deferred to the next",
            ],
        );
    }

    #[test]
    fn a_cleanup_without_cohort_streams_renders_as_before() {
        let stats = OrphanStreamCleanupStats {
            streams: 3,
            idle: 2,
            deleted: 1,
            deferred: 1,
            unmapped: 1,
            ..Default::default()
        };
        let report = OrphanCleanupReport {
            streams: stats.clone(),
            cohort: CohortCleanupStats::default(),
        };
        let expected = "Orphan session stream cleanup on cluster 'prod' (grace=24h, max=1): \
             streams=3 idle=2 deleted=1 skipped_recent=0 skipped_active=0 skipped_metadata=0 \
             deferred=1 unmapped=1 errors=0\n\
             Unmappable streams are reported and never deleted automatically; see \
             'harnx list orphan-streams --cluster prod'.\n\
             1 candidates were beyond this run's batch limit and are deferred to the next \
             pass; re-run the command until the backlog clears, or pass a larger --max.\n";
        assert_eq!(
            render_cleanup_report(report, "prod", SECONDS_PER_DAY, 1),
            expected
        );
        assert_eq!(
            render_cleanup_report(&stats, "prod", SECONDS_PER_DAY, 1),
            expected
        );
    }

    #[test]
    fn the_cohort_block_reports_purges_and_kept() {
        let report = OrphanCleanupReport {
            streams: OrphanStreamCleanupStats::default(),
            cohort: CohortCleanupStats {
                streams: 2,
                prefixes: 9,
                idle_orphans: 6,
                purged: 3,
                entries_purged: 40,
                sessions_deleted: 1,
                skipped_recent: 1,
                skipped_active: 1,
                skipped_metadata: 1,
                deferred: 1,
                kept_unlisted: 0,
                unmapped: 2,
                streams_deleted: 1,
                errors: 0,
            },
        };

        let text = render_cleanup_report(report, "prod", SECONDS_PER_DAY, 3);

        assert!(
            text.ends_with(
                "Cohort session log cleanup on cluster 'prod': streams=2 prefixes=9 \
                 idle_orphans=6 purged=3 entries_purged=40 sessions_deleted=1 \
                 streams_deleted=1 skipped_recent=1 skipped_active=1 skipped_metadata=1 deferred=1 unmapped=2 \
                 errors=0\n\
                 Unmappable cohort streams and subjects are reported and never purged; see \
                 'harnx list orphan-streams --cluster prod'.\n\
                 1 cohort prefixes were beyond this run's batch limit and are deferred to the \
                 next pass.\n"
            ),
            "{text}"
        );
        assert!(
            text.starts_with("Orphan session stream cleanup on cluster 'prod'"),
            "{text}"
        );
    }

    #[test]
    fn prefixes_an_incomplete_cohort_listing_kept_are_not_blamed_on_the_batch_limit() {
        let report = OrphanCleanupReport {
            streams: OrphanStreamCleanupStats::default(),
            cohort: CohortCleanupStats {
                streams: 2,
                prefixes: 3,
                idle_orphans: 2,
                kept_unlisted: 2,
                unmapped: 1,
                ..Default::default()
            },
        };

        let text = render_cleanup_report(report, "prod", SECONDS_PER_DAY, 3);

        assert!(
            text.ends_with(
                "Cohort session log cleanup on cluster 'prod': streams=2 prefixes=3 \
                 idle_orphans=2 purged=0 entries_purged=0 sessions_deleted=0 \
                 streams_deleted=0 skipped_recent=0 skipped_active=0 skipped_metadata=0 \
                 deferred=0 kept_unlisted=2 unmapped=1 errors=0\n\
                 Unmappable cohort streams and subjects are reported and never purged; see \
                 'harnx list orphan-streams --cluster prod'.\n\
                 2 cohort prefixes whose session has no record are kept: a SESSIONS_ stream \
                 could not be read as a cohort stream or listed, so they wait until it can \
                 be; see 'harnx list orphan-streams --cluster prod'.\n"
            ),
            "{text}"
        );
        assert!(!text.contains("batch limit"), "{text}");
    }

    #[test]
    fn cleanup_report_without_unmapped_or_deferred_stays_quiet() {
        let stats = OrphanStreamCleanupStats {
            streams: 2,
            idle: 2,
            deleted: 2,
            ..Default::default()
        };
        let text = render_cleanup_report(&stats, "prod", SECONDS_PER_DAY, 5);
        assert_contains_all(&text, &["idle=2 deleted=2", "deferred=0"]);
        for absent in ["Unmappable streams", "deferred to the next"] {
            assert!(!text.contains(absent), "unexpected {absent:?} in {text:?}");
        }
    }
}
