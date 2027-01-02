// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows that a thread shows for the agent's tool calls and sub-agents.

mod approval;
mod outage;
mod sub_agents;
mod takeover;
mod turns;

use super::{
    super::{
        inbox::support::{until, Log},
        prompt::support::{reply, thread},
    },
    model::Answer,
    sessions::{summarizer, COMPACTING},
    support::{answered, assert_not_logged, quoted, World},
    tools::{FAILING, FAILURE, RESULT, SLOW},
};
use crate::fake_slack::FakeRow;
use harnx_core::session::SessionLogEntry;
use harnx_slack_gateway::{
    records::{Start, SyncRecord, ThreadRecord},
    render::CopyFilter,
};
use serde_json::json;

const RUNNING: &str = "in_progress";
const DONE: &str = "complete";
const FAILED: &str = "error";

/// `helper` can call the tools and has `coder` as a sub-agent.
const HELPER: &str = "use_tools: fixture_slow_tool,fixture_failing_tool,fixture_asking_tool,\
                      coder_session_prompt\n";

/// Calls the slow tool.
fn slow(text: &str, what: &str) -> Answer {
    slow_as(&format!("call-{what}"), text, what)
}

/// The same with this call ID.
fn slow_as(id: &str, text: &str, what: &str) -> Answer {
    Answer::whole(text).with_call_as(id, SLOW, json!({ "what": what }))
}

