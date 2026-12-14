// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, Replica, ReviewFixture};
use crate::nats_auth::fixture::MACHINE_KEY;
use axum::http::Method;
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

fn scripts() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/pantheon/scripts")
}

fn machine_client(replica: &Replica) -> Command {
    let mut command = Command::new("python3");
    command
        .arg(scripts().join("harnx-review-client.py"))
        .env("HARNX_REVIEW_BASE_URL", format!("{}/review/", replica.url))
        .env("HARNX_REVIEW_TOKEN", MACHINE_KEY)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .kill_on_drop(true);
    command
}

async fn client_json(mut command: Command) -> Value {
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .expect("client deadline")
        .expect("client process");
    assert!(output.status.success(), "{:?}", output);
    serde_json::from_slice(&output.stdout).expect("machine JSON")
}

fn submitted_client(f: &ReviewFixture, operation: &str, thread: Option<&Value>) -> Command {
    let mut command = machine_client(&f.b);
    command.args([
        operation,
        "--repo-id",
        "42",
        "--head-sha",
        &f.auth.git.feature,
    ]);
    if let Some(thread) = thread {
        command.args([
            "--comment-id",
            thread["comments"][0]["id"].as_str().unwrap(),
            "--generation",
            thread["generation"].as_str().unwrap(),
            "--version",
            &thread["comments"][0]["version"].to_string(),
        ]);
    }
    command
}

fn waiting(f: &ReviewFixture, root: &std::path::Path) -> Command {
    let path = format!("{}:{}", root.display(), std::env::var("PATH").unwrap());
    let mut command = Command::new("bash");
    command
        .arg(scripts().join("wait-for-pr-stable.sh"))
        .args([
            "--repo",
            "owner/repo",
            "--branch",
            "feature/name",
            "--expected-sha",
            &f.auth.git.feature,
            "--max-wait-seconds",
            "20",
        ])
        .env("HARNX_REVIEW_BASE_URL", format!("{}/review/", f.a.url))
        .env("HARNX_REVIEW_TOKEN", MACHINE_KEY)
        .env("HARNX_WAIT_PR_POLL_SECONDS", "0.02")
        .env("LIST_BARRIER", root.join("listed"))
        .env("PATH", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn waiter_result(command: Command) -> Value {
    let mut command = command;
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("reason=review_submitted"), "{text}");
    let review = text
        .lines()
        .find_map(|line| line.strip_prefix("review="))
        .expect("submitted JSON in waiter result");
    serde_json::from_str(review).unwrap()
}

#[tokio::test]
async fn actual_client_and_pre_pr_waiter_cross_replica_submit_reply_complete_and_approval() {
    let f = ReviewFixture::new().await;
    let missing = client_json(submitted_client(&f, "comments", None)).await;
    assert_eq!(missing["review_exists"], false);
    assert_eq!(missing["ready"], false);
    let mut url_client = machine_client(&f.a);
    url_client.args([
        "url",
        "--repo",
        "owner/repo",
        "--head",
        "feature/name",
        "--base",
        "main",
    ]);
    let url = client_json(url_client).await;
    assert_eq!(url["head_sha"], f.auth.git.feature);
    assert_eq!(url["repo"]["id"], 42);
    assert!(url["url"]
        .as_str()
        .unwrap()
        .contains("/review/owner/repo/compare/"));
    let comparison = f.compare(&f.a, &f.alice).await;
    f.comment(&f.a, &f.alice, &comparison, "submitted human feedback")
        .await;
    f.comment(&f.b, &f.bob, &comparison, "not yet submitted")
        .await;
    let root = tempfile::tempdir().unwrap();
    let gh = root.path().join("gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\n[ \"$1 $2\" = 'pr list' ] || exit 91\ntouch \"$LIST_BARRIER\"\n",
    )
    .unwrap();
    std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let command = waiting(&f, root.path());
    let wait = tokio::spawn(waiter_result(command));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !root.path().join("listed").exists() {
            assert!(!wait.is_finished(), "unsubmitted feedback must not return");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("waiter must poll submitted state before no-PR gate");
    let shared = f.read(&f.b, &f.alice_b).await;
    f.submit(
        &f.b,
        &f.alice_b,
        &shared,
        selection(&shared["review"]["comments"].as_array().unwrap()[..1]),
    )
    .await;
    let feedback = wait.await.unwrap();
    assert_eq!(feedback["comments"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["comments"][0]["body"], "submitted human feedback");
    assert_eq!(waiter_result(waiting(&f, root.path())).await, feedback);
    let mut reply = submitted_client(&f, "reply", Some(&feedback));
    reply
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = reply.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"bot handled feedback")
        .await
        .unwrap();
    let replied = child.wait_with_output().await.unwrap();
    assert!(replied.status.success(), "{replied:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&replied.stdout).unwrap(),
        json!({"ok":true})
    );
    let machine = client_json(submitted_client(&f, "comments", None)).await;
    let completed = client_json(submitted_client(&f, "resolve", Some(&machine))).await;
    assert_eq!(completed, json!({"ok":true}));
    let browser_a = f.read(&f.a, &f.alice).await;
    let browser_b = f.read(&f.b, &f.alice_b).await;
    assert_eq!(browser_a, browser_b);
    assert_eq!(browser_a["review"]["comments"][0]["completed"], true);
    assert_eq!(
        browser_a["review"]["comments"][0]["replies"][0]["body"],
        "bot handled feedback"
    );
    let id = browser_a["review"]["comments"][0]["id"].as_str().unwrap();
    let edited = f.json(&f.a, Method::PATCH, &f.comment_path(id), f.alice.write(), Some(json!({"generation":feedback["generation"],"content_version":1,"body":"edited clears readiness"}))).await;
    f.submit(&f.b, &f.bob, &edited, json!([])).await;
    let approval = waiter_result(waiting(&f, root.path())).await;
    assert_eq!(approval["ready"], true);
    assert_eq!(approval["comments"], json!([]));
    assert_eq!(approval["reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(approval["reviewers"][0]["author"]["github_user_id"], 8);
}
