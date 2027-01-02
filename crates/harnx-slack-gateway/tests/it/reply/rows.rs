// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replies with rows for tool calls and sub-agents.

use super::{takeover::disturb, *};
use crate::{
    fake_slack::FakeRow,
    markdown::{shown, Random},
};
use harnx_core::{
    api_types::CompletionTokenUsage,
    event::{SubAgentProgress, SubAgentProgressStatus},
    session::ToolOutput,
    tool::ToolCall,
};
use harnx_slack_gateway::rows::{RowStatus, Rows, WantedRow};
use std::collections::BTreeSet;

mod delays;
mod headings;
mod trouble;

const RUNNING: &str = "in_progress";
const DONE: &str = "complete";
const LINK: &str = "https://harnx.example/s2";
const MESSAGE_AGE: Duration = Duration::from_millis(200);

/// What happens to the rows of a turn. Each call has the same ID as its summary.
trait Turn {
    fn begin(&mut self, call: &str);
    fn settle_with(&mut self, call: &str, output: Value);
    fn finish(&mut self, call: &str) {
        self.settle_with(call, json!({}));
    }
    fn fail(&mut self, call: &str) {
        self.settle_with(call, json!({ "isError": true }));
    }
    /// A call that is over, in a row of its own.
    fn whole(&mut self, call: &str) {
        self.begin(call);
        self.finish(call);
    }
    fn sub_agent(&mut self, status: SubAgentProgressStatus);
}

impl Turn for Rows {
    fn begin(&mut self, call: &str) {
        let arguments = json!({});
        let id = Some(call.to_owned());
        self.call(&[ToolCall::new("bash_exec".into(), arguments, id, None)]);
        self.started(call, Some(call));
    }

    fn settle_with(&mut self, call: &str, output: Value) {
        let output = ToolOutput {
            id: Some(call.into()),
            name: "bash_exec".into(),
            output,
            markdown: None,
            content: Vec::new(),
            user_surfaces: Vec::new(),
            switch_agent: None,
            coalesce_key: None,
        };
        self.settle(&[output], &|_, _| None);
        self.close_group();
    }

    fn sub_agent(&mut self, status: SubAgentProgressStatus) {
        let progress = SubAgentProgress {
            invocation_id: "i1".into(),
            agent: "coder".into(),
            session_id: "s2".into(),
            status,
            elapsed_ms: 65_000,
            usage: CompletionTokenUsage::default(),
            tool_call_count: 3,
            title: None,
            tool_call_id: None,
            pending_interaction: None,
        };
        self.child(&progress, Some(LINK.into()));
    }
}

impl Fixture {
    fn rows(&self) -> Vec<Vec<FakeRow>> {
        self.fake.rows(&thread())
    }

    /// What stands above the rows of each message, or "" if it has none.
    fn headings(&self) -> Vec<String> {
        let headings = self.fake.headings(&thread()).into_iter();
        headings.map(Option::unwrap_or_default).collect()
    }

    /// One whose messages get old soon.
    fn hasty(&self) -> Reply {
        self.reply().with_timings(Timings {
            flush_interval: Duration::from_millis(10),
            message_age: MESSAGE_AGE,
            ..Timings::default()
        })
    }

    /// The reply of another replica, which reads the record that this one wrote.
    fn hand_over(&self, reply: &Reply) -> Reply {
        let rows = serde_json::to_value(reply.rows()).unwrap();
        let mut next = self.resume(saved(reply));
        next.set_rows(serde_json::from_value(rows).unwrap());
        next
    }

    /// The same when the message has become old.
    fn hand_over_later(&self, reply: &Reply) -> Reply {
        let mut next = self.resume(Some(aged(saved(reply).unwrap(), TimeDelta::minutes(9))));
        next.set_rows(reply.rows().clone());
        next
    }

    /// The rows that the last call of `method` had.
    fn last_rows(&self, method: &str) -> Vec<Value> {
        let call = self.fake.calls(method).pop().unwrap();
        let chunks = call["chunks"].as_array().cloned().unwrap_or_default();
        let is_row = |chunk: &Value| chunk["type"] == "task_update";
        chunks.into_iter().filter(is_row).collect()
    }
}

