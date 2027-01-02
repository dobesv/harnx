// SPDX-License-Identifier: MIT OR Apache-2.0

mod rows;
mod takeover;

use crate::{
    fake_slack::{FakeAnswer, FakeSlack},
    support::settings,
};
use chrono::{TimeDelta, Utc};
use harnx_slack_gateway::{
    cli::Settings,
    records::OpenMessage,
    reply::{Reply, ReplyError, Timings},
    slack::{Slack, SlackFailure, ThreadRef},
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const START: &str = "chat.startStream";
const APPEND: &str = "chat.appendStream";
const STOP: &str = "chat.stopStream";
const POST: &str = "chat.postMessage";

const LIMIT: usize = 11_000;

struct Fixture {
    fake: FakeSlack,
    slack: Slack,
}

impl Fixture {
    async fn new() -> Self {
        let fake = FakeSlack::start().await;
        let slack = Slack::new(&Settings {
            slack_api_url: Some(fake.url.clone()),
            ..settings()
        })
        .unwrap();
        Self { fake, slack }
    }

    fn reply(&self) -> Reply {
        self.resume(None)
    }

    fn resume(&self, open: Option<OpenMessage>) -> Reply {
        self.reply_in(&thread(), open)
    }

    fn reply_in(&self, thread: &ThreadRef, open: Option<OpenMessage>) -> Reply {
        let slack = self.slack.clone();
        let reply = Reply::new(slack, thread.clone(), "U1".into(), "T1".into(), open);
        reply.with_timings(Timings {
            retry_time: Duration::from_secs(20),
            first_retry: Duration::from_millis(5),
            ..Timings::default()
        })
    }

    /// One that gives up at once instead of trying again.
    fn impatient(&self, open: Option<OpenMessage>) -> Reply {
        self.resume(open).with_timings(impatience())
    }

    fn messages(&self) -> Vec<String> {
        self.fake.thread_text(&thread())
    }

    fn count(&self, method: &str) -> usize {
        self.fake.calls(method).len()
    }
}

fn impatience() -> Timings {
    Timings {
        retry_time: Duration::ZERO,
        ..Timings::default()
    }
}

fn thread() -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: "1700000000.000100".into(),
    }
}

async fn send(reply: &mut Reply, text: &str) {
    reply.push(text);
    reply.flush().await.unwrap();
}

/// What another replica reads back from the record.
fn saved(reply: &Reply) -> Option<OpenMessage> {
    let open = reply.open_message()?;
    Some(serde_json::from_value(serde_json::to_value(open).unwrap()).unwrap())
}

fn aged(mut open: OpenMessage, age: TimeDelta) -> OpenMessage {
    open.started_at = Utc::now() - age;
    open
}

/// 100 characters, line end included.
fn line_of_code() -> String {
    "x".repeat(99) + "\n"
}

/// Numbered paragraphs of 1,000 characters, line ends included.
fn paragraphs(count: usize) -> Vec<String> {
    (0..count)
        .map(|number| format!("{number:03} {}\n\n", "word ".repeat(199).trim_end()))
        .collect()
}

#[tokio::test]
async fn one_message_per_reply() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    assert!(reply.open_message().is_none());

    send(&mut reply, "one").await;
    send(&mut reply, "").await;
    send(&mut reply, " two").await;
    let open = reply.open_message().unwrap();
    assert_eq!(
        (open.ts.as_str(), open.sent_chars),
        ("1800000000.000001", 7)
    );
    reply.push(" three");
    reply.end().await.unwrap();
    assert!(reply.open_message().is_none());
    assert_eq!(slack.messages(), ["one two three"]);
    assert_eq!((slack.count(START), slack.count(APPEND)), (1, 2));
    let stop = json!({ "channel": "D1", "ts": "1800000000.000001" });
    assert_eq!(slack.fake.calls(STOP), [stop]);

    reply.push("next");
    reply.end().await.unwrap();
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one two three", "next"]);
    assert_eq!(slack.count(STOP), 2, "nothing to stop the third time");
}

#[tokio::test]
async fn long_text_continues_in_a_second_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let paragraphs = paragraphs(16);
    for text in paragraphs.chunks(3) {
        send(&mut reply, &text.concat()).await;
    }
    assert_eq!(
        slack.messages(),
        [paragraphs[..11].concat(), paragraphs[11..].concat()]
    );
    assert_eq!(
        slack.fake.calls(STOP),
        [json!({
            "channel": "D1",
            "ts": "1800000000.000001",
            "session_status": "processing",
        })],
        "the first is finished, and the agent still at work"
    );
    assert_eq!(slack.fake.overlapping_writes(), []);
}

