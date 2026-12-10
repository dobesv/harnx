//! The cohort prefix sweep against a broker. Entries carry the broker's
//! clock, so a test that wants a prefix idle runs the pass at a time past
//! the window instead of waiting it out.

use super::*;
use crate::nats_lease::NatsLeaseConfig;
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_log::{stream_name_for_session, subject_for_session};
use crate::nats_session_metadata::{activity_key, SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream::{self, Context};
use futures_util::TryStreamExt;

/// Short, so [`idle_clock`] stays on the date a prefix written now has, or
/// the next one: a stream of today is then never old enough to remove.
pub(super) const IDLE_SECS: u64 = 60;

fn wall_clock_secs() -> u64 {
    chrono::Utc::now().timestamp().unsigned_abs()
}

/// A clock just past the window, so a prefix written now is idle.
pub(super) fn idle_clock() -> u64 {
    wall_clock_secs() + IDLE_SECS + 60
}

pub(super) fn options(max_deletions: usize) -> OrphanStreamCleanupOptions {
    OrphanStreamCleanupOptions {
        idle_secs: IDLE_SECS,
        max_deletions,
    }
}

// qual:test_helper
pub(super) async fn context(
    js: &Context,
    lease_store: Option<jetstream::kv::Store>,
) -> StreamGcContext {
    let metadata_store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    StreamGcContext::from_parts(js.clone(), metadata_store, lease_store)
}

/// A pass over the `SESSIONS_` streams one listing of the broker returns,
/// as the `SESSION_` sweep's listing hands them over.
pub(super) async fn pass(
    ctx: &StreamGcContext,
    now: u64,
    options: &OrphanStreamCleanupOptions,
) -> CohortCleanupStats {
    let streams: Vec<StreamInfo> = ctx
        .jetstream
        .streams()
        .try_filter(|info| {
            std::future::ready(crate::cohort_stream_orphans::is_cohort_stream(&info.config))
        })
        .try_collect()
        .await
        .unwrap();
    cohort_cleanup_pass(ctx, &streams, now, options).await
}

// qual:test_helper
async fn sweep(js: &Context, now: u64, max_deletions: usize) -> CohortCleanupStats {
    pass(&context(js, None).await, now, &options(max_deletions)).await
}

/// A cohort session whose record is gone, holding `entries` entries.
// qual:test_helper
async fn orphan_with_entries(js: &Context, entries: u64) -> (SessionMetadata, CohortLocation) {
    let (metadata, location) = session_with_entries(js, entries).await;
    purge_record(js, &metadata.storage_key()).await;
    (metadata, location)
}

/// How many entries the stream holds under `location`'s prefix, counted at
/// the stream rather than read through a log handle.
// qual:test_helper
pub(super) async fn entries_under(js: &Context, location: &CohortLocation) -> usize {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .info_with_subjects(location.entries_filter())
        .await
        .unwrap()
        .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
        .await
        .unwrap()
}

/// A context whose lease bucket holds a session lease on `storage_key`.
// qual:test_helper
async fn leased_context(js: &Context, storage_key: &str) -> StreamGcContext {
    let leases = js
        .create_key_value(jetstream::kv::Config {
            bucket: "harnx_leases".into(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    leases
        .put(
            NatsLeaseConfig::default().key_for_session(storage_key),
            "held".into(),
        )
        .await
        .unwrap();
    context(js, Some(leases)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_prefix_with_no_record_is_purged_with_the_keys_leftovers() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (orphan, location) = orphan_with_entries(&js, 3).await;
    let key = orphan.storage_key();
    let metadata = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    metadata
        .kv_store()
        .put(activity_key(&key), "left behind".into())
        .await
        .unwrap();
    let plans = harnx_blob_store::plans::ensure_plans_bucket(&js, 1)
        .await
        .unwrap();
    let plan_key = format!("plan/{key}/test/index.md");
    plans.put(&plan_key, "# Left behind".into()).await.unwrap();

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            idle_orphans: 1,
            purged: 1,
            entries_purged: 3,
            sessions_deleted: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &location).await, 0);
    assert_eq!(
        metadata.kv_store().get(activity_key(&key)).await.unwrap(),
        None
    );
    assert_eq!(plans.get(&plan_key).await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_written_within_the_window_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = orphan_with_entries(&js, 2).await;

    let stats = sweep(&js, wall_clock_secs(), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &location).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphan_key_held_by_a_lease_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (orphan, location) = orphan_with_entries(&js, 2).await;
    let ctx = leased_context(&js, &orphan.storage_key()).await;

    let stats = pass(&ctx, idle_clock(), &options(5)).await;

    assert_eq!(
        (stats.idle_orphans, stats.skipped_active, stats.purged),
        (1, 1, 0)
    );
    assert_eq!(entries_under(&js, &location).await, 2);
}

/// The prefix is idle and the key's own `SESSION_` stream, written two
/// seconds later, is not: the window ends between them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphan_key_with_a_recent_own_stream_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (orphan, location) = orphan_with_entries(&js, 2).await;
    let key = orphan.storage_key();
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    let stream_name = stream_name_for_session(&key);
    js.create_stream(jetstream::stream::Config {
        name: stream_name.clone(),
        subjects: vec![subject_for_session(&key)],
        ..Default::default()
    })
    .await
    .unwrap();
    js.publish(subject_for_session(&key), "entry".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let mut own = js.get_stream(&stream_name).await.unwrap();
    let written = crate::session_stream_gc::last_write_unix_secs(own.info().await.unwrap());
    let ctx = context(&js, None).await;
    let window = OrphanStreamCleanupOptions {
        idle_secs: 1,
        max_deletions: 5,
    };

    let stats = pass(&ctx, written, &window).await;

    assert_eq!(
        (stats.idle_orphans, stats.skipped_recent, stats.purged),
        (1, 1, 0)
    );
    assert_eq!(entries_under(&js, &location).await, 2);
    assert!(js.get_stream(&stream_name).await.is_ok());
}

/// The live session's lease belongs to the new incarnation and says nothing
/// about the old prefix.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_superseded_prefix_is_purged_and_the_new_incarnation_keeps_its_entries() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, old) = session_with_entries(&js, 2).await;
    let new = created_again_with_an_entry(&js, &metadata, &old).await;
    let key = metadata.storage_key();
    let ctx = leased_context(&js, &key).await;

    let stats = pass(&ctx, idle_clock(), &options(5)).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 2,
            idle_orphans: 1,
            purged: 1,
            entries_purged: 2,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &old).await, 0);
    assert_eq!(entries_under(&js, &new).await, 1);
    assert!(ctx.metadata_present(&key).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_location_a_live_record_names_is_left_alone() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 2).await;
    let closed = CohortLocation {
        closed: true,
        ..location.clone()
    };
    put_record(&js, &with_location(&metadata, &closed)).await;

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &location).await, 2);
}