fn change(reply: &mut Reply, change: impl FnOnce(&mut Rows)) {
    reply.change_rows(change);
}

/// A reply with this many rows that are over, of which Slack has none.
fn with_rows(slack: &Fixture, count: usize) -> Reply {
    let mut reply = slack.reply();
    for number in 1..=count {
        change(&mut reply, |rows| rows.whole(&number.to_string()));
    }
    reply
}

async fn show(reply: &mut Reply, news: impl FnOnce(&mut Rows)) {
    change(reply, news);
    reply.flush().await.unwrap();
    assert!(!reply.has_unsent_rows());
}

/// Flush once rows that failed are due again.
async fn flush_when_due(reply: &mut Reply) {
    tokio::time::sleep_until(reply.next_flush().unwrap()).await;
    reply.flush().await.unwrap();
}

fn command(number: u64, status: &str, details: &str) -> FakeRow {
    FakeRow {
        id: format!("tool:{number}"),
        title: "Running a command".into(),
        status: status.into(),
        details: details.into(),
        links: Vec::new(),
    }
}

fn continued(row: FakeRow) -> FakeRow {
    FakeRow {
        title: format!("{} (continued below)", row.title),
        status: DONE.into(),
        ..row
    }
}

#[tokio::test]
async fn a_row_grows_without_repeating_itself() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    show(&mut reply, |rows| rows.begin("pwd")).await;
    let mut row = command(1, RUNNING, "ls\npwd");
    row.title = "Running a command ×2".into();
    assert_eq!(slack.rows(), [[row]]);
    let sent = slack.last_rows(APPEND);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["details"], "\npwd");
}

#[tokio::test]
async fn an_unchanged_row_is_not_sent_again() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    show(&mut reply, |_| {}).await;
    assert_eq!((slack.count(START), slack.count(APPEND)), (1, 0));
    let due = reply.next_flush().unwrap() - tokio::time::Instant::now();
    assert!(due > Duration::from_secs(8 * 60), "only to finish it");

    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.last_rows(APPEND)[0]["details"], Value::Null);
    assert!(reply.rows().is_empty(), "Slack has it");
    show(&mut reply, |rows| rows.begin("pwd")).await;
    assert_eq!(slack.last_rows(APPEND).len(), 1);
    show(&mut reply, |rows| rows.finish("pwd")).await;
    assert_eq!(slack.count(APPEND), 3);
    assert_eq!(reply.next_flush(), None);
    let rows = [command(1, DONE, "ls"), command(2, DONE, "pwd")];
    assert_eq!(slack.rows(), [rows]);
}

#[tokio::test]
async fn rows_and_text_go_out_together() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("I'll look.");
    show(&mut reply, |rows| rows.begin("ls")).await;
    assert_eq!(slack.messages(), ["I'll look."]);
    assert_eq!(slack.rows(), [[command(1, RUNNING, "ls")]]);

    reply.push(" Done.");
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.messages(), ["I'll look. Done."]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
    assert_eq!((slack.count(START), slack.count(APPEND)), (1, 1));
}

#[tokio::test]
async fn a_reply_with_only_rows_starts_a_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    assert_eq!(reply.next_flush(), None);
    change(&mut reply, |rows| rows.begin("ls"));
    assert!(reply.has_unsent_rows());
    assert!(reply.next_flush().unwrap() <= tokio::time::Instant::now());
    reply.flush().await.unwrap();
    assert!(reply.got_on());
    assert_eq!(slack.rows(), [[command(1, RUNNING, "ls")]]);

    change(&mut reply, |rows| rows.finish("ls"));
    reply.push("\n\nDone.");
    reply.end().await.unwrap();
    assert_eq!(slack.messages(), ["Done."]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
    let stop = json!({ "channel": "D1", "ts": "1800000000.000001" });
    assert_eq!(slack.fake.calls(STOP), [stop]);
}

