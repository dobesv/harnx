// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the parts of a session are put together in the thread.

use super::{
    super::inbox::support::until,
    model::Answer,
    support::{answered, quoted, World},
};
use crate::fake_slack::FakeAnswer;
use serde_json::json;

/// An agent whose model may call a tool. The call fails, because no server offers the tool.
const WITH_TOOL: &str = "use_tools: coder_session_handoff\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passages_are_apart() {
    let Some(world) = World::with_helper(WITH_TOOL).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    // A call without a prompt is refused, and the model goes on.
    let refused = Answer::live(&["Let me ", "look."]).with_call("coder_session_handoff", json!({}));
    world.model.plan(refused);
    world.model.plan(Answer::live(&["Found ", "it."]));
    world.show_prompt(&session, "go").await;
    for _ in 0..6 {
        world.model.go();
    }
    let text = answered("go", "Let me look.\n\nFound it.");
    world.wait_for_answers(&[&text]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_during_a_passage_is_shown_after_it() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(Answer::live(&["Hello ", "big ", "world"]));
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("Hello ").await;
    world.prompt(&session, "and then?").await;
    until("the prompt is stored", async || {
        let prompts = world.prompts(&session.storage_key).await;
        prompts.iter().any(|(_, text)| text == "and then?")
    })
    .await;
    // Text said after that is only shown with the entry, because the worker still counts it as
    // following the first prompt.
    for _ in 0..3 {
        world.model.go();
    }
    let text = format!(
        "{}\n\nHello big world\n\n{}",
        quoted("go"),
        quoted("and then?")
    );
    world.wait_for_answers(&[&text, "Done."]).await;
}

/// The model call broke off in a code block, so its text gets no entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_note_after_unfinished_code_is_not_part_of_it() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world
        .model
        .plan(Answer::live(&["Run:\n```sh\nls"]).failing("the model is gone"));
    world.show_prompt(&session, "go").await;
    world.model.go();
    world.wait_for_saved_passage("Run:\n```sh\nls").await;
    world.model.go();
    let text = format!(
        "{}\n\nRun:\n```sh\nls\n```\n\n_(error: the model is gone)_",
        quoted("go")
    );
    world.wait_for_answers(&[&text]).await;
}

/// Without streams every flush is a message, so there is one for each passage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passages_are_posted_whole_when_slack_refuses_streams() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let refused = FakeAnswer::Code("streaming_mode_mismatch");
    world.slack.fail_next("chat.startStream", refused);
    let _replica = world.replica().await;
    let long = format!("{}end", "A long line of text.\n".repeat(400));
    let pieces = ["One ", "two ", long.as_str()];
    world.model.plan(Answer::live(&pieces));
    world.show_prompt(&session, "go").await;
    for _ in 0..4 {
        world.model.go();
    }
    let reply = pieces.concat();
    world.wait_for_answers(&[&quoted("go"), &reply]).await;
    world.wait_until_done().await;
    assert_eq!(world.slack.calls("chat.startStream").len(), 1);
}

/// Text that came at once is sent in pieces, so that a crash repeats little of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_text_is_sent_in_pieces() {
    let Some(world) = World::start().await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let long = format!("{}end", "A long line of text.\n".repeat(400));
    world.model.plan(Answer::whole(&long));
    world.prompt(&session, "go").await;
    let text = format!("{}\n\n{long}", quoted("go"));
    world.wait_for_answers(&[&text]).await;
    for call in world.slack.calls("chat.appendStream") {
        let text = call["chunks"][0]["text"].as_str().unwrap();
        assert!(text.chars().count() <= 2_100, "{}", text.len());
    }
}