/// `text` as the details of a row have it, where Slack reads Markdown.
fn escaped(text: &str) -> String {
    let mut escaped = String::new();
    for character in text.chars() {
        if r"\`*_~[]{}()#+-=.!|:".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// The details are given as Slack shows them.
fn row(title: &str, status: &str, details: &str) -> FakeRow {
    FakeRow {
        id: "tool:1".into(),
        title: title.into(),
        status: status.into(),
        details: escaped(details),
        links: Vec::new(),
    }
}

/// The row of one slow call.
fn slow_row(status: &str) -> FakeRow {
    row(SLOW, status, "Slowly: dishes")
}

impl World {
    /// The rows of the thread's messages.
    fn rows(&self) -> Vec<Vec<FakeRow>> {
        self.slack.rows(&thread())
    }

    /// Wait until the thread has these rows, in whatever messages.
    async fn wait_for_rows(&self, expected: &[FakeRow]) {
        let shown = async || self.rows().concat() == expected;
        let waiting = async {
            while !shown().await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let limit = std::time::Duration::from_secs(60);
        if tokio::time::timeout(limit, waiting).await.is_err() {
            assert_eq!(self.rows().concat(), expected);
        }
    }

    /// Wait until the sync record says that Slack has all of the rows so far.
    async fn wait_for_saved_row(&self, details: &str) {
        until("the row is saved", async || {
            let [record] = self.sync_records().await.try_into().unwrap();
            let message = record.message.as_ref();
            let rows = message.map_or(&[][..], |message| &message.rows);
            rows.iter().any(|row| row.details == escaped(details).len())
        })
        .await;
    }

    /// Every call to Slack so far, as text.
    fn all_calls(&self) -> String {
        let methods = [
            "chat.startStream",
            "chat.appendStream",
            "chat.stopStream",
            "chat.postMessage",
        ];
        let calls = methods.map(|method| json!(self.slack.calls(method)).to_string());
        calls.concat()
    }

    async fn record(&self) -> SyncRecord {
        let [record] = self.sync_records().await.try_into().unwrap();
        record
    }

    /// Cancel the turn from another client.
    async fn interrupt(&self, session: &ThreadRecord) {
        let client = self.open_session(&session.agent, &session.session_id);
        client.await.interrupt("test").await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_shows_while_it_runs_and_when_it_is_done() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(slow("", "dishes"));
    world.prompt(&session, "go").await;
    world.tools.wait_for(1).await;
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    assert_eq!(world.answers(), [quoted("go")]);

    world.tools.go();
    world.wait_for_answers(&[&answered("go", "Done.")]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
    assert_eq!(world.slack.calls("chat.startStream").len(), 1);
    let record = world.record().await;
    assert!(record.message.is_none() && record.rows.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_tool_shows_as_failed() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let what = json!({ "what": "it" });
    world.model.plan(
        Answer::whole("I'll try.")
            .with_call_as("one", FAILING, what.clone())
            .with_call_as("two", FAILING, what),
    );
    world.prompt(&session, "go").await;
    let text = answered("go", "I'll try.\n\nDone.");
    world.wait_for_answers(&[&text]).await;
    world.wait_until_done().await;
    let line = escaped(&format!("{FAILING}: what: it"));
    let [shown] = world.rows().concat().try_into().unwrap();
    assert_eq!(shown.title, format!("{FAILING} ×2"));
    assert_eq!(shown.status, FAILED);
    let count = |line: &str| shown.details.lines().filter(|it| *it == line).count();
    assert_eq!(count(&format!(r"Failed\: {line}")), 2, "{}", shown.details);
    assert!(!world.all_calls().contains(FAILURE));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_and_thoughts_are_never_sent() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let logged = Log::install();
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let thought = "a private thought";
    for mut answer in [slow("", "dishes"), Answer::whole("Ready.")] {
        answer.thought = Some(thought.into());
        world.model.plan(answer);
    }
    world.tools.go();
    world.prompt(&session, "go").await;
    world.wait_for_answers(&[&answered("go", "Ready.")]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows().concat(), [slow_row(DONE)]);
    let calls = world.all_calls();
    for private in [thought, RESULT] {
        assert!(!calls.contains(private), "{private}");
    }
    let log = logged.text();
    let ours: Vec<_> = log.lines().filter(|it| it.contains("slack")).collect();
    assert!(!ours.concat().contains("dishes"));
    assert_not_logged(&logged, &["Ready."]);
}

/// Only the agent's own text comes between two rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_share_a_row_until_the_agent_says_something() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    for (text, what) in [("One.", "dishes"), ("", "floor"), ("Two.", "roof")] {
        world.model.plan(slow(text, what));
    }
    world.prompt(&session, "go").await;
    world.tools.wait_for(1).await;
    // The quote of this prompt comes between the first two calls.
    world.prompt(&session, "be quick").await;
    for count in 1..=3 {
        world.tools.wait_for(count).await;
        world.tools.go();
    }
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    let first = row(
        "fixture_slow_tool ×2",
        DONE,
        "Slowly: dishes\nSlowly: floor",
    );
    let mut second = row(SLOW, DONE, "Slowly: roof");
    second.id = "tool:2".into();
    assert_eq!(world.rows(), [[first, second]]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_turn_stops_its_rows() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(slow("", "dishes"));
    world.prompt(&session, "go").await;
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.interrupt(&session).await;
    let stopped = row(&format!("{SLOW} (stopped)"), FAILED, "Slowly: dishes");
    world.wait_for_rows(std::slice::from_ref(&stopped)).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[stopped]]);
    assert!(world.record().await.rows.is_empty());
}

/// harnx ends such a turn with the error alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_turn_ends_its_rows() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(slow("", "dishes"));
    let failing = Answer::whole("").failing("the model is gone");
    world.model.plan(failing);
    world.tools.go();
    world.prompt(&session, "go").await;
    let text = answered("go", "_(error: the model is gone)_");
    world.wait_for_answers(&[&text]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows(), [[slow_row(DONE)]]);
    assert!(world.record().await.rows.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compaction_adds_no_rows() {
    compact_a_turn_with(|what| slow("", what)).await;
}

/// Some providers count the calls of each answer from one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compaction_adds_no_rows_when_call_ids_repeat() {
    compact_a_turn_with(|what| slow_as("call-1", "", what)).await;
}

async fn compact_a_turn_with(answer: impl Fn(&str) -> Answer) {
    let _summarizer = summarizer().await;
    let settings = format!("{HELPER}{COMPACTING}");
    let Some(world) = World::with_tools(&settings, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let whats = ["dishes", "floor", "roof"];
    for what in whats {
        world.model.plan(answer(what));
        world.tools.go();
    }
    world.prompt(&session, "go").await;
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    let entries = world.log(&session.storage_key).load_events_async().await;
    let mut copies = CopyFilter::default();
    let repeated = entries.unwrap().into_iter().filter(|(_, entry)| {
        copies.is_copy(entry) && matches!(entry, SessionLogEntry::ToolCalls { .. })
    });
    assert!(repeated.count() > 0, "no call was written again");
    let details = whats.map(|what| format!("Slowly: {what}")).join("\n");
    let expected = row(&format!("{SLOW} ×3"), DONE, &details);
    assert_eq!(world.rows().concat(), [expected]);
}

/// Neither from the log nor from the live events of the turn that was running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_thread_shows_no_rows_from_before_it_starts() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let record = world.record().await;
    let waiting = SyncRecord {
        start_at: Some(Start::Message(reply("").ts)),
        ..record.clone()
    };
    world.records.put_sync(&record, &waiting).await.unwrap();
    world.model.plan(slow("", "dishes"));
    world.open_session("coder", "child-1").await;
    let agent = json!({ "message": "help", "session_id": "child-1" });
    let delegating = Answer::whole("").with_call("coder_session_prompt", agent);
    world.model.plan(delegating);
    let _replica = world.replica().await;
    world.prompt(&session, "go").await;
    world.tools.wait_for(1).await;
    world.wait_for_follower(&session.storage_key).await;
    world.tools.go();
    world.wait_for_turn(&session, 1).await;
    world.wait_until_done().await;
    assert_eq!(world.writes(), 0);

    world.model.plan(slow("", "dishes"));
    world.tools.go();
    world.pass_on(&reply("and now?")).await;
    world.wait_for_answers(&["Done."]).await;
    world.wait_until_done().await;
    assert_eq!(world.rows().concat(), [slow_row(DONE)]);
}

/// Its message is finished, and so are the rows in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_leaves_no_running_row() {
    let Some(world) = World::with_tools(HELPER, "").await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let replica = world.replica().await;
    world.model.plan(slow("", "dishes"));
    world.prompt(&session, "go").await;
    world.wait_for_rows(&[slow_row(RUNNING)]).await;
    world.wait_for_saved_row("Slowly: dishes").await;
    replica.kill();
    world.interrupt(&session).await;
    until("the worker lets go", async || {
        let count = world.log(&session.storage_key).load_events_async().await;
        let entries = count.unwrap();
        let is_result =
            |entry: &SessionLogEntry| matches!(entry, SessionLogEntry::ToolResults { .. });
        entries.iter().any(|(_, entry)| is_result(entry))
    })
    .await;
    world.delete_session(&session).await;

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    let stopped = row(&format!("{SLOW} (stopped)"), FAILED, "Slowly: dishes");
    world.wait_for_rows(&[stopped]).await;
    world.wait_until_done().await;
    assert_eq!(world.sync_records().await, []);
    let heading = Some("1 step, 1 failed".to_owned());
    assert_eq!(world.slack.headings(&thread()), [heading]);
}