#[tokio::test]
async fn one_long_text_is_divided_among_messages() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push(&paragraphs(30).concat());
    reply.end().await.unwrap();
    let messages = slack.messages();
    assert_eq!(messages.concat(), paragraphs(30).concat());
    let lengths: Vec<_> = messages.iter().map(|text| text.chars().count()).collect();
    assert_eq!(lengths, [LIMIT, LIMIT, 8_000]);
}

#[tokio::test]
async fn a_code_block_survives_the_split() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let line = line_of_code();
    send(&mut reply, "Look:\n\n```rust\n").await;
    for _ in 0..15 {
        send(&mut reply, &line.repeat(10)).await;
    }
    reply.push("```\n\nDone.");
    reply.end().await.unwrap();

    let messages = slack.messages();
    let first = format!("Look:\n\n```rust\n{}```", line.repeat(109));
    let second = format!("```rust\n{}```\n\nDone.", line.repeat(41));
    assert_eq!(messages, [first, second]);
    assert!(messages[0].len() <= LIMIT);
}

#[tokio::test]
async fn a_message_older_than_nine_minutes_is_replaced() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one\n").await;
    let open = saved(&reply).unwrap();

    let mut reply = slack.resume(Some(aged(open.clone(), TimeDelta::seconds(8 * 60 + 30))));
    send(&mut reply, "two\n").await;
    let open = saved(&reply).unwrap();
    let mut reply = slack.resume(Some(aged(open, TimeDelta::minutes(9))));
    send(&mut reply, "\n").await;
    assert_eq!(slack.count(START), 1, "blank text needs no new message");
    send(&mut reply, "three").await;

    assert_eq!(slack.messages(), ["one\ntwo\n", "three"]);
    assert_eq!(slack.fake.calls(STOP)[0]["session_status"], "processing");
    let open = reply.open_message().unwrap();
    assert!(Utc::now() - open.started_at < TimeDelta::minutes(1));
}

/// A fence, a grapheme and a code block that were sent in part when the message is replaced.
#[tokio::test]
async fn what_an_old_message_has_in_part_stays_whole() {
    let slack = Fixture::new().await;
    for (sent, text, expected) in [
        ("a\n```ru", "st\nb", ["a\n```ru\n```", "```rust\nb"]),
        ("e", "\u{301}b", ["e\u{301}", "b"]),
        ("```sh\nls", "\npwd\n", ["```sh\nls\n```", "```sh\npwd\n"]),
        ("```sh\nls\n", "```\n\nb", ["```sh\nls\n```", "b"]),
    ] {
        let known = slack.messages().len();
        let mut reply = slack.reply();
        send(&mut reply, sent).await;
        let open = aged(saved(&reply).unwrap(), TimeDelta::minutes(9));
        send(&mut slack.resume(Some(open)), text).await;
        assert_eq!(slack.messages()[known..], expected, "{sent}");
    }
}

#[tokio::test]
async fn an_expired_stream_continues_in_a_new_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls\n").await;
    slack.fake.expire_streams();
    send(&mut reply, "pwd\n").await;
    send(&mut reply, "cd\n").await;
    assert_eq!(slack.messages(), ["```sh\nls\n", "```sh\npwd\ncd\n"]);
    assert_eq!(slack.count(STOP), 0, "Slack has finished it");

    // Slack finds the message too long, whatever the gateway counted.
    slack
        .fake
        .fail_next(APPEND, FakeAnswer::Code("msg_too_long"));
    send(&mut reply, "pwd\n").await;
    assert_eq!(slack.messages()[2..], ["```sh\npwd\n"]);
    assert_eq!(slack.fake.calls(STOP)[0]["chunks"], Value::Null);
}

#[tokio::test]
async fn ending_an_expired_message_is_fine() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    slack.fake.expire_streams();
    reply.end().await.unwrap();
    assert!(reply.open_message().is_none());
    assert_eq!(slack.messages(), ["one"]);
}

