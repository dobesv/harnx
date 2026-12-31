// SPDX-License-Identifier: MIT OR Apache-2.0

use async_nats::jetstream;
use futures_util::{future::BoxFuture, FutureExt};
use harnx_slack_gateway::{
    inbox::{run_inbox, Attempt, DmEvent, HandleDm, Handled, Inbox, InboxTimings, STREAM},
    slack::ThreadRef,
};
use harnx_test_bins::NatsServerHandle;
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// How long a test waits for something before it fails. Only a broken gateway takes this long.
const LIMIT: Duration = Duration::from_secs(60);

/// Wait until `check` says yes.
pub async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let checking = async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(LIMIT, checking).await;
    waited.unwrap_or_else(|_| panic!("waited too long until {what}"));
}

pub struct Broker {
    pub server: NatsServerHandle,
    pub js: jetstream::Context,
}

impl Broker {
    /// `None` when `nats-server` is missing.
    pub async fn start() -> Option<Self> {
        Self::with_config("").await
    }

    pub async fn with_config(config: &str) -> Option<Self> {
        let server = harnx_test_bins::spawn_configured_nats_server(config)
            .await
            .unwrap()?;
        let js = connect(server.url()).await;
        Some(Self { server, js })
    }

    /// Another replica's inbox, with a connection of its own.
    pub async fn inbox(&self, timings: InboxTimings) -> Inbox {
        open_inbox(self.server.url(), timings).await
    }

    /// How many messages are stored.
    pub async fn stored(&self) -> u64 {
        let stream = self.js.get_stream(STREAM).await.unwrap();
        stream.cached_info().state.messages
    }

    pub async fn wait_until_empty(&self) {
        until("the stream is empty", async || self.stored().await == 0).await;
    }
}

pub async fn connect(url: &str) -> jetstream::Context {
    jetstream::new(async_nats::connect(url).await.unwrap())
}

pub async fn open_inbox(url: &str, timings: InboxTimings) -> Inbox {
    let inbox = Inbox::open(&connect(url).await, 1).await.unwrap();
    inbox.with_timings(timings)
}

/// Timings that keep the waits for another look at a thread short.
pub fn quick() -> InboxTimings {
    InboxTimings {
        busy_delay: Duration::from_millis(50),
        retry_delay: Duration::from_millis(100),
        ..Default::default()
    }
}

/// The message `event_id` in the thread whose number is `thread`.
pub fn event(thread: u32, event_id: &str) -> DmEvent {
    DmEvent {
        event_id: event_id.into(),
        team: "T1".into(),
        user: "U1".into(),
        thread: ThreadRef {
            channel: "D1".into(),
            ts: format!("1700000000.{thread:06}"),
        },
        ts: "1700000001.000100".into(),
        text: "hello".into(),
        has_files: false,
    }
}

/// A handler that notes each message it gets and then does what `handle` says.
pub struct Handler {
    seen: Mutex<Vec<(String, Attempt)>>,
    handle: Box<dyn Fn(DmEvent) -> BoxFuture<'static, Handled> + Send + Sync>,
}

impl Handler {
    pub fn new<F: Future<Output = Handled> + Send + 'static>(
        handle: impl Fn(DmEvent) -> F + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::default(),
            handle: Box::new(move |event| handle(event).boxed()),
        })
    }

    /// A handler that is done at once.
    pub fn instant() -> Arc<Self> {
        Self::new(|_| async { Handled::Done })
    }

    pub fn attempts(&self) -> Vec<(String, Attempt)> {
        self.seen.lock().unwrap().clone()
    }

    /// The events in the order in which their handling began.
    pub fn seen(&self) -> Vec<String> {
        self.attempts().into_iter().map(|(id, _)| id).collect()
    }

    /// Wait until handling has begun this many times.
    pub async fn wait_for(&self, count: usize) {
        let what = format!("{count} events are handled");
        until(&what, async || self.seen().len() >= count).await;
    }
}

impl HandleDm for Handler {
    async fn handle(&self, event: DmEvent, attempt: Attempt) -> Handled {
        let entry = (event.event_id.clone(), attempt);
        self.seen.lock().unwrap().push(entry);
        (self.handle)(event).await
    }
}

/// A running `run_inbox`.
pub struct Replica {
    shutdown: CancellationToken,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Replica {
    pub fn start(inbox: Inbox, handler: Arc<impl HandleDm>) -> Self {
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(run_inbox(inbox, handler, shutdown.clone()));
        Self { shutdown, task }
    }

    /// Run for as long as the runtime does.
    pub async fn stop_never(self) {
        self.task.await.unwrap().unwrap();
    }

    pub fn begin_shutdown(&self) {
        self.shutdown.cancel();
    }

    pub fn has_stopped(&self) -> bool {
        self.task.is_finished()
    }

    pub async fn stop(self) {
        self.shutdown.cancel();
        self.task.await.unwrap().unwrap();
    }
}

/// Send a message that a mapping of the broker diverted to `from` on to `to`, from where another
/// mapping takes it to its stream.
pub async fn pass_on(
    client: &async_nats::Client,
    message: async_nats::Message,
    from: &str,
    to: &str,
) {
    let key = message.subject.strip_prefix(from).unwrap();
    let passed_on = client.publish_with_reply_and_headers(
        format!("{to}{key}"),
        message.reply.unwrap(),
        message.headers.unwrap_or_default(),
        message.payload,
    );
    passed_on.await.unwrap();
}

/// Keeps what the gateway logs.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<String>>);

impl Log {
    /// Only one test in a process can do this.
    pub fn install() -> Self {
        let log = Self::default();
        log::set_boxed_logger(Box::new(log.clone())).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
        log
    }

    pub fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

impl log::Log for Log {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target().starts_with("harnx")
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {}\n", record.level(), record.args());
            self.0.lock().unwrap().push_str(&line);
        }
    }

    fn flush(&self) {}
}
