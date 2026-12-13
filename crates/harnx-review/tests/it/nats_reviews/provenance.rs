// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{
    machine_headers, selection, submit_body, viewed_file, Replica, ReviewFixture,
};
use crate::fixtures::git;
use crate::nats_auth::fixture::hash;
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

async fn local_compare(f: &ReviewFixture, local: &Replica) -> Value {
    f.json(
        local,
        Method::GET,
        "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname&source=local",
        f.alice.read(),
        None,
    )
    .await
}

fn local_path(comparison: &Value, suffix: &str) -> String {
    let sha = comparison["snapshot"]["head_sha"].as_str().unwrap();
    format!("/review/api/reviews/42/{sha}{suffix}?source=local")
}

async fn ready_local_quote(f: &ReviewFixture, local: &Replica, comparison: &Value) -> Value {
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["new_path"] == "edit.txt")
        .unwrap();
    let request = json!({"generation":comparison["review"]["review"]["generation"], "body":"local review", "locator":{"snapshot":comparison["snapshot"], "file":file}, "lines":{"side":"new", "start":1, "end":1}});
    let saved = f
        .json(
            local,
            Method::POST,
            &local_path(comparison, "/comments"),
            f.alice.write(),
            Some(request),
        )
        .await;
    let submit = submit_body(
        &saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    );
    f.json(
        local,
        Method::POST,
        &local_path(comparison, "/submit"),
        f.alice.write(),
        Some(submit),
    )
    .await
}

#[tokio::test]
async fn unpublished_committed_quote_is_browser_only_even_after_the_commit_is_pushed() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let checkout = &f.auth.git.checkout;
    tokio::fs::write(checkout.join("edit.txt"), "unpublished fixture line\n")
        .await
        .unwrap();
    git(checkout, &["commit", "-am", "local commit"]).await;
    let comparison = local_compare(&f, &local).await;
    let sha = git(checkout, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        comparison["target"],
        json!({"kind":"local_commit","repo_id":42,"head_sha":sha})
    );
    let ready = ready_local_quote(&f, &local, &comparison).await;
    assert_eq!(
        ready["review"]["comments"][0]["anchor"]["quote"]["text"],
        "unpublished fixture line\n"
    );
    assert!(ready["review"]["reviewers"]["7"].is_object());
    let browser_path = local_path(&comparison, "");
    assert_eq!(
        f.json(&local, Method::GET, &browser_path, f.bob.read(), None)
            .await,
        ready
    );
    assert_eq!(
        f.request(&f.b, Method::GET, &browser_path, f.bob.read(), None)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );

    let machine = format!("/review/api/machine/reviews/42/{sha}");
    let before = f
        .json(&local, Method::GET, &machine, machine_headers(), None)
        .await;
    assert_eq!(before["review_exists"], false);
    assert_eq!(before["comments"], json!([]));
    assert_eq!(before["ready"], false);
    let generation = &ready["review"]["generation"];
    let id = ready["review"]["comments"][0]["id"].as_str().unwrap();
    for (method, suffix, body) in [
        (Method::GET, String::new(), None),
        (
            Method::POST,
            format!("/comments/{id}/replies"),
            Some(json!({"generation":generation,"version":1,"body":"reply"})),
        ),
        (
            Method::PUT,
            format!("/comments/{id}/completed"),
            Some(json!({"generation":generation,"version":1,"completed":true})),
        ),
    ] {
        let response = f
            .request(
                &local,
                method,
                &format!("{machine}{suffix}?source=local"),
                machine_headers(),
                body,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // Publication doesn't retroactively make a local review (or its approval) pushed.
    f.auth.git.push().await;
    let pushed = f.compare(&f.b, &f.bob).await;
    assert_eq!(
        pushed["target"],
        json!({"kind":"commit","repo_id":42,"head_sha":sha})
    );
    assert_ne!(pushed["review"]["review"]["generation"], *generation);
    let after = f
        .json(&f.b, Method::GET, &machine, machine_headers(), None)
        .await;
    assert_eq!(after["review_exists"], true);
    assert_eq!(after["ready"], false);
    assert_eq!(after["comments"], json!([]));
    assert_eq!(
        after["generation"],
        pushed["review"]["review"]["generation"]
    );
    assert_eq!(
        f.json(&local, Method::GET, &browser_path, f.alice.read(), None)
            .await,
        ready
    );
}

#[tokio::test]
async fn same_sha_source_keeps_pushed_thread_mutations_and_viewed_generation_separate() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let comparison = local_compare(&f, &local).await;
    let local_ready = ready_local_quote(&f, &local, &comparison).await;
    let (pushed, saved, generation) = f.saved_comment("pushed review").await;
    assert_eq!(
        pushed["target"]["head_sha"],
        comparison["target"]["head_sha"]
    );
    assert_ne!(generation, local_ready["review"]["generation"]);
    f.submit(
        &f.a,
        &f.alice,
        &saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    )
    .await;
    let submitted = f.machine().await;
    assert_eq!(submitted["comments"], saved["review"]["comments"]);
    let id = submitted["comments"][0]["id"].as_str().unwrap();
    let thread = format!("{}/comments/{id}", f.machine_path());
    for (method, suffix, body) in [
        (
            Method::POST,
            "replies",
            json!({"generation":generation,"version":1,"body":"pushed reply"}),
        ),
        (
            Method::PUT,
            "completed",
            json!({"generation":generation,"version":2,"completed":true}),
        ),
    ] {
        assert_eq!(
            f.json(
                &local,
                method,
                &format!("{thread}/{suffix}"),
                machine_headers(),
                Some(body)
            )
            .await,
            json!({"ok":true})
        );
    }
    assert_eq!(f.machine().await["comments"][0]["completed"], true);
    let local_gen = local_ready["review"]["generation"].as_str().unwrap();
    let put = json!({"generation":local_gen,"expected_revision":0,"file":viewed_file(&comparison)});
    f.json(
        &local,
        Method::PUT,
        &local_path(&comparison, "/viewed"),
        f.alice.write(),
        Some(put),
    )
    .await;
    for suffix in ["viewed", "events"] {
        let path = f.endpoint(&format!("/{suffix}?generation={local_gen}"));
        assert_eq!(
            f.request(&local, Method::GET, &path, f.alice.read(), None)
                .await
                .status(),
            StatusCode::GONE
        );
    }
    assert_eq!(
        f.json(
            &local,
            Method::GET,
            &local_path(&comparison, ""),
            f.alice.read(),
            None
        )
        .await,
        local_ready
    );
}

