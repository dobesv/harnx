// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the read tools page and report GitHub failures: a page too large for the body cap
//! is read again with smaller pages, and each kind of failed reply maps to its code.

use super::{message, Env, PR_URL};
use crate::{
    fetch::world_with,
    mock::{param, reply, Hit, Pr},
};
use axum::http::StatusCode;
use serde_json::json;

const FILES: &str = "list_pull_request_files";
const FILES_ROUTE: &str = "repos/o/r/pulls/7/files";

/// A files page over the 8 MiB list body cap.
fn oversized() -> String {
    let patch = "x".repeat(9 * 1024 * 1024);
    json!([{"filename": "big.rs", "status": "modified", "patch": patch}]).to_string()
}

fn pr_with_files(count: usize) -> Pr {
    let mut pr = Pr::open("o", "r");
    for index in 0..count {
        pr.push(
            "files",
            json!({"filename": format!("src/f{index}.rs"), "status": "modified",
                   "additions": 1, "deletions": 0, "changes": 1}),
        );
    }
    pr
}

fn file_hits(env: &Env) -> Vec<Hit> {
    env.mock
        .hits()
        .into_iter()
        .filter(|hit| hit.route() == FILES_ROUTE)
        .collect()
}

#[tokio::test]
async fn a_page_too_large_is_read_again_with_smaller_pages() {
    // Pages of 100 and 50 are over the cap; 25 fits.
    let env = Env::with_hook(world_with(pr_with_files(30)), |hit: &Hit| {
        let big = hit.route() == FILES_ROUTE && param(hit, "per_page").unwrap_or(0) > 25;
        big.then(|| {
            reply(
                StatusCode::OK,
                &[("content-type", "application/json")],
                oversized(),
            )
        })
    })
    .await;
    let session = env.session().await;
    let result = env
        .call(&session, FILES, json!({"pr_url": PR_URL}))
        .await
        .unwrap();
    assert_eq!(result["total_files"], 30, "{result}");
    assert_eq!(result["complete"], true);
    let sizes: Vec<_> = file_hits(&env)
        .iter()
        .map(|hit| (param(hit, "per_page"), param(hit, "page")))
        .collect();
    assert_eq!(
        sizes,
        [
            (Some(100), Some(1)),
            (Some(50), Some(1)),
            (Some(25), Some(1)),
            (Some(25), Some(2)),
        ]
    );
}

#[tokio::test]
async fn pages_too_large_at_every_size_are_unavailable() {
    let env = Env::with_hook(world_with(pr_with_files(1)), |hit: &Hit| {
        (hit.route() == FILES_ROUTE).then(|| {
            reply(
                StatusCode::OK,
                &[("content-type", "application/json")],
                oversized(),
            )
        })
    })
    .await;
    let session = env.session().await;
    let error = message(env.call(&session, FILES, json!({"pr_url": PR_URL})).await);
    assert!(error.starts_with("github_unavailable:"), "{error}");
    let sizes: Vec<_> = file_hits(&env)
        .iter()
        .map(|hit| param(hit, "per_page"))
        .collect();
    assert_eq!(sizes, [Some(100), Some(50), Some(25), Some(10)]);
}

#[tokio::test]
async fn failed_reads_map_to_their_codes() {
    let cases: [(StatusCode, &str, &str); 6] = [
        (StatusCode::NOT_FOUND, "{}", "pr_not_accessible:"),
        (StatusCode::FORBIDDEN, "{}", "pr_not_accessible:"),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            "github_request_failed:",
        ),
        (StatusCode::BAD_GATEWAY, "{}", "github_unavailable:"),
        (StatusCode::OK, "not json", "github_unavailable:"),
        (StatusCode::OK, r#"{"files": []}"#, "github_unavailable:"),
    ];
    for (status, body, code) in cases {
        let env = Env::with_hook(world_with(pr_with_files(1)), move |hit: &Hit| {
            (hit.route() == FILES_ROUTE)
                .then(|| reply(status, &[("content-type", "application/json")], body))
        })
        .await;
        let session = env.session().await;
        let error = message(env.call(&session, FILES, json!({"pr_url": PR_URL})).await);
        assert!(error.starts_with(code), "{status} {body}: {error}");
    }
}
