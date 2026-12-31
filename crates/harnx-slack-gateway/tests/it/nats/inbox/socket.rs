// SPDX-License-Identifier: MIT OR Apache-2.0

//! From Slack's Socket Mode connections into the stream.

use super::support::{quick, until, Broker, Log};
use crate::{
    fake_slack::{Acked, FakeAnswer, FakeSlack, Hangup, LINK},
    support::settings,
};
use futures_util::StreamExt;
use harnx_slack_gateway::{
    cli::Settings,
    inbox::{DmEvent, Inbox, InboxTimings, STREAM},
    slack::socket::{Socket, SocketTimings},
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{sync::watch, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

const OPEN: &str = "apps.connections.open";

fn dm(text: &str) -> Value {
    json!({
        "type": "message",
        "channel": "D1",
        "channel_type": "im",
        "user": "U1",
        "ts": "1700000000.000100",
        "text": text,
    })
}

fn settings_for(slack: &FakeSlack, connections: usize) -> Settings {
    Settings {
        slack_api_url: Some(slack.url.clone()),
        connections,
        ..settings()
    }
}

/// The gateway's side of the connections, with short waits.
struct Receiver {
    open: watch::Receiver<usize>,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl Receiver {
    fn start(slack: &FakeSlack, inbox: Inbox, connections: usize) -> Self {
        let socket = Socket::new(&settings_for(slack, connections), inbox).unwrap();
        let socket = socket.with_timings(SocketTimings {
            connect: Duration::from_secs(1),
            ping: Duration::from_millis(100),
            silence: Duration::from_secs(1),
            first_pause: Duration::from_millis(20),
            longest_pause: Duration::from_millis(100),
        });
        let shutdown = CancellationToken::new();
        Self {
            open: socket.open_connections(),
            shutdown: shutdown.clone(),
            task: tokio::spawn(socket.run(shutdown)),
        }
    }

    async fn wait_for_open(&self, count: usize) {
        let what = format!("{count} connections are open");
        until(&what, async || *self.open.borrow() == count).await;
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.task.await.unwrap();
    }
}

/// The stored messages, oldest first.
async fn stored(broker: &Broker) -> Vec<DmEvent> {
    let stream = broker.js.get_stream(STREAM).await.unwrap();
    let mut events = Vec::new();
    for sequence in 1..=stream.cached_info().state.last_sequence {
        let message = stream.get_raw_message(sequence).await.unwrap();
        events.push(serde_json::from_slice(&message.payload).unwrap());
    }
    events
}

#[tokio::test]
async fn a_dm_is_stored_and_acked() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let inbox = broker.inbox(InboxTimings::default()).await;
    let receiver = Receiver::start(&slack, inbox, 2);

    assert_eq!(slack.send_event("E1", dm("hello")).await, Acked::Yes);
    let events = stored(&broker).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, "E1");
    assert_eq!(events[0].text, "hello");
    receiver.stop().await;
}

/// The broker hands the message to the test, which confirms it in the stream's place.
#[tokio::test]
async fn an_event_is_acked_only_after_it_is_stored() {
    let config = "mappings: { \"harnx.slack_events.*.*\": \"harnx.test.held\" }";
    let Some(broker) = Broker::with_config(config).await else {
        return;
    };
    let client = broker.js.client();
    let mut held = client.subscribe("harnx.test.held").await.unwrap();
    client.flush().await.unwrap();
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);

    let sending = slack.send_event("E1", dm("hello"));
    tokio::pin!(sending);
    let message = tokio::select! {
        message = held.next() => message.unwrap(),
        acked = &mut sending => panic!("{acked:?} before it was sent to NATS"),
    };
    let early = tokio::time::timeout(Duration::from_millis(500), &mut sending).await;
    assert!(early.is_err(), "{early:?} before NATS confirmed it");
    let confirmation = json!({ "stream": STREAM, "seq": 1 }).to_string();
    let confirmed = client.publish(message.reply.unwrap(), confirmation.into());
    confirmed.await.unwrap();
    assert_eq!(sending.await, Acked::Yes);
    receiver.stop().await;
}

#[tokio::test]
async fn an_event_that_cannot_be_stored_is_not_acked() {
    let Some(mut broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);
    assert_eq!(slack.send_event("E1", dm("one")).await, Acked::Yes);
    broker.server.kill().unwrap();
    broker.server.wait().unwrap();

    assert_eq!(slack.send_event("E2", dm("two")).await, Acked::No);
    receiver.stop().await;
}

#[tokio::test]
async fn what_is_not_a_dm_is_acked_and_not_stored() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);

    let mut from_bot = dm("beep");
    from_bot["bot_id"] = "B1".into();
    for event in [from_bot, json!({ "type": "invented_later" }), json!(7)] {
        let acked = slack.send_event("E1", event.clone()).await;
        assert_eq!(acked, Acked::Yes, "{event}");
    }
    for frame in [
        json!({ "type": "interactive", "payload": { "type": "block_actions" } }),
        json!({ "type": "slash_commands", "payload": {} }),
        json!({ "type": "invented_later" }),
        json!({ "type": "events_api", "payload": { "type": "app_rate_limited" } }),
        json!({ "type": "events_api" }),
    ] {
        let acked = slack.send_frame(frame.clone()).await;
        assert_eq!(acked, Acked::Yes, "{frame}");
    }
    assert_eq!(stored(&broker).await, []);
    receiver.stop().await;
}

