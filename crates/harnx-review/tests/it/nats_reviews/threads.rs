// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, selection, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn stale_thread_versions_conflict_for_browser_and_machine_without_changing_readiness() {
    let f = ReviewFixture::new().await;
    let (_, saved, generation) = f.saved_comment("ready thread").await;
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let replied = f
        .json(
            &f.b,
            Method::POST,
            &f.reply_path(id),
            f.bob.write(),
            Some(json!({"generation":generation,"version":1,"body":"discussion"})),
        )
        .await;
    let ready = f
        .submit(
            &f.a,
            &f.alice,
            &replied,
            selection(replied["review"]["comments"].as_array().unwrap()),
        )
        .await;
    for (path, headers) in [
        (f.path(), f.bob.write()),
        (f.machine_path(), machine_headers()),
    ] {
        for (suffix, method, body) in [
            (
                "replies",
                Method::POST,
                json!({"generation":generation,"version":1,"body":"stale"}),
            ),
            (
                "completed",
                Method::PUT,
                json!({"generation":generation,"version":1,"completed":true}),
            ),
        ] {
            let response = f
                .request(
                    &f.a,
                    method,
                    &format!("{path}/comments/{id}/{suffix}"),
                    headers.clone(),
                    Some(body),
                )
                .await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
        }
    }
    assert_eq!(f.read(&f.b, &f.alice_b).await, ready);
    assert_eq!(f.machine().await["comments"], ready["review"]["comments"]);
}

#[tokio::test]
async fn reply_count_limit_is_atomic_does_not_drop_ready_state_or_silently_truncate_discussion() {
    let f = ReviewFixture::new().await;
    let (_, saved, generation) = f.saved_comment("reply cap").await;
    let ready = f
        .submit(
            &f.a,
            &f.alice,
            &saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let path = format!("{}/comments/{id}/replies", f.machine_path());
    for version in 1..=100 {
        let result = f.json(&f.b,Method::POST,&path,machine_headers(),Some(json!({"generation":generation,"version":version,"body":format!("reply {version}")}))).await;
        assert_eq!(result, json!({"ok":true}));
    }
    let before = f.read(&f.a, &f.alice).await;
    let overflow = f
        .request(
            &f.a,
            Method::POST,
            &path,
            machine_headers(),
            Some(json!({"generation":generation,"version":101,"body":"too many"})),
        )
        .await;
    assert_eq!(overflow.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(f.read(&f.b, &f.alice_b).await, before);
    assert_eq!(before["review"]["reviewers"], ready["review"]["reviewers"]);
    let machine = f.machine().await;
    assert_eq!(
        machine["comments"][0]["replies"].as_array().unwrap().len(),
        100
    );
    assert_eq!(machine["comments"][0]["content_version"], 1);
    assert_eq!(machine["comments"][0]["version"], 101);
}
