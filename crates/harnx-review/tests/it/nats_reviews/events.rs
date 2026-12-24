// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, ReviewFixture};
use axum::http::{Method, StatusCode};
use harnx_review::reviews::ReviewPolicy;
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, time::Duration};

mod reconciliation;

pub(super) async fn event(response: &mut reqwest::Response) -> String {
    let mut text = String::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let bytes = response
                .chunk()
                .await
                .unwrap()
                .expect("SSE closed before expected invalidation");
            text.push_str(std::str::from_utf8(&bytes).unwrap());
            if text.contains("event: invalidate") {
                return text;
            }
        }
    })
    .await
    .expect("SSE invalidation timed out")
}

#[tokio::test]
async fn watched_same_user_viewed_key_independent_users_and_cross_replica_final_states() {
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_secs(10),
        ..Default::default()
    })
    .await;
    let generation = comparison["review"]["review"]["generation"]
        .as_str()
        .unwrap();

    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(stream.headers()["x-accel-buffering"], "no");
    assert!(event(&mut stream).await.contains("initial"));
    let file = &comparison["files"][0];
    let viewed_file = json!({"base_sha":comparison["snapshot"]["base_sha"],"merge_base_sha":comparison["snapshot"]["merge_base_sha"],"path":file["new_path"].as_str().or(file["old_path"].as_str()).unwrap(),"old_id":file["old_id"],"new_id":file["new_id"],"viewed":true,"collapsed":true});
    let request = json!({"generation":generation,"expected_revision":0,"file":viewed_file});
    let viewed = f
        .json(
            &f.a,
            Method::PUT,
            &f.endpoint("/viewed"),
            f.alice.write(),
            Some(request.clone()),
        )
        .await;
    let invalidation = event(&mut stream).await;
    assert!(
        invalidation.contains("viewed") || invalidation.contains("overflow"),
        "{invalidation}"
    );
    assert!(!invalidation.contains("csrf") && !invalidation.contains("a.txt"));
    let path = format!("{}/viewed?generation={generation}", f.path());
    let mut read = f
        .json(&f.b, Method::GET, &path, f.alice_b.read(), None)
        .await;
    // The GET also returns the review version it fenced against; PUT responses don't.
    assert_eq!(read["review"]["review"]["generation"], generation);
    read.as_object_mut().unwrap().remove("review");
    assert_eq!(read, viewed);
    assert_eq!(
        f.json(&f.a, Method::GET, &path, f.bob.read(), None).await["viewed"]["files"],
        json!({})
    );
    let stale = f
        .request(
            &f.b,
            Method::PUT,
            &f.endpoint("/viewed"),
            f.alice_b.write(),
            Some(request),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let saved = f.comment(&f.a, &f.alice, &comparison, "live save").await;
    assert!(event(&mut stream).await.contains("invalidate"));
    assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    let submitted = f
        .submit(
            &f.b,
            &f.alice_b,
            &saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    assert_eq!(
        f.feedback().await["comments"],
        submitted["review"]["comments"]
    );
    let mut reset = viewed_file;
    reset["old_id"] = json!("a".repeat(40));
    reset["viewed"] = json!(false);
    reset["collapsed"] = json!(false);
    let reset = f.json(&f.b,Method::PUT,&f.endpoint("/viewed"),f.alice_b.write(),Some(json!({"generation":generation,"expected_revision":viewed["revision"],"file":reset}))).await;
    assert_eq!(reset["viewed"]["files"], json!({}));
}

#[tokio::test]
async fn stream_rechecks_repository_revocation_and_shutdown_closes_active_bodies() {
    let f = ReviewFixture::policy(ReviewPolicy {
        auth_interval: Duration::from_millis(200),
        ..Default::default()
    })
    .await;
    let (path, mut stream) = f.open_events().await;
    event(&mut stream).await;
    f.auth.state.user_denied.store(true, Ordering::SeqCst);
    wait_closed(Duration::from_secs(10), &mut stream)
        .await
        .expect("revoked SSE remained open");
    f.auth.state.user_denied.store(false, Ordering::SeqCst);
    let mut stream = f
        .request(&f.a, Method::GET, &path, f.alice.read(), None)
        .await;
    assert_eq!(stream.status(), StatusCode::OK);
    event(&mut stream).await;
    f.a.store.events.stop();
    wait_closed(Duration::from_secs(10), &mut stream)
        .await
        .expect("SSE blocked graceful shutdown");
    let denied = f
        .request(&f.b, Method::GET, &path, axum::http::HeaderMap::new(), None)
        .await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn periodic_authoritative_reconciliation_invalidates_without_writes() {
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_millis(100),
        ..Default::default()
    })
    .await;

    event(&mut stream).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if event(&mut stream).await.contains("reconcile") {
                break;
            }
        }
    })
    .await
    .unwrap();
    let final_review: Value = f.read(&f.a, &f.alice).await;
    assert_eq!(final_review["revision"], comparison["review"]["revision"]);
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn watch_error_reopens_before_resync_and_connection_reconnect_keeps_final_state() {
    use futures_util::TryStreamExt;
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_secs(25),
        ..Default::default()
    })
    .await;

    event(&mut stream).await;
    let review_stream = f
        .auth
        .js
        .get_stream("KV_harnx_review_documents")
        .await
        .unwrap();
    let consumers: Vec<_> = review_stream.consumer_names().try_collect().await.unwrap();
    assert_eq!(consumers.len(), 1);
    review_stream.delete_consumer(&consumers[0]).await.unwrap();
    let saved = f
        .comment(&f.a, &f.alice, &comparison, "saved in watch recovery gap")
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if event(&mut stream).await.contains("resync") {
                break;
            }
        }
    })
    .await
    .expect("broken watch was not reopened");
    assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    f.b.js.client().force_reconnect().await.unwrap();
    let submitted = f
        .submit(
            &f.a,
            &f.alice,
            &saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    event(&mut stream).await;
    assert_eq!(f.read(&f.b, &f.alice_b).await, submitted);
    assert_eq!(
        f.feedback().await["comments"],
        submitted["review"]["comments"]
    );
    drop(stream);
    let mut reconnected = f.stream(&f.b, &f.alice_b, &comparison).await;
    let initial = event(&mut reconnected).await;
    assert!(initial.contains(&submitted["revision"].to_string()));
}

