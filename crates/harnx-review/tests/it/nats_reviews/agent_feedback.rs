// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, ReviewFixture};
use crate::review_agent::ReviewAgent;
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

async fn feedback(f: &ReviewFixture, agent: &ReviewAgent, args: Value) -> Result<Value, String> {
    agent.feedback(42, &f.auth.git.feature, args).await
}

#[tokio::test]
async fn agent_feedback_over_32_kib_starts_with_a_bounded_first_page() {
    let (f, _) = submitted_feedback(3).await;
    let agent = f.agent().await;
    let page = feedback(&f, agent, json!({})).await.unwrap();
    assert_eq!(page["format"], "submitted_review_json");
    assert_eq!(page["ready"], true);
    assert_eq!(page["repo_id"], 42);
    assert_eq!(page["byte_offset"], 0);
    assert!(page["next_byte_offset"].as_u64().is_some());
    let bytes = serde_json::to_vec(&page).unwrap();
    assert!(bytes.len() <= 32 * 1024);
    assert!(!String::from_utf8_lossy(&bytes).contains("private draft"));
    let explicit = feedback(&f, agent, json!({"byte_offset": 0}))
        .await
        .unwrap();
    assert_eq!(explicit, page);
}

#[tokio::test]
async fn agent_feedback_pages_large_submissions_across_replicas_and_rejects_stale_pins() {
    let (f, bodies) = submitted_feedback(5).await;
    // Agents reading through each replica's service see the same pinned projection.
    let agents = [f.agent_on(&f.a).await, f.agent_on(&f.b).await];
    let first = feedback(&f, &agents[0], json!({"byte_offset": 0}))
        .await
        .unwrap();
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
        page = feedback(
            &f,
            &agents[pages % 2],
            json!({"generation": first["generation"], "revision": first["revision"], "byte_offset": next}),
        )
        .await
        .unwrap();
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
    agents[1]
        .call(
            42,
            &f.auth.git.feature,
            "resolve",
            json!({"generation": first["generation"], "comment_id": comment["id"], "version": comment["version"], "completed": true}),
        )
        .await
        .unwrap();
    let stale = feedback(
        &f,
        &agents[0],
        json!({"generation": first["generation"], "revision": first["revision"], "byte_offset": 1}),
    )
    .await
    .unwrap_err();
    assert!(stale.starts_with("feedback_changed"), "{stale}");
}