#[tokio::test]
async fn refused_rows_do_not_cost_text() {
    let slack = Fixture::new().await;
    for refused in [START, APPEND] {
        let known = slack.messages().len();
        let mut reply = slack.reply();
        if refused == APPEND {
            send(&mut reply, "one").await;
        }
        slack
            .fake
            .fail_next(refused, FakeAnswer::Code("invalid_chunks"));
        reply.push(" two");
        show(&mut reply, |rows| rows.begin("ls")).await;
        reply.push(" three");
        show(&mut reply, |rows| rows.begin("pwd")).await;
        assert!(!reply.is_plain());
        assert_eq!(reply.next_flush(), None);
        let messages = slack.messages().split_off(known);
        assert_eq!(messages.len(), 1, "{refused}: {messages:?}");
        assert!(messages[0].ends_with(" two three"));
        assert_eq!(slack.rows()[known], []);

        change(&mut reply, Rows::end_turn);
        reply.end().await.unwrap();
        show(&mut reply, |rows| rows.whole("next turn")).await;
        assert_eq!(slack.rows()[known + 1].len(), 1, "the next reply has rows");
        reply.end().await.unwrap();
    }
    assert_eq!(slack.count(POST), 0);
}

/// Slack may not take blank text, so it is never in a call with rows.
#[tokio::test]
async fn blank_text_does_not_cost_the_rows() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    reply.push("\n\n");
    show(&mut reply, |rows| rows.begin("ls")).await;
    assert_eq!(reply.unsent(), "");
    send(&mut reply, "\n").await;
    assert_eq!((slack.count(START), slack.count(APPEND)), (1, 0));

    send(&mut reply, "one").await;
    reply.push("\n\n");
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.messages(), ["one\n\n"]);
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
    let calls = slack.fake.calls(APPEND).split_off(1);
    let types_of = |call: &Value| {
        let chunks = call["chunks"].as_array().unwrap().iter();
        chunks.map(|chunk| chunk["type"].clone()).collect()
    };
    let types: Vec<Vec<Value>> = calls.iter().map(types_of).collect();
    let expected = [&["task_update", "plan_update"][..], &["markdown_text"]];
    assert_eq!(types, expected);
}

#[tokio::test]
async fn a_message_is_finished_before_slack_fails_its_rows() {
    let slack = Fixture::new().await;
    let mut reply = slack.hasty();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let due = reply.next_flush().unwrap();
    assert!(due <= tokio::time::Instant::now() + MESSAGE_AGE);
    tokio::time::sleep_until(due).await;
    // The clock that ages the message isn't the one that wakes the caller.
    until(|| {
        let started_at = reply.open_message().unwrap().started_at;
        Utc::now() - started_at >= TimeDelta::from_std(MESSAGE_AGE).unwrap()
    })
    .await;
    reply.flush().await.unwrap();
    let first = continued(command(1, RUNNING, "ls"));
    assert_eq!(slack.rows(), [[first.clone()]]);
    assert_eq!(slack.headings(), ["Working…"]);
    assert_eq!(slack.fake.calls(STOP)[0]["session_status"], "processing");
    assert_eq!(reply.next_flush(), None);
    reply.flush().await.unwrap();
    assert_eq!((slack.count(START), slack.count(STOP)), (1, 1));

    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.rows(), [[first], [command(1, DONE, "ls")]]);
    assert_eq!(slack.headings(), ["Working…", "1 step"]);
}

/// The person sees what became of a row in the message where they saw it start.
#[tokio::test]
async fn a_row_that_is_over_is_shown_as_over_in_the_message_it_is_in() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over_later(&reply);
    reply.push("Done.");
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.rows(), [vec![command(1, DONE, "ls")], vec![]]);
    assert_eq!(slack.messages(), ["", "Done."]);
    assert!(reply.rows().is_empty());
    assert_eq!(slack.count(STOP), 1);
}

