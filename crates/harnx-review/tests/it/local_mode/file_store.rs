// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local mode with its reviews in a directory. The fixture's NATS server runs, but no instance
//! here is given its URL.

use super::{instances, plan_api, review_path, settings_files, Local, COMPARE};
use crate::{
    nats_auth::fixture::AuthFixture,
    nats_reviews::{
        events::event,
        fixture::{selection, viewed_file},
    },
};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, TimeDelta, Utc};
use harnx_review::{
    auth::{
        config::{OAuthEndpoints, OAuthProvider},
        AuthOptions,
    },
    github::Backend,
    plan_source::PlanRoots,
    reviews::{
        bucket::{
            files::{FileBucket, FileStore},
            KvBucket,
        },
        ReviewPolicy,
    },
    runtime::{ModeSettings, OAuthSettings, Runtime, RuntimeSettings, StoreSettings},
};
use serde_json::{json, Value};
use std::{
    future::IntoFuture,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub(super) fn store_dir(f: &AuthFixture) -> PathBuf {
    f.git.root.path().join("store")
}

/// A ready instance on the fixture's shared cache and store directories.
pub(super) async fn start(f: &AuthFixture) -> Local {
    let local = Local::start_files(f, instances(f), store_dir(f)).await;
    local.ready().await;
    local
}

/// [`start`] with plan files only from `plan_roots`.
pub(super) async fn start_within(f: &AuthFixture, plan_roots: PlanRoots) -> Local {
    let mut settings = settings_files(f, instances(f), store_dir(f));
    settings.store = StoreSettings::Files {
        dir: store_dir(f),
        plan_roots,
    };
    let local = Local::from_settings(settings).await.unwrap();
    local.ready().await;
    local
}

/// The only plan record in the store's `plans` bucket: its key, content and bucket.
async fn plan_record(f: &AuthFixture) -> (String, Value, Arc<FileBucket>) {
    let store = FileStore::open(&store_dir(f), ReviewPolicy::default().retention).unwrap();
    only_record(store.bucket("plans", 64 * 1024).unwrap()).await
}

/// The only record in `bucket`: its key, content and bucket.
pub(crate) async fn only_record(bucket: Arc<FileBucket>) -> (String, Value, Arc<FileBucket>) {
    let keys = bucket.keys("").await.unwrap();
    let [key] = &keys[..] else {
        panic!("{keys:?}");
    };
    let entry = bucket.get(key).await.unwrap().unwrap();
    let record = serde_json::from_slice(&entry.value.unwrap()).unwrap();
    (key.clone(), record, bucket)
}

/// Makes the store's only plan look last renewed two days ago.
pub(super) async fn age_plan_record(f: &AuthFixture) {
    let (key, mut record, plans) = plan_record(f).await;
    record["renewed_at"] = json!(Utc::now() - TimeDelta::days(2));
    plans.put(&key, record.to_string().into()).await.unwrap();
}

pub(super) async fn assert_plan_record_renewed(f: &AuthFixture) {
    let (_, record, _) = plan_record(f).await;
    let renewed_at: DateTime<Utc> = serde_json::from_value(record["renewed_at"].clone()).unwrap();
    let age = Utc::now() - renewed_at;
    assert!(age < TimeDelta::minutes(1), "{renewed_at}");
}

/// How many records `bucket` holds, expired ones included.
fn records(store: &Path, bucket: &str) -> usize {
    std::fs::read_dir(store.join(bucket))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("k-") && name.ends_with(".rec"))
        .count()
}

async fn read(local: &Local, comparison: &Value) -> Value {
    let (status, review) = local.get(&review_path(comparison, "")).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    review
}

/// Marks one file of the comparison viewed, returning the viewed state.
async fn put_viewed(local: &Local, comparison: &Value) -> Value {
    let request = json!({
        "generation": comparison["review"]["review"]["generation"],
        "expected_revision": 0,
        "file": viewed_file(comparison),
    });
    let path = review_path(comparison, "/viewed");
    let headers = local.write_headers();
    let (status, viewed) = local.send(Method::PUT, &path, &headers, request).await;
    assert_eq!(status, StatusCode::OK, "{viewed}");
    viewed
}

#[tokio::test]
async fn comments_submit_and_viewed_state_live_in_the_store_directory() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = start(&f).await;
    assert!(local.runtime.nats.is_none());
    assert_eq!(local.runtime.replicas, 1);
    let comparison = local.comment("first").await;
    let review = read(&local, &comparison).await;
    let generation = review["review"]["generation"].as_str().unwrap();
    let comments = review["review"]["comments"].as_array().unwrap();
    assert_eq!(comments[0]["body"], "first");
    let (status, submitted) = local
        .send(
            Method::POST,
            &review_path(&comparison, "/submit"),
            &local.write_headers(),
            json!({
                "generation": generation,
                "expected_revision": review["revision"],
                "selected": selection(comments),
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    assert_eq!(read(&local, &comparison).await, submitted);
    assert_ne!(submitted["review"]["reviewers"], json!({}));

    let viewed = put_viewed(&local, &comparison).await;
    let path = review_path(&comparison, &format!("/viewed?generation={generation}"));
    let (status, stored) = local.get(&path).await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["viewed"], viewed["viewed"]);
    assert_eq!(stored["viewed"]["files"].as_object().unwrap().len(), 1);

    assert_eq!(records(&store_dir(&f), "documents"), 1);
    assert_eq!(records(&store_dir(&f), "viewed"), 1);
}

#[tokio::test]
async fn a_restarted_instance_reads_what_the_last_one_wrote() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let first = start(&f).await;
    let comparison = first.comment("before the restart").await;
    drop(first);

    let second = start(&f).await;
    let review = read(&second, &comparison).await;
    assert_eq!(
        review["review"]["generation"],
        comparison["review"]["review"]["generation"]
    );
    assert_eq!(
        review["review"]["comments"][0]["body"],
        "before the restart"
    );
}