/// The guarded purge reads the record again, from the leader, just before
/// purging: a record written after the listing found the prefix orphaned
/// keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_written_after_the_listing_keeps_its_prefix() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = orphan_with_entries(&js, 2).await;
    put_record(&js, &metadata).await;
    let ctx = context(&js, None).await;
    let window = OrphanStreamCleanupWindow {
        now_unix_secs: idle_clock(),
        idle_secs: IDLE_SECS,
    };

    let purged = purge_orphan_prefix_guarded(&ctx, &location, Siblings::Listed(&[]), window)
        .await
        .unwrap();

    assert_eq!(purged, GuardedPrefixPurge::Named);
    assert_eq!(entries_under(&js, &location).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_batch_limit_defers_the_rest() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let mut locations = Vec::new();
    for _ in 0..3 {
        locations.push(orphan_with_entries(&js, 1).await.1);
    }

    let stats = sweep(&js, idle_clock(), 2).await;

    assert_eq!(
        (stats.idle_orphans, stats.purged, stats.deferred),
        (3, 2, 1)
    );
    let mut remaining = 0;
    for location in &locations {
        remaining += entries_under(&js, location).await;
    }
    assert_eq!(remaining, 1, "one prefix waits for the next pass");

    let next = sweep(&js, idle_clock(), 2).await;
    assert_eq!((next.purged, next.deferred), (1, 0));
}

