use super::record::check_storage_key;
use super::*;
use anyhow::Result;
use async_nats::jetstream::{self, stream};
use chrono::{DateTime, Duration, Utc};
use harnx_test_bins::NatsServerHandle;
use serde_json::json;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("timestamp")
}

fn registration(storage_key: &str, created: DateTime<Utc>) -> Registration {
    Registration {
        storage_key: storage_key.to_string(),
        session_id: "abc123".to_string(),
        agent: Some("sisyphus".to_string()),
        session_created_at: created,
        owner: "dobesv".to_string(),
        repo: "harnx".to_string(),
        number: 3500,
        pr_url: "https://github.com/dobesv/harnx/pull/3500".to_string(),
        route: json!({"kind": "local", "worker_id": "local-1"}),
        now: at(0),
        expires_at: at(3 * 86_400),
        cursors: json!({"v": 1, "seen": []}),
        next_poll_at: at(900),
    }
}

fn pending(batch_seq: u64, text: &str) -> PendingBatch {
    PendingBatch {
        batch_seq,
        text: text.to_string(),
        cursors_after: json!({"v": 1, "seen": [7, 8, 9]}),
        terminal: false,
        last_activity_at_after: at(1000),
        next_poll_at_after: at(1900),
    }
}

/// `first` as the poller leaves it after staging batch `batch_seq`.
fn staged_copy(first: &StoredPrWatch, batch_seq: u64, text: &str) -> PrWatch {
    let mut staged = first.watch.clone();
    staged.cursors = json!({"v": 1, "seen": [batch_seq]});
    staged.batch_seq = batch_seq;
    staged.pending = Some(pending(batch_seq, text));
    staged
}

/// A private broker, the jetstream handle for it, and a watch handle on it.
struct Fixture {
    _server: NatsServerHandle,
    js: jetstream::Context,
    watches: PrWatches,
}

/// A broker with no watch bucket yet. `None` when `nats-server` is missing.
async fn bare_fixture() -> Result<Option<Fixture>> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_nats_server().await? else {
        return Ok(None);
    };
    let js = jetstream::new(async_nats::connect(server.url()).await?);
    let watches = PrWatches::new(&js);
    Ok(Some(Fixture {
        _server: server,
        js,
        watches,
    }))
}

/// A broker with the watch bucket created and one watch registered.
async fn fixture() -> Result<Option<(Fixture, StoredPrWatch)>> {
    let Some(mut fixture) = bare_fixture().await? else {
        return Ok(None);
    };
    fixture.watches = PrWatches::ensure(&fixture.js, 1).await?;
    let first = fixture
        .watches
        .upsert_registration(&registration("sess", at(0)))
        .await
        .expect("register")
        .stored;
    Ok(Some((fixture, first)))
}

async fn get_main(watches: &PrWatches) -> Result<Option<StoredPrWatch>> {
    watches.get("sess", "dobesv", "harnx", 3500).await
}

#[test]
fn key_is_session_scoped_with_a_stable_pr_hash() {
    let key = watch_key("sess-1", "dobesv", "harnx", 3500);
    let digest = harnx_core::crypto::sha256("dobesv/harnx#3500");
    assert_eq!(key, format!("w.sess-1.{}", &digest[..16]));
    assert_ne!(key, watch_key("sess-1", "dobesv", "harnx", 3501));
    assert_ne!(key, watch_key("sess-2", "dobesv", "harnx", 3500));
}

#[test]
fn storage_keys_cannot_inject_subject_tokens() {
    for bad in ["", "a.b", "a*", "a>", "a b", "a/b"] {
        assert!(check_storage_key(bad).is_err(), "{bad:?}");
    }
    assert!(check_storage_key("Ab_9-z").is_ok());
}

#[tokio::test]
async fn pr_watches_reads_on_a_missing_bucket_are_empty() -> Result<()> {
    let Some(Fixture {
        js,
        watches,
        _server,
    }) = bare_fixture().await?
    else {
        return Ok(());
    };
    assert!(get_main(&watches).await?.is_none());
    assert!(watches.list_for_session("sess").await?.is_empty());
    assert!(watches.list_all().await?.is_empty());
    // Nothing above created the bucket, and a write doesn't invent it either.
    let error = watches
        .upsert_registration(&registration("sess", at(0)))
        .await
        .expect_err("no bucket");
    assert!(matches!(error, WriteError::Unavailable(_)), "{error}");
    assert!(js.get_stream("KV_harnx_pr_watches").await.is_err());
    Ok(())
}

