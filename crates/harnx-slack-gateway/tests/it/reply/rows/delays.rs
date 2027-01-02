// SPDX-License-Identifier: MIT OR Apache-2.0

//! When rows are sent again after a problem, and that text doesn't wait for that.

use super::{trouble::had_rows, *};

/// No test waits this long.
const LONG: Duration = Duration::from_secs(3_600);

/// How many calls of any kind had rows.
fn calls_with_rows(slack: &Fixture) -> usize {
    let methods = [START, APPEND, STOP];
    let calls = methods.map(|method| had_rows(slack, method)).concat();
    calls.iter().filter(|had_rows| **had_rows).count()
}

/// One that tries nothing twice, and rows only after `first_retry`.
fn slow_to_retry(slack: &Fixture, first_retry: Duration) -> Reply {
    slack.reply().with_timings(Timings {
        flush_interval: Duration::ZERO,
        first_retry,
        ..impatience()
    })
}

/// The next message has room for them.
#[tokio::test]
async fn a_message_that_is_too_long_with_rows_is_left_without_them() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over_later(&reply);
    slack.fake.fail_next(STOP, FakeAnswer::Code("msg_too_long"));
    reply.push("two");
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(had_rows(&slack, STOP), [true, false]);
    assert_eq!(slack.messages(), ["one", "two"]);
    assert_eq!(slack.rows()[1], [command(1, DONE, "ls")]);
}

#[tokio::test]
async fn a_message_that_is_too_long_with_rows_is_finished_without_them() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_next(STOP, FakeAnswer::Code("msg_too_long"));
    reply.end().await.unwrap();
    assert_eq!(had_rows(&slack, STOP), [true, false]);
    assert!(!reply.has_unsent_rows());
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.rows()[1], [command(1, DONE, "ls")]);
}

/// The limit is for the method, so the text waits too.
#[tokio::test]
async fn a_rate_limit_is_heeded_for_the_text_too() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_next(APPEND, FakeAnswer::RateLimited(2));
    let retry_after = Duration::from_secs(2);
    let begin = tokio::time::Instant::now();
    change(&mut reply, |rows| rows.finish("ls"));
    reply.push(" two");
    let limited = ReplyError::Slack(SlackFailure::RateLimited { retry_after });
    assert_eq!(reply.flush().await, Err(limited));
    assert_eq!((slack.count(APPEND), reply.unsent()), (1, " two"));
    let due = reply.next_flush().unwrap();
    assert!(due >= begin + retry_after);

    tokio::time::sleep_until(due).await;
    reply.flush().await.unwrap();
    assert_eq!(slack.messages(), ["one two"]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
    assert_eq!(slack.count(APPEND), 2);
}

/// The rest has no text that could wait, but the end of the reply comes at once.
#[tokio::test]
async fn an_end_heeds_the_rate_limit_of_its_rows() {
    for seconds in [3_600, u64::MAX] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply();
        show(&mut reply, |rows| rows.begin("ls")).await;
        slack
            .fake
            .fail_next(APPEND, FakeAnswer::RateLimited(seconds));
        change(&mut reply, |rows| rows.finish("ls"));
        reply.flush().await.unwrap_err();
        reply.end().await.unwrap_err();
        assert_eq!(
            (slack.count(APPEND), had_rows(&slack, STOP)),
            (1, vec![false])
        );
        assert!(reply.open_message().is_none() && reply.has_unsent_rows());
    }
}

/// As without rows, the message is given up. Slack has the row, so no other message follows.
#[tokio::test]
async fn a_rate_limit_at_the_end_is_heeded() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    for _ in 0..3 {
        slack.fake.fail_next(STOP, FakeAnswer::RateLimited(3_600));
    }
    for _ in 0..3 {
        reply.end().await.unwrap();
    }
    assert_eq!((slack.count(STOP), slack.messages().len()), (1, 1));
    assert!(reply.open_message().is_none() && !reply.has_unsent_rows());
}

/// Not even into the last call for a full message.
#[tokio::test]
async fn rows_wait_while_text_fills_a_message() {
    let slack = Fixture::new().await;
    let mut reply = slow_to_retry(&slack, LONG);
    send(&mut reply, &paragraphs(10).concat()).await;
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.finish("ls"));
    reply.flush().await.unwrap_err();
    let before = calls_with_rows(&slack);
    send(&mut reply, &paragraphs(3).concat()).await;
    assert_eq!((slack.count(STOP), slack.messages().len()), (1, 2));
    assert_eq!(calls_with_rows(&slack), before);
    let last = slack.fake.calls(STOP)[0]["chunks"].to_string();
    assert!(!last.contains("plan_update"), "{last}");
    assert!(reply.has_unsent_rows());
}