#[tokio::test]
async fn a_change_that_the_last_message_did_not_take_goes_into_the_next() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.expire_streams();
    show(&mut reply, |rows| rows.finish("ls")).await;
    let rows = [[command(1, "error", "ls")], [command(1, DONE, "ls")]];
    assert_eq!(slack.rows(), rows);
}

#[tokio::test]
async fn an_unchanged_row_of_an_earlier_message_is_not_sent() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| {
        rows.sub_agent(SubAgentProgressStatus::Running)
    })
    .await;
    send(&mut reply, &paragraphs(11).concat()).await;
    send(&mut reply, "more").await;
    let left = &slack.rows()[0][0];
    assert_eq!(left.title, "coder (continued below)");
    assert_eq!(
        (left.status.as_str(), &left.links[..]),
        (DONE, &[LINK.to_owned()][..])
    );
    assert_eq!(slack.rows()[1], []);
    assert!(!reply.has_unsent_rows());
    assert_eq!(reply.next_flush(), None, "nothing here has to be finished");

    // Nor is it in the one after that, or sent by another replica.
    let mut reply = slack.hand_over_later(&reply);
    send(&mut reply, "still more").await;
    assert_eq!(slack.rows()[1..], [[], []]);
    assert_eq!(slack.headings(), ["Working…", "", ""]);

    show(&mut reply, |rows| {
        rows.sub_agent(SubAgentProgressStatus::Done)
    })
    .await;
    let row = &slack.rows()[2][0];
    assert_eq!((row.title.as_str(), row.status.as_str()), ("coder", DONE));
    assert_eq!(row.details, "done · 1m 5s · 3 tool calls");
    assert_eq!(row.links, [LINK]);
}

#[tokio::test]
async fn a_link_is_sent_once_per_message() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| {
        rows.sub_agent(SubAgentProgressStatus::Running)
    })
    .await;
    let source = json!([{ "type": "url", "url": LINK, "text": "session" }]);
    assert_eq!(slack.last_rows(START)[0]["sources"], source);
    show(&mut reply, |rows| {
        rows.sub_agent(SubAgentProgressStatus::Done)
    })
    .await;
    assert_eq!(slack.rows()[0][0].links, [LINK]);
}

#[tokio::test]
async fn the_fifty_first_row_goes_into_another_message() {
    let slack = Fixture::new().await;
    let mut reply = with_rows(&slack, 50);
    reply.flush().await.unwrap();
    reply.push("One more.");
    show(&mut reply, |rows| rows.begin("51")).await;
    let rows = slack.rows();
    assert_eq!((rows.len(), rows[0].len()), (2, 50));
    assert_eq!(rows[1], [command(51, RUNNING, "51")]);
    assert_eq!(slack.messages(), ["One more.", ""]);
    assert_eq!(slack.count(STOP), 1);
}

#[tokio::test]
async fn another_replica_goes_on_with_a_row() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over(&reply);
    assert!(!reply.has_unsent_rows());
    show(&mut reply, |rows| rows.finish("ls")).await;
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
}

/// The next message has to open the code block again, although the rows come first.
#[tokio::test]
async fn text_goes_on_after_rows_as_if_they_were_not_there() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls\n").await;
    let mut reply = slack.hand_over_later(&reply);
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over(&reply);
    send(&mut reply, "\n").await;
    send(&mut reply, "pwd\n```").await;
    assert_eq!(slack.messages(), ["```sh\nls\n```", "```sh\npwd\n```"]);

    // Nothing needs closing in a message without text.
    let mut reply = slack.hand_over_later(&reply);
    send(&mut reply, "\n\n```sh\n").await;
    let mut reply = slack.hand_over_later(&reply);
    show(&mut reply, |rows| rows.begin("cd")).await;
    let mut reply = slack.hand_over_later(&reply);
    send(&mut reply, "cd\n").await;
    let messages = slack.messages();
    assert_eq!(messages[messages.len() - 2..], ["", "```sh\ncd\n"]);
}

