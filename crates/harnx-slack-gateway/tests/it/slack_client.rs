// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    fake_slack::{permalink, FakeAnswer, FakeSlack},
    support::settings,
};
use harnx_slack_gateway::{
    cli::Settings,
    slack::{Chunk, Slack, SlackFailure, ThreadRef},
};
use serde_json::json;
use std::{error::Error, time::Duration};
use url::Url;

const START: &str = "chat.startStream";
const APPEND: &str = "chat.appendStream";
const POST: &str = "chat.postMessage";

fn client(url: Url) -> Slack {
    Slack::new(&Settings {
        slack_api_url: Some(url),
        ..settings()
    })
    .unwrap()
}

async fn fake_slack() -> (FakeSlack, Slack) {
    let fake = FakeSlack::start().await;
    let slack = client(fake.url.clone());
    (fake, slack)
}

fn thread() -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: "1700000000.000100".into(),
    }
}

async fn start(slack: &Slack, text: &str) -> Result<String, SlackFailure> {
    slack
        .start_stream(&thread(), "U1", "T1", &[Chunk::Text(text)])
        .await
}

#[tokio::test]
async fn streams_text_to_a_thread() {
    let (fake, slack) = fake_slack().await;
    let thread = thread();

    let ts = start(&slack, "one").await.unwrap();
    slack
        .append_stream(&thread, &ts, &[Chunk::Text(" two")])
        .await
        .unwrap();
    slack.stop_stream(&thread, &ts, &[]).await.unwrap();

    assert_eq!(fake.thread_text(&thread), ["one two"]);
    assert_eq!(
        fake.calls(START),
        [json!({
            "channel": "D1",
            "thread_ts": "1700000000.000100",
            "recipient_user_id": "U1",
            "recipient_team_id": "T1",
            "task_display_mode": "plan",
            "chunks": [{ "type": "markdown_text", "text": "one" }],
        })]
    );
}

#[tokio::test]
async fn posts_text_unchanged() {
    let (fake, slack) = fake_slack().await;
    let text = "**bold** <@U1> & `a < b`\n\n- item\n";

    let ts = slack.post(&thread(), text).await.unwrap();

    assert_eq!(fake.thread_text(&thread()), [text]);
    assert_eq!(
        slack
            .append_stream(&thread(), &ts, &[Chunk::Text("more")])
            .await,
        Err(SlackFailure::StreamEnded)
    );
}

#[tokio::test]
async fn a_message_outside_a_thread_begins_one() {
    let (fake, slack) = fake_slack().await;

    let ts = slack.post_new("D1", "_one_").await.unwrap();
    let thread = ThreadRef {
        channel: "D1".into(),
        ts,
    };
    slack.post(&thread, "two").await.unwrap();

    assert_eq!(fake.thread_text(&thread), ["_one_", "two"]);
    let link = slack.permalink(&thread).await.unwrap();
    assert_eq!(link, permalink(&thread));
}

#[tokio::test]
async fn sets_the_processing_status() {
    let (fake, slack) = fake_slack().await;

    slack.set_processing(&thread(), true).await.unwrap();
    slack.set_processing(&thread(), false).await.unwrap();

    let call = |status| json!({ "channel_id": "D1", "thread_ts": thread().ts, "status": status });
    assert_eq!(
        fake.calls("agents.sessions.setStatus"),
        [call("processing"), call("active")]
    );
}

#[tokio::test]
async fn a_stream_that_was_stopped_or_ran_out_has_ended() {
    let (fake, slack) = fake_slack().await;
    let thread = thread();

    let stopped = start(&slack, "one").await.unwrap();
    slack.stop_stream(&thread, &stopped, &[]).await.unwrap();
    let expired = start(&slack, "two").await.unwrap();
    fake.expire_streams();

    for ts in [&stopped, &expired] {
        assert_eq!(
            slack
                .append_stream(&thread, ts, &[Chunk::Text("more")])
                .await,
            Err(SlackFailure::StreamEnded)
        );
        assert_eq!(
            slack.stop_stream(&thread, ts, &[]).await,
            Err(SlackFailure::StreamEnded)
        );
    }
    assert_eq!(fake.thread_text(&thread), ["one", "two"]);
}

#[tokio::test]
async fn a_message_holds_12000_characters() {
    let (fake, slack) = fake_slack().await;
    let full = "é".repeat(12_000);

    let ts = start(&slack, &full).await.unwrap();
    assert_eq!(
        slack
            .append_stream(&thread(), &ts, &[Chunk::Text("x")])
            .await,
        Err(SlackFailure::TooLong)
    );
    slack.post(&thread(), &full).await.unwrap();
    assert_eq!(
        slack.post(&thread(), &format!("{full}x")).await,
        Err(SlackFailure::TooLong)
    );
    assert_eq!(fake.thread_text(&thread()), [full.clone(), full]);
}

