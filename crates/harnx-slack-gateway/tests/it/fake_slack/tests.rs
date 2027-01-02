// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fake against the Slack library's own client.

use super::{Acked, FakeRow, FakeSlack};
use crate::support::settings;
use harnx_slack_gateway::{
    cli::Settings,
    slack::{client::open_client, ThreadRef},
};
use serde_json::{json, Value};
use slack_morphism::{errors::SlackClientError, prelude::*};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

/// What the listener has received, and what it waits for.
#[derive(Clone)]
struct Listener {
    greetings: Arc<Mutex<Vec<u32>>>,
    events: Arc<Mutex<Vec<SlackPushEventCallback>>>,
    /// Lets the events whose ID is `E-blocked` through.
    unblock: Arc<Semaphore>,
}

impl Listener {
    /// Listen on this many connections and wait until all of them are open.
    async fn start(slack: &FakeSlack, connections: u32) -> Self {
        let listener = Self {
            greetings: Arc::default(),
            events: Arc::default(),
            unblock: Arc::new(Semaphore::new(0)),
        };
        let settings = Settings {
            slack_api_url: Some(slack.url.clone()),
            ..settings()
        };
        let client = Arc::new(open_client(&settings).unwrap());
        let environment =
            SlackClientEventsListenerEnvironment::new(client).with_user_state(listener.clone());
        let socket_mode = SlackClientSocketModeListener::new(
            &SlackClientSocketModeConfig::new()
                .with_max_connections_count(connections)
                .with_initial_backoff_in_seconds(0),
            Arc::new(environment),
            SlackSocketModeListenerCallbacks::new()
                .with_hello_events(on_hello)
                .with_push_events(on_event),
        );
        let token = SlackApiToken::new(settings.app_token.into());
        socket_mode.listen_for(&token).await.unwrap();
        socket_mode.start().await;
        while listener.greetings.lock().unwrap().len() < connections as usize {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Its connections stop working once it is dropped.
        std::mem::forget(socket_mode);
        listener
    }

    fn event_ids(&self) -> Vec<String> {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .map(|event| event.event_id.0.clone())
            .collect()
    }
}

async fn on_hello(
    hello: SlackSocketModeHelloEvent,
    _client: Arc<SlackHyperClient>,
    states: SlackClientEventsUserState,
) {
    let states = states.read().await;
    let listener = states.get_user_state::<Listener>().unwrap();
    listener
        .greetings
        .lock()
        .unwrap()
        .push(hello.num_connections);
}

async fn on_event(
    event: SlackPushEventCallback,
    _client: Arc<SlackHyperClient>,
    states: SlackClientEventsUserState,
) -> UserCallbackResult<()> {
    let listener = {
        let states = states.read().await;
        states.get_user_state::<Listener>().unwrap().clone()
    };
    let id = event.event_id.0.clone();
    listener.events.lock().unwrap().push(event);
    match id.as_str() {
        "E-refused" => Err("not stored".into()),
        "E-blocked" => {
            listener.unblock.acquire().await?.forget();
            Ok(())
        }
        _ => Ok(()),
    }
}

fn message(text: &str) -> Value {
    json!({
        "type": "message",
        "channel": "D1",
        "channel_type": "im",
        "user": "U1",
        "ts": "1700000000.000100",
        "text": text,
    })
}

#[tokio::test]
async fn an_event_reaches_the_library_and_is_acknowledged() {
    let slack = FakeSlack::start().await;
    let listener = Listener::start(&slack, 1).await;

    assert_eq!(slack.send_event("E1", message("hello")).await, Acked::Yes);

    let events = listener.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id.0, "E1");
    assert_eq!(events[0].team_id.0, "T1");
    let SlackEventCallbackBody::Message(message) = &events[0].event else {
        panic!("not a message: {:?}", events[0].event);
    };
    assert_eq!(message.sender.user.as_ref().unwrap().0, "U1");
    let content = message.content.as_ref().unwrap();
    assert_eq!(content.text.as_deref(), Some("hello"));
}

