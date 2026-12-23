//! Whole turns with a backend and a worker that hold only their role's grants.
//!
//! The broker answers a denied publish or subscription with an error the
//! client only logs, so a missing grant rarely fails the call that needed it:
//! an advisory is dropped, or a subscription stays silent. These tests check
//! both what the turn shows a client and what the broker says it refused.

use super::load_permissions_config;
use crate::{
    streaming::{finish, snapshot_text, until_artifact, Frames},
    support::{Harness, Script},
    unary::{
        hitl::{challenge, reply},
        message, Http,
    },
};
use anyhow::{Context, Result};
use serde_json::json;

async fn restricted(script: Script) -> Result<Http> {
    let profile = load_permissions_config();
    Http::from_harness(Harness::start_with_broker(script, None, Some(&profile)).await?).await
}

/// The broker names the user of each connection it refuses, so this also
/// fails when a process connects without its login: an anonymous connection
/// may do nothing.
fn assert_nothing_refused(http: &Http) -> Result<()> {
    let refused = http.h._broker.permission_violations()?;
    assert!(refused.is_empty(), "{}", refused.join("\n"));
    Ok(())
}

/// The model holds its answer after the first word, so the word can reach the
/// client only as an advisory: the session log gets the text when the model
/// call ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restricted_roles_stream_a_turn_live() -> Result<()> {
    let http = restricted(Script::Text).await?;
    let request = json!({"message": message("restricted-stream", None)});
    let mut frames = Frames::open(&http, "SendStreamingMessage", request).await?;
    let first = frames.event().await?.context("missing snapshot")?;
    let mut answer = snapshot_text(&first["task"]);
    until_artifact(&mut frames, &mut answer).await?;
    assert_eq!(answer, "Hello ");
    http.h.llm.release.notify_one();
    finish(&mut frames, &mut answer).await?;
    assert_nothing_refused(&http)
}

/// A tool call that waits for approval, then runs on a tool server the worker
/// started: the backend's decision, the interaction checkpoint, the tool
/// registry and the call to the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restricted_roles_run_an_approved_tool() -> Result<()> {
    approve(Script::ConfirmTool).await
}

/// The worker itself queues the work of the agent it hands off to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restricted_roles_run_an_approved_handoff() -> Result<()> {
    approve(Script::Tool).await
}

async fn approve(script: Script) -> Result<()> {
    let http = restricted(script).await?;
    let task = challenge(&http).await?;
    let approval = json!({"message": reply("restricted-approval", &task, "yes", true)});
    let approved = http.rpc("SendMessage", approval).await?;
    assert_eq!(
        approved["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{approved}"
    );
    assert_nothing_refused(&http)
}

/// The worker drops a model call it is still reading, and the backend settles
/// the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restricted_roles_cancel_a_running_turn() -> Result<()> {
    let http = restricted(Script::Text).await?;
    let task = http.working(message("restricted-cancel", None)).await?;
    http.h.llm.requested.notified().await;
    let canceled = http.rpc("CancelTask", json!({"id": task["id"]})).await?;
    assert_eq!(
        canceled["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "{canceled}"
    );
    assert_nothing_refused(&http)
}
