// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fake against the Slack library's own Socket Mode client.

use super::{Acked, FakeSlack};
use crate::support::settings;
use harnx_slack_gateway::{cli::Settings, slack::client::open_client};
use serde_json::{json, Value};
use slack_morphism::prelude::*;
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
