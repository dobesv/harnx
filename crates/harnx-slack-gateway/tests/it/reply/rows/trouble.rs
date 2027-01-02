// SPDX-License-Identifier: MIT OR Apache-2.0

//! Rows that Slack has a problem with, and rows that wait for a person.

use super::*;

fn waiting(row: FakeRow) -> FakeRow {
    FakeRow {
        title: format!("{} (waiting)", row.title),
        status: DONE.into(),
        ..row
    }
}

/// Whether each call of `method` had rows.
pub(super) fn had_rows(slack: &Fixture, method: &str) -> Vec<bool> {
    let calls = slack.fake.calls(method);
    let has_rows = |call: Value| call["chunks"].to_string().contains("task_update");
    calls.into_iter().map(has_rows).collect()
}

fn problem() -> ReplyError {
    ReplyError::Slack(SlackFailure::Temporary("HTTP 503".into()))
}

/// This reply would try again for a minute.
#[tokio::test]
async fn text_goes_at_once_without_rows_that_slack_has_a_problem_with() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply().with_timings(Timings {
        flush_interval: Duration::ZERO,
        first_retry: Duration::from_secs(3),
        ..Timings::default()
    });
    send(&mut reply, "one").await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.begin("ls"));
    reply.push(" two");
    assert_eq!(reply.flush().await, Err(problem()));
    assert_eq!(
        (slack.messages(), reply.unsent()),
        (vec!["one two".into()], "")
    );
    assert_eq!(had_rows(&slack, APPEND), [true, false]);

    // The rows wait on their own, even for a call that has text.
    let due = reply.next_flush().unwrap() - tokio::time::Instant::now();
    assert!(due > Duration::from_secs(2), "{due:?}");
    slack.fake.stop_failing();
    send(&mut reply, " three").await;
    assert_eq!(had_rows(&slack, APPEND), [true, false, false]);
    assert!(reply.has_unsent_rows());

    flush_when_due(&mut reply).await;
    assert_eq!(slack.rows(), [[command(1, RUNNING, "ls")]]);
    assert_eq!(slack.messages(), ["one two three"]);
}

#[tokio::test]
async fn a_row_that_waits_for_a_person_does_so_in_a_finished_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    reply.end().await.unwrap();
    assert!(reply.open_message().is_none() && !reply.has_unsent_rows());
    assert_eq!(reply.next_flush(), None);
    let shown = waiting(command(1, RUNNING, "ls"));
    assert_eq!(slack.rows(), [[shown.clone()]]);
    assert_eq!(had_rows(&slack, STOP), [true]);
    assert_eq!(slack.headings(), ["Waiting…"]);

    reply.end().await.unwrap();
    assert_eq!(slack.count(STOP), 1, "nothing has happened");
    let mut reply = slack.hand_over(&reply);
    show(&mut reply, |rows| rows.finish("ls")).await;
    reply.end().await.unwrap();
    assert_eq!(slack.rows(), [[shown], [command(1, DONE, "ls")]]);
    assert!(reply.rows().is_empty());
}

#[tokio::test]
async fn a_message_is_finished_without_rows_that_slack_refuses() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_rows(FakeAnswer::Code("invalid_chunks"));
    reply.end().await.unwrap();
    assert_eq!(had_rows(&slack, STOP), [true, false]);
    assert_eq!(reply.next_flush(), None);
}

/// Then the text of the next message need not wait, and the rows go there.
#[tokio::test]
async fn a_message_is_finished_when_only_rows_are_missing() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    send(&mut reply, "one").await;
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.whole("ls"));
    assert_eq!(reply.end().await, Err(problem()));
    assert!(reply.open_message().is_none() && reply.has_unsent_rows());
    assert_eq!(slack.count(STOP), 1);

    slack.fake.stop_failing();
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one", ""]);
    assert_eq!(slack.rows(), [vec![], vec![command(1, DONE, "ls")]]);
}

/// The start is tried again without the rows, so the text stays in one message.
#[tokio::test]
async fn a_message_starts_without_rows_that_slack_has_a_problem_with() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    slack.fake.fail_next(START, FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.begin("ls"));
    reply.push("one");
    assert_eq!(reply.flush().await, Err(problem()));
    assert_eq!(had_rows(&slack, START), [true, false]);
    flush_when_due(&mut reply).await;
    send(&mut reply, " two").await;
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["one two"]);
    assert_eq!(slack.rows(), [[waiting(command(1, RUNNING, "ls"))]]);
}