#[tokio::test]
async fn stopping_drops_the_rest_of_the_turn_only() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    slack
        .fake
        .fail_next(APPEND, FakeAnswer::Code("stopped_by_user"));
    send(&mut reply, " two").await;
    send(&mut reply, " three").await;
    assert_eq!(slack.count(APPEND), 1);
    assert!(reply.open_message().unwrap().stopped);

    let mut reply = slack.resume(saved(&reply));
    send(&mut reply, " four").await;
    assert!(reply.open_message().unwrap().stopped);
    reply.push(" five");
    reply.end().await.unwrap();
    assert!(reply.open_message().is_none());
    assert_eq!(slack.count(STOP), 0, "Slack has finished it");

    send(&mut reply, "next turn").await;
    assert_eq!(slack.messages(), ["one", "next turn"]);
}

#[tokio::test]
async fn stopping_while_the_text_moves_on_drops_it_too() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one\n").await;
    let open = aged(saved(&reply).unwrap(), TimeDelta::minutes(9));
    slack
        .fake
        .fail_next(STOP, FakeAnswer::Code("stopped_by_user"));
    let mut reply = slack.resume(Some(open));
    send(&mut reply, "two").await;
    assert!(reply.open_message().unwrap().stopped);
    assert_eq!(slack.messages(), ["one\n"]);
}

#[tokio::test]
async fn a_rate_limit_is_waited_out() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    for method in [START, APPEND, STOP] {
        slack.fake.fail_next(method, FakeAnswer::RateLimited(1));
    }
    let begin = Instant::now();
    send(&mut reply, "one").await;
    assert!(begin.elapsed() >= Duration::from_secs(1));
    send(&mut reply, " two").await;
    assert!(begin.elapsed() >= Duration::from_secs(2));
    reply.end().await.unwrap();
    assert!(begin.elapsed() >= Duration::from_secs(3));
    assert_eq!(slack.messages(), ["one two"]);
    assert_eq!((slack.count(START), slack.count(APPEND)), (2, 2));
    assert_eq!((slack.count(STOP), slack.count(POST)), (2, 0));
}

/// Waiting would take longer than the text may.
#[tokio::test]
async fn a_long_rate_limit_is_not_waited_out() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let begin = Instant::now();
    slack.fake.fail_next(START, FakeAnswer::RateLimited(3_600));
    send(&mut reply, "one").await;
    assert_eq!((slack.count(START), slack.count(POST)), (1, 1));

    send(&mut reply, "two").await;
    slack.fake.fail_next(APPEND, FakeAnswer::RateLimited(3_600));
    reply.push(" three");
    let retry_after = Duration::from_secs(3_600);
    assert_eq!(
        reply.flush().await,
        Err(ReplyError::Slack(SlackFailure::RateLimited { retry_after }))
    );
    assert!(begin.elapsed() < Duration::from_secs(20));
    assert_eq!(slack.messages(), ["one", "two"]);
}

#[tokio::test]
async fn a_short_problem_is_not_noticed() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    for method in [START, APPEND, STOP] {
        slack.fake.fail_next(method, FakeAnswer::Status(503));
        slack
            .fake
            .fail_next(method, FakeAnswer::Code("internal_error"));
    }
    send(&mut reply, "one").await;
    send(&mut reply, " two").await;
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one two"]);
    assert_eq!((slack.count(STOP), slack.count(POST)), (3, 0));
}

#[tokio::test]
async fn falls_back_to_a_plain_message_when_streams_are_refused() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let line = line_of_code();
    slack
        .fake
        .fail_next(START, FakeAnswer::Code("missing_scope"));
    send(&mut reply, &format!("```sh\n{}", line.repeat(150))).await;
    assert_eq!((slack.count(START), slack.count(POST)), (1, 2));
    assert!(reply.open_message().is_none());

    reply.push("ls\n```\n");
    assert_eq!(reply.next_flush(), None, "only whole passages are posted");
    reply.flush().await.unwrap();
    send(&mut reply, "Done.").await;
    let messages = slack.messages();
    assert_eq!(
        messages,
        [
            format!("```sh\n{}```", line.repeat(109)),
            format!("```sh\n{}```", line.repeat(41)),
            "```sh\nls\n```\n".to_owned(),
            "Done.".to_owned(),
        ]
    );
    assert_eq!(slack.count(START), 1, "the rest is posted too");

    reply.end().await.unwrap();
    reply.push("next turn");
    assert!(reply.next_flush().is_some());
    reply.flush().await.unwrap();
    assert_eq!(slack.count(START), 2, "the next reply tries a stream again");
}

