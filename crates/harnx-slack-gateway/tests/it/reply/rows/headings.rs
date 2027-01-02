// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stands above the rows of a message.

use super::{trouble::had_rows, *};

/// Whether each call of `method` had a heading.
fn had_heading(slack: &Fixture, method: &str) -> Vec<bool> {
    let calls = slack.fake.calls(method).into_iter();
    calls
        .map(|call| call["chunks"].to_string().contains("plan_update"))
        .collect()
}

#[tokio::test]
async fn the_newest_row_that_runs_is_the_heading() {
    use SubAgentProgressStatus::{Done, Running};
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    assert_eq!(slack.headings(), ["Running a command"]);
    show(&mut reply, |rows| rows.sub_agent(Running)).await;
    assert_eq!(slack.headings(), ["coder"]);

    // A change of an older row isn't news.
    let mut reply = slack.hand_over(&reply);
    show(&mut reply, |rows| {
        rows.begin("pwd");
        rows.close_group();
        rows.sub_agent(Done);
        rows.begin("cd");
        rows.finish("cd");
    })
    .await;
    assert_eq!(slack.headings(), ["Running a command"]);
    let rows = slack.rows().concat();
    let statuses: Vec<_> = rows.iter().map(|row| row.status.as_str()).collect();
    assert_eq!(statuses, [RUNNING, DONE, RUNNING, DONE]);
}

#[tokio::test]
async fn rows_that_are_over_are_counted() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.whole("1")).await;
    assert_eq!(slack.headings(), ["1 step"]);
    show(&mut reply, |rows| rows.begin("2")).await;
    assert_eq!(slack.headings(), ["Running a command"]);

    // Another replica counts those too that it knows only from the message.
    let mut reply = slack.hand_over(&reply);
    show(&mut reply, |rows| rows.finish("2")).await;
    assert_eq!(slack.headings(), ["2 steps"]);
    show(&mut reply, |rows| rows.fail("3")).await;
    assert_eq!(slack.headings(), ["2 steps"], "no such call");
    show(&mut reply, |rows| {
        rows.begin("3");
        rows.fail("3");
        rows.whole("4");
    })
    .await;
    assert_eq!(slack.headings(), ["4 steps, 1 failed"]);
}

/// Slack would write that something went wrong.
#[tokio::test]
async fn a_failed_row_with_text_after_it_is_counted() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    change(&mut reply, |rows| rows.fail("ls"));
    reply.push("It failed.");
    reply.end().await.unwrap();
    assert_eq!(slack.rows()[0][0].status, "error");
    assert_eq!(slack.headings(), ["1 step, 1 failed"]);
    assert_eq!(slack.messages(), ["It failed."]);
    assert_eq!((slack.count(APPEND), slack.count(STOP)), (1, 1));
}

/// The change goes into the call that finishes the message.
#[tokio::test]
async fn a_message_left_at_the_end_of_the_turn_counts_its_rows() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over_later(&reply);
    show(&mut reply, |rows| {
        rows.finish("ls");
        rows.end_turn();
    })
    .await;
    assert_eq!((slack.count(APPEND), slack.count(STOP)), (0, 1));
    assert_eq!(slack.headings(), ["1 step"]);
}

/// Those of an earlier message don't count.
#[tokio::test]
async fn each_message_counts_its_own_rows() {
    let slack = Fixture::new().await;
    let mut reply = with_rows(&slack, 50);
    reply.flush().await.unwrap();
    show(&mut reply, |rows| {
        rows.whole("51");
        rows.whole("52");
    })
    .await;
    assert_eq!(slack.headings(), ["Working…", "2 steps"]);
}

#[tokio::test]
async fn only_calls_that_change_rows_have_a_heading() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "one").await;
    send(&mut reply, &paragraphs(13).concat()).await;
    show(&mut reply, |rows| rows.begin("ls")).await;
    send(&mut reply, "two").await;
    show(&mut reply, |rows| rows.finish("ls")).await;
    send(&mut reply, "three").await;
    reply.end().await.unwrap();
    assert!(had_heading(&slack, APPEND).contains(&true));
    for method in [START, APPEND, STOP] {
        assert_eq!(had_heading(&slack, method), had_rows(&slack, method));
    }
}

#[tokio::test]
async fn a_call_tried_again_without_rows_has_no_heading() {
    for answer in [FakeAnswer::Status(503), FakeAnswer::Code("invalid_chunks")] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply().with_timings(Timings {
            first_retry: Duration::from_secs(3),
            ..Timings::default()
        });
        send(&mut reply, "one").await;
        slack.fake.fail_rows(answer);
        reply.push(" two");
        change(&mut reply, |rows| rows.begin("ls"));
        let _ = reply.flush().await;
        assert_eq!(slack.messages(), ["one two"]);
        assert_eq!(had_heading(&slack, APPEND), [true, false]);
    }
}
