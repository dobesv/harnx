// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared object model for loopback REST, GraphQL and smart-HTTP fixtures.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::path::Path;
use tokio::process::Command;

pub fn commit(id: u64, sha: &str) -> Value {
    json!({"sha": sha, "node_id": format!("fixture:{id}:{sha}")})
}

pub async fn get_commit(remote: &Path, id: u64, reference: &str) -> Response {
    let output = Command::new("git")
        .arg("-C")
        .arg(remote)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ])
        .output()
        .await
        .unwrap();
    if output.status.success() {
        return Json(commit(id, String::from_utf8_lossy(&output.stdout).trim())).into_response();
    }
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"message": format!("No commit found for SHA: {reference}"), "status":"422"})),
    )
        .into_response()
}

pub async fn graphql(remote: &Path, id: u64, body: &Value) -> Json<Value> {
    let variables = &body["variables"];
    let query = body["query"].as_str().unwrap();
    if query.starts_with("query VerifyCommit(") {
        let node = variables["id"]
            .as_str()
            .unwrap()
            .strip_prefix("fixture:")
            .unwrap();
        let (repo, oid) = node.split_once(':').unwrap();
        return Json(json!({"data":{"node":{"oid":oid,"repository":{"fullDatabaseId":repo}}}}));
    }
    assert!(query.starts_with("query ListHeads("));
    let output = Command::new("git")
        .arg("-C")
        .arg(remote)
        .args([
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(objectname)",
            "refs/heads/",
        ])
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let refs = String::from_utf8(output.stdout).unwrap();
    let after = variables["after"]
        .as_str()
        .map_or(0, |c| c.parse().unwrap());
    let first = variables["first"].as_u64().unwrap();
    assert!((1..=100).contains(&first));
    let mut page = refs.lines().skip(after);
    let nodes: Vec<_> = page
        .by_ref()
        .take(first as usize)
        .map(|line| {
            let (name, oid) = line.split_once('\t').unwrap();
            json!({"name":name,"target":{"oid":oid}})
        })
        .collect();
    let more = page.next().is_some();
    let page_info = json!({"hasNextPage":more,"endCursor":(after + nodes.len()).to_string()});
    Json(
        json!({"data":{"repository":{"fullDatabaseId":id,"refs":{"nodes":nodes,"pageInfo":page_info}}}}),
    )
}