#[tokio::test]
async fn old_unqualified_commit_rows_are_not_promoted_to_pushed_reviews() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let comparison = local_compare(&f, &local).await;
    let ready = ready_local_quote(&f, &local, &comparison).await;
    let mut doc = ready["review"].clone();
    doc["target"]["kind"] = json!("commit");
    let mut target = doc["target"].clone();
    target.sort_all_objects();
    let old_key = format!("r.42.{}", hash(&serde_json::to_string(&target).unwrap()));
    let kv = f
        .auth
        .js
        .get_key_value("harnx_review_documents")
        .await
        .unwrap();
    kv.create(&old_key, serde_json::to_vec(&doc).unwrap().into())
        .await
        .unwrap();
    let machine = f.machine().await;
    assert_eq!(machine["review_exists"], false);
    assert_eq!(machine["comments"], json!([]));
    let (pushed, generation) = f.opened().await;
    assert_ne!(generation, doc["generation"]);
    assert_eq!(pushed["review"]["review"]["comments"], json!([]));
    assert_eq!(f.machine().await["ready"], false);
}

#[tokio::test]
async fn retained_routes_require_both_contents_proofs_to_match_the_authorized_repository() {
    use crate::{fixtures::TOKEN, nats_auth::fixture::ACCESS_TOKEN};
    use std::sync::atomic::Ordering::SeqCst;
    let f = ReviewFixture::new().await;
    let (_, saved, _) = f.saved_comment("submitted feedback").await;
    f.submit(
        &f.a,
        &f.alice,
        &saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    )
    .await;
    // The same commit OID exists in both fixture identities. Metadata still says 42;
    // the Contents result identifies the repository that served this particular request.
    for missing in [false, true] {
        f.auth.state.missing_ref.store(missing, SeqCst);
        for (user, service) in [(43, 0), (0, 43)] {
            f.auth.state.user_contents_id.store(user, SeqCst);
            f.auth.state.service_contents_id.store(service, SeqCst);
            f.auth.state.requests.lock().unwrap().clear();
            let response = f
                .request(&f.b, Method::GET, &f.path(), f.bob.read(), None)
                .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let requests = f.auth.state.requests.lock().unwrap().clone();
            assert!(requests
                .iter()
                .any(|(path, token)| path == "/graphql" && token.starts_with(ACCESS_TOKEN)));
            assert_eq!(
                requests
                    .iter()
                    .any(|(path, token)| path == "/graphql" && token == TOKEN),
                user == 0
            );
            assert_eq!(
                requests
                    .iter()
                    .any(|(path, _)| path.ends_with("/commits/main")),
                missing
            );
            let machine = f
                .request(
                    &f.a,
                    Method::GET,
                    &f.machine_path(),
                    machine_headers(),
                    None,
                )
                .await;
            assert_eq!(
                machine.status(),
                if service == 0 {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                }
            );
        }
    }
    f.auth.state.service_contents_id.store(0, SeqCst);
    assert_eq!(f.machine().await["comments"], saved["review"]["comments"]);
}
