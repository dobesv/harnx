// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::fixture::{Replica, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

const PATHS: [&str; 3] = ["edit.txt", "local-added.txt", "local-renamed.txt"];

async fn compare(f: &ReviewFixture, local: &Replica) -> Value {
    f.json(
        local,
        Method::POST,
        "/review/api/compare",
        f.alice.write(),
        Some(json!({"repo":{"owner":"owner","name":"repo"},"base":"main","head":"WORKTREE","source":"local"})),
    )
    .await
}

/// A viewed GET without the fenced review version, comparable to a viewed PUT response.
fn viewed_only(mut read: Value) -> Value {
    let review = read.as_object_mut().unwrap().remove("review").unwrap();
    assert_eq!(review["review"]["generation"], read["viewed"]["generation"]);
    read
}

fn endpoint(f: &ReviewFixture, comparison: &Value) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for field in ["mapping", "fingerprint"] {
        query.append_pair(field, comparison["target"][field].as_str().unwrap());
    }
    query.append_pair(
        "generation",
        comparison["review"]["review"]["generation"]
            .as_str()
            .unwrap(),
    );
    f.endpoint(&format!("/viewed?{}", query.finish()))
}

fn file_state(comparison: &Value, path: &str) -> Value {
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == path)
        .unwrap();
    assert!(file["new_id"].as_str().unwrap().starts_with("worktree:"));
    json!({"base_sha":comparison["snapshot"]["base_sha"],"merge_base_sha":comparison["snapshot"]["merge_base_sha"],"path":path,"old_id":file["old_id"],"new_id":file["new_id"],"viewed":true,"collapsed":true})
}

async fn save_files(f: &ReviewFixture, local: &Replica, comparison: &Value) -> Value {
    let path = endpoint(f, comparison);
    let mut state = f
        .json(local, Method::GET, &path, f.alice.read(), None)
        .await;
    assert_eq!(state["revision"], 0);
    assert_eq!(state["viewed"]["files"], json!({}));
    for name in PATHS {
        let file = file_state(comparison, name);
        state = f
            .json(
                local,
                Method::PUT,
                &path,
                f.alice.write(),
                Some(json!({"generation":state["viewed"]["generation"],"expected_revision":state["revision"],"file":file})),
            )
            .await;
        assert!(state["viewed"]["files"]
            .as_object()
            .unwrap()
            .values()
            .any(|saved| saved == &file));
    }
    assert_eq!(
        state["viewed"]["files"].as_object().unwrap().len(),
        PATHS.len()
    );
    let read = f
        .json(local, Method::GET, &path, f.alice_b.read(), None)
        .await;
    assert_eq!(viewed_only(read), state);
    let bob = f.json(local, Method::GET, &path, f.bob.read(), None).await;
    assert_eq!(bob["viewed"]["files"], json!({}));
    state
}

#[tokio::test]
async fn modified_added_renamed_files_persist_viewed_and_actual_content_changes_reset_state() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let checkout = &f.auth.git.checkout;
    tokio::fs::write(checkout.join(PATHS[0]), "local modification\n")
        .await
        .unwrap();
    tokio::fs::write(checkout.join(PATHS[1]), "local addition\n")
        .await
        .unwrap();
    tokio::fs::rename(checkout.join("renamed.txt"), checkout.join(PATHS[2]))
        .await
        .unwrap();
    let first = compare(&f, &local).await;
    let renamed = first["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == PATHS[2])
        .unwrap();
    assert_eq!(renamed["old_path"], "rename.txt");
    assert!(renamed["status"].as_str().unwrap().starts_with('R'));
    assert_eq!(file_state(&first, PATHS[1])["old_id"], Value::Null);
    let saved = save_files(&f, &local, &first).await;
    let unchanged = compare(&f, &local).await;
    assert_eq!(unchanged["target"], first["target"]);
    assert_eq!(
        viewed_only(
            f.json(
                &local,
                Method::GET,
                &endpoint(&f, &unchanged),
                f.alice_b.read(),
                None
            )
            .await
        ),
        saved
    );

    for name in PATHS {
        tokio::fs::write(checkout.join(name), format!("changed bytes for {name}\n"))
            .await
            .unwrap();
    }
    let changed = compare(&f, &local).await;
    assert_ne!(changed["target"], first["target"]);
    for name in PATHS {
        assert_ne!(
            file_state(&first, name)["new_id"],
            file_state(&changed, name)["new_id"]
        );
    }
    let updated = save_files(&f, &local, &changed).await;
    assert_ne!(
        updated["viewed"]["generation"],
        saved["viewed"]["generation"]
    );
    assert_eq!(
        viewed_only(
            f.json(
                &local,
                Method::GET,
                &endpoint(&f, &first),
                f.alice_b.read(),
                None
            )
            .await
        ),
        saved
    );
    let reopened = harnx_review::reviews::ReviewStore::open(&f.auth.js, 1, Default::default())
        .await
        .unwrap();
    let target = serde_json::from_value(changed["target"].clone()).unwrap();
    let persisted = reopened
        .read_viewed(
            &target,
            updated["viewed"]["generation"].as_str().unwrap(),
            7,
        )
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(persisted.viewed).unwrap(), updated);
    assert_eq!(f.feedback().await["review_exists"], false);
}

#[tokio::test]
async fn malformed_content_ids_and_non_git_comparison_shas_are_rejected_without_mutation() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let comparison = compare(&f, &local).await;
    let file = file_state(&comparison, "edit.txt");
    let path = endpoint(&f, &comparison);
    let generation = &comparison["review"]["review"]["generation"];
    let initial = f
        .json(&local, Method::GET, &path, f.alice.read(), None)
        .await;
    let malformed = vec![
        String::new(),
        "a".repeat(39),
        "a".repeat(41),
        "A".repeat(40),
        format!("worktree:{}", "a".repeat(39)),
        format!("worktree:{}", "a".repeat(41)),
        format!("worktree:{}", "g".repeat(40)),
        format!("worktree:{}", "A".repeat(40)),
        format!("WORKTREE:{}", "a".repeat(40)),
        format!("worktree:worktree:{}", "a".repeat(40)),
        format!("worktree:{}\n", "a".repeat(40)),
    ];
    for field in ["old_id", "new_id", "base_sha", "merge_base_sha"] {
        let mut invalid = malformed.clone();
        if field.ends_with("sha") {
            invalid.push(format!("worktree:{}", "a".repeat(40)));
        }
        for id in invalid {
            let mut invalid_file = file.clone();
            invalid_file[field] = json!(id);
            let response = f
                .request(
                    &local,
                    Method::PUT,
                    &path,
                    f.alice.write(),
                    Some(
                        json!({"generation":generation,"expected_revision":0,"file":invalid_file}),
                    ),
                )
                .await;
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{field}: {id:?}"
            );
            let error: Value = response.json().await.unwrap();
            assert_eq!(error["error"], "invalid_request");
            assert_eq!(error["message"], "invalid viewed content identifiers");
        }
    }
    assert_eq!(
        f.json(&local, Method::GET, &path, f.alice_b.read(), None)
            .await,
        initial
    );
}
