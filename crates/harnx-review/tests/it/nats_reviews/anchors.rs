// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

#[tokio::test]
async fn base_variants_share_generation_but_keep_each_anchor_and_placeholder_lines_are_rejected() {
    let f = ReviewFixture::new().await;
    let first = f.compare(&f.a, &f.alice).await;
    let other = f.json(&f.b,Method::POST,"/review/api/compare",f.alice_b.write(),Some(json!({"repo":{"owner":"owner","name":"repo"},"head":"feature/name","base":f.auth.git.base}))).await;
    assert_eq!(first["target"], other["target"]);
    assert_eq!(
        first["review"]["review"]["generation"],
        other["review"]["review"]["generation"]
    );
    assert_ne!(first["snapshot"]["base_sha"], other["snapshot"]["base_sha"]);
    f.comment(&f.a, &f.alice, &first, "main base").await;
    let saved = f.comment(&f.b, &f.alice_b, &other, "old base").await;
    assert_eq!(
        saved["review"]["comments"][0]["anchor"]["snapshot"],
        first["snapshot"]
    );
    assert_eq!(
        saved["review"]["comments"][1]["anchor"]["snapshot"],
        other["snapshot"]
    );
    assert_ne!(
        saved["review"]["comments"][0]["anchor"]["url"],
        saved["review"]["comments"][1]["anchor"]["url"]
    );
    for path in ["binary.bin", "large.txt"] {
        let file = first["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["new_path"] == path)
            .unwrap();
        let mut request = json!({"generation":saved["review"]["generation"],"body":"placeholder","locator":{"snapshot":first["snapshot"],"file":file},"lines":{"side":"new","start":1,"end":1}});
        let response = f
            .request(
                &f.a,
                Method::POST,
                &f.endpoint("/comments"),
                f.alice.write(),
                Some(request.clone()),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        request["lines"] = Value::Null;
        let saved = f
            .json(
                &f.b,
                Method::POST,
                &f.endpoint("/comments"),
                f.alice_b.write(),
                Some(request),
            )
            .await;
        assert_eq!(
            saved["review"]["comments"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["anchor"]["quote"],
            Value::Null
        );
    }
    assert_eq!(
        f.read(&f.a, &f.alice).await["review"]["comments"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(f.machine().await["ready"], false);
}

#[tokio::test]
async fn worktree_generation_is_separate_from_pushed_head_and_changed_worktree_quote_write_conflicts(
) {
    use std::sync::atomic::Ordering;
    let f = ReviewFixture::new().await;
    let committed = f.compare(&f.a, &f.alice).await;
    let local = f.local_replica().await;
    f.auth.state.missing_ref.store(true, Ordering::SeqCst);
    tokio::fs::write(f.auth.git.checkout.join("edit.txt"), "local unpublished\n")
        .await
        .unwrap();
    let comparison = f.json(&local,Method::POST,"/review/api/compare",f.alice.write(),Some(json!({"repo":{"owner":"owner","name":"repo"},"base":"main","head":"WORKTREE","source":"local"}))).await;
    assert_eq!(comparison["target"]["kind"], "worktree");
    assert_eq!(
        comparison["snapshot"]["head_sha"],
        committed["snapshot"]["head_sha"]
    );
    assert_ne!(
        comparison["review"]["review"]["generation"],
        committed["review"]["review"]["generation"]
    );
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("mapping", comparison["target"]["mapping"].as_str().unwrap())
        .append_pair(
            "fingerprint",
            comparison["target"]["fingerprint"].as_str().unwrap(),
        );
    let query = query.finish();
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == "edit.txt")
        .unwrap();
    let request = json!({"generation":comparison["review"]["review"]["generation"],"body":"local only","locator":{"snapshot":comparison["snapshot"],"file":file},"lines":{"side":"new","start":1,"end":1}});
    let saved = f
        .json(
            &local,
            Method::POST,
            &f.endpoint(&format!("/comments?{query}")),
            f.alice.write(),
            Some(request.clone()),
        )
        .await;
    assert_eq!(
        saved["review"]["comments"][0]["anchor"]["quote"]["text"],
        "local unpublished\n"
    );
    let ready = f
        .json(
            &local,
            Method::POST,
            &f.endpoint(&format!("/submit?{query}")),
            f.alice.write(),
            Some(super::fixture::submit_body(
                &saved,
                super::fixture::selection(saved["review"]["comments"].as_array().unwrap()),
            )),
        )
        .await;
    assert!(ready["review"]["reviewers"].get("7").is_some());
    assert_eq!(f.machine().await["ready"], false);
    assert_eq!(
        f.read(&f.b, &f.alice_b).await["review"]["comments"],
        json!([])
    );
    tokio::fs::write(f.auth.git.checkout.join("edit.txt"), "changed again\n")
        .await
        .unwrap();
    let stale = f
        .request(
            &local,
            Method::POST,
            &f.endpoint(&format!("/comments?{query}")),
            f.alice.write(),
            Some(request),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["error"],
        "stale_snapshot"
    );
    let denied = f
        .request(
            &f.a,
            Method::GET,
            &format!("{}?{query}", f.machine_path()),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
}
