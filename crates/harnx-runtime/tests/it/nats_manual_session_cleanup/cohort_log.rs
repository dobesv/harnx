//! A cohort session's log in the manual cleanup report: its entry count,
//! read before the cascade, in place of the `SESSION_` stream bytes NATS
//! cannot report for one session's subjects.
use super::{cleanup_options, local_broker, seed_session_record, Seeded};
use anyhow::{Context as _, Result};
use futures_util::TryStreamExt;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::manual_session_cleanup::{
    run_manual_expired_session_cleanup, SessionCleanupStatus,
};
use harnx_runtime::nats_session_log::NatsSessionLog;
use harnx_runtime::nats_session_metadata::{
    session_log_location, SessionInitializer, SessionMetadata,
};
use harnx_runtime::session_log_layout::{CohortLocation, SessionLogLayout};

const ENTRIES: u64 = 4;

/// The record of a stale cohort session of `gc-agent`, and the location it
/// names. Nothing is stored there.
async fn seed_stale_cohort_record(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<(Seeded, CohortLocation)> {
    let metadata = SessionMetadata::new(
        session_id,
        SessionInitializer::named("gc-agent", Default::default())
            .with_log_layout(SessionLogLayout::Cohort)?,
    );
    let location = session_log_location(&metadata)?.context("a cohort location")?;
    Ok((
        seed_session_record(jetstream, metadata, 1, false).await?,
        location,
    ))
}

/// A stale cohort session of `gc-agent` holding [`ENTRIES`] entries under
/// its prefix, appended the way a writer stores them.
async fn seed_stale_cohort_session(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<(Seeded, CohortLocation)> {
    let (stale, location) = seed_stale_cohort_record(jetstream, session_id).await?;
    jetstream
        .get_or_create_stream(location.stream_config(1)?)
        .await?;
    let log = NatsSessionLog::new(jetstream.clone(), &stale.storage_key);
    for number in 1..=ENTRIES {
        log.append_event_async(&SessionLogEntry::Message {
            id: None,
            role: MessageRole::User,
            content: MessageContent::Text(format!("stale {number}")),
            timestamp: None,
            fence_token: None,
        })
        .await?;
    }
    Ok((stale, location))
}

/// How many entries `location`'s prefix holds.
async fn stored_entries(
    jetstream: &async_nats::jetstream::Context,
    location: &CohortLocation,
) -> Result<u64> {
    let stream = jetstream.get_stream(&location.stream).await?;
    let held = stream
        .info_with_subjects(location.entries_filter())
        .await?
        .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
        .await?;
    Ok(u64::try_from(held)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_preview_reports_a_cohort_sessions_entries() -> Result<()> {
    let Some((_server, config, jetstream)) = local_broker().await? else {
        return Ok(());
    };
    let (stale, location) = seed_stale_cohort_session(&jetstream, "preview-cohort").await?;

    let outcome =
        run_manual_expired_session_cleanup(&config, "local", cleanup_options(1, 100, true)).await?;

    assert!(!outcome.failed, "clean preview: {outcome:?}");
    let preview = &outcome.report.sessions[..];
    assert_eq!(preview.len(), 1, "{preview:?}");
    assert_eq!(preview[0].storage_key, stale.storage_key);
    assert_eq!(preview[0].status, SessionCleanupStatus::WouldDelete);
    assert_eq!(
        (preview[0].log_entries, preview[0].stream_bytes),
        (ENTRIES, 0)
    );
    assert_eq!(outcome.report.log_entries_deleted, 0);
    assert_eq!(stored_entries(&jetstream, &location).await?, ENTRIES);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_cohort_session_counts_its_entries() -> Result<()> {
    let Some((_server, config, jetstream)) = local_broker().await? else {
        return Ok(());
    };
    let (stale, location) = seed_stale_cohort_session(&jetstream, "deleted-cohort").await?;

    let outcome =
        run_manual_expired_session_cleanup(&config, "local", cleanup_options(1, 100, false))
            .await?;

    assert!(!outcome.failed, "clean pass: {outcome:?}");
    let report = &outcome.report;
    assert_eq!(report.sessions.len(), 1, "{report:?}");
    assert_eq!(report.sessions[0].storage_key, stale.storage_key);
    assert_eq!(report.sessions[0].status, SessionCleanupStatus::Deleted);
    assert_eq!(report.sessions[0].log_entries, ENTRIES);
    assert_eq!(report.log_entries_deleted, ENTRIES);
    assert_eq!(report.stream_bytes_deleted, 0);
    assert_eq!(stored_entries(&jetstream, &location).await?, 0);
    Ok(())
}

/// A stale cohort session of `gc-agent` whose record names a cohort location
/// that holds nothing: no entry was ever appended, so its stream was never
/// created.
async fn seed_stale_cohort_session_without_a_stream(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<(Seeded, CohortLocation)> {
    let (stale, location) = seed_stale_cohort_record(jetstream, session_id).await?;
    assert!(
        jetstream.get_stream(&location.stream).await.is_err(),
        "the cohort stream {} does not exist",
        location.stream
    );
    Ok((stale, location))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_preview_reports_no_entries_for_a_cohort_session_whose_stream_does_not_exist(
) -> Result<()> {
    let Some((_server, config, jetstream)) = local_broker().await? else {
        return Ok(());
    };
    let (stale, _) = seed_stale_cohort_session_without_a_stream(&jetstream, "preview-none").await?;

    let outcome =
        run_manual_expired_session_cleanup(&config, "local", cleanup_options(1, 100, true)).await?;

    assert!(!outcome.failed, "clean preview: {outcome:?}");
    let preview = &outcome.report.sessions[..];
    assert_eq!(preview.len(), 1, "{preview:?}");
    assert_eq!(preview[0].storage_key, stale.storage_key);
    assert_eq!(preview[0].status, SessionCleanupStatus::WouldDelete);
    assert_eq!((preview[0].log_entries, preview[0].stream_bytes), (0, 0));
    assert!(stale
        .metadata_store
        .get(&stale.storage_key)
        .await?
        .is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cohort_session_whose_stream_does_not_exist_is_deleted() -> Result<()> {
    let Some((_server, config, jetstream)) = local_broker().await? else {
        return Ok(());
    };
    let (stale, _) = seed_stale_cohort_session_without_a_stream(&jetstream, "deleted-none").await?;

    let outcome =
        run_manual_expired_session_cleanup(&config, "local", cleanup_options(1, 100, false))
            .await?;

    assert!(!outcome.failed, "clean pass: {outcome:?}");
    let report = &outcome.report;
    assert_eq!(report.sessions.len(), 1, "{report:?}");
    assert_eq!(report.sessions[0].storage_key, stale.storage_key);
    assert_eq!(report.sessions[0].status, SessionCleanupStatus::Deleted);
    assert_eq!(report.sessions[0].log_entries, 0);
    assert_eq!((report.deleted, report.errors), (1, 0), "{report:?}");
    assert!(stale
        .metadata_store
        .get(&stale.storage_key)
        .await?
        .is_none());
    Ok(())
}
