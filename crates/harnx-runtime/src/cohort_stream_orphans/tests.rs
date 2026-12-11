//! The cohort orphan inventory against a broker.

use super::*;
use crate::nats_lease::NatsLeaseConfig;
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_metadata::{SessionMetadata, SessionMetadataStore, SESSION_LOG_NAMESPACE};
use crate::session_log_layout::{CohortStream, SessionLogLayout};
use async_nats::jetstream::{self, Context};
use futures_util::TryStreamExt;

// qual:test_helper
async fn context(js: &Context, lease_store: Option<jetstream::kv::Store>) -> StreamGcContext {
    let metadata_store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    StreamGcContext::from_parts(js.clone(), metadata_store, lease_store)
}

/// The inventory of every `SESSIONS_` stream on the broker.
// qual:test_helper
async fn inventory(ctx: &StreamGcContext) -> CohortOrphanInventory {
    inventory_at(ctx, chrono::Utc::now().timestamp().unsigned_abs()).await
}

/// [`inventory`] taken at `now_unix_secs`.
// qual:test_helper
async fn inventory_at(ctx: &StreamGcContext, now_unix_secs: u64) -> CohortOrphanInventory {
    let streams: Vec<StreamInfo> = ctx
        .jetstream
        .streams()
        .try_filter(|info| std::future::ready(is_cohort_stream(&info.config)))
        .try_collect()
        .await
        .unwrap();
    cohort_inventory(ctx, &streams, now_unix_secs)
        .await
        .unwrap()
}

fn orphan_prefixes(inventory: &CohortOrphanInventory) -> Vec<(&str, &OrphanPrefixKind)> {
    inventory
        .orphans
        .iter()
        .map(|orphan| (orphan.prefix.as_str(), &orphan.kind))
        .collect()
}