/// What comes next in the log waits for each of these calls.
#[tokio::test]
async fn rows_that_timed_out_are_not_tried_before_they_are_due() {
    let mut slack = Fixture::new().await;
    slack.slack = slack.slack.with_call_timeout(Duration::from_millis(100));
    let mut reply = slow_to_retry(&slack, LONG);
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_rows(FakeAnswer::Hang);
    change(&mut reply, |rows| rows.finish("ls"));
    reply.flush().await.unwrap_err();
    let before = calls_with_rows(&slack);
    for _ in 0..2 {
        reply.flush().await.unwrap();
        assert!(reply.has_unsent_rows());
    }
    reply.end().await.unwrap_err();
    assert_eq!(calls_with_rows(&slack), before);
    assert_eq!(slack.count(STOP), 1);
}

#[tokio::test]
async fn rows_are_sent_when_they_are_due_although_no_text_comes() {
    let slack = Fixture::new().await;
    let first_retry = Duration::from_millis(200);
    let mut reply = slow_to_retry(&slack, first_retry);
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.begin("ls"));
    let begin = tokio::time::Instant::now();
    reply.flush().await.unwrap_err();
    slack.fake.stop_failing();
    let due = reply.next_flush().unwrap();
    assert!(due >= begin + first_retry);
    tokio::time::sleep_until(due).await;
    reply.flush().await.unwrap();
    assert_eq!(slack.rows(), [[command(1, RUNNING, "ls")]]);
    assert!(!reply.has_unsent_rows());
}

/// The text takes longer than the rows have to wait, but the end still tries them only once more.
#[tokio::test]
async fn rows_wait_from_the_end_of_the_flush() {
    let slack = Fixture::new().await;
    let mut reply = slow_to_retry(&slack, Duration::from_millis(150));
    send(&mut reply, "one").await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    slack.fake.slow_down(Duration::from_millis(300));
    change(&mut reply, |rows| rows.whole("ls"));
    reply.push(" two");
    reply.flush().await.unwrap_err();
    reply.end().await.unwrap_err();
    assert_eq!(calls_with_rows(&slack), 2);
    assert_eq!(slack.messages(), ["one two"]);
}

#[tokio::test]
async fn an_end_after_one_that_left_text_sends_everything() {
    let slack = Fixture::new().await;
    let mut reply = slow_to_retry(&slack, LONG);
    send(&mut reply, "one").await;
    slack.fake.break_down(APPEND);
    change(&mut reply, |rows| rows.whole("ls"));
    reply.push(" two");
    reply.end().await.unwrap_err();
    assert_eq!(reply.unsent(), " two");

    slack.fake.stop_failing();
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one two"]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
}

#[tokio::test]
async fn an_end_tries_rows_that_are_due_again() {
    let slack = Fixture::new().await;
    let first_retry = Duration::from_millis(20);
    let mut reply = slow_to_retry(&slack, first_retry);
    send(&mut reply, "one").await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.whole("ls"));
    reply.flush().await.unwrap_err();
    slack.fake.stop_failing();
    tokio::time::sleep(first_retry).await;
    reply.end().await.unwrap();
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
}

/// The change of the row goes out with the last text, and would otherwise need another message.
#[tokio::test]
async fn an_end_waits_for_rows_after_one_failure() {
    for finds_out_early in [true, false] {
        let slack = Fixture::new().await;
        let mut reply = slow_to_retry(&slack, Duration::from_millis(50));
        show(&mut reply, |rows| rows.begin("ls")).await;
        slack.fake.fail_next(APPEND, FakeAnswer::Status(503));
        change(&mut reply, |rows| rows.finish("ls"));
        reply.push("Done.");
        if finds_out_early {
            reply.flush().await.unwrap_err();
        }
        reply.end().await.unwrap();
        assert_eq!(slack.messages(), ["Done."]);
        assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
        assert_eq!(slack.headings(), ["1 step"]);
        assert_eq!(had_rows(&slack, APPEND), [true, false, true]);
        assert_eq!(slack.count(STOP), 1);
    }
}

/// Each end tries them twice at most, and only the first has time to wait for that.
#[tokio::test]
async fn ends_that_follow_each_other_do_not_wait_longer_and_longer() {
    let slack = Fixture::new().await;
    let mut reply = slow_to_retry(&slack, Duration::from_millis(20));
    send(&mut reply, "one").await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.whole("ls"));
    for calls in [2, 3, 4] {
        reply.end().await.unwrap_err();
        assert_eq!(calls_with_rows(&slack), calls);
    }
    assert_eq!((slack.count(STOP), slack.messages().len()), (1, 1));
}

/// The lease is lost, or the gateway stops.
#[tokio::test]
async fn an_end_dropped_while_it_waits_for_rows_loses_nothing() {
    let slack = Fixture::new().await;
    let mut reply = slow_to_retry(&slack, LONG);
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_next(APPEND, FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.finish("ls"));
    reply.push("Done.");
    reply.flush().await.unwrap_err();
    let ended = tokio::time::timeout(Duration::from_millis(50), reply.end()).await;
    ended.expect_err("it waits for the rows");
    assert_eq!((calls_with_rows(&slack), slack.count(STOP)), (2, 0));
    let mut reply = slack.hand_over(&reply);
    assert!(reply.has_unsent_rows());
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["Done."]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
}
