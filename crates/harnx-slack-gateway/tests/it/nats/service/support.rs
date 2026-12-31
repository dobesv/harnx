// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::{inbox::support::until, sync::support::World};
use crate::{
    fake_slack::{Acked, FakeSlack},
    support::settings,
};
use harnx_healthz::Readiness;
use harnx_slack_gateway::{cli::Settings, run, slack::ThreadRef};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    io::copy,
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

/// A running gateway, with the timings it has in production.
pub struct Service {
    pub readiness: Readiness,
    shutdown: CancellationToken,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Service {
    pub fn start(slack: &FakeSlack) -> Self {
        let settings = Settings {
            slack_api_url: Some(slack.url.clone()),
            ..settings()
        };
        let readiness = Readiness::default();
        let shutdown = CancellationToken::new();
        Self {
            task: tokio::spawn(run(settings, readiness.clone(), shutdown.clone())),
            readiness,
            shutdown,
        }
    }

    pub async fn started(slack: &FakeSlack) -> Self {
        let service = Self::start(slack);
        service.wait_until_ready(true).await;
        service
    }

    pub async fn wait_until_ready(&self, ready: bool) {
        let what = format!("ready is {ready}");
        until(&what, async || self.readiness.is_ready() == ready).await;
    }

    pub fn begin_shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Wait until it ends by itself.
    pub async fn end(self) -> anyhow::Result<()> {
        self.task.await.unwrap()
    }

    pub async fn stop(self) {
        self.begin_shutdown();
        self.end().await.unwrap();
    }
}

/// A thread that a DM with this number starts.
pub fn thread(number: usize) -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: format!("1700000700.{number:06}"),
    }
}

/// Send the DM that starts the thread with this number, again and again until it is acked, as
/// Slack does.
pub async fn send_dm(slack: &FakeSlack, number: usize, text: &str) {
    until("the DM is acked", async || {
        send_dm_once(slack, number, text).await == Acked::Yes
    })
    .await;
}

pub async fn send_dm_once(slack: &FakeSlack, number: usize, text: &str) -> Acked {
    let ts = thread(number).ts;
    slack
        .send_event(&format!("Ev{number}"), dm(&ts, text))
        .await
}

/// Reply in the thread with this number. The reply is acked at once.
pub async fn reply_in(slack: &FakeSlack, number: usize, text: &str) {
    let mut reply = dm(&format!("1700000800.{number:06}"), text);
    reply["thread_ts"] = thread(number).ts.into();
    let sent = slack.send_event(&format!("EvReply{number}"), reply).await;
    assert_eq!(sent, Acked::Yes);
}

fn dm(ts: &str, text: &str) -> Value {
    json!({
        "type": "message",
        "channel": "D1",
        "channel_type": "im",
        "user": "U1",
        "ts": ts,
        "text": text,
    })
}

impl World {
    /// Let the model talk until the thread with this number shows some of it.
    pub async fn talk_until_shown(&self, number: usize) {
        until("the thread shows live text", async || {
            self.model.go();
            tokio::time::sleep(Duration::from_millis(200)).await;
            !self.slack.thread_text(&thread(number)).is_empty()
        })
        .await;
    }
}

/// The gateway's metrics, from the whole process.
pub struct Metrics(Snapshotter);

impl Metrics {
    /// Only one test in a process can do this.
    pub fn install() -> Self {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        recorder.install().unwrap();
        Self(snapshotter)
    }

    /// Each series as `name{label=value,...}` with its value, or how many were observed since
    /// the last call.
    pub fn read(&self) -> BTreeMap<String, f64> {
        let series = self.0.snapshot().into_vec().into_iter();
        let ours = series.filter(|(key, ..)| key.key().name().starts_with("harnx_slack_"));
        ours.map(|(key, _, _, value)| {
            let labels = key.key().labels();
            let labels: Vec<_> = labels
                .map(|label| format!("{}={}", label.key(), label.value()))
                .collect();
            let value = match value {
                DebugValue::Counter(count) => count as f64,
                DebugValue::Gauge(value) => value.into_inner(),
                DebugValue::Histogram(values) => values.len() as f64,
            };
            let name = key.key().name();
            (format!("{name}{{{}}}", labels.join(",")), value)
        })
        .collect()
    }
}

/// Passes on what is said between a client and a server, until it freezes. Then the connection
/// stays open and nobody answers.
pub struct Relay {
    pub address: String,
    frozen: watch::Sender<bool>,
}

impl Relay {
    /// `server` is `host:port`.
    pub async fn start(server: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (frozen, freezing) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(&server).await.unwrap();
                tokio::spawn(relay(client, server, freezing.clone()));
            }
        });
        Self { address, frozen }
    }

    pub fn freeze(&self) {
        self.frozen.send_replace(true);
    }
}

async fn relay(client: TcpStream, server: TcpStream, mut frozen: watch::Receiver<bool>) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    tokio::select! {
        _ = copy(&mut from_client, &mut to_server) => return,
        _ = copy(&mut from_server, &mut to_client) => return,
        _ = frozen.wait_for(|frozen| *frozen) => {}
    }
    std::future::pending::<()>().await;
}