/// A `SESSIONS_` stream whose subjects are not a cohort's is never listed or
/// purged, and the streams beside it are still swept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_with_foreign_subjects_is_counted_as_unmapped_and_the_pass_goes_on() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    js.create_stream(jetstream::stream::Config {
        name: "SESSIONS_20261203_handmade".into(),
        subjects: vec!["handmade.>".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    js.publish("handmade.1", "x".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let (_, location) = orphan_with_entries(&js, 1).await;

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!(
        (stats.streams, stats.unmapped, stats.errors, stats.purged),
        (2, 1, 0, 1)
    );
    assert_eq!(entries_under(&js, &location).await, 0);
    let mut handmade = js.get_stream("SESSIONS_20261203_handmade").await.unwrap();
    assert_eq!(handmade.info().await.unwrap().state.messages, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_sessions_in_the_stream_keep_their_entries() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (live_record, live) = session_with_entries(&js, 3).await;
    // Created at the same instant, so the two share a stream even when the
    // test runs across midnight.
    let mut neighbour = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    neighbour.created_at = live_record.created_at;
    let (neighbour, orphan) = store_session(&js, neighbour, 2).await;
    purge_record(&js, &neighbour.storage_key()).await;
    assert_eq!(live.stream, orphan.stream);

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!((stats.prefixes, stats.purged), (2, 1));
    assert_eq!(entries_under(&js, &orphan).await, 0);
    assert_eq!(entries_under(&js, &live).await, 3);
}

/// A storage key no record has ever named.
pub(super) fn key_without_record() -> String {
    record(AGENT, &new_id(), SessionLogLayout::Cohort).storage_key()
}

/// The instant `unix_secs` names.
pub(super) fn instant(unix_secs: u64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(i64::try_from(unix_secs).unwrap(), 0).unwrap()
}

/// A prefix of `storage_key` in the cohort stream of `days_ago` days before
/// `reference`, holding `entries` entries, with no record naming it. Pass
/// the pass's own clock as `reference`, so the stream's age at the pass
/// does not depend on the time of day.
// qual:test_helper
pub(super) async fn prefix_days_ago(
    js: &Context,
    storage_key: &str,
    reference: chrono::DateTime<chrono::Utc>,
    days_ago: i64,
    entries: u64,
) -> CohortLocation {
    let created_at = reference - chrono::Duration::days(days_ago);
    let location = CohortLocation::mint(Some(AGENT), storage_key, created_at).unwrap();
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    store_entries(js, &location, 1, entries).await;
    location
}

/// Both prefixes are candidates. The first purges both with the cascade,
/// past a batch limit of one, and the second, already purged, is not
/// counted as deferred.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_listed_prefix_of_an_orphan_key_goes_with_its_cascade() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let now = idle_clock();
    let key = key_without_record();
    // One date before the pass's: never old enough to remove.
    let older = prefix_days_ago(&js, &key, instant(now), 1, 2).await;
    let newer = prefix_days_ago(&js, &key, instant(now), 0, 3).await;
    assert_ne!(older.stream, newer.stream);

    let stats = sweep(&js, now, 1).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 2,
            prefixes: 2,
            idle_orphans: 2,
            purged: 2,
            entries_purged: 5,
            sessions_deleted: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &older).await, 0);
    assert_eq!(entries_under(&js, &newer).await, 0);
}