#[tokio::test]
async fn each_error_code_maps_to_its_class() {
    use SlackFailure::{Refused, StoppedByUser, StreamEnded, Temporary, ThreadGone, TooLong};
    let (fake, slack) = fake_slack().await;
    for (code, class) in [
        ("message_not_in_streaming_state", StreamEnded),
        ("message_not_found", StreamEnded),
        ("stopped_by_user", StoppedByUser),
        ("msg_too_long", TooLong),
        ("channel_not_found", ThreadGone),
        ("is_archived", ThreadGone),
        ("messages_tab_disabled", ThreadGone),
        ("cannot_reply_to_message", ThreadGone),
        ("internal_error", Temporary("internal_error".into())),
        (
            "service_unavailable",
            Temporary("service_unavailable".into()),
        ),
        ("fatal_error", Temporary("fatal_error".into())),
        ("invalid_auth", Refused("invalid_auth".into())),
        ("missing_scope", Refused("missing_scope".into())),
    ] {
        fake.fail_next(POST, FakeAnswer::Code(code));
        assert_eq!(slack.post(&thread(), "text").await, Err(class), "{code}");
    }
    for (status, class) in [
        (500, Temporary("HTTP 500".into())),
        (503, Temporary("HTTP 503".into())),
        (403, Refused("HTTP 403".into())),
        (200, Temporary("unreadable answer".into())),
    ] {
        fake.fail_next(POST, FakeAnswer::Status(status));
        assert_eq!(slack.post(&thread(), "text").await, Err(class), "{status}");
    }
}

#[tokio::test]
async fn rate_limit_carries_the_wait() {
    let (fake, slack) = fake_slack().await;
    for (answer, seconds) in [
        (FakeAnswer::RateLimited(7), 7),
        (FakeAnswer::Status(429), 1),
        (FakeAnswer::Code("ratelimited"), 1),
        (FakeAnswer::Code("rate_limited"), 1),
    ] {
        fake.fail_next(START, answer);
        assert_eq!(
            start(&slack, "text").await,
            Err(SlackFailure::RateLimited {
                retry_after: Duration::from_secs(seconds)
            }),
            "{answer:?}"
        );
    }
    assert_eq!(fake.calls(START).len(), 4, "the library tried again itself");
}

#[tokio::test]
async fn a_hanging_call_times_out_as_temporary() {
    let (fake, slack) = fake_slack().await;
    let hasty = slack.clone().with_call_timeout(Duration::from_millis(200));
    fake.fail_next(START, FakeAnswer::Hang);

    assert_eq!(
        start(&hasty, "one").await,
        Err(SlackFailure::Temporary("timeout".into()))
    );
    // Clones share their connections, so this would wait for the stuck one if calls shared it.
    start(&slack, "two").await.unwrap();
    assert_eq!(fake.thread_text(&thread()), ["two"]);
}

#[tokio::test]
async fn no_connection_is_temporary() {
    let slack = client("http://127.0.0.1:1/api".parse().unwrap());
    assert_eq!(
        start(&slack, "text").await,
        Err(SlackFailure::Temporary("connection error".into()))
    );
}

/// Taking such an answer for success would lose the text.
#[tokio::test]
async fn an_answer_that_is_not_slacks_is_a_failure() {
    let (fake, slack) = fake_slack().await;
    let ts = start(&slack, "one").await.unwrap();
    for answer in [
        FakeAnswer::Html,
        FakeAnswer::Status(204),
        FakeAnswer::Status(200),
        FakeAnswer::NotOk,
    ] {
        fake.fail_next(APPEND, answer);
        assert_eq!(
            slack
                .append_stream(&thread(), &ts, &[Chunk::Text(" two")])
                .await,
            Err(SlackFailure::Temporary("unreadable answer".into())),
            "{answer:?}"
        );
    }
}

#[tokio::test]
async fn failures_never_contain_the_token() {
    let (fake, slack) = fake_slack().await;
    let hasty = slack.clone().with_call_timeout(Duration::from_millis(200));
    for (answer, slack) in [
        (FakeAnswer::Code("invalid_auth"), &slack),
        (FakeAnswer::Code("internal_error"), &slack),
        (FakeAnswer::RateLimited(1), &slack),
        (FakeAnswer::Html, &slack),
        (FakeAnswer::NotOk, &slack),
        (FakeAnswer::Status(200), &slack),
        (FakeAnswer::Status(403), &slack),
        (FakeAnswer::Status(500), &slack),
        (FakeAnswer::Hang, &hasty),
    ] {
        fake.fail_next(APPEND, answer);
        let failure = slack
            .append_stream(
                &thread(),
                "1800000000.000001",
                &[Chunk::Text("private words")],
            )
            .await
            .unwrap_err();
        let shown = format!("{failure} {failure:?} {:?}", failure.source());
        assert!(!shown.contains("xoxb"), "{shown}");
        assert!(!shown.contains("private words"), "{shown}");
    }
}

#[tokio::test]
async fn the_fake_notices_calls_that_write_to_one_thread_at_once() {
    let (fake, slack) = fake_slack().await;
    let thread = thread();
    let other_thread = ThreadRef {
        ts: "1700000000.000200".into(),
        ..thread.clone()
    };
    fake.slow_down(Duration::from_millis(300));

    let ts = start(&slack, "one").await.unwrap();
    let (append, elsewhere) = tokio::join!(
        slack.append_stream(&thread, &ts, &[Chunk::Text(" two")]),
        slack.post(&other_thread, "three"),
    );
    append.unwrap();
    elsewhere.unwrap();
    assert_eq!(fake.overlapping_writes(), []);

    let append = slack.append_stream(&thread, &ts, &[Chunk::Text(" four")]);
    let post = async {
        while fake.calls(APPEND).len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        slack.post(&thread, "five").await
    };
    let (append, post) = tokio::join!(append, post);
    append.unwrap();
    post.unwrap();
    assert_eq!(
        fake.overlapping_writes(),
        [(thread, APPEND.to_owned(), POST.to_owned())]
    );
}
