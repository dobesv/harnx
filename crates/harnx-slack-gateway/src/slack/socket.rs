// SPDX-License-Identifier: MIT OR Apache-2.0

//! Receiving Slack's events over Socket Mode.
//!
//! The Slack library has a client for this, but it waits without limit for a connection, reports
//! neither that nor a lost connection, and logs addresses with their tickets. A connect that hangs
//! would leave the gateway deaf without anyone knowing.

mod connection;

use super::Slack;
use crate::{
    cli::Settings,
    inbox::{dm_from_push, Inbox},
    metrics::{self, EventResult},
};
use anyhow::Result;
use async_nats::rustls::ClientConfig;
use connection::{tls_config, Connection, Lost};
use serde::Deserialize;
use serde_json::{json, Value};
use slack_morphism::prelude::{SlackEventCallbackBody, SlackPushEventCallback};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;

/// Tests shorten these.
#[derive(Clone, Debug)]
pub struct SocketTimings {
    /// How long asking for an address may take, and then opening the connection up to Slack's
    /// greeting.
    pub connect: Duration,
    /// How often to ask Slack for a sign of life.
    pub ping: Duration,
    /// How long Slack may give none before the connection counts as lost.
    pub silence: Duration,
    /// The pause before connecting again. It doubles with each attempt in a row that fails or
    /// doesn't last.
    pub first_pause: Duration,
    pub longest_pause: Duration,
}

const DEFAULT_TIMINGS: SocketTimings = SocketTimings {
    connect: Duration::from_secs(15),
    ping: Duration::from_secs(15),
    silence: Duration::from_secs(60),
    first_pause: Duration::from_secs(1),
    longest_pause: Duration::from_secs(30),
};

impl Default for SocketTimings {
    fn default() -> Self {
        DEFAULT_TIMINGS
    }
}

impl SocketTimings {
    /// The pause before connecting again, after a connection or an attempt that lasted this long.
    fn next_pause(&self, previous: Duration, lasted: Duration) -> Duration {
        if lasted >= self.longest_pause {
            Duration::ZERO
        } else {
            (previous * 2).clamp(self.first_pause, self.longest_pause)
        }
    }
}

/// The gateway's Socket Mode connections. Slack sends each event over one of them.
pub struct Socket {
    slack: Slack,
    tls: Arc<ClientConfig>,
    inbox: Inbox,
    connections: usize,
    timings: SocketTimings,
    open: watch::Sender<usize>,
}

impl Socket {
    pub fn new(settings: &Settings, inbox: Inbox) -> Result<Self> {
        Ok(Self {
            slack: Slack::for_app(settings)?,
            tls: tls_config()?,
            inbox,
            connections: settings.connections,
            timings: SocketTimings::default(),
            open: watch::Sender::new(0),
        })
    }

    pub fn with_timings(mut self, timings: SocketTimings) -> Self {
        self.slack = self.slack.with_call_timeout(timings.connect);
        self.timings = timings;
        self
    }

    /// How many connections are open, counted from Slack's greeting on.
    pub fn open_connections(&self) -> watch::Receiver<usize> {
        self.open.subscribe()
    }

    /// Store the DMs people send in the inbox until `shutdown`. Slack can close the connections at
    /// any time, and this opens new ones for as long as it runs.
    pub async fn run(self, shutdown: CancellationToken) {
        let connections =
            (1..=self.connections).map(|number| self.stay_connected(number, &shutdown));
        futures_util::future::join_all(connections).await;
    }

    async fn stay_connected(&self, number: usize, shutdown: &CancellationToken) {
        let mut backoff = Duration::ZERO;
        loop {
            let started = Instant::now();
            let Err(lost) = self.connect_and_receive(number, shutdown).await else {
                return;
            };
            backoff = self.timings.next_pause(backoff, started.elapsed());
            let pause = backoff.max(lost.retry_after());
            log::log!(
                lost.level(),
                "Slack connection {number}: {lost}; connecting again in {pause:?}"
            );
            let waited = shutdown.run_until_cancelled(tokio::time::sleep(pause));
            if waited.await.is_none() {
                return;
            }
        }
    }