#[tokio::test]
async fn bounded_notification_overflow_forces_authoritative_reread_and_stream_limit_releases() {
    use crate::nats_auth::fixture::call;
    use futures_util::TryStreamExt;
    use http_body_util::BodyExt;
    let f = ReviewFixture::policy(ReviewPolicy {
        max_streams: 1,
        reconcile_interval: Duration::from_secs(25),
        ..Default::default()
    })
    .await;
    let (comparison, generation) = f.opened().await;
    let path = f.events_path(&generation);
    // Don't poll this body: its one-slot queue retains the initial event while the watcher runs.
    let response = call(&f.b.app, Method::GET, &path, &f.alice_b.read(), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let limit = f
        .request(&f.b, Method::GET, &path, f.alice_b.read(), None)
        .await;
    assert_eq!(limit.status(), StatusCode::SERVICE_UNAVAILABLE);
    let saved = f
        .comment(
            &f.a,
            &f.alice,
            &comparison,
            "overflowed invalidation still visible",
        )
        .await;
    let stream = f
        .auth
        .js
        .get_stream("KV_harnx_review_documents")
        .await
        .unwrap();
    let names: Vec<_> = stream.consumer_names().try_collect().await.unwrap();
    let mut consumer = stream
        .get_consumer::<async_nats::jetstream::consumer::push::Config>(&names[0])
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let info = consumer.info().await.unwrap();
            if info.ack_floor.stream_sequence >= saved["revision"].as_u64().unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("watch did not ack queued change");
    let mut body = response.into_body();
    let initial = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(std::str::from_utf8(&initial).unwrap().contains("initial"));
    let overflow = tokio::time::timeout(Duration::from_secs(10), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(std::str::from_utf8(&overflow).unwrap().contains("overflow"));
    assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    assert_eq!(f.feedback().await["ready"], false);
    drop(body);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let response = f
                .request(&f.b, Method::GET, &path, f.alice_b.read(), None)
                .await;
            if response.status() == StatusCode::OK {
                break;
            }
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("SSE disconnect retained its stream permit");
}

#[tokio::test]
async fn short_session_expiry_closes_stream_before_thirty_second_recheck() {
    use harnx_review::auth::config::AuthPolicy;
    let f = ReviewFixture::policies(
        ReviewPolicy::default(),
        AuthPolicy {
            session_ttl: Duration::from_secs(5),
            ..Default::default()
        },
    )
    .await;
    let (path, mut stream) = f.open_events().await;
    assert_eq!(stream.status(), StatusCode::OK);
    event(&mut stream).await;
    let started = tokio::time::Instant::now();
    wait_closed(Duration::from_secs(15), &mut stream)
        .await
        .expect("expired grant did not close stream");
    assert!(started.elapsed() < Duration::from_secs(15));
    let response = f
        .request(&f.b, Method::GET, &path, f.alice_b.read(), None)
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.feedback().await["review_exists"], true);
}

async fn wait_closed(
    deadline: Duration,
    response: &mut reqwest::Response,
) -> Result<(), tokio::time::error::Elapsed> {
    tokio::time::timeout(deadline, async {
        while response.chunk().await.unwrap().is_some() {}
    })
    .await
}

/// Pauses Tokio time and keeps it still across real socket I/O, so only the test moves it.
/// Tokio doesn't advance a paused clock by itself while a blocking task is alive. The task ends
/// with the returned sender, or after three minutes, so that a hung test reaches its own timeouts.
fn freeze_clock() -> std::sync::mpsc::Sender<()> {
    let (hold, released) = std::sync::mpsc::channel();
    tokio::time::pause();
    tokio::task::spawn_blocking(move || {
        let _ = released.recv_timeout(Duration::from_secs(180));
    });
    hold
}

/// Half the auth interval equals the reconcile interval, so both fall due at the same instant.
/// The clock is frozen: a slow recheck can't use up its budget, and the deadlines can't drift.
#[tokio::test]
async fn coincident_auth_and_reconcile_deadlines_keep_recovering_and_writes_remain_visible() {
    let interval = Duration::from_secs(1);
    let f = ReviewFixture::policy(ReviewPolicy {
        auth_interval: interval * 2,
        reconcile_interval: interval,
        ..Default::default()
    })
    .await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let clock = freeze_clock();
    let mut stream = f.stream(&f.b, &f.alice_b, &comparison).await;
    event(&mut stream).await;
    let authorizations = || f.auth.state.requests.lock().unwrap().len();
    for index in 0..3 {
        let before = authorizations();
        // Tokio rounds timers up to a whole millisecond.
        tokio::time::advance(interval + Duration::from_millis(1)).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if event(&mut stream).await.contains("reconcile") {
                    break;
                }
            }
        })
        .await
        .expect("reconciliation lost at coincident auth boundary");
        assert!(authorizations() > before, "the grant was not rechecked");
        let saved = f
            .comment(
                &f.a,
                &f.alice,
                &comparison,
                &format!("boundary write {index}"),
            )
            .await;
        event(&mut stream).await;
        assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    }
    // Starting the agent session for the feedback below needs time to pass.
    drop(clock);
    tokio::time::resume();
    let saved = f.read(&f.a, &f.alice).await;
    let ready = f
        .submit(
            &f.a,
            &f.alice,
            &saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    super::fixture::assert_comments_equal(
        &f.feedback().await["comments"],
        &ready["review"]["comments"],
    );
}