#[tokio::test]
async fn a_refused_append_makes_the_rest_plain() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls\n").await;
    slack
        .fake
        .fail_next(APPEND, FakeAnswer::Code("streaming_mode_mismatch"));
    send(&mut reply, "pwd\n").await;
    send(&mut reply, "cd\n").await;
    assert_eq!(
        slack.messages(),
        ["```sh\nls\n```", "```sh\npwd\n```", "```sh\ncd\n```"]
    );
    assert_eq!((slack.count(START), slack.count(APPEND)), (1, 1));
    assert_eq!((slack.count(STOP), slack.count(POST)), (1, 2));
}

/// The next flush doesn't try the stream again when this one ended before the text was posted.
#[tokio::test]
async fn a_refused_stream_is_not_tried_again_after_a_dropped_flush() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    let refused = FakeAnswer::Code("streaming_mode_mismatch");
    slack.fake.fail_next(APPEND, refused);
    slack.fake.fail_next(STOP, FakeAnswer::Hang);
    reply.push(" two");
    tokio::select! {
        sent = reply.flush() => panic!("{STOP} hangs, but: {sent:?}"),
        () = until(|| slack.count(STOP) == 1) => {}
    }
    reply.flush().await.unwrap();
    assert_eq!(slack.count(APPEND), 1);
    assert_eq!(slack.messages(), ["one", " two"]);
}

#[tokio::test]
async fn text_after_closed_code_is_not_part_of_it() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls").await;
    reply.push(" -l");
    reply.close_code();
    reply.close_code();
    reply.push("\n\nDone.");
    reply.flush().await.unwrap();
    reply.close_code();
    assert_eq!(reply.unsent(), "");
    assert_eq!(slack.messages(), ["```sh\nls -l\n```\n\nDone."]);
}

#[tokio::test]
async fn stopping_after_a_refused_append_drops_the_rest() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    let refused = FakeAnswer::Code("streaming_mode_mismatch");
    slack.fake.fail_next(APPEND, refused);
    slack
        .fake
        .fail_next(STOP, FakeAnswer::Code("stopped_by_user"));
    send(&mut reply, " two").await;
    assert!(reply.open_message().unwrap().stopped);
    assert_eq!(slack.count(POST), 0);
}

#[tokio::test]
async fn falls_back_to_a_plain_message_when_starting_keeps_failing() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    slack.fake.fail_next(START, FakeAnswer::Status(503));
    send(&mut reply, "one").await;
    assert_eq!((slack.count(START), slack.count(POST)), (1, 1));

    slack.fake.fail_next(START, FakeAnswer::Status(503));
    slack.fake.fail_next(POST, FakeAnswer::Status(503));
    reply.push("two");
    let failure = SlackFailure::Temporary("HTTP 503".into());
    assert_eq!(reply.flush().await, Err(ReplyError::Slack(failure)));
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one", "two"]);
}

#[tokio::test]
async fn text_is_not_lost_when_an_append_fails() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    send(&mut reply, "one").await;
    let before = saved(&reply);
    slack.fake.fail_next(APPEND, FakeAnswer::Status(503));
    reply.push(" two");
    let failure = SlackFailure::Temporary("HTTP 503".into());
    assert_eq!(reply.flush().await, Err(ReplyError::Slack(failure)));
    assert_eq!((saved(&reply), reply.unsent()), (before.clone(), " two"));

    slack.fake.fail_next(APPEND, FakeAnswer::Status(503));
    reply.end().await.unwrap_err();
    assert_eq!(saved(&reply), before, "it can be ended later");
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one two"]);
}

#[tokio::test]
async fn text_is_not_lost_when_slack_refuses_everything() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    for method in [APPEND, STOP, POST] {
        slack
            .fake
            .fail_next(method, FakeAnswer::Code("invalid_auth"));
    }
    reply.push(" two");
    let failure = SlackFailure::Refused("invalid_auth".into());
    assert_eq!(reply.flush().await, Err(ReplyError::Slack(failure)));
    assert_eq!(reply.unsent(), " two");
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one", " two"]);
}

#[tokio::test]
async fn the_unsent_text_is_what_slack_does_not_have() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    let paragraphs = paragraphs(16);
    reply.push(&paragraphs[..5].concat());
    assert_eq!(reply.unsent(), paragraphs[..5].concat());
    reply.flush().await.unwrap();
    assert_eq!(reply.unsent(), "");

    slack.fake.fail_next(START, FakeAnswer::Status(503));
    slack.fake.fail_next(POST, FakeAnswer::Status(503));
    reply.push(&paragraphs[5..].concat());
    reply.flush().await.unwrap_err();
    assert_eq!(slack.messages(), [paragraphs[..11].concat()]);
    assert_eq!(reply.unsent(), paragraphs[11..].concat());
}