#[tokio::test]
async fn an_event_the_listener_refuses_is_not_acknowledged() {
    let slack = FakeSlack::start().await;
    let listener = Listener::start(&slack, 1).await;

    assert_eq!(
        slack.send_event("E-refused", message("hello")).await,
        Acked::No
    );
    assert_eq!(slack.send_event("E2", message("hello")).await, Acked::Yes);
    assert_eq!(listener.event_ids(), ["E-refused", "E2"]);
}

#[tokio::test]
async fn each_event_goes_to_one_of_the_open_connections() {
    let slack = FakeSlack::start().await;
    let listener = Listener::start(&slack, 2).await;
    let mut greetings = listener.greetings.lock().unwrap().clone();
    greetings.sort();
    assert_eq!(greetings, [1, 2]);

    // A connection handles its events in order, so while one is blocked, an acknowledgement can
    // only come from the other.
    let blocked = slack.send_event("E-blocked", message("one"));
    let next = async {
        while listener.event_ids().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let acked = slack.send_event("E2", message("two")).await;
        listener.unblock.add_permits(1);
        acked
    };
    assert_eq!(tokio::join!(blocked, next), (Acked::Yes, Acked::Yes));
    assert_eq!(listener.event_ids(), ["E-blocked", "E2"]);
}

/// Streams to one thread.
struct Stream {
    slack: FakeSlack,
    client: SlackHyperClient,
}

impl Stream {
    async fn new() -> Self {
        let slack = FakeSlack::start().await;
        let client = open_client(&Settings {
            slack_api_url: Some(slack.url.clone()),
            ..settings()
        });
        Self {
            slack,
            client: client.unwrap(),
        }
    }

    /// Start a message with these chunks. Returns its `ts`.
    async fn start(&self, chunks: Value) -> Result<String, String> {
        let thread_ts = thread().ts;
        let call = json!({ "channel": "D1", "thread_ts": thread_ts, "chunks": chunks });
        self.call("chat.startStream", call).await
    }

    async fn append(&self, ts: &str, chunks: Value) -> Result<String, String> {
        let call = json!({ "channel": "D1", "ts": ts, "chunks": chunks });
        self.call("chat.appendStream", call).await
    }

    async fn call(&self, method: &str, call: Value) -> Result<String, String> {
        let token = SlackApiToken::new(settings().bot_token.into());
        let session = self.client.open_session(&token);
        let api = &session.http_session_api;
        match api.http_post::<_, Value>(method, &call, None).await {
            Ok(answer) => Ok(answer["ts"].as_str().unwrap().to_owned()),
            Err(SlackClientError::ApiError(error)) => Err(error.code),
            Err(error) => panic!("{error}"),
        }
    }

    /// That of the first message.
    fn heading(&self) -> Option<String> {
        self.slack.headings(&thread()).swap_remove(0)
    }

    fn rows(&self) -> Vec<FakeRow> {
        self.slack.rows(&thread()).concat()
    }
}

fn thread() -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: "1700000000.000100".into(),
    }
}

fn row(id: &str, status: &str) -> Value {
    json!({ "type": "task_update", "id": id, "title": id, "status": status })
}

#[tokio::test]
async fn a_row_replaces_its_title_and_status_and_appends_the_rest() {
    let stream = Stream::new().await;
    let source = |url: &str| json!([{ "type": "url", "url": url, "text": "session" }]);
    let ts = stream
        .start(json!([{
            "type": "task_update", "id": "a", "title": "one", "status": "in_progress",
            "details": "ls", "sources": source("https://harnx.example/1"),
        }]))
        .await
        .unwrap();
    let update = json!([
        {
            "type": "task_update", "id": "a", "title": "two", "status": "complete",
            "details": "\npwd", "sources": source("https://harnx.example/2"),
        },
        { "type": "plan_update", "title": "Working" },
        { "type": "markdown_text", "text": "Done." },
    ]);
    stream.append(&ts, update).await.unwrap();

    let expected = FakeRow {
        id: "a".into(),
        title: "two".into(),
        status: "complete".into(),
        details: "ls\npwd".into(),
        links: vec![
            "https://harnx.example/1".into(),
            "https://harnx.example/2".into(),
        ],
    };
    assert_eq!(stream.rows(), [expected]);
    assert_eq!(stream.heading().as_deref(), Some("Working"));
    assert_eq!(stream.slack.thread_text(&thread()), ["Done."]);
}

