// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the gateway itself says in a thread.

use super::support::{first, stored, thread, Gateway, FIRST};
use crate::fake_slack::FakeAnswer;
use harnx_slack_gateway::inbox::{DmEvent, Handled};

const NOT_PASSED_ON: &str = "I couldn't pass your message on. Please send it again.";

fn with_files(event: DmEvent) -> DmEvent {
    DmEvent {
        has_files: true,
        ..event
    }
}

#[tokio::test]
async fn a_prefix_without_text_asks_for_the_message() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("harnx/coder: ")).await;
    assert_eq!(
        gateway.answers(),
        ["Add your message after `harnx/coder:`."]
    );
    assert_eq!(gateway.thread_record().await, None);
}

#[tokio::test]
async fn a_message_with_only_files_is_refused() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&with_files(first(" "))).await;
    assert_eq!(
        gateway.answers(),
        ["I can't read files here yet. Please send your message as text."]
    );
    assert_eq!(gateway.thread_record().await, None);
}

#[tokio::test]
async fn the_text_beside_files_is_used() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&with_files(first("what is this?"))).await;
    assert_eq!(
        gateway.answers(),
        ["I can't read files here yet, so I only used your text."]
    );
    let key = gateway.session().await.storage_key;
    assert_eq!(
        gateway.prompts(&key).await,
        stored(&[(FIRST, "what is this?")])
    );
}

/// A forwarded message, for example.
#[tokio::test]
async fn a_message_with_neither_text_nor_files_is_refused() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.pass_on(&first("")).await;
    assert_eq!(
        gateway.answers(),
        ["I can only read text here. Please send your message as text."]
    );
    assert_eq!(gateway.thread_record().await, None);
}

/// The person is told only once nothing more is tried.
#[tokio::test]
async fn the_person_is_told_when_the_last_attempt_fails() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    gateway.refuse_records().await;
    assert_eq!(gateway.handle(&first("hello")).await, Handled::Retry);
    assert!(gateway.answers().is_empty());
    assert_eq!(gateway.handle_last(&first("hello")).await, Handled::GivenUp);
    assert_eq!(gateway.answers(), [NOT_PASSED_ON]);
    assert_eq!(gateway.statuses(), ["active"]);
}

/// An answer that may get through later is tried again. One that Slack refuses is not.
#[tokio::test]
async fn an_answer_slack_does_not_take_is_tried_again() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    let refused = first("harnx/missing: hello");
    for answer in [FakeAnswer::RateLimited(1), FakeAnswer::Status(503)] {
        gateway.slack.fail_next("chat.postMessage", answer);
        assert_eq!(gateway.handle(&refused).await, Handled::Retry);
    }
    let gone = FakeAnswer::Code("channel_not_found");
    gateway.slack.fail_next("chat.postMessage", gone);
    assert_eq!(gateway.handle(&refused).await, Handled::Done);
    assert!(gateway.slack.thread_text(&thread()).is_empty());
}

/// The prompt matters more than what is said beside it.
#[tokio::test]
async fn a_prompt_is_stored_even_when_slack_takes_no_calls() {
    let Some(gateway) = Gateway::start().await else {
        return;
    };
    for method in ["chat.postMessage", "agents.sessions.setStatus"] {
        gateway.slack.fail_next(method, FakeAnswer::Status(503));
    }
    gateway.pass_on(&with_files(first("hello"))).await;
    let key = gateway.session().await.storage_key;
    assert_eq!(gateway.prompts(&key).await, stored(&[(FIRST, "hello")]));
}