#[tokio::test]
async fn the_next_flush_waits_as_long_as_slack_asks() {
    let slack = Fixture::new().await;
    let minute = FakeAnswer::RateLimited(60);
    let mut reply = slack.reply();
    slack.fake.fail_next(START, minute);
    let begin = tokio::time::Instant::now();
    send(&mut reply, "posted").await;
    reply.push("one");
    assert!(reply.next_flush().unwrap() >= begin + Duration::from_secs(60));
    reply.flush().await.unwrap();

    slack.fake.fail_next(APPEND, minute);
    reply.push(" two");
    let begin = tokio::time::Instant::now();
    reply.flush().await.unwrap_err();
    assert!(reply.next_flush().unwrap() >= begin + Duration::from_secs(60));

    // No time is that far away.
    slack
        .fake
        .fail_next(APPEND, FakeAnswer::RateLimited(u64::MAX));
    reply.flush().await.unwrap_err();
    assert!(reply.next_flush().is_some());
}

/// Neither what a message repeats of the last one nor what can't be cut may grow with the text.
#[tokio::test]
async fn an_endless_fence_or_grapheme_takes_few_messages() {
    for before in ["", "```sh\nls\n"] {
        for sign in ["`", "~", "\u{301}"] {
            let slack = Fixture::new().await;
            let mut reply = slack.reply();
            send(&mut reply, before).await;
            for _ in 0..3 {
                send(&mut reply, &sign.repeat(13_000)).await;
            }
            reply.push("\nDone.");
            reply.end().await.unwrap();
            let messages = slack.messages();
            assert!((4..=6).contains(&messages.len()), "{}", messages.len());
            let signs = messages.concat().matches(sign).count();
            assert!((39_000..39_050).contains(&signs), "{signs}");
        }
    }
}

#[tokio::test]
async fn combining_characters_that_never_end_do_not_overfill_a_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "a").await;
    for _ in 0..30 {
        send(&mut reply, &"\u{301}".repeat(500)).await;
    }
    let messages = slack.messages();
    let lengths: Vec<_> = messages.iter().map(|text| text.chars().count()).collect();
    assert_eq!(lengths.iter().sum::<usize>(), 15_001);
    assert!(lengths[0] <= LIMIT, "{lengths:?}");
}

/// Slack refuses a message without text, and would refuse it again after each retry.
#[tokio::test]
async fn text_after_very_many_spaces_arrives() {
    for before in ["", "one\n\n"] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply();
        send(&mut reply, before).await;
        reply.push(&format!("{}two", " ".repeat(2 * LIMIT + 500)));
        reply.end().await.unwrap();
        let messages = slack.messages();
        assert!(messages.iter().all(|text| !text.trim().is_empty()));
        assert_eq!(messages.last().unwrap(), "two", "after {before:?}");
    }
}

/// The gateway drops a flush when it loses the thread's lease.
#[tokio::test]
async fn a_dropped_flush_keeps_its_text() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    for (method, text) in [(START, "one"), (APPEND, " two")] {
        slack.fake.fail_next(method, FakeAnswer::Hang);
        reply.push(text);
        let calls = slack.count(method);
        tokio::select! {
            sent = reply.flush() => panic!("{method} hangs, but: {sent:?}"),
            () = until(|| slack.count(method) > calls) => {}
        }
        assert!(reply.next_flush().is_some());
        reply.flush().await.unwrap();
    }
    assert_eq!(slack.messages(), ["one two"]);

    slack.fake.fail_next(STOP, FakeAnswer::Hang);
    tokio::select! {
        ended = reply.end() => panic!("{STOP} hangs, but: {ended:?}"),
        () = until(|| slack.count(STOP) == 1) => {}
    }
    reply.end().await.unwrap();
    assert_eq!(slack.count(STOP), 2);
}

async fn until(condition: impl Fn() -> bool) {
    while !condition() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn an_old_message_that_cannot_be_finished_holds_nothing_up() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, &paragraphs(11).concat()).await;
    slack.fake.fail_next(STOP, FakeAnswer::RateLimited(3_600));
    send(&mut reply, "two").await;
    assert_eq!(slack.messages()[1..], ["two"]);
    assert_eq!(slack.count(STOP), 1);
}