#[tokio::test]
async fn two_instances_share_one_store_dir() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (a, b) = tokio::join!(start(&f), start(&f));
    let ((a_status, a_opened), (b_status, b_opened)) = tokio::join!(a.get(COMPARE), b.get(COMPARE));
    assert_eq!(a_status, StatusCode::OK, "{a_opened}");
    assert_eq!(b_status, StatusCode::OK, "{b_opened}");
    let generation = &a_opened["review"]["review"]["generation"];
    assert!(generation.is_string());
    assert_eq!(generation, &b_opened["review"]["review"]["generation"]);

    let comparison = a.comment("from a").await;
    let review = read(&b, &comparison).await;
    assert_eq!(&review["review"]["generation"], generation);
    assert_eq!(review["review"]["comments"][0]["body"], "from a");
}

#[tokio::test]
async fn events_report_a_change_made_by_another_instance() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (a, b) = tokio::join!(start(&f), start(&f));
    let (status, comparison) = a.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    let generation = comparison["review"]["review"]["generation"]
        .as_str()
        .unwrap();
    let path = review_path(&comparison, &format!("/events?generation={generation}"));
    let url = format!("http://{}{path}", a.runtime.addr);
    let server = tokio::spawn(axum::serve(a._listeners.review, a.app).into_future());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut stream = client.get(url).send().await.unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(event(&mut stream).await.contains("initial"));

    b.comment("from b").await;
    // The periodic reconciliation also sends events, so wait for the watch's own.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !event(&mut stream).await.contains(r#""reason":"review""#) {}
    })
    .await
    .expect("the other instance's comment was not reported");
    server.abort();
}

/// The instance that finds the review expired has a shorter retention than the one that wrote it,
/// so a slow machine can't expire the review while it is being written.
#[tokio::test]
async fn an_expired_review_is_gone_and_swept() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let store = store_dir(&f);
    let writer = start(&f).await;
    let comparison = writer.comment("short-lived").await;
    put_viewed(&writer, &comparison).await;
    drop(writer);
    assert_eq!(
        (records(&store, "documents"), records(&store, "viewed")),
        (1, 1)
    );

    let mut settings = settings_files(&f, instances(&f), store.clone());
    settings.policy = ReviewPolicy {
        retention: Duration::from_secs(1),
        ..Default::default()
    };
    let local = Local::from_settings(settings).await.unwrap();
    local.ready().await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (status, error) = local.get(&review_path(&comparison, "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "review_missing");
    let (status, error) = local
        .send(
            Method::POST,
            &review_path(&comparison, "/comments"),
            &local.write_headers(),
            json!({
                "generation": comparison["review"]["review"]["generation"],
                "body": "too late",
                "locator": {"snapshot": comparison["snapshot"], "file": comparison["files"][0]},
                "lines": null,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::GONE, "{error}");

    local.runtime.store.sweep().await.unwrap();
    let files = local.runtime.file_store.as_ref().unwrap();
    files.sweep().await.unwrap();
    assert_eq!(
        (records(&store, "documents"), records(&store, "viewed")),
        (0, 0)
    );
}

#[tokio::test]
async fn an_unlinked_file_plan_is_not_served() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = start(&f).await;
    let file = f.git.root.path().join("plan.md");
    std::fs::write(&file, "# Plan\n").unwrap();
    let plans = local.runtime.file_plans.as_ref().unwrap();
    let roots = PlanRoots::open(f.git.root.path(), &[]).unwrap();
    let plan = plans.register(Path::new("/"), &[file], &roots).await;
    let plan = plan.unwrap();
    let (status, error) = local.get(&plan_api::api(&plan, "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "not_found");
    // Only the review is missing: the plan itself can be read.
    local.runtime.plans.load(&plan).await.unwrap();
}

/// The error [`Runtime::start`] gives for `settings`.
async fn refusal(settings: RuntimeSettings) -> anyhow::Error {
    Runtime::start(settings).await.err().expect("refused")
}

#[tokio::test]
async fn an_invalid_policy_creates_no_store_directory() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut settings = settings_files(&f, instances(&f), store_dir(&f));
    settings.policy.retention = Duration::ZERO;
    let error = format!("{:#}", refusal(settings).await);
    assert!(error.contains("invalid review retention"), "{error}");
    assert!(!error.contains("--store-dir"), "{error}");
    assert!(!store_dir(&f).exists());
}

#[tokio::test]
async fn a_bucket_that_cannot_be_opened_names_the_store_flag() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    for bucket in ["documents", "viewed", "plans"] {
        let store = f.git.root.path().join(format!("broken-{bucket}"));
        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join(bucket), "in the way").unwrap();
        let error = refusal(settings_files(&f, instances(&f), store)).await;
        assert!(format!("{error:#}").contains("--store-dir"), "{error:#}");
    }
}

#[tokio::test]
async fn oauth_mode_refuses_the_file_store_before_opening_anything() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut settings = settings_files(&f, instances(&f), store_dir(&f));
    // Binding this address would fail with a different error.
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    settings.addr = taken.local_addr().unwrap();
    settings.public_base = Some(f.base.clone());
    settings.mode = ModeSettings::OAuth(Box::new(OAuthSettings {
        config: f.config(),
        backend: Backend::PatFile(f.git.root.path().join("token")),
        options: AuthOptions {
            endpoints: OAuthEndpoints::loopback_fixture(f.origin.clone()).unwrap(),
            ..Default::default()
        },
    }));
    let error = refusal(settings).await;
    assert!(error.to_string().contains("single-user"), "{error:#}");
    assert!(!store_dir(&f).exists());
}