fn the_stream(inventory: &CohortOrphanInventory) -> &CohortStreamReport {
    match inventory.streams.as_slice() {
        [stream] => stream,
        streams => panic!("one cohort stream expected: {streams:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_whose_record_is_gone_is_an_orphan_with_no_record() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 2).await;
    purge_record(&js, &metadata.storage_key()).await;

    let found = inventory(&context(&js, None).await).await;

    assert_eq!(
        orphan_prefixes(&found),
        vec![(location.prefix.as_str(), &OrphanPrefixKind::NoRecord)]
    );
    let orphan = &found.orphans[0];
    assert_eq!(orphan.stream_name, location.stream);
    assert_eq!(orphan.storage_key, metadata.storage_key());
    assert_eq!(orphan.incarnation, location.incarnation);
    assert_eq!(the_stream(&found).prefixes, 1);
    assert!(found.unmapped.is_empty(), "{:?}", found.unmapped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_of_a_session_created_again_is_superseded_and_the_new_one_is_not_listed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, old) = session_with_entries(&js, 2).await;
    created_again_with_an_entry(&js, &metadata, &old).await;

    let found = inventory(&context(&js, None).await).await;

    assert_eq!(
        orphan_prefixes(&found),
        vec![(old.prefix.as_str(), &OrphanPrefixKind::Superseded)]
    );
    assert_eq!(the_stream(&found).prefixes, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_of_a_session_created_again_as_legacy_is_superseded() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let location = location_in(&metadata);
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    store_entries(&js, &location, 1, 1).await;
    let legacy = record(AGENT, &id, SessionLogLayout::Legacy);
    assert_eq!(legacy.storage_key(), metadata.storage_key());
    put_record(&js, &legacy).await;

    let found = inventory(&context(&js, None).await).await;

    assert_eq!(
        orphan_prefixes(&found),
        vec![(location.prefix.as_str(), &OrphanPrefixKind::Superseded)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_location_a_live_record_names_is_not_an_orphan() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 2).await;
    let closed = CohortLocation {
        closed: true,
        ..location
    };
    put_record(&js, &with_location(&metadata, &closed)).await;

    let found = inventory(&context(&js, None).await).await;

    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    assert!(found.unmapped.is_empty(), "{:?}", found.unmapped);
    assert_eq!(the_stream(&found).prefixes, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_whose_location_cannot_be_read_is_reported_and_not_an_orphan() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 1).await;
    let mut unreadable = metadata.clone();
    unreadable
        .extensions
        .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
    put_record(&js, &unreadable).await;

    let found = inventory(&context(&js, None).await).await;

    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    match found.unmapped.as_slice() {
        [unmapped] => {
            assert_eq!(unmapped.stream_name, location.stream);
            assert_eq!(unmapped.subject.as_deref(), Some(location.prefix.as_str()));
            assert!(!unmapped.reason.is_empty());
        }
        unmapped => panic!("one unmapped report expected: {unmapped:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_stream_with_foreign_subjects_is_unmapped_and_not_listed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for (name, subjects) in [
        ("SESSIONS_20261203_handmade", "slog.>"),
        ("SESSIONS_handmade", "handmade.*"),
    ] {
        js.create_stream(jetstream::stream::Config {
            name: name.into(),
            subjects: vec![subjects.into()],
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let incarnation = uuid::Uuid::new_v4().simple();
    for subject in [
        format!("slog.20261203.handmade.k1.{incarnation}.1"),
        "handmade.1".to_string(),
    ] {
        js.publish(subject, "x".into())
            .await
            .unwrap()
            .await
            .unwrap();
    }

    let found = inventory(&context(&js, None).await).await;

    assert!(found.streams.is_empty(), "{:?}", found.streams);
    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    let mut unmapped: Vec<_> = found
        .unmapped
        .iter()
        .map(|report| (report.stream_name.as_str(), report.subject.as_deref()))
        .collect();
    unmapped.sort_unstable();
    assert_eq!(
        unmapped,
        vec![
            ("SESSIONS_20261203_handmade", None),
            ("SESSIONS_handmade", None)
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subject_that_does_not_parse_is_reported_as_unmapped() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = session_with_entries(&js, 1).await;
    let (session, _) = location.prefix.rsplit_once('.').unwrap();
    let short_incarnation = &uuid::Uuid::new_v4().simple().to_string()[..31];
    let stray = format!("{session}.{short_incarnation}.1");
    js.publish(stray.clone(), "x".into())
        .await
        .unwrap()
        .await
        .unwrap();

    let found = inventory(&context(&js, None).await).await;

    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    match found.unmapped.as_slice() {
        [unmapped] => {
            assert_eq!(unmapped.stream_name, location.stream);
            assert_eq!(unmapped.subject.as_deref(), Some(stray.as_str()));
        }
        unmapped => panic!("one unmapped report expected: {unmapped:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_report_carries_entries_last_write_and_guards() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // Whole seconds, rounded down like the report's: the broker stores the
    // entries between the two readings of the same clock.
    let before = chrono::Utc::now().timestamp().unsigned_abs();
    let (metadata, location) = session_with_entries(&js, 3).await;
    let key = metadata.storage_key();
    purge_record(&js, &key).await;
    let leases = js
        .create_key_value(jetstream::kv::Config {
            bucket: "harnx_leases".into(),
            history: 5,
            ..Default::default()
        })
        .await
        .unwrap();
    for lease in [
        NatsLeaseConfig::default().key_for_session(&key),
        format!("sessions/{key}/a2a/lock"),
    ] {
        leases.put(lease, "held".into()).await.unwrap();
    }
    SessionMetadataStore::ensure(&js, 1)
        .await
        .unwrap()
        .kv_store()
        .put(
            format!("sessions/{key}/a2a/context"),
            r#"{"state":{"active":{"snapshot":{"task":{"status":{"state":"TASK_STATE_WORKING"}}}}}}"#.into(),
        )
        .await
        .unwrap();

    let found = inventory(&context(&js, Some(leases)).await).await;

    let [orphan] = found.orphans.as_slice() else {
        panic!("one orphan expected: {:?}", found.orphans);
    };
    assert_eq!(
        (orphan.prefix.as_str(), orphan.entries),
        (location.prefix.as_str(), 3)
    );
    let after = chrono::Utc::now().timestamp().unsigned_abs();
    assert!(
        (before..=after).contains(&orphan.last_write_unix_secs),
        "written at {}, not within {before}..={after}",
        orphan.last_write_unix_secs
    );
    assert!(
        orphan.session_lease_present && orphan.a2a_lease_present && orphan.a2a_unresolved_tasks
    );
    let stream = the_stream(&found);
    assert_eq!((stream.messages, stream.prefixes), (3, 1));
    assert!(stream.bytes > 0);
    assert_eq!(
        stream.date,
        CohortStream::parse(&location.stream).unwrap().date
    );
}

fn at(rfc3339: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// A session record created at `created_at` and the empty stream its
/// location is in. The record is not stored.
// qual:test_helper
async fn empty_stream_of(js: &Context, created_at: &str) -> (SessionMetadata, CohortLocation) {
    let mut metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    metadata.created_at = at(created_at);
    let location =
        CohortLocation::mint(Some(AGENT), &metadata.storage_key(), metadata.created_at).unwrap();
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    (with_location(&metadata, &location), location)
}

fn empty_old_by_stream(inventory: &CohortOrphanInventory) -> Vec<(&str, Option<EmptyOldStream>)> {
    let mut streams: Vec<_> = inventory
        .streams
        .iter()
        .map(|stream| (stream.stream_name.as_str(), stream.empty_old))
        .collect();
    streams.sort_by_key(|(name, _)| *name);
    streams
}

/// At 2026-12-05T00:00:00Z the streams of 2026-12-03 and before are old
/// enough, and the one of 2026-12-04 is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_empty_stream_is_marked_by_whether_a_record_names_it() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (named_record, named) = empty_stream_of(&js, "2026-12-03T12:00:00Z").await;
    put_record(&js, &named_record).await;
    let (_, eligible) = empty_stream_of(&js, "2026-12-02T12:00:00Z").await;
    let (_, young) = empty_stream_of(&js, "2026-12-04T12:00:00Z").await;
    let (_, with_entries) = empty_stream_of(&js, "2026-12-01T12:00:00Z").await;
    store_entries(&js, &with_entries, 1, 1).await;
    let now = at("2026-12-05T00:00:00Z").timestamp().unsigned_abs();

    let found = inventory_at(&context(&js, None).await, now).await;

    assert_eq!(
        empty_old_by_stream(&found),
        vec![
            (with_entries.stream.as_str(), None),
            (eligible.stream.as_str(), Some(EmptyOldStream::Eligible)),
            (named.stream.as_str(), Some(EmptyOldStream::NamedByRecord)),
            (young.stream.as_str(), None),
        ]
    );
}

/// A record whose location can't be read may name any stream, so no stream
/// is marked, and the inventory still succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_record_leaves_old_empty_streams_unmarked() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, eligible) = empty_stream_of(&js, "2026-12-02T12:00:00Z").await;
    let mut unreadable = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    unreadable
        .extensions
        .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
    put_record(&js, &unreadable).await;
    let now = at("2026-12-05T00:00:00Z").timestamp().unsigned_abs();

    let found = inventory_at(&context(&js, None).await, now).await;

    assert_eq!(
        empty_old_by_stream(&found),
        vec![(eligible.stream.as_str(), None)]
    );
}

/// A cohort stream as the server reports it, its unset limits as -1, maps;
/// one with any limit that could remove an entry on its own does not.
#[test]
fn a_stream_with_limits_that_remove_entries_is_unmapped() {
    let stream = CohortStream::parse("SESSIONS_20261203_agent__a").unwrap();
    let reported = StreamConfig {
        max_messages: -1,
        max_bytes: -1,
        max_messages_per_subject: -1,
        ..stream.stream_config(3)
    };
    assert_eq!(mapped_stream(&reported), Ok(stream.clone()));
    for limited in [
        StreamConfig {
            max_age: std::time::Duration::from_secs(60),
            ..reported.clone()
        },
        StreamConfig {
            max_messages: 10,
            ..reported.clone()
        },
        StreamConfig {
            max_bytes: 10,
            ..reported.clone()
        },
        StreamConfig {
            max_messages_per_subject: 1,
            ..reported.clone()
        },
    ] {
        assert_eq!(
            mapped_stream(&limited),
            Err(Unmapped::Settings(
                "its limits can remove entries individually".to_string()
            ))
        );
    }
}

/// The configuration a cohort stream is created with.
fn cohort_config() -> StreamConfig {
    CohortStream::parse("SESSIONS_20261203_agent__a")
        .unwrap()
        .stream_config(1)
}

/// Whether `config` is unmapped for its settings, with the reason a
/// retention, rollup or message TTL setting gives.
fn is_unmapped_for_entry_removing_settings(config: &StreamConfig) -> bool {
    mapped_stream(config)
        == Err(Unmapped::Settings(
            "its retention, rollup or message TTL settings can remove entries individually"
                .to_string(),
        ))
}

#[test]
fn a_stream_with_work_queue_retention_is_unmapped_for_its_settings() {
    for retention in [
        jetstream::stream::RetentionPolicy::WorkQueue,
        jetstream::stream::RetentionPolicy::Interest,
    ] {
        let config = StreamConfig {
            retention,
            ..cohort_config()
        };
        assert!(
            is_unmapped_for_entry_removing_settings(&config),
            "{retention:?}: {:?}",
            mapped_stream(&config)
        );
    }
}

#[test]
fn a_stream_that_allows_rollup_is_unmapped_for_its_settings() {
    let config = StreamConfig {
        allow_rollup: true,
        ..cohort_config()
    };
    assert!(
        is_unmapped_for_entry_removing_settings(&config),
        "{:?}",
        mapped_stream(&config)
    );
}

#[test]
fn a_stream_that_allows_message_ttl_is_unmapped_for_its_settings() {
    for config in [
        StreamConfig {
            allow_message_ttl: true,
            ..cohort_config()
        },
        StreamConfig {
            subject_delete_marker_ttl: Some(std::time::Duration::from_secs(60)),
            ..cohort_config()
        },
    ] {
        assert!(
            is_unmapped_for_entry_removing_settings(&config),
            "{:?}",
            mapped_stream(&config)
        );
    }
}

#[test]
fn a_stream_with_an_age_limit_is_unmapped_for_its_settings() {
    let config = StreamConfig {
        max_age: std::time::Duration::from_secs(60),
        ..cohort_config()
    };
    assert_eq!(
        mapped_stream(&config),
        Err(Unmapped::Settings(
            "its limits can remove entries individually".to_string()
        ))
    );
}

/// A stream whose subjects reach the session logs' could hold some, whatever
/// its name; one with other subjects could not.
#[test]
fn a_stream_with_other_subjects_is_not_a_cohort_stream() {
    let wider = StreamConfig {
        subjects: vec!["slog.>".into()],
        ..cohort_config()
    };
    let Err(Unmapped::LogSubjects(reason)) = mapped_stream(&wider) else {
        panic!("log subjects expected: {:?}", mapped_stream(&wider));
    };
    assert!(reason.contains("slog.>"), "{reason}");
    let misnamed = StreamConfig {
        name: "SESSIONS_handmade".into(),
        ..cohort_config()
    };
    assert!(matches!(
        mapped_stream(&misnamed),
        Err(Unmapped::LogSubjects(_))
    ));
    for wildcard in ["*.20261203.agent__a.>", ">"] {
        let config = StreamConfig {
            subjects: vec![wildcard.into()],
            ..cohort_config()
        };
        let unmapped = mapped_stream(&config).unwrap_err();
        assert!(unmapped.may_hold_session_logs(), "{wildcard}: {unmapped:?}");
    }
    for name in ["SESSIONS_handmade", "SESSIONS_20261203_agent__a"] {
        let foreign = StreamConfig {
            name: name.into(),
            subjects: vec!["handmade.>".into(), "slogs.>".into()],
            ..cohort_config()
        };
        let unmapped = mapped_stream(&foreign).unwrap_err();
        assert!(matches!(unmapped, Unmapped::NotCohort(_)), "{unmapped:?}");
        assert!(!unmapped.may_hold_session_logs());
    }
}

/// A stream that lets one message be deleted could lose one entry of a
/// prefix, so it is not read as one of ours, and it could still hold logs.
#[test]
fn a_stream_that_allows_single_message_deletion_is_not_mapped() {
    let config = StreamConfig {
        deny_delete: false,
        ..cohort_config()
    };
    let unmapped = mapped_stream(&config).unwrap_err();
    let Unmapped::Settings(reason) = &unmapped else {
        panic!("settings expected: {unmapped:?}");
    };
    assert!(reason.contains("deleted"), "{reason}");
    assert!(unmapped.may_hold_session_logs());
}

#[test]
fn a_stream_created_with_the_cohort_config_maps() {
    assert_eq!(
        mapped_stream(&cohort_config()),
        Ok(CohortStream::parse("SESSIONS_20261203_agent__a").unwrap())
    );
}

/// A cohort stream holding only entry 2 of a prefix: nothing lists it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_with_messages_but_no_first_entry_is_reported() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = stream_without_a_first_entry(&js, chrono::Utc::now()).await;

    let found = inventory(&context(&js, None).await).await;

    let unmapped = the_unmapped(&found);
    assert_eq!(
        (unmapped.stream_name.as_str(), unmapped.subject.as_deref()),
        (location.stream.as_str(), None)
    );
    assert!(
        unmapped
            .reason
            .contains("holds messages but no session log's first entry"),
        "{}",
        unmapped.reason
    );
    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    assert_eq!(
        (the_stream(&found).messages, the_stream(&found).prefixes),
        (1, 0)
    );
}

/// The stream listing saw entry 2 of a prefix, and the stream was emptied
/// before its subjects were listed: it holds nothing to report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_emptied_after_the_stream_listing_is_not_reported() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let listed_before = listed_then_emptied(&js, chrono::Utc::now()).await;

    let found = cohort_inventory(
        &context(&js, None).await,
        &[listed_before],
        chrono::Utc::now().timestamp().unsigned_abs(),
    )
    .await
    .unwrap();

    assert!(found.unmapped.is_empty(), "{:?}", found.unmapped);
    assert_eq!(the_stream(&found).prefixes, 0);
}

fn the_unmapped(inventory: &CohortOrphanInventory) -> &UnmappedCohortReport {
    match inventory.unmapped.as_slice() {
        [unmapped] => unmapped,
        unmapped => panic!("one unmapped report expected: {unmapped:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_stream_with_an_age_limit_is_reported_and_not_listed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location) = session_with_entries(&js, 1).await;
    let mut config = js
        .get_stream(&location.stream)
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .config
        .clone();
    config.max_age = std::time::Duration::from_secs(24 * 60 * 60);
    js.update_stream(config).await.unwrap();

    let found = inventory(&context(&js, None).await).await;

    assert!(found.streams.is_empty(), "{:?}", found.streams);
    assert!(found.orphans.is_empty(), "{:?}", found.orphans);
    match found.unmapped.as_slice() {
        [unmapped] => {
            assert_eq!(unmapped.stream_name, location.stream);
            assert_eq!(unmapped.subject, None);
            assert_eq!(
                unmapped.reason,
                "its limits can remove entries individually"
            );
        }
        unmapped => panic!("one unmapped report expected: {unmapped:?}"),
    }
}