#[tokio::test]
async fn pr_watches_reads_see_a_bucket_created_after_the_handle() -> Result<()> {
    let Some(Fixture {
        js,
        watches,
        _server,
    }) = bare_fixture().await?
    else {
        return Ok(());
    };
    assert!(watches.list_all().await?.is_empty());
    let writer = PrWatches::ensure(&js, 1).await?;
    writer
        .upsert_registration(&registration("sess", at(0)))
        .await
        .expect("register");
    assert_eq!(watches.list_all().await?.len(), 1);
    assert!(get_main(&watches).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn pr_watches_a_squatting_stream_is_an_error_not_an_empty_bucket() -> Result<()> {
    let Some(Fixture {
        js,
        watches,
        _server,
    }) = bare_fixture().await?
    else {
        return Ok(());
    };
    js.create_stream(stream::Config {
        name: "KV_harnx_pr_watches".to_string(),
        subjects: vec!["squat.>".to_string()],
        ..Default::default()
    })
    .await?;
    assert!(get_main(&watches).await.is_err());
    assert!(watches.list_all().await.is_err());
    assert!(watches.list_for_session("sess").await.is_err());
    Ok(())
}

#[tokio::test]
async fn pr_watches_registration_creates_a_baseline_record() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let watch = &first.watch;
    assert_eq!(watch.version, RECORD_VERSION);
    assert_eq!(watch.batch_seq, 0);
    assert!(watch.pending.is_none());
    assert_eq!(watch.generation.len(), 32);
    assert_eq!(watch.created_at, at(0));
    assert_eq!(watch.last_activity_at, at(0));
    assert_eq!(watch.next_poll_at, at(900));
    assert_eq!(get_main(&watches).await?, Some(first));
    Ok(())
}

#[tokio::test]
async fn pr_watches_same_incarnation_renewal_keeps_state_and_refreshes_schedule() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    // The poller stages a batch and moves the cursors on.
    let mut staged = staged_copy(&first, 2, "2 new events");
    staged.last_error = Some("transient".to_string());
    let staged_revision = watches
        .update_checked(&staged, first.revision)
        .await
        .expect("stage");

    let mut renewal = registration("sess", at(0));
    renewal.now = at(5000);
    renewal.expires_at = at(5000 + 3 * 86_400);
    renewal.next_poll_at = at(5900);
    renewal.route = json!({"kind": "cluster", "cluster": "prod"});
    renewal.cursors = json!({"v": 1, "seen": ["ignored"]});
    let renewed = watches.upsert_registration(&renewal).await.expect("renew");

    assert_eq!(renewed.kind, RegistrationKind::Renewed);
    assert!(renewed.stored.revision > staged_revision);
    let watch = &renewed.stored.watch;
    assert_eq!(watch.generation, first.watch.generation);
    assert_eq!(watch.cursors, staged.cursors);
    assert_eq!(watch.pending, staged.pending);
    assert_eq!(watch.batch_seq, 2);
    assert_eq!(watch.created_at, first.watch.created_at);
    assert_eq!(watch.route, renewal.route);
    assert_eq!(watch.expires_at, renewal.expires_at);
    assert_eq!(watch.last_activity_at, at(5000));
    assert_eq!(watch.next_poll_at, at(5900));
    assert_eq!(get_main(&watches).await?, Some(renewed.stored));
    Ok(())
}

#[tokio::test]
async fn pr_watches_different_incarnation_replaces_the_record() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let staged = staged_copy(&first, 4, "old batch");
    watches
        .update_checked(&staged, first.revision)
        .await
        .expect("stage");

    let mut recreated = registration("sess", at(0) + Duration::seconds(60));
    recreated.cursors = json!({"v": 1, "seen": ["fresh"]});
    recreated.route = json!({"kind": "local", "worker_id": "local-2"});
    let replaced = watches
        .upsert_registration(&recreated)
        .await
        .expect("replace");

    assert_eq!(replaced.kind, RegistrationKind::Replaced);
    let watch = &replaced.stored.watch;
    assert_ne!(watch.generation, first.watch.generation);
    assert_eq!(watch.session_created_at, recreated.session_created_at);
    assert_eq!(watch.cursors, recreated.cursors);
    assert_eq!(watch.route, recreated.route);
    assert_eq!(watch.batch_seq, 0);
    assert!(watch.pending.is_none());
    assert!(watch.last_error.is_none());
    assert_eq!(get_main(&watches).await?, Some(replaced.stored));
    Ok(())
}

#[tokio::test]
async fn pr_watches_record_recreated_after_delete_gets_a_new_generation() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    watches
        .delete_checked("sess", "dobesv", "harnx", 3500, first.revision)
        .await
        .expect("delete");
    assert!(get_main(&watches).await?.is_none());
    assert!(watches.list_for_session("sess").await?.is_empty());
    assert!(watches.list_all().await?.is_empty());

    // Same incarnation, same pull request: still a new watch.
    let again = watches
        .upsert_registration(&registration("sess", at(0)))
        .await
        .expect("register again");
    assert_eq!(again.kind, RegistrationKind::Created);
    assert_ne!(again.stored.watch.generation, first.watch.generation);
    assert_eq!(watches.list_all().await?, vec![again.stored]);
    Ok(())
}