#[tokio::test]
async fn both_exact_key_watches_activate_before_authoritative_initial_reads() {
    use futures_util::{FutureExt, StreamExt};
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let client = f.auth.js.client();
    let mut audit = client.subscribe("$JS.API.>").await.unwrap();
    f.auth.js.query_account().await.unwrap();
    let mut stream = f.stream(&f.b, &f.alice_b, &comparison).await;
    let initial = event(&mut stream).await;
    assert!(initial.contains(&comparison["review"]["revision"].to_string()));
    f.auth.js.query_account().await.unwrap();
    let mut subjects = Vec::new();
    while let Some(Some(message)) = audit.next().now_or_never() {
        subjects.push(message.subject.to_string());
    }
    let mut watches = Vec::new();
    let mut reads = Vec::new();
    for bucket in ["harnx_review_documents", "harnx_review_viewed"] {
        watches.push(
            subjects
                .iter()
                .position(|s| s.starts_with(&format!("$JS.API.CONSUMER.CREATE.KV_{bucket}")))
                .expect("watch creation was not audited"),
        );
        reads.push(
            subjects
                .iter()
                .position(|s| s == &format!("$JS.API.STREAM.MSG.GET.KV_{bucket}"))
                .expect("leader read was not audited"),
        );
    }
    assert!(
        watches.iter().max().unwrap() < reads.iter().min().unwrap(),
        "read preceded both watches: {subjects:?}"
    );
    let saved = f
        .comment(&f.a, &f.alice, &comparison, "write after watch handshake")
        .await;
    assert!(event(&mut stream).await.contains("review"));
    assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    assert_eq!(f.feedback().await["ready"], false);
}