/// The older prefix is idle and the newer one, written two seconds later in
/// another stream, is not: `now` is the newer prefix's own write and the
/// window one second, so the cutoff falls between the two writes. Both
/// streams hold entries throughout, so neither is ever removed, whatever
/// their age at the pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphan_key_with_a_recent_prefix_in_another_stream_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let reference = instant(wall_clock_secs());
    let key = key_without_record();
    let older = prefix_days_ago(&js, &key, reference, 1, 2).await;
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    let newer = prefix_days_ago(&js, &key, reference, 0, 1).await;
    assert_ne!(older.stream, newer.stream);
    let written = prefix_tail(&js, &newer)
        .await
        .unwrap()
        .unwrap()
        .last_write_unix_secs;
    let window = OrphanStreamCleanupOptions {
        idle_secs: 1,
        max_deletions: 5,
    };

    let stats = pass(&context(&js, None).await, written, &window).await;

    assert_eq!(
        (stats.idle_orphans, stats.skipped_recent, stats.purged),
        (1, 1, 0)
    );
    assert_eq!(entries_under(&js, &older).await, 2);
    assert_eq!(entries_under(&js, &newer).await, 1);
}

/// Stream A is a cohort stream with an idle prefix whose key has no record.
/// Stream B has a cohort stream's name and subjects and a `max_age`, so its
/// prefixes are not listed: the key may have a recent log there, and A's
/// prefix is kept. B's own idle prefix, whose key has no record either, is
/// never swept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_stream_with_changed_settings_defers_no_record_cascades() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let now = idle_clock();
    let changed = CohortLocation::mint(
        Some(AGENT),
        &key_without_record(),
        instant(now) - chrono::Duration::days(1),
    )
    .unwrap();
    js.create_stream(jetstream::stream::Config {
        max_age: std::time::Duration::from_secs(7 * 24 * 60 * 60),
        ..changed.stream_config(1).unwrap()
    })
    .await
    .unwrap();
    store_entries(&js, &changed, 1, 3).await;
    let orphan = prefix_days_ago(&js, &key_without_record(), instant(now), 0, 2).await;
    assert_ne!(orphan.stream, changed.stream);

    let stats = sweep(&js, now, 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 2,
            prefixes: 1,
            idle_orphans: 1,
            kept_unlisted: 1,
            unmapped: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &orphan).await, 2);
    assert_eq!(entries_under(&js, &changed).await, 3);
}

/// A `SESSIONS_` stream whose subjects are wider than a cohort's is not
/// listed, and could hold a recent log of any key: the idle prefix of a key
/// with no record, in a cohort stream beside it, is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_with_wider_log_subjects_defers_no_record_cascades() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    js.create_stream(jetstream::stream::Config {
        name: "SESSIONS_20200101_handmade".into(),
        subjects: vec!["slog.20200101.handmade.>".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let (_, orphan) = orphan_with_entries(&js, 2).await;

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 2,
            prefixes: 1,
            idle_orphans: 1,
            kept_unlisted: 1,
            unmapped: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &orphan).await, 2);
}

/// A first-entry subject under a prefix `mint` does not give is no listed
/// prefix, and could be a recent log of the orphan's key: the orphan's idle
/// prefix is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_entry_of_no_minted_prefix_defers_no_record_cascades() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, orphan) = orphan_with_entries(&js, 2).await;
    let (session, incarnation) = orphan.prefix.rsplit_once('.').unwrap();
    let stray = format!("{session}.{}.1", &incarnation[..31]);
    js.publish(stray, "x".into()).await.unwrap().await.unwrap();

    let stats = sweep(&js, idle_clock(), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            idle_orphans: 1,
            kept_unlisted: 1,
            unmapped: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &orphan).await, 2);
}

/// An old cohort stream holding only entry 2 of a prefix lists no session
/// log: it is counted as unmapped and, holding messages, is not removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_with_messages_but_no_first_entry_is_counted_as_unmapped() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = stream_without_a_first_entry(&js, at(STREAM_DAY)).await;

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            unmapped: 1,
            ..Default::default()
        }
    );
    assert!(stream_exists(&js, &location.stream).await);
}

