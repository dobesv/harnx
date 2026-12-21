use super::record::{check_storage_key, check_watch_key};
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
        branch: None,
        number: Some(3500),
        pr_url: Some("https://github.com/dobesv/harnx/pull/3500".to_string()),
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
    watches
        .get(&watch_key("sess", "dobesv", "harnx", 3500))
        .await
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
async fn pr_watches_an_expired_record_is_replaced_not_renewed() -> Result<()> {
    let Some((fixture, first)) = fixture().await? else {
        return Ok(());
    };
    let watches = &fixture.watches;
    let stale = staged_copy(&first, 3, "stale batch");
    watches.update_checked(&stale, first.revision).await?;

    // Same incarnation, but registering after the record expired and before the
    // poller swept it.
    let mut late = registration("sess", at(0));
    late.now = first.watch.expires_at;
    late.expires_at = late.now + Duration::days(3);
    late.next_poll_at = late.now + Duration::minutes(15);
    late.cursors = json!({"v": 1, "seen": ["fresh"]});
    let replaced = watches.upsert_registration(&late).await.expect("replace");

    assert_eq!(replaced.kind, RegistrationKind::Replaced);
    let watch = &replaced.stored.watch;
    assert_ne!(watch.generation, first.watch.generation);
    assert_eq!(watch.cursors, late.cursors);
    assert_eq!(watch.batch_seq, 0);
    assert!(watch.pending.is_none());
    assert_eq!(watch.created_at, late.now);
    assert_eq!(watch.expires_at, late.expires_at);
    assert_eq!(get_main(watches).await?, Some(replaced.stored));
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
        .delete_checked(&first.watch, first.revision)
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
        request.number = Some(number);
        watches
            .upsert_registration(&request)
            .await
            .expect("register");
    }

    let numbers = |stored: Vec<StoredPrWatch>| {
        let mut numbers: Vec<u64> = stored.iter().map(|s| s.watch.number.unwrap()).collect();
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
    let stale_delete = watches.delete_checked(&first.watch, first.revision).await;
    assert!(matches!(stale_delete, Err(WriteError::Conflict)));
    let read = get_main(&watches).await?.expect("still stored");
    assert_eq!(read.revision, second_revision);
    assert_eq!(read.watch.last_error.as_deref(), Some("boom"));

    watches
        .delete_checked(&changed, second_revision)
        .await
        .expect("delete at current revision");
    // Neither an update nor a second delete resurrects or hides a deleted record.
    assert!(matches!(
        watches.update_checked(&changed, second_revision).await,
        Err(WriteError::Conflict)
    ));
    assert!(matches!(
        watches.delete_checked(&changed, second_revision).await,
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
    renewal.number = Some(9);
    let create = watches.upsert_registration(&renewal).await;
    assert!(matches!(create, Err(WriteError::Unavailable(_))));
    assert_eq!(get_main(&watches).await?, Some(first));
    assert!(watches
        .get(&watch_key("sess", "dobesv", "harnx", 9))
        .await?
        .is_none());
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
    future.number = Some(3);
    future.version = RECORD_VERSION + 1;
    store
        .put(key_for(3), serde_json::to_vec(&future)?.into())
        .await?;

    // A record filed under another watch's key.
    let mut misfiled = PrWatch::from(registration("sess", at(0)));
    misfiled.number = Some(99);
    store
        .put(key_for(4), serde_json::to_vec(&misfiled)?.into())
        .await?;

    let listed = watches.list_for_session("sess").await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].watch.number, Some(3500));
    for number in [2, 3, 4] {
        assert!(watches.get(&key_for(number)).await.is_err());
    }
    let mismatch = watches.get(&key_for(4)).await.expect_err("misfiled");
    assert!(format!("{mismatch:#}").contains("holds a record for"));
    Ok(())
}

// Branch-targeted watches.