/// What the rest of the reply can't show must not fill the record.
#[tokio::test]
async fn rows_that_cannot_be_shown_are_forgotten_when_they_are_over() {
    for (method, code) in [
        (APPEND, "stopped_by_user"),
        (APPEND, "invalid_chunks"),
        (START, "missing_scope"),
    ] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply();
        if method == APPEND {
            send(&mut reply, "one").await;
        }
        slack.fake.fail_next(method, FakeAnswer::Code(code));
        if method == START {
            send(&mut reply, "one").await;
            assert!(reply.is_plain());
        }
        change(&mut reply, |rows| rows.begin("ls"));
        reply.flush().await.unwrap();
        assert_eq!(reply.rows().all().len(), 1, "it still runs");
        change(&mut reply, |rows| rows.finish("ls"));
        assert!(reply.rows().is_empty(), "{code}");
        assert!(!reply.has_unsent_rows());
        assert_eq!(reply.next_flush(), None);
        reply.flush().await.unwrap();
        assert_eq!(slack.rows(), [[]], "{code}");

        reply.end().await.unwrap();
        show(&mut reply, |rows| rows.whole("next turn")).await;
        assert_eq!(slack.rows()[1].len(), 1, "the next reply has rows");
    }
}

/// The message is finished without the rows then, and its code block closed.
#[tokio::test]
async fn rows_refused_in_the_last_call_for_a_message_are_not_sent_again() {
    for refusals in [1, 2] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply();
        reply.push("```sh\nls\n");
        show(&mut reply, |rows| rows.begin("ls")).await;
        let mut reply = slack.hand_over_later(&reply);
        for _ in 0..refusals {
            slack
                .fake
                .fail_next(STOP, FakeAnswer::Code("invalid_chunks"));
        }
        reply.push("pwd\n");
        show(&mut reply, |rows| rows.finish("ls")).await;
        show(&mut reply, |rows| rows.begin("pwd")).await;
        let first = match refusals {
            1 => "```sh\nls\n```",
            _ => "```sh\nls\n",
        };
        assert_eq!(slack.messages(), [first, "```sh\npwd\n"]);
        assert_eq!(slack.rows()[1], []);
        assert_eq!((slack.count(STOP), slack.count(APPEND)), (2, 0));
        let closing = json!([{ "type": "markdown_text", "text": "```" }]);
        assert_eq!(slack.fake.calls(STOP)[1]["chunks"], closing);
        assert!(!reply.is_plain());
    }
}

#[tokio::test]
async fn stopping_while_a_message_is_finished_drops_the_rows_too() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over_later(&reply);
    slack
        .fake
        .fail_next(STOP, FakeAnswer::Code("stopped_by_user"));
    reply.push("two");
    show(&mut reply, |rows| {
        rows.finish("ls");
        rows.whole("pwd");
    })
    .await;
    assert!(reply.open_message().unwrap().stopped);
    assert!(reply.rows().is_empty());
    assert_eq!((reply.unsent(), reply.next_flush()), ("", None));
    show(&mut reply, |rows| rows.whole("cd")).await;
    assert_eq!((slack.count(START), slack.count(STOP)), (1, 1));
}

#[tokio::test]
async fn an_outage_keeps_the_last_fifty_rows_that_are_over() {
    let slack = Fixture::new().await;
    let mut reply = with_rows(&slack, 60);
    change(&mut reply, |rows| rows.begin("61"));
    let all = reply.rows().all();
    let is_over = |row: &&WantedRow| row.status != RowStatus::Running;
    assert_eq!(all.iter().filter(is_over).count(), 50);
    assert_eq!((all[0].id.as_str(), all.len()), ("tool:11", 51));

    reply.flush().await.unwrap();
    let lengths: Vec<_> = slack.rows().iter().map(Vec::len).collect();
    assert_eq!(lengths, [50, 1]);
}