/// Stream A holds an idle prefix whose key has no record. Stream B, a cohort
/// stream of the day before, holds only entry 2 of another prefix: nothing
/// lists those entries, and they could be the recent log of A's key, so A's
/// prefix is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_with_entries_but_no_first_entry_defers_no_record_cascades() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let now = idle_clock();
    let headless =
        stream_without_a_first_entry(&js, instant(now) - chrono::Duration::days(1)).await;
    let orphan = prefix_days_ago(&js, &key_without_record(), instant(now), 0, 2).await;
    assert_ne!(orphan.stream, headless.stream);

    let stats = sweep(&js, now, 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 2,
            prefixes: 1,
            idle_orphans: 1,
            kept_unlisted: 1,
            unmapped: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &orphan).await, 2);
}

/// The stream listing saw entry 2 of a prefix, and the stream was emptied
/// before the pass listed its subjects: it holds nothing to report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_emptied_after_the_stream_listing_is_not_counted_as_unmapped() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let listed_before = listed_then_emptied(&js, at(STREAM_DAY)).await;

    let stats = cohort_cleanup_pass(
        &context(&js, None).await,
        &[listed_before],
        unix(STILL_YOUNG),
        &options(5),
    )
    .await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            ..Default::default()
        }
    );
}

/// The UTC date of every stream the removal tests make, at noon.
const STREAM_DAY: &str = "2026-12-03T12:00:00Z";
/// The last instant a stream of [`STREAM_DAY`] is too young to remove.
const STILL_YOUNG: &str = "2026-12-04T23:59:59Z";
/// The first instant a stream of [`STREAM_DAY`] is old enough to remove.
const OLD_ENOUGH: &str = "2026-12-05T00:00:00Z";

fn at(rfc3339: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

fn unix(rfc3339: &str) -> u64 {
    at(rfc3339).timestamp().unsigned_abs()
}

/// A session record created at `created_at`, whose location is in that
/// day's stream, and the stream, created and left empty. The record is not
/// stored.
// qual:test_helper
async fn empty_stream_of(
    js: &Context,
    created_at: chrono::DateTime<chrono::Utc>,
) -> (SessionMetadata, CohortLocation) {
    let mut metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    metadata.created_at = created_at;
    let location = CohortLocation::mint(Some(AGENT), &metadata.storage_key(), created_at).unwrap();
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    (with_location(&metadata, &location), location)
}

// qual:test_helper
async fn stream_exists(js: &Context, name: &str) -> bool {
    match js.get_stream(name).await {
        Ok(_) => true,
        Err(error) if crate::nats_admin::stream_missing(&error.kind()) => false,
        Err(error) => panic!("could not inspect stream {name}: {error}"),
    }
}

#[test]
fn a_stream_is_old_enough_two_utc_dates_after_its_own() {
    let stream = CohortStream::parse("SESSIONS_20261203_agent__a").unwrap();

    assert!(!old_enough(&stream, unix(STILL_YOUNG)));
    assert!(old_enough(&stream, unix(OLD_ENOUGH)));
}

/// Run a pass at `now` over an empty stream of [`STREAM_DAY`] that no
/// record names; the pass's counters and whether the stream is still there.
// qual:test_helper
async fn pass_over_an_unnamed_empty_stream(js: &Context, now: &str) -> (CohortCleanupStats, bool) {
    let (_, location) = empty_stream_of(js, at(STREAM_DAY)).await;
    let stats = sweep(js, unix(now), 5).await;
    (stats, stream_exists(js, &location.stream).await)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_empty_stream_no_record_names_is_deleted() {
    let Some((_server, js)) = broker().await else {
        return;
    };

    let (stats, exists) = pass_over_an_unnamed_empty_stream(&js, OLD_ENOUGH).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            streams_deleted: 1,
            ..Default::default()
        }
    );
    assert!(!exists);
}