/// A record exactly as builds before branch watches wrote it (field order and all).
const V1_RECORD: &str = concat!(
    r#"{"version":1,"storage_key":"sess","session_id":"abc123","agent":"sisyphus","#,
    r#""session_created_at":"2027-01-15T08:00:00Z","owner":"dobesv","repo":"harnx","#,
    r#""number":3500,"pr_url":"https://github.com/dobesv/harnx/pull/3500","#,
    r#""route":{"kind":"local","worker_id":"local-1"},"created_at":"2027-01-15T08:00:00Z","#,
    r#""expires_at":"2027-01-18T08:00:00Z","generation":"0123456789abcdef0123456789abcdef","#,
    r#""batch_seq":2,"pending":{"batch_seq":2,"text":"2 new events","#,
    r#""cursors_after":{"v":1,"seen":[7,8]},"terminal":false,"#,
    r#""last_activity_at_after":"2027-01-15T08:16:40Z","next_poll_at_after":"2027-01-15T08:31:40Z"},"#,
    r#""cursors":{"v":1,"seen":[7]},"last_error":"transient","#,
    r#""last_activity_at":"2027-01-15T08:16:40Z","next_poll_at":"2027-01-15T08:15:00Z"}"#,
);

/// `w.sess.` + hex16(sha256("dobesv/harnx#3500")).
const V1_KEY: &str = "w.sess.f2f50aeec586b9d1";

fn feature_x(base: Option<&str>) -> BranchTarget {
    BranchTarget {
        head_owner: "dobesv".to_string(),
        branch: "feature-x".to_string(),
        base: base.map(str::to_string),
    }
}

/// A registration by branch that found no open pull request.
fn branch_registration(storage_key: &str, base: Option<&str>) -> Registration {
    Registration {
        branch: Some(feature_x(base)),
        number: None,
        pr_url: None,
        ..registration(storage_key, at(0))
    }
}

/// A broker with the watch bucket and one waiting branch watch, for `feature-x`.
async fn waiting_fixture() -> Result<Option<(Fixture, StoredPrWatch)>> {
    let Some(mut fixture) = bare_fixture().await? else {
        return Ok(None);
    };
    fixture.watches = PrWatches::ensure(&fixture.js, 1).await?;
    let waiting = fixture
        .watches
        .upsert_registration(&branch_registration("sess", None))
        .await
        .expect("register")
        .stored;
    Ok(Some((fixture, waiting)))
}

fn binding(batch_seq: u64) -> Binding {
    Binding {
        number: 7,
        pr_url: "https://github.com/dobesv/harnx/pull/7".to_string(),
        cursors: json!({"v": 1, "seen": []}),
        pending: pending(batch_seq, "opened"),
    }
}

#[test]
fn a_version_1_record_from_before_branch_watches_keeps_its_key_and_bytes() {
    let watch: PrWatch = serde_json::from_str(V1_RECORD).expect("decode");
    assert_eq!(watch.version, RECORD_VERSION);
    assert_eq!(watch.branch, None);
    assert_eq!(
        watch.pull_request(),
        Some((3500, "https://github.com/dobesv/harnx/pull/3500"))
    );
    watch.check().expect("valid");
    assert_eq!(watch.key(), V1_KEY);
    assert_eq!(watch.key(), watch_key("sess", "dobesv", "harnx", 3500));
    // Rewriting it (as a poll does) keeps the exact bytes older builds read.
    assert_eq!(serde_json::to_string(&watch).expect("encode"), V1_RECORD);
}

#[test]
fn branch_key_pins_its_identity_encoding() {
    // `w.sess.` + hex16(sha256(r#"["branch-watch","dobesv/harnx","dobesv","feature-x",null]"#)).
    let key = branch_watch_key("sess", "dobesv", "harnx", &feature_x(None));
    assert_eq!(key, "w.sess.cd6b70fc5d5628fd");
    assert_ne!(key, watch_key("sess", "dobesv", "harnx", 3500));
    // Logins are case-insensitive, so the head owner is too.
    let mut shouting = feature_x(None);
    shouting.head_owner = "DobesV".to_string();
    assert_eq!(branch_watch_key("sess", "dobesv", "harnx", &shouting), key);
    check_watch_key(&key).expect("well formed");
}

