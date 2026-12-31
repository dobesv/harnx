// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fake's Socket Mode connections.

use axum::extract::ws::{Message, WebSocket};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

/// How long Slack waits for an acknowledgement.
const ACK_TIME: Duration = Duration::from_secs(3);
const CONNECT_TIME: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Acked {
    Yes,
    No,
}

/// A way in which Slack ends a connection.
#[derive(Clone, Copy, Debug)]
pub enum Hangup {
    /// It asks the app to disconnect, for this reason, and sends no more events.
    Ask(&'static str),
    /// It closes the WebSocket.
    Close,
    /// The network connection breaks.
    Break,
    /// It says nothing any more and doesn't answer.
    FallSilent,
}

enum Step {
    Send(Value),
    HangUp(Hangup),
}

#[derive(Default)]
pub struct Sockets {
    connections: Mutex<Connections>,
    /// Whether new connections have to wait for their greeting.
    silent: watch::Sender<bool>,
}

#[derive(Default)]
struct Connections {
    /// The connections that get events, by number, with what to do on each.
    open: Vec<(usize, mpsc::UnboundedSender<Step>)>,
    opened: usize,
    sent: usize,
    /// The events that wait for an acknowledgement, by envelope ID.
    waiting: HashMap<String, oneshot::Sender<()>>,
}

impl Connections {
    /// Add a connection. Slack greets it before anything else.
    fn add(&mut self) -> (usize, mpsc::UnboundedReceiver<Step>) {
        let (steps, next_steps) = mpsc::unbounded_channel();
        self.opened += 1;
        let hello = json!({
            "type": "hello",
            "connection_info": { "app_id": "A1" },
            "num_connections": self.open.len() + 1,
            "debug_info": { "host": "fake", "approximate_connection_time": 3600 },
        });
        steps.send(Step::Send(hello)).unwrap();
        self.open.push((self.opened, steps));
        (self.opened, next_steps)
    }

    /// Send a frame that wants an acknowledgement to one connection, taking turns.
    fn send(&mut self, mut frame: Value) -> (String, oneshot::Receiver<()>) {
        self.sent += 1;
        let envelope_id = format!("envelope-{}", self.sent);
        frame["envelope_id"] = json!(envelope_id);
        let (_, steps) = &self.open[self.sent % self.open.len()];
        // Fails when the connection is closing. The event is then lost, as it can be with Slack.
        let _ = steps.send(Step::Send(frame));
        let (acked, ack) = oneshot::channel();
        self.waiting.insert(envelope_id.clone(), acked);
        (envelope_id, ack)
    }
}

impl Sockets {
    fn connections(&self) -> MutexGuard<'_, Connections> {
        self.connections.lock().unwrap()
    }

    pub async fn send_event(&self, event_id: &str, event: Value) -> Acked {
        self.send_frame(json!({
            "type": "events_api",
            "accepts_response_payload": false,
            "retry_attempt": 0,
            "retry_reason": "",
            "payload": {
                "type": "event_callback",
                "team_id": "T1",
                "api_app_id": "A1",
                "event_id": event_id,
                "event_time": 1_800_000_000,
                "event": event,
            },
        }))
        .await
    }

    pub async fn send_frame(&self, frame: Value) -> Acked {
        let (envelope_id, ack) =
            tokio::time::timeout(CONNECT_TIME, self.send_once_connected(frame))
                .await
                .expect("no Socket Mode connection was opened");
        match tokio::time::timeout(ACK_TIME, ack).await {
            Ok(Ok(())) => Acked::Yes,
            _ => {
                self.connections().waiting.remove(&envelope_id);
                Acked::No
            }
        }
    }

    async fn send_once_connected(&self, frame: Value) -> (String, oneshot::Receiver<()>) {
        loop {
            {
                let mut connections = self.connections();
                if !connections.open.is_empty() {
                    return connections.send(frame);
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn open(&self) -> usize {
        self.connections().open.len()
    }

    /// Connections opened so far, also those that ended.
    pub fn opened(&self) -> usize {
        self.connections().opened
    }

    pub fn be_silent(&self, silent: bool) {
        self.silent.send_replace(silent);
    }

    pub fn hang_up(&self, hangup: Hangup) {
        for (_, steps) in self.connections().open.drain(..) {
            let _ = steps.send(Step::HangUp(hangup));
        }
    }

    /// Exchange frames until the client disconnects.
    pub async fn serve(&self, mut socket: WebSocket) {
        let mut silent = self.silent.subscribe();
        silent.wait_for(|silent| !silent).await.unwrap();
        let (number, mut steps) = self.connections().add();
        loop {
            tokio::select! {
                Some(step) = steps.recv() => {
                    let message = match step {
                        Step::Send(frame) => Message::text(frame.to_string()),
                        Step::HangUp(Hangup::Ask(reason)) => Message::text(
                            json!({
                                "type": "disconnect",
                                "reason": reason,
                                "debug_info": { "host": "fake" },
                            })
                            .to_string(),
                        ),
                        Step::HangUp(Hangup::Close) => Message::Close(None),
                        Step::HangUp(Hangup::Break) => break,
                        Step::HangUp(Hangup::FallSilent) => std::future::pending().await,
                    };
                    if socket.send(message).await.is_err() {
                        break;
                    }
                }
                received = socket.recv() => match received {
                    Some(Ok(Message::Text(frame))) => self.acknowledge(&frame),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    _ => break,
                },
            }
        }
        self.connections().open.retain(|(open, _)| *open != number);
    }

    fn acknowledge(&self, frame: &str) {
        let frame: Value = serde_json::from_str(frame).unwrap();
        let envelope_id = frame["envelope_id"].as_str().unwrap();
        if let Some(acked) = self.connections().waiting.remove(envelope_id) {
            let _ = acked.send(());
        }
    }
}