/// Or that message would end with a row that runs.
#[tokio::test]
async fn an_outage_keeps_the_rows_that_the_open_message_has() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    change(&mut reply, |rows| rows.finish("ls"));
    for number in 2..=61 {
        change(&mut reply, |rows| rows.whole(&number.to_string()));
    }
    let all = reply.rows().all();
    let ids: Vec<_> = all.iter().map(|row| row.id.as_str()).collect();
    assert_eq!((ids.len(), &ids[..2]), (50, &["tool:1", "tool:13"][..]));
    reply.flush().await.unwrap();
    assert_eq!(slack.rows()[0][0], command(1, DONE, "ls"));
}

/// Text can be posted while Slack starts no streams. Rows have to wait.
#[tokio::test]
async fn rows_wait_while_text_is_posted() {
    let slack = Fixture::new().await;
    let mut reply = slack.impatient(None);
    // Without the rows too.
    for _ in 0..2 {
        slack.fake.fail_next(START, FakeAnswer::Status(503));
    }
    reply.push("one");
    change(&mut reply, |rows| rows.whole("ls"));
    let failure = ReplyError::Slack(SlackFailure::Temporary("HTTP 503".into()));
    assert_eq!(reply.flush().await, Err(failure));
    assert_eq!(slack.messages(), ["one"]);
    assert_eq!((slack.count(START), reply.unsent()), (2, ""));
    assert!(reply.has_unsent_rows());

    flush_when_due(&mut reply).await;
    assert_eq!(slack.rows(), [vec![], vec![command(1, DONE, "ls")]]);
}

/// The row that runs isn't shown a second time after a message that was posted.
#[tokio::test]
async fn a_posted_message_does_not_repeat_a_row() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    let mut reply = slack.hand_over_later(&reply);
    slack.fake.fail_next(START, FakeAnswer::RateLimited(3_600));
    send(&mut reply, "posted").await;
    assert_eq!(slack.count(POST), 1);
    assert!(!reply.has_unsent_rows());
    send(&mut reply, "streamed").await;
    assert_eq!(slack.rows()[1..], [[], []]);
}

#[tokio::test]
async fn a_dropped_flush_keeps_its_rows() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    for method in [START, APPEND] {
        slack.fake.fail_next(method, FakeAnswer::Hang);
        change(&mut reply, |rows| match method {
            START => rows.begin("ls"),
            _ => rows.finish("ls"),
        });
        tokio::select! {
            sent = reply.flush() => panic!("{method} hangs, but: {sent:?}"),
            () = until(|| slack.count(method) == 1) => {}
        }
        assert!(reply.has_unsent_rows() && reply.next_flush().is_some());
        reply.flush().await.unwrap();
    }
    assert_eq!(slack.rows(), [[command(1, DONE, "ls")]]);
}

#[tokio::test]
async fn a_flush_dropped_while_a_message_is_finished_loses_nothing() {
    for answer in [FakeAnswer::Hang, FakeAnswer::Lost] {
        let slack = Fixture::new().await;
        let mut reply = slack.reply();
        show(&mut reply, |rows| rows.begin("ls")).await;
        let mut reply = slack.hand_over_later(&reply);
        slack.fake.fail_next(STOP, answer);
        reply.push("Done.");
        change(&mut reply, |rows| rows.finish("ls"));
        let took_it = || slack.rows()[0][0].status == DONE;
        let is_lost = matches!(answer, FakeAnswer::Lost);
        tokio::select! {
            sent = reply.flush() => panic!("{STOP} hangs, but: {sent:?}"),
            () = until(|| slack.count(STOP) == 1 && (!is_lost || took_it())) => {}
        }
        assert!(reply.has_unsent_rows());
        assert_eq!(reply.unsent(), "Done.");
        reply.flush().await.unwrap();
        // Only Slack knows that it has the row already, so the next message shows it too.
        let next = match is_lost {
            true => vec![command(1, DONE, "ls")],
            false => Vec::new(),
        };
        assert_eq!(slack.rows(), [vec![command(1, DONE, "ls")], next]);
        assert_eq!(slack.messages(), ["", "Done."]);
        assert_eq!(slack.count(STOP), 2);
    }
}