/// The library alone would lose the text of the first and the whole second one.
#[tokio::test]
async fn details_the_library_cannot_read_cost_no_text() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);

    let mut with_file = dm("one");
    with_file["subtype"] = "file_share".into();
    with_file["files"] = json!([{ "id": "F1", "url_private": "" }]);
    assert_eq!(slack.send_event("E1", with_file).await, Acked::Yes);
    let payload = json!({
        "team_id": "T1",
        "api_app_id": "A1",
        "event_id": "E2",
        "event_time": 1_800_000_000,
        "authorizations": [{ "team_id": null, "user_id": "U2" }],
        "event": dm("two"),
    });
    let frame = json!({ "type": "events_api", "payload": payload });
    assert_eq!(slack.send_frame(frame).await, Acked::Yes);

    let events = stored(&broker).await;
    let texts: Vec<_> = events
        .iter()
        .map(|event| (event.text.as_str(), event.has_files))
        .collect();
    assert_eq!(texts, [("one", true), ("two", false)]);
    receiver.stop().await;
}

#[tokio::test]
async fn it_connects_again_after_every_kind_of_disconnect() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 2);
    receiver.wait_for_open(2).await;
    let mut opened = 2;
    for hangup in [
        Hangup::Ask("warning"),
        Hangup::Ask("refresh_requested"),
        Hangup::Ask("link_disabled"),
        Hangup::Close,
        Hangup::Break,
        Hangup::FallSilent,
    ] {
        slack.hang_up(hangup);
        opened += 2;
        let reconnected = async || slack.connections() == (2, opened);
        until(&format!("it reconnects after {hangup:?}"), reconnected).await;
        receiver.wait_for_open(2).await;
        let id = format!("E{opened}");
        let acked = slack.send_event(&id, dm("hello")).await;
        assert_eq!(acked, Acked::Yes, "after {hangup:?}");
    }
    receiver.stop().await;
}

#[tokio::test]
async fn it_connects_in_the_end_whatever_goes_wrong_at_first() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    for (method, answer) in [
        (OPEN, FakeAnswer::Hang),
        (OPEN, FakeAnswer::Code("internal_error")),
        (OPEN, FakeAnswer::Html),
        (LINK, FakeAnswer::Hang),
        (LINK, FakeAnswer::Status(403)),
    ] {
        slack.fail_next(method, answer);
    }
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);
    assert_eq!(slack.send_event("E1", dm("hello")).await, Acked::Yes);
    assert_eq!(slack.calls(OPEN).len(), 6);
    assert_eq!(slack.connections(), (1, 1));
    receiver.stop().await;
}

/// Asking again sooner would only make Slack wait longer.
#[tokio::test]
async fn it_waits_as_long_as_slack_asks_before_it_connects() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    slack.fail_next(OPEN, FakeAnswer::RateLimited(2));
    let started = Instant::now();
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);
    receiver.wait_for_open(1).await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(2), "{waited:?}");
    assert_eq!(slack.calls(OPEN).len(), 2);
    receiver.stop().await;
}

#[tokio::test]
async fn shutdown_closes_the_connections() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let slack = FakeSlack::start().await;
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 3);
    receiver.wait_for_open(3).await;
    let open = receiver.open.clone();
    receiver.stop().await;
    assert_eq!(*open.borrow(), 0);
    let closed = async || slack.connections() == (0, 3);
    until("Slack sees them closed", closed).await;

    slack.fail_next(OPEN, FakeAnswer::Hang);
    let connecting = Receiver::start(&slack, broker.inbox(quick()).await, 1);
    let asked = async || slack.calls(OPEN).len() == 4;
    until("it asks for an address", asked).await;
    connecting.stop().await;
}

#[tokio::test]
async fn logs_name_events_and_hold_nothing_private() {
    harnx_core::require_nextest();
    let Some(mut broker) = Broker::start().await else {
        return;
    };
    let logged = Log::install();

    let slack = FakeSlack::start().await;
    slack.fail_next(OPEN, FakeAnswer::Code("internal_error"));
    slack.fail_next(LINK, FakeAnswer::Status(403));
    let receiver = Receiver::start(&slack, broker.inbox(quick()).await, 1);
    let mut nobody = dm("private words");
    nobody["user"] = Value::Null;
    assert_eq!(slack.send_event("E-nobody", nobody).await, Acked::Yes);
    let mut nowhere = dm("private words");
    nowhere["channel"] = Value::Null;
    assert_eq!(slack.send_event("E-nowhere", nowhere).await, Acked::Yes);
    let mut timeless = dm("private words");
    timeless["ts"] = Value::Null;
    assert_eq!(slack.send_event("E-timeless", timeless).await, Acked::Yes);
    let mut odd = dm("private words");
    odd["user"] = json!({ "id": "U1" });
    assert_eq!(slack.send_event("E-odd", odd).await, Acked::Yes);
    let payload = json!({ "event_id": "E-unreadable", "event": dm("private words") });
    let frame = json!({ "type": "events_api", "payload": payload });
    assert_eq!(slack.send_frame(frame).await, Acked::Yes);
    broker.server.kill().unwrap();
    broker.server.wait().unwrap();
    let unstored = slack.send_event("E-unstored", dm("private words"));
    assert_eq!(unstored.await, Acked::No);
    receiver.stop().await;

    let logged = logged.text();
    for expected in [
        "Slack connection 1 is open",
        "Slack connection 1 is closed",
        "internal_error",
        "HTTP 403",
        "E-nobody",
        "E-nowhere",
        "E-timeless",
        "E-odd",
        "E-unreadable",
        "E-unstored",
    ] {
        assert!(logged.contains(expected), "no {expected} in:\n{logged}");
    }
    for private in ["private words", "xapp-", "ticket"] {
        assert!(!logged.contains(private), "{private} in:\n{logged}");
    }
}