/// The first message is finished and the next one fails, so only the record knows of the code.
#[tokio::test]
async fn another_replica_moves_on_where_the_first_one_failed() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls\n").await;
    let open = aged(saved(&reply).unwrap(), TimeDelta::minutes(9));
    let mut reply = slack.impatient(Some(open));
    slack.fake.fail_next(START, FakeAnswer::Status(503));
    slack.fake.fail_next(POST, FakeAnswer::Status(503));
    reply.push("pwd\n");
    reply.flush().await.unwrap_err();

    let mut reply = slack.resume(saved(&reply));
    send(&mut reply, "pwd\n").await;
    assert_eq!(slack.messages(), ["```sh\nls\n```", "```sh\npwd\n"]);
    assert_eq!((slack.count(APPEND), slack.count(STOP)), (0, 1));
}

#[tokio::test]
async fn resumes_an_open_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\n").await;
    send(&mut reply, "ls\n").await;
    let open = saved(&reply);
    assert_eq!(open.as_ref(), reply.open_message());

    let mut reply = slack.resume(open);
    send(&mut reply, "pwd\n").await;
    assert_eq!(slack.messages(), ["```sh\nls\npwd\n"]);
    assert_eq!(slack.count(START), 1);
    let open = reply.open_message().unwrap();
    assert_eq!(open.sent_chars, "```sh\nls\npwd\n".len());

    // The other replica knows how much the message holds and that it is in a code block.
    let mut reply = slack.resume(saved(&reply));
    let line = line_of_code();
    send(&mut reply, &line.repeat(110)).await;
    let messages = slack.messages();
    assert!(messages[0].len() <= LIMIT && messages[0].ends_with("x\n```"));
    assert_eq!(messages[1], format!("```sh\n{line}"));
}

#[tokio::test]
async fn blank_text_waits_for_more() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "\n\n").await;
    assert_eq!((slack.count(START), reply.next_flush()), (0, None));
    send(&mut reply, "one").await;
    send(&mut reply, "\n\n").await;
    assert_eq!(slack.messages(), ["one\n\n"]);

    // Slack may not take blank text on its own.
    slack.fake.fail_next(APPEND, FakeAnswer::Code("no_text"));
    send(&mut reply, "\n").await;
    assert_eq!((slack.count(START), slack.count(POST)), (1, 0));
    send(&mut reply, "two").await;
    assert_eq!(slack.messages(), ["one\n\n", "two"]);
    assert_eq!(slack.count(START), 2, "it still takes streams");
    reply.end().await.unwrap();

    reply.push("\n");
    reply.end().await.unwrap();
    send(&mut reply, "three").await;
    assert_eq!(slack.messages()[2..], ["three"]);
}

#[tokio::test]
async fn a_flush_is_due_a_second_after_the_last_one() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    assert_eq!(reply.next_flush(), None);
    reply.push("one");
    assert!(reply.next_flush().unwrap() <= tokio::time::Instant::now());

    let begin = tokio::time::Instant::now();
    reply.flush().await.unwrap();
    let end = tokio::time::Instant::now();
    assert_eq!(reply.next_flush(), None);
    reply.push(" two");
    let second = Duration::from_secs(1);
    let due = reply.next_flush().unwrap();
    assert!((begin + second..=end + second).contains(&due));
}

#[tokio::test]
async fn a_deleted_channel_is_reported() {
    let slack = Fixture::new().await;
    let gone = FakeAnswer::Code("channel_not_found");
    let mut reply = slack.reply();
    slack.fake.fail_next(START, gone);
    reply.push("one");
    assert_eq!(reply.flush().await, Err(ReplyError::ThreadGone));
    assert_eq!(slack.count(POST), 0);

    reply.flush().await.unwrap();
    slack.fake.fail_next(APPEND, gone);
    reply.push(" two");
    assert_eq!(reply.flush().await, Err(ReplyError::ThreadGone));

    reply.flush().await.unwrap();
    slack.fake.fail_next(STOP, gone);
    assert_eq!(reply.end().await, Err(ReplyError::ThreadGone));
    assert!(reply.open_message().is_none());
}

/// Threads are followed in tasks of their own.
#[tokio::test]
async fn a_reply_can_be_written_in_a_task() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let task = tokio::spawn(async move {
        reply.push("one");
        reply.end().await
    });
    task.await.unwrap().unwrap();
    assert_eq!(slack.messages(), ["one"]);
}