#[tokio::test]
async fn a_lost_answer_repeats_details_at_most_once() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    show(&mut reply, |rows| rows.begin("ls")).await;
    slack.fake.fail_next(APPEND, FakeAnswer::Lost);
    reply.push("one");
    change(&mut reply, |rows| rows.begin("pwd"));
    tokio::select! {
        sent = reply.flush() => panic!("{APPEND} hangs, but: {sent:?}"),
        () = until(|| slack.rows()[0][0].details == "ls\npwd") => {}
    }
    assert!(reply.has_unsent_rows());
    reply.flush().await.unwrap();
    show(&mut reply, |rows| rows.begin("cd")).await;
    let mut row = command(1, RUNNING, "ls\npwd\npwd\ncd");
    row.title = "Running a command ×3".into();
    assert_eq!(slack.rows(), [[row]]);
    assert_eq!(slack.messages(), ["oneone"]);
}

/// One that needs no second between two flushes.
fn quick(reply: Reply) -> Reply {
    reply.with_timings(Timings {
        flush_interval: Duration::ZERO,
        first_retry: Duration::from_millis(5),
        ..Timings::default()
    })
}

/// Send the text, and the rows a second time if it had to go without them.
async fn send_through_trouble(slack: &Fixture, reply: &mut Reply, text: &str) {
    reply.push(text);
    let sent = reply.flush().await;
    slack.fake.stop_failing();
    assert_eq!(sent.is_err(), reply.has_unsent_rows(), "{sent:?}");
    if sent.is_err() {
        flush_when_due(reply).await;
    }
}

/// Whether Slack wrote this above the rows, because no call did.
fn is_slacks(heading: &str) -> bool {
    ["Something went wrong", "Thinking completed"].contains(&heading)
}

/// Text in random pieces and calls at random times, while messages end and replicas take over.
#[tokio::test]
async fn rows_never_change_the_text() {
    let slack = Fixture::new().await;
    let mut rows_shown = 0;
    for seed in 1..=40 {
        let mut random = Random::new(seed);
        let text = random.text();
        let thread = ThreadRef {
            channel: "D1".into(),
            ts: format!("1700000000.{seed:06}"),
        };
        let mut reply = quick(slack.reply_in(&thread, None));
        let mut waiting = text.as_str();
        let mut calls = 0;
        while !waiting.is_empty() {
            let piece: String = waiting.chars().take(1 + random.below(30)).collect();
            waiting = &waiting[piece.len()..];
            match random.below(4) {
                0 => {
                    calls += 1;
                    change(&mut reply, |rows| rows.begin(&format!("call {calls};")));
                }
                1 => change(&mut reply, |rows| rows.finish(&format!("call {calls};"))),
                _ => {}
            }
            disturb(&slack, &mut random, &piece);
            send_through_trouble(&slack, &mut reply, &piece).await;
            assert_eq!(reply.unsent(), "", "seed {seed}");
            assert!(!reply.has_unsent_rows(), "seed {seed}");
            if let Some(mut open) = saved(&reply) {
                if random.below(4) == 0 {
                    open = aged(open, TimeDelta::minutes(9));
                }
                let rows = reply.rows().clone();
                reply = quick(slack.reply_in(&thread, Some(open)));
                reply.set_rows(rows);
            }
        }
        change(&mut reply, Rows::end_turn);
        reply.end().await.unwrap();
        assert!(reply.rows().is_empty(), "seed {seed}");
        let messages = slack.fake.thread_text(&thread);
        assert_eq!(
            shown(&messages),
            shown(std::slice::from_ref(&text)),
            "seed {seed}: {text}\n{messages:#?}"
        );
        let headings = slack.fake.headings(&thread);
        assert!(
            !headings.iter().flatten().any(|it| is_slacks(it)),
            "{headings:?}"
        );
        for row in slack.fake.rows(&thread).concat() {
            rows_shown += 1;
            let lines: BTreeSet<_> = row.details.lines().collect();
            assert_eq!(lines.len(), row.details.lines().count(), "seed {seed}");
        }
    }
    assert!(rows_shown > 50, "{rows_shown}");
}