/// The session was created and has not written its first entry yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_empty_stream_a_record_names_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = empty_stream_of(&js, at(STREAM_DAY)).await;
    put_record(&js, &metadata).await;

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            ..Default::default()
        }
    );
    assert!(stream_exists(&js, &location.stream).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_empty_stream_a_closed_record_names_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = empty_stream_of(&js, at(STREAM_DAY)).await;
    let closed = CohortLocation {
        closed: true,
        ..location.clone()
    };
    put_record(&js, &with_location(&metadata, &closed)).await;

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!(stats.streams_deleted, 0);
    assert!(stream_exists(&js, &location.stream).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_young_empty_stream_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };

    let (stats, exists) = pass_over_an_unnamed_empty_stream(&js, STILL_YOUNG).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            ..Default::default()
        }
    );
    assert!(exists);
}

/// The entries are written after [`OLD_ENOUGH`] by the broker's clock, so
/// the prefix is not idle and is kept too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_stream_with_entries_is_kept() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = empty_stream_of(&js, at(STREAM_DAY)).await;
    store_entries(&js, &location, 1, 2).await;

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            ..Default::default()
        }
    );
    assert_eq!(entries_under(&js, &location).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_emptied_by_the_sweep_is_deleted_in_the_same_pass() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let now = idle_clock();
    let location = prefix_days_ago(&js, &key_without_record(), instant(now), 3, 2).await;

    let stats = sweep(&js, now, 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            prefixes: 1,
            idle_orphans: 1,
            purged: 1,
            entries_purged: 2,
            sessions_deleted: 1,
            streams_deleted: 1,
            ..Default::default()
        }
    );
    assert!(!stream_exists(&js, &location.stream).await);
}

/// Streams beyond the batch limit wait for the next pass, and the limit is
/// not shared with the prefix purges.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_batch_limit_leaves_old_empty_streams_for_the_next_pass() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let mut streams = Vec::new();
    for days in 0..3 {
        let created_at = at(STREAM_DAY) - chrono::Duration::days(days);
        streams.push(empty_stream_of(&js, created_at).await.1.stream);
    }

    let first = sweep(&js, unix(OLD_ENOUGH), 2).await;
    let mut left = Vec::new();
    for stream in &streams {
        if stream_exists(&js, stream).await {
            left.push(stream.clone());
        }
    }
    let second = sweep(&js, unix(OLD_ENOUGH), 2).await;

    assert_eq!((first.streams_deleted, first.errors), (2, 0));
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!((second.streams, second.streams_deleted), (1, 1));
    assert!(!stream_exists(&js, &left[0]).await);
}

/// Another session's record names a location that can't be read, so it may
/// name the empty stream: no stream is removed in that pass, and the pass
/// counts it as an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_record_location_stops_stream_removal() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = empty_stream_of(&js, at(STREAM_DAY)).await;
    let mut unreadable = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    unreadable.extensions.insert(
        crate::nats_session_metadata::SESSION_LOG_NAMESPACE.into(),
        serde_json::json!("x"),
    );
    put_record(&js, &unreadable).await;

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!(
        stats,
        CohortCleanupStats {
            streams: 1,
            errors: 1,
            ..Default::default()
        }
    );
    assert!(stream_exists(&js, &location.stream).await);
}

/// A record that can't be decoded fails the listing of every record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_listing_that_fails_stops_stream_removal_as_an_error() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = empty_stream_of(&js, at(STREAM_DAY)).await;
    let metadata = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    metadata
        .kv_store()
        .put(
            crate::nats_session_metadata::metadata_key(&key_without_record()),
            "not a record".into(),
        )
        .await
        .unwrap();

    let stats = sweep(&js, unix(OLD_ENOUGH), 5).await;

    assert_eq!((stats.streams_deleted, stats.errors), (0, 1));
    assert!(stream_exists(&js, &location.stream).await);
}
