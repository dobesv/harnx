// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, selection, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};

async fn submitted_feedback(count: usize) -> (ReviewFixture, Vec<String>) {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let bodies: Vec<_> = ["é", "b", "c", "d", "e"]
        .iter()
        .take(count)
        .map(|letter| letter.repeat(15 * 1024 / letter.len()))
        .collect();
    for body in &bodies {
        f.comment(&f.a, &f.alice, &comparison, body).await;
    }
    f.comment(&f.b, &f.bob, &comparison, "private draft").await;
    let saved = f.read(&f.a, &f.alice).await;
    f.submit(
        &f.a,
        &f.alice,
        &saved,
        selection(&saved["review"]["comments"].as_array().unwrap()[..count]),
    )
    .await;
    (f, bodies)
}

#[tokio::test]
async fn machine_feedback_retains_legacy_shape_between_32_and_64_kib() {
    let (f, _) = submitted_feedback(3).await;
    let legacy = f.machine().await;
    let bytes = serde_json::to_vec(&legacy).unwrap();
    assert!((32 * 1024..=64 * 1024).contains(&bytes.len()));
    assert!(!String::from_utf8_lossy(&bytes).contains("private draft"));
    // Preserve the pre-pagination HTTP contract, not an implicit first page.
    assert_eq!(legacy["repo"]["id"], 42);
    assert_eq!(legacy["repo"]["name"]["owner"], "owner");
    assert_eq!(legacy["repo"]["name"]["name"], "repo");
    assert_eq!(legacy["head_sha"], f.auth.git.feature);
    assert!(legacy["url"]
        .as_str()
        .unwrap()
        .contains("/review/owner/repo/compare/"));
    assert_eq!(legacy["review_exists"], true);
    assert_eq!(legacy["ready"], true);
    assert_eq!(legacy["comments"].as_array().unwrap().len(), 3);
    assert_eq!(legacy["reviewers"].as_array().unwrap().len(), 1);
    assert!(legacy.get("format").is_none());

    let page = f
        .json(
            &f.b,
            Method::GET,
            &format!("{}?byte_offset=0", f.machine_path()),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(page["format"], "submitted_review_json");
    assert_eq!(page["generation"], legacy["generation"]);
    assert_eq!(page["revision"], legacy["revision"]);
    assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
}

#[tokio::test]
async fn machine_feedback_pages_large_submissions_across_replicas_and_rejects_stale_pins() {
    let (f, bodies) = submitted_feedback(5).await;
    let legacy = f
        .request(
            &f.b,
            Method::GET,
            &f.machine_path(),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(legacy.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let refusal: Value = legacy.json().await.unwrap();
    assert_eq!(refusal["error"], "review_output_too_large");
    assert!(refusal["url"].as_str().unwrap().contains("/compare/"));
    assert!(refusal.get("text").is_none());
    let first = f
        .json(
            &f.a,
            Method::GET,
            &format!("{}?byte_offset=0", f.machine_path()),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(first["format"], "submitted_review_json");
    assert_eq!(first["ready"], true);
    let mut recovered = String::new();
    let mut page = first.clone();
    let mut pages = 0;
    loop {
        assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
        assert_eq!(page["generation"], first["generation"]);
        assert_eq!(page["revision"], first["revision"]);
        assert_eq!(page["byte_offset"], recovered.len());
        recovered.push_str(page["text"].as_str().unwrap());
        pages += 1;
        let Some(next) = page["next_byte_offset"].as_u64() else {
            assert_eq!(page["total_bytes"], recovered.len());
            break;
        };
        assert_eq!(next as usize, recovered.len());
        let path = format!(
            "{}?generation={}&revision={}&byte_offset={next}",
            f.machine_path(),
            first["generation"].as_str().unwrap(),
            first["revision"],
        );
        // Different replica public bases must not change a pinned projection's bytes.
        let replica = if pages % 2 == 0 { &f.a } else { &f.b };
        page = f
            .json(replica, Method::GET, &path, machine_headers(), None)
            .await;
    }
    assert!(pages > 1);
    assert!(recovered.len() > 64 * 1024);
    let decoded: Value = serde_json::from_str(&recovered).unwrap();
    assert_eq!(decoded["comments"].as_array().unwrap().len(), 5);
    for body in &bodies {
        assert!(decoded["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"] == *body));
    }
    assert!(!recovered.contains("private draft"));
    let comment = &decoded["comments"][0];
    f.json(
        &f.b,
        Method::PUT,
        &format!("{}/comments/{}/completed", f.machine_path(), comment["id"].as_str().unwrap()),
        machine_headers(),
        Some(json!({"generation": first["generation"], "version": comment["version"], "completed": true})),
    ).await;
    let stale = f
        .request(
            &f.a,
            Method::GET,
            &format!(
                "{}?generation={}&revision={}&byte_offset=1",
                f.machine_path(),
                first["generation"].as_str().unwrap(),
                first["revision"]
            ),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let error: Value = stale.json().await.unwrap();
    assert_eq!(error["error"], "feedback_changed");
    assert!(error.get("text").is_none());
}