    /// Open a connection and use it until it is lost or `shutdown`.
    async fn connect_and_receive(
        &self,
        number: usize,
        shutdown: &CancellationToken,
    ) -> Result<(), Lost> {
        let connecting = Connection::open(&self.slack, self.tls.clone(), &self.timings);
        let Some(connection) = shutdown.run_until_cancelled(connecting).await else {
            return Ok(());
        };
        let mut connection = connection?;
        log::info!("Slack connection {number} is open");
        self.open.send_modify(|open| *open += 1);
        let received = self.receive(&mut connection, shutdown).await;
        self.open.send_modify(|open| *open -= 1);
        connection.close().await;
        if received.is_ok() {
            log::info!("Slack connection {number} is closed, because the gateway stops");
        }
        received
    }

    async fn receive(
        &self,
        connection: &mut Connection,
        shutdown: &CancellationToken,
    ) -> Result<(), Lost> {
        while let Some(frame) = shutdown.run_until_cancelled(connection.next()).await {
            // Not cut off by `shutdown`, so that Slack doesn't send a stored event again.
            if let Some(acknowledgement) = self.answer(&frame?).await? {
                connection.send(acknowledgement).await?;
            }
        }
        Ok(())
    }

    /// Do what a frame asks. Returns the acknowledgement, if Slack should get one.
    async fn answer(&self, frame: &str) -> Result<Option<String>, Lost> {
        let Ok(frame) = serde_json::from_str::<Frame>(frame) else {
            log::warn!("ignoring an unreadable frame from Slack");
            return Ok(None);
        };
        match frame.kind.as_str() {
            "disconnect" => return Err(Lost::Asked(frame.reason.unwrap_or_default())),
            "events_api" if !self.store(frame.payload).await => return Ok(None),
            // Nothing else is of use yet, and Slack repeats what isn't acknowledged.
            _ => {}
        }
        let acknowledgement = |id| json!({ "envelope_id": id }).to_string();
        Ok(frame.envelope_id.map(acknowledgement))
    }

    /// Store the DM in an event. False when Slack should send the event again.
    async fn store(&self, payload: Value) -> bool {
        let id = payload["event_id"].as_str().unwrap_or("without an ID");
        let id = id.to_owned();
        let Some(event) = read_event(payload) else {
            log::warn!("ignoring the unreadable Slack event {id}");
            return true;
        };
        let Some(dm) = dm_from_push(&event) else {
            return true;
        };
        let stored = self.inbox.save(&dm).await;
        if let Err(error) = &stored {
            metrics::event(EventResult::NotStored);
            log::warn!("the Slack event {id} is not stored, Slack will send it again: {error:#}");
        }
        stored.is_ok()
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: String,
    envelope_id: Option<String>,
    #[serde(default)]
    payload: Value,
    /// Why Slack wants to disconnect.
    reason: Option<String>,
}

/// Read an event so that a detail the library doesn't expect can't cost a person's message.
fn read_event(mut payload: Value) -> Option<SlackPushEventCallback> {
    // The library refuses the whole event for an authorization it can't read.
    payload.as_object_mut()?.remove("authorizations");
    let body = payload["event"].clone();
    let mut event: SlackPushEventCallback = serde_json::from_value(payload).ok()?;
    // It drops a message's text for a file or attachment it can't read.
    event.event = SlackEventCallbackBody::Unknown(body);
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pause_grows_until_a_connection_lasts() {
        let timings = SocketTimings::default();
        let seconds = Duration::from_secs;
        let mut pause = Duration::ZERO;
        let mut pauses = Vec::new();
        for lasted in [0, 1, 0, 0, 29, 0, 0, 30, 0] {
            pause = timings.next_pause(pause, seconds(lasted));
            pauses.push(pause.as_secs());
        }
        assert_eq!(pauses, [1, 2, 4, 8, 16, 30, 30, 0, 1]);
    }
}