#[test]
fn branch_keys_differ_by_base_branch_case_and_delimiters() {
    let target = |head_owner: &str, branch: &str, base: Option<&str>| BranchTarget {
        head_owner: head_owner.to_string(),
        branch: branch.to_string(),
        base: base.map(str::to_string),
    };
    let targets = [
        target("o", "feature", None),
        target("o", "feature", Some("main")),
        target("o", "feature", Some("release")),
        target("o", "Feature", None),
        // Branch text that looks like a delimiter plus the next field.
        target("o", r#"feature","main"#, None),
        target("o", "feature:main", None),
        target("o", "feature.main", None),
        target("o", "feature/main", None),
        target("o:feature", "main", None),
        target("o", "feature", Some("")),
        target("o", "null", None),
        target("o", "feature", Some("null")),
    ];
    let keys: std::collections::HashSet<String> = targets
        .iter()
        .map(|t| branch_watch_key("sess", "o", "r", t))
        .collect();
    assert_eq!(keys.len(), targets.len(), "{keys:#?}");
    // Repository and session still separate keys.
    let base = branch_watch_key("sess", "o", "r", &targets[0]);
    assert_ne!(base, branch_watch_key("sess", "o", "r2", &targets[0]));
    assert_ne!(base, branch_watch_key("sess2", "o", "r", &targets[0]));
}

#[test]
fn watches_need_a_branch_or_a_pull_request() {
    let waiting = PrWatch::from(branch_registration("sess", None));
    waiting.check().expect("a waiting branch watch is valid");
    assert!(waiting.is_waiting());
    assert_eq!(waiting.pull_request(), None);

    let mut neither = waiting.clone();
    neither.branch = None;
    let error = neither.check().expect_err("neither branch nor number");
    assert!(format!("{error:#}").contains("neither"), "{error:#}");

    let mut half_bound = waiting.clone();
    half_bound.number = Some(7);
    assert!(half_bound.check().is_err());
}

#[test]
fn binding_keeps_the_key_and_stages_the_opening_batch() {
    let waiting = PrWatch::from(branch_registration("sess", Some("main")));
    let bound = waiting.bound(binding(0)).expect("bind");
    assert_eq!(bound.key(), waiting.key());
    assert_eq!(
        bound.pull_request(),
        Some((7, "https://github.com/dobesv/harnx/pull/7"))
    );
    assert_eq!(bound.branch, waiting.branch);
    assert_eq!(bound.cursors, json!({"v": 1, "seen": []}));
    assert_eq!(bound.pending, Some(pending(0, "opened")));
    assert_eq!(bound.next_poll_at, at(1900));
    assert_eq!(bound.generation, waiting.generation);
    bound.check().expect("valid");

    assert!(bound.bound(binding(0)).is_err(), "already bound");
    assert!(waiting.bound(binding(1)).is_err(), "wrong batch");
    let by_number = PrWatch::from(registration("sess", at(0)));
    assert!(by_number.bound(binding(0)).is_err(), "not a branch watch");
}

#[test]
fn watch_keys_must_be_well_formed() {
    check_watch_key(V1_KEY).expect("well formed");
    for bad in [
        "",
        "w.sess",
        "w.sess.f2f50aeec586b9d",
        "w.sess.F2F50AEEC586B9D1",
        "w.sess.f2f50aeec586b9d1.x",
        "w.se.ss.f2f50aeec586b9d1",
        "w.*.f2f50aeec586b9d1",
        "w.>",
        "x.sess.f2f50aeec586b9d1",
    ] {
        assert!(check_watch_key(bad).is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn pr_watches_a_version_1_record_from_before_branch_watches_reads_lists_and_deletes(
) -> Result<()> {
    let Some(Fixture { js, _server, .. }) = bare_fixture().await? else {
        return Ok(());
    };
    let watches = PrWatches::ensure(&js, 1).await?;
    let store = js.get_key_value(PR_WATCHES_BUCKET).await?;
    store.put(V1_KEY, V1_RECORD.into()).await?;

    let read = watches.get(V1_KEY).await?.expect("stored");
    assert_eq!(read.watch.key(), V1_KEY);
    assert_eq!(read.watch.number, Some(3500));
    assert_eq!(read.watch.batch_seq, 2);
    assert!(read.watch.pending.is_some());
    assert_eq!(watches.list_all().await?, vec![read.clone()]);
    assert_eq!(watches.list_for_session("sess").await?, vec![read.clone()]);

    // A poll rewrites it in place, byte for byte as older builds wrote it.
    let revision = watches
        .update_checked(&read.watch, read.revision)
        .await
        .expect("rewrite");
    let raw = store.get(V1_KEY).await?.expect("raw");
    assert_eq!(std::str::from_utf8(&raw)?, V1_RECORD);

    watches
        .delete_checked(&read.watch, revision)
        .await
        .expect("delete");
    assert!(watches.get(V1_KEY).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pr_watches_a_waiting_branch_watch_round_trips_and_lists() -> Result<()> {
    let Some((
        Fixture {
            js,
            watches,
            _server,
        },
        numbered,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let registered = watches
        .upsert_registration(&branch_registration("sess", None))
        .await
        .expect("register");
    assert_eq!(registered.kind, RegistrationKind::Created);
    let waiting = &registered.stored;
    let key = branch_watch_key("sess", "dobesv", "harnx", &feature_x(None));
    assert_eq!(waiting.watch.key(), key);
    assert!(waiting.watch.is_waiting());
    assert_eq!(waiting.watch.branch, Some(feature_x(None)));
    assert_eq!(waiting.watch.version, RECORD_VERSION);
    assert_eq!(watches.get(&key).await?.as_ref(), Some(waiting));

    // Stored without number or pr_url fields, with the branch target.
    let raw = js
        .get_key_value(PR_WATCHES_BUCKET)
        .await?
        .get(&key)
        .await?
        .expect("raw");
    let raw: serde_json::Value = serde_json::from_slice(&raw)?;
    assert!(
        raw.get("number").is_none() && raw.get("pr_url").is_none(),
        "{raw}"
    );
    assert_eq!(
        raw["branch"],
        json!({"head_owner": "dobesv", "branch": "feature-x"})
    );

    // The same pull request number watch and the branch watch live side by side.
    let mut expected = vec![numbered, waiting.clone()];
    expected.sort_by_key(|stored| stored.watch.key());
    assert_eq!(watches.list_for_session("sess").await?, expected);
    assert_eq!(watches.list_all().await?, expected);

    // Another base is another watch.
    let main = watches
        .upsert_registration(&branch_registration("sess", Some("main")))
        .await
        .expect("register main");
    assert_eq!(main.kind, RegistrationKind::Created);
    assert_ne!(main.stored.watch.key(), key);
    assert_eq!(watches.list_all().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn pr_watches_binding_a_branch_watch_keeps_its_key() -> Result<()> {
    let Some((
        Fixture {
            watches, _server, ..
        },
        waiting,
    )) = waiting_fixture().await?
    else {
        return Ok(());
    };
    let key = waiting.watch.key();

    let bound = watches
        .bind_checked(&waiting.watch, waiting.revision, binding(0))
        .await
        .expect("bind");
    assert!(bound.revision > waiting.revision);
    assert_eq!(bound.watch.key(), key);
    assert_eq!(bound.watch.number, Some(7));
    assert_eq!(bound.watch.pending, Some(pending(0, "opened")));
    assert_eq!(watches.get(&key).await?, Some(bound.clone()));
    assert_eq!(watches.list_all().await?, vec![bound.clone()]);
    // Nothing was written under the pull request's number key.
    assert!(watches
        .get(&watch_key("sess", "dobesv", "harnx", 7))
        .await?
        .is_none());

    // A stale bind loses the race; binding a bound watch is refused.
    assert!(matches!(
        watches
            .bind_checked(&waiting.watch, waiting.revision, binding(0))
            .await,
        Err(WriteError::Conflict)
    ));
    assert!(matches!(
        watches
            .bind_checked(&bound.watch, bound.revision, binding(0))
            .await,
        Err(WriteError::Unavailable(_))
    ));
    assert_eq!(watches.get(&key).await?, Some(bound));
    Ok(())
}

#[tokio::test]
async fn pr_watches_branch_renewal_keeps_binding_cursors_and_generation() -> Result<()> {
    let Some((
        Fixture {
            watches, _server, ..
        },
        waiting,
    )) = waiting_fixture().await?
    else {
        return Ok(());
    };

    // Renewing a waiting watch keeps it waiting and makes it due now, even when
    // this registration found a pull request.
    let mut found = branch_registration("sess", None);
    found.now = at(300);
    found.next_poll_at = at(1200);
    found.number = Some(7);
    found.pr_url = Some("https://github.com/dobesv/harnx/pull/7".to_string());
    let renewed = watches.upsert_registration(&found).await.expect("renew");
    assert_eq!(renewed.kind, RegistrationKind::Renewed);
    assert!(renewed.stored.watch.is_waiting());
    assert_eq!(renewed.stored.watch.next_poll_at, at(300));
    assert_eq!(renewed.stored.watch.generation, waiting.watch.generation);

    // Bind, then commit the opening batch as the poller does.
    let bound = watches
        .bind_checked(&renewed.stored.watch, renewed.stored.revision, binding(0))
        .await
        .expect("bind");
    let mut committed = bound.watch.clone();
    let opening = committed.pending.take().expect("staged");
    committed.cursors = opening.cursors_after;
    committed.batch_seq += 1;
    let revision = watches
        .update_checked(&committed, bound.revision)
        .await
        .expect("commit");

    let mut again = branch_registration("sess", None);
    again.now = at(5000);
    again.expires_at = at(5000 + 3 * 86_400);
    again.next_poll_at = at(5900);
    again.route = json!({"kind": "cluster", "cluster": "prod"});
    again.cursors = json!({"v": 1, "seen": ["ignored"]});
    let renewed = watches
        .upsert_registration(&again)
        .await
        .expect("renew bound");
    assert_eq!(renewed.kind, RegistrationKind::Renewed);
    assert!(renewed.stored.revision > revision);
    let watch = &renewed.stored.watch;
    assert_eq!(watch.key(), waiting.watch.key());
    assert_eq!(
        watch.pull_request(),
        Some((7, "https://github.com/dobesv/harnx/pull/7"))
    );
    assert_eq!(watch.cursors, json!({"v": 1, "seen": [7, 8, 9]}));
    assert_eq!(watch.generation, waiting.watch.generation);
    assert_eq!(watch.batch_seq, 1);
    assert!(watch.pending.is_none());
    assert_eq!(watch.route, again.route);
    assert_eq!(watch.expires_at, again.expires_at);
    assert_eq!(watch.next_poll_at, at(5900));
    assert_eq!(watches.list_all().await?, vec![renewed.stored]);
    Ok(())
}

#[tokio::test]
async fn pr_watches_records_with_neither_branch_nor_number_are_refused() -> Result<()> {
    let Some((
        Fixture {
            js,
            watches,
            _server,
        },
        first,
    )) = fixture().await?
    else {
        return Ok(());
    };
    let mut neither = first.watch.clone();
    neither.number = None;
    neither.pr_url = None;
    let key = neither.key();
    let store = js.get_key_value(PR_WATCHES_BUCKET).await?;
    store
        .put(&key, serde_json::to_vec(&neither)?.into())
        .await?;

    let error = watches.get(&key).await.expect_err("invalid record");
    assert!(format!("{error:#}").contains("neither"), "{error:#}");
    assert_eq!(watches.list_all().await?, vec![first.clone()]);
    assert_eq!(watches.list_for_session("sess").await?, vec![first.clone()]);

    // Nor can one be written.
    let mut request = registration("sess", at(0));
    request.number = None;
    request.pr_url = None;
    assert!(matches!(
        watches.upsert_registration(&request).await,
        Err(WriteError::Unavailable(_))
    ));
    assert!(matches!(
        watches.update_checked(&neither, first.revision).await,
        Err(WriteError::Unavailable(_))
    ));
    assert_eq!(get_main(&watches).await?, Some(first));
    Ok(())
}

#[tokio::test]
async fn pr_watches_a_branch_keyed_watch_is_reread_and_deleted_by_its_key() -> Result<()> {
    let Some((
        Fixture {
            watches, _server, ..
        },
        waiting,
    )) = waiting_fixture().await?
    else {
        return Ok(());
    };
    let bound = watches
        .bind_checked(&waiting.watch, waiting.revision, binding(0))
        .await
        .expect("bind");

    // The record still names the waiting state's revision: deleting it conflicts,
    // and rereading by the record's own key finds the bound one.
    assert!(matches!(
        watches
            .delete_checked(&waiting.watch, waiting.revision)
            .await,
        Err(WriteError::Conflict)
    ));
    let current = watches.get(&waiting.watch.key()).await?.expect("reread");
    assert_eq!(current, bound);
    watches
        .delete_checked(&current.watch, current.revision)
        .await
        .expect("delete");
    assert!(watches.get(&bound.watch.key()).await?.is_none());
    assert!(watches.list_all().await?.is_empty());
    assert!(matches!(
        watches
            .delete_checked(&current.watch, current.revision)
            .await,
        Err(WriteError::Conflict)
    ));
    Ok(())
}