/// The text of the next turn may be waiting, so the end tries them only once.
#[tokio::test]
async fn the_end_of_a_turn_waits_only_once_for_rows() {
    for finds_out_early in [true, false] {
        let mut slack = Fixture::new().await;
        slack.slack = slack.slack.with_call_timeout(Duration::from_millis(100));
        let mut reply = slack.reply();
        reply.push("one");
        show(&mut reply, |rows| rows.begin("ls")).await;
        slack.fake.fail_rows(FakeAnswer::Hang);
        if finds_out_early {
            // The text that is left goes out before the end of the turn counts.
            change(&mut reply, |rows| rows.finish("ls"));
            reply.push(" two");
            reply.flush().await.unwrap_err();
        }
        change(&mut reply, Rows::end_turn);
        reply.end().await.unwrap_err();
        let methods = [START, APPEND, STOP];
        let calls = methods.map(|method| had_rows(&slack, method)).concat();
        // The first one is from before the trouble.
        assert_eq!(calls.iter().filter(|had_rows| **had_rows).count(), 2);
        assert_eq!(slack.count(STOP), 1);
        assert!(reply.open_message().is_none() && reply.has_unsent_rows());
    }
}

#[tokio::test]
async fn an_end_with_text_reports_rows_that_wait() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    slack.fake.fail_rows(FakeAnswer::Status(503));
    change(&mut reply, |rows| rows.whole("ls"));
    assert_eq!(reply.flush().await, Err(problem()));
    reply.push("one");
    assert_eq!(reply.end().await, Err(problem()));
    assert_eq!((slack.messages(), reply.unsent()), (vec!["one".into()], ""));
    assert!(reply.has_unsent_rows());
}

/// The session is gone. Nothing goes on below, so the call has no title either.
#[tokio::test]
async fn a_message_is_left_without_rows_that_slack_refuses() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("one");
    show(&mut reply, |rows| rows.begin("ls")).await;
    change(&mut reply, Rows::end_turn);
    slack.fake.fail_rows(FakeAnswer::Code("invalid_chunks"));
    reply.leave(true).await;
    assert_eq!(had_rows(&slack, STOP), [true, false]);
}

/// A turn that failed leaves its message open, and so does a replica that hands over at the end.
#[tokio::test]
async fn turns_in_one_message_have_rows_of_their_own() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| {
        rows.whole("ls");
        rows.end_turn();
    })
    .await;
    let mut reply = slack.hand_over(&reply);
    show(&mut reply, |rows| rows.begin("pwd")).await;
    let rows = [command(1, DONE, "ls"), command(2, RUNNING, "pwd")];
    assert_eq!(slack.rows(), [rows]);
}

#[tokio::test]
async fn a_sub_agent_of_the_last_turn_is_corrected_in_its_row() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| {
        rows.sub_agent(SubAgentProgressStatus::Failed);
        rows.end_turn();
    })
    .await;
    let mut reply = slack.hand_over(&reply);
    show(&mut reply, |rows| {
        rows.begin("ls");
        rows.sub_agent(SubAgentProgressStatus::Done);
    })
    .await;
    let row = &slack.rows()[0][0];
    assert_eq!((row.title.as_str(), row.status.as_str()), ("coder", DONE));
    let outcomes = "failed · 1m 5s · 3 tool calls\ndone · 1m 5s · 3 tool calls";
    assert_eq!(row.details, outcomes);
}

/// The message of a row that runs and can't be finished. `change_rows` is what happens after Slack
/// has the row, and all calls of `failing` fail from then on. Returns how many messages there are
/// after each of five ends, and whether rows are still unsent. With `hands_over`, another replica
/// goes on after each end.
async fn end_again_and_again(
    failing: &[&str],
    hands_over: bool,
    change_rows: impl FnOnce(&mut Rows),
) -> (Vec<usize>, bool) {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    show(&mut reply, |rows| rows.begin("ls")).await;
    for method in failing {
        slack.fake.break_down(method);
    }
    change(&mut reply, change_rows);
    let mut counts = Vec::new();
    for _ in 0..5 {
        let _ = reply.end().await;
        counts.push(slack.messages().len());
        if hands_over {
            reply = slack.hand_over(&reply).with_timings(impatience());
        }
    }
    (counts, reply.has_unsent_rows())
}

#[tokio::test]
async fn a_message_that_cannot_be_finished_is_not_started_again() {
    for hands_over in [false, true] {
        let counts = end_again_and_again(&[STOP], hands_over, |_| ()).await;
        assert_eq!(counts, (vec![1; 5], false));
    }
}

/// The part goes into one more message, and that is all.
#[tokio::test]
async fn a_part_that_slack_never_took_costs_one_message() {
    let changes: [fn(&mut Rows); 4] = [
        |rows| rows.begin("pwd"),
        |rows| rows.finish("ls"),
        Rows::end_turn,
        |rows| {
            rows.begin("pwd");
            rows.end_turn();
        },
    ];
    for hands_over in [false, true] {
        for change_rows in changes {
            let counts = end_again_and_again(&[APPEND, STOP], hands_over, change_rows).await;
            assert_eq!(counts, (vec![1, 2, 2, 2, 2], false));
        }
    }
}

/// One message has no room for them.
#[tokio::test]
async fn many_running_rows_are_not_started_again() {
    for hands_over in [false, true] {
        let counts = end_again_and_again(&[STOP], hands_over, |rows| {
            for number in 2..=60 {
                rows.close_group();
                rows.begin(&number.to_string());
            }
        });
        assert_eq!(counts.await, (vec![2; 5], false));
    }
}