#[tokio::test]
async fn pr_watches_list_for_session_isolates_sessions_and_prefix_keys() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        _,
    )) = fixture().await?
    else {
        return Ok(());
    };
    // "sess" already holds PR 3500.
    for (storage_key, number) in [("sess", 2), ("sessions", 3), ("se", 4), ("xyz", 5)] {
        let mut request = registration(storage_key, at(0));
        request.number = number;
        watches
            .upsert_registration(&request)
            .await
            .expect("register");
    }

    let numbers = |stored: Vec<StoredPrWatch>| {
        let mut numbers: Vec<u64> = stored.iter().map(|s| s.watch.number).collect();
        numbers.sort_unstable();
        numbers
    };
    assert_eq!(numbers(watches.list_for_session("sess").await?), [2, 3500]);
    assert_eq!(numbers(watches.list_for_session("sessions").await?), [3]);
    assert_eq!(numbers(watches.list_for_session("se").await?), [4]);
    assert_eq!(numbers(watches.list_for_session("xyz").await?), [5]);
    assert!(watches.list_for_session("s").await?.is_empty());
    assert_eq!(numbers(watches.list_all().await?), [2, 3, 4, 5, 3500]);
    Ok(())
}

#[tokio::test]
async fn pr_watches_stale_revision_update_and_delete_fail() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let mut changed = first.watch.clone();
    changed.last_error = Some("boom".to_string());
    let second_revision = watches
        .update_checked(&changed, first.revision)
        .await
        .expect("update at current revision");
    assert!(second_revision > first.revision);

    let stale_update = watches.update_checked(&changed, first.revision).await;
    assert!(matches!(stale_update, Err(WriteError::Conflict)));
    let stale_delete = watches
        .delete_checked("sess", "dobesv", "harnx", 3500, first.revision)
        .await;
    assert!(matches!(stale_delete, Err(WriteError::Conflict)));
    let read = get_main(&watches).await?.expect("still stored");
    assert_eq!(read.revision, second_revision);
    assert_eq!(read.watch.last_error.as_deref(), Some("boom"));

    watches
        .delete_checked("sess", "dobesv", "harnx", 3500, second_revision)
        .await
        .expect("delete at current revision");
    // Neither an update nor a second delete resurrects or hides a deleted record.
    assert!(matches!(
        watches.update_checked(&changed, second_revision).await,
        Err(WriteError::Conflict)
    ));
    assert!(matches!(
        watches
            .delete_checked("sess", "dobesv", "harnx", 3500, second_revision)
            .await,
        Err(WriteError::Conflict)
    ));
    assert!(get_main(&watches).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pr_watches_oversize_records_are_refused_and_leave_the_stored_one() -> Result<()> {
    let Some((
        Fixture {
            js: _,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let huge = json!({"v": 1, "blob": "x".repeat(MAX_RECORD_BYTES)});
    let mut oversize = first.watch.clone();
    oversize.cursors = huge.clone();
    let update = watches.update_checked(&oversize, first.revision).await;
    assert!(matches!(update, Err(WriteError::Unavailable(_))));
    let mut renewal = registration("sess", at(0));
    renewal.cursors = huge.clone();
    renewal.number = 9;
    let create = watches.upsert_registration(&renewal).await;
    assert!(matches!(create, Err(WriteError::Unavailable(_))));
    assert_eq!(get_main(&watches).await?, Some(first));
    assert!(watches.get("sess", "dobesv", "harnx", 9).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pr_watches_unreadable_records_are_skipped_in_lists() -> Result<()> {
    let Some((
        Fixture {
            js,
            watches,
            _server,
        },
        _,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let store = js.get_key_value(PR_WATCHES_BUCKET).await?;
    let key_for = |number| watch_key("sess", "dobesv", "harnx", number);
    store.put(key_for(2), "not json".into()).await?;

    let mut future = PrWatch::from(registration("sess", at(0)));
    future.number = 3;
    future.version = RECORD_VERSION + 1;
    store
        .put(key_for(3), serde_json::to_vec(&future)?.into())
        .await?;

    // A record filed under another watch's key.
    let mut misfiled = PrWatch::from(registration("sess", at(0)));
    misfiled.number = 99;
    store
        .put(key_for(4), serde_json::to_vec(&misfiled)?.into())
        .await?;

    let listed = watches.list_for_session("sess").await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].watch.number, 3500);
    for number in [2, 3, 4] {
        assert!(watches
            .get("sess", "dobesv", "harnx", number)
            .await
            .is_err());
    }
    let mismatch = watches
        .get("sess", "dobesv", "harnx", 4)
        .await
        .expect_err("misfiled");
    assert!(format!("{mismatch:#}").contains("holds a record for"));
    Ok(())
}