#[tokio::test]
async fn a_message_shows_50_rows() {
    let stream = Stream::new().await;
    let ids: Vec<String> = (1..=51).map(|number| number.to_string()).collect();
    let rows: Vec<Value> = ids.iter().map(|id| row(id, "in_progress")).collect();
    let ts = stream.start(json!(rows)).await.unwrap();
    let updates = json!([row("1", "complete"), row("51", "complete")]);
    stream.append(&ts, updates).await.unwrap();

    let shown = stream.rows();
    let shown_ids: Vec<&String> = shown.iter().map(|row| &row.id).collect();
    assert_eq!(shown_ids, ids[..50].iter().collect::<Vec<_>>());
    assert_eq!(shown[0].status, "complete");
}

#[tokio::test]
async fn a_stream_that_times_out_fails_its_running_rows() {
    let stream = Stream::new().await;
    let rows = json!([row("a", "in_progress"), row("b", "complete")]);
    stream.start(rows).await.unwrap();
    stream.slack.expire_streams();
    let shown = stream.rows();
    let statuses: Vec<&str> = shown.iter().map(|row| row.status.as_str()).collect();
    assert_eq!(statuses, ["error", "complete"]);
}

#[tokio::test]
async fn slack_writes_a_heading_if_no_call_has_one() {
    let stream = Stream::new().await;
    let text = json!({ "type": "markdown_text", "text": "text" });
    let ts = stream.start(json!([text])).await.unwrap();
    assert_eq!(stream.heading(), None);
    for (rows, heading) in [
        (
            json!([row("a", "in_progress"), row("b", "in_progress")]),
            "b",
        ),
        (json!([row("b", "error")]), "a"),
        (json!([row("a", "complete")]), "Something went wrong"),
        (json!([row("b", "complete")]), "Thinking completed"),
    ] {
        stream.append(&ts, rows).await.unwrap();
        assert_eq!(stream.heading().as_deref(), Some(heading));
    }
}

#[tokio::test]
async fn a_message_that_is_finished_fails_its_running_rows() {
    let stream = Stream::new().await;
    for title in [None, Some("1 step")] {
        let ts = stream.start(json!([row("a", "in_progress")])).await;
        let chunks = title.map(|title| json!([{ "type": "plan_update", "title": title }]));
        let call = json!({ "channel": "D1", "ts": ts.unwrap(), "chunks": chunks });
        stream.call("chat.stopStream", call).await.unwrap();
        assert_eq!(stream.rows().pop().unwrap().status, "error");
        let heading = stream.slack.headings(&thread()).pop().unwrap();
        let expected = title.unwrap_or("Something went wrong");
        assert_eq!(heading.as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn a_call_with_a_broken_row_does_nothing() {
    let stream = Stream::new().await;
    let ts = stream.start(json!([row("a", "pending")])).await.unwrap();
    for broken in [
        row("a", "running"),
        json!({ "type": "task_update", "title": "a", "status": "complete" }),
        json!({ "type": "task_update", "id": "a", "status": "complete" }),
        json!({
            "type": "task_update", "id": "a", "title": "a", "status": "complete",
            "sources": [{ "type": "url", "url": "https://harnx.example/1" }],
        }),
        json!({ "type": "plan_update" }),
    ] {
        let text = json!({ "type": "markdown_text", "text": "text" });
        let chunks = json!([text, row("a", "complete"), broken]);
        let refused = Err("invalid_chunks".to_owned());
        assert_eq!(stream.append(&ts, chunks.clone()).await, refused);
        assert_eq!(stream.start(chunks).await, refused);
    }
    assert_eq!(stream.rows()[0].status, "pending");
    assert_eq!(stream.slack.thread_text(&thread()), [""]);
}
