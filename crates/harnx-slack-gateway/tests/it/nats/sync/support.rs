// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    super::{
        inbox::support::{pass_on, until, Log},
        prompt::support::{people, thread, Gateway, Setup},
    },
    model::Model,
    tools::{serve, Tools},
};
use crate::support::settings;
use futures_util::StreamExt;
use harnx_core::{
    abort::create_abort_signal, instance::HARNX_SERVER_SCOPE, session::SessionLogEntry,
};
use harnx_runtime::{
    config::{Config, ConfigLock},
    nats_event_sink::events_subject,
    nats_session_metadata::SessionInitializer,
    nats_worker::{run_worker_daemon, worker_ready_subject, WorkerDaemonConfig},
    session_notices, NatsSession, NatsSessionConfig, SessionActivationRoute,
};
use harnx_slack_gateway::{
    cli::Settings,
    harnx::Harnx,
    prompt::LISTENER,
    records::{Records, SyncRecord, ThreadRecord, BUCKET},
    reply,
    sign::SignTimings,
    slack::{Slack, ThreadRef},
    sync::{run_sync, SyncDeps, SyncTimings},
};
use std::{
    ops::Deref,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{runtime::Runtime, task::JoinHandle};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

/// Timings that keep the waits for another look at a session short.
pub fn quick() -> SyncTimings {
    SyncTimings {
        lease: Duration::from_secs(3),
        busy_delay: Duration::from_millis(100),
        first_retry: Duration::from_millis(100),
        longest_retry: Duration::from_secs(1),
        hand_over: Duration::from_secs(2),
        reply: reply::Timings {
            flush_interval: Duration::from_millis(50),
            retry_time: Duration::from_millis(300),
            first_retry: Duration::from_millis(100),
            ..Default::default()
        },
        sign: SignTimings {
            call: Duration::from_millis(300),
            end: Duration::from_secs(4),
            first_retry: Duration::from_millis(100),
        },
        ..Default::default()
    }
}

/// A gateway's surroundings: a broker, a fake Slack, a worker whose model does what the test says,
/// and the DM handler. Replicas that keep threads in sync are started by the test.
// qual:allow(srp, god_struct) reason: "test fixture: most helpers reach the broker through Deref, which rustqual can't see."
pub struct World {
    pub gateway: Gateway,
    pub model: Arc<Model>,
    /// Only [`World::with_tools`] offers them.
    pub tools: Arc<Tools>,
    _worker: AbortOnDropHandle<anyhow::Result<()>>,
    _tool_server: Option<AbortOnDropHandle<anyhow::Result<()>>>,
}

impl Deref for World {
    type Target = Gateway;

    fn deref(&self) -> &Gateway {
        &self.gateway
    }
}

/// Never asked anything, because the test says what the model answers.
const PROVIDER: &str = "\
type: openai
api_key: sk-test
models:
  - name: test-model
    type: chat
    max_input_tokens: 4096
";

impl World {
    /// `None` when `nats-server` is missing.
    pub async fn start() -> Option<Self> {
        Self::with_helper("").await
    }

    /// The same, with these lines in the settings of the agent `helper`.
    pub async fn with_helper(settings: &str) -> Option<Self> {
        Self::with_agents(settings, "").await
    }

    /// The same, with these lines in the settings of `helper` and `coder`.
    pub async fn with_agents(helper: &str, coder: &str) -> Option<Self> {
        let gateway = Gateway::start().await?;
        Some(Self::around(gateway, [helper, coder]).await)
    }

    /// The same, and the agents can call the tools of [`Tools`] too.
    pub async fn with_tools(helper: &str, coder: &str) -> Option<Self> {
        let gateway = Gateway::start().await?;
        Some(Self::with_tools_around(gateway, [helper, coder]).await)
    }

    /// The same with a broker that has this configuration.
    pub async fn with_broker(broker_config: String, helper: &str) -> Option<Self> {
        let setup = Setup {
            broker_config,
            ..Default::default()
        };
        let gateway = Gateway::with(setup).await?;
        Some(Self::around(gateway, [helper, ""]).await)
    }

    /// The same with a broker that has these lines in its configuration, and something that
    /// passes on what they divert.
    pub async fn with_relay(
        broker_config: String,
        start_relay: impl AsyncFnOnce(async_nats::Client),
    ) -> Option<Self> {
        let setup = Setup {
            broker_config,
            ..Default::default()
        };
        let gateway = Gateway::with_relay(setup, start_relay).await?;
        Some(Self::around(gateway, [""; 2]).await)
    }

    /// The same with a broker whose messages to `subject` and its last `tokens` tokens can be
    /// refused.
    pub async fn with_refusals(subject: &str, tokens: usize) -> Option<(Self, Arc<Refusals>)> {
        let (gateway, refusals) = refusing_gateway(subject, tokens).await?;
        Some((Self::around(gateway, [""; 2]).await, refusals))
    }

    /// The same as [`World::with_tools`], and saving how far a thread is can be refused.
    pub async fn with_tools_and_refusals(helper: &str) -> Option<(Self, Arc<Refusals>)> {
        let (gateway, refusals) = refusing_gateway(SAVES.0, SAVES.1).await?;
        Some((
            Self::with_tools_around(gateway, [helper, ""]).await,
            refusals,
        ))
    }

    async fn with_tools_around(gateway: Gateway, agents: [&str; 2]) -> Self {
        let tools = Arc::new(Tools::default());
        let server = serve(&tools, &gateway.broker).await;
        let mut world = Self::around(gateway, agents).await;
        (world.tools, world._tool_server) = (tools, Some(server));
        world
    }

    async fn around(gateway: Gateway, [helper, coder]: [&str; 2]) -> Self {
        let config = &gateway.config;
        config.write("config.yaml", "model: openai:test-model\nstream: false\n");
        config.write("clients/openai.yaml", PROVIDER);
        for (agent, settings) in [("helper", helper), ("coder", coder)] {
            let content = format!("---\nmodel: openai:test-model\n{settings}---\nHelp.\n");
            config.write(format!("agents/{agent}.md"), &content);
        }
        let model = Model::new();
        let worker = start_worker(&gateway, &model).await;
        Self {
            gateway,
            model,
            tools: Arc::default(),
            _worker: AbortOnDropHandle::new(worker),
            _tool_server: None,
        }
    }

    /// The session `id` of `agent`, which [`thread`] follows.
    pub async fn followed_session(&self, agent: &str, id: &str) -> ThreadRecord {
        self.session_for(thread(), agent, id).await
    }

    pub async fn session_for(&self, thread: ThreadRef, agent: &str, id: &str) -> ThreadRecord {
        let session = self.open_session(agent, id).await;
        let record = ThreadRecord {
            agent: agent.into(),
            session_id: id.into(),
            storage_key: session.storage_key().into(),
            user: "U1".into(),
            team: "T1".into(),
            session_created: true,
            first_message: thread.ts.clone(),
        };
        let writing = self.records.put_thread(&thread, None, &record);
        writing.await.unwrap();
        self.follow(&record, thread).await;
        record
    }

    /// Have one more thread follow a session.
    pub async fn follow(&self, session: &ThreadRecord, thread: ThreadRef) {
        let owner = session.clone();
        let record = SyncRecord {
            thread: Some(thread),
            user: owner.user,
            team: owner.team,
            agent: owner.agent,
            session_id: owner.session_id,
            ..Default::default()
        };
        self.records.add_sync(&record).await.unwrap();
        let metadata = &self.harnx.metadata;
        let listening = metadata.add_session_listener(&session.storage_key, LISTENER);
        listening.await.unwrap();
    }

    /// Open a session, creating it for the person `U1` when it is missing.
    pub async fn open_session(&self, agent: &str, id: &str) -> NatsSession {
        self.open_session_of("U1", agent, id).await
    }

    pub async fn open_session_of(&self, user: &str, agent: &str, id: &str) -> NatsSession {
        let initializer = SessionInitializer::named(agent, Default::default());
        let config = NatsSessionConfig {
            cluster: "shared".into(),
            initializer: initializer.with_user_id(format!("slack:T1:{user}")),
            session_id: Some(id.into()),
            activation_route: SessionActivationRoute::ClusterShared,
        };
        let js = self.harnx.js.clone();
        let session = NatsSession::new(config, js.client(), js, create_abort_signal()).await;
        session.unwrap()
    }

    /// Send a prompt from another client than Slack. During a turn it joins that.
    pub async fn prompt(&self, session: &ThreadRecord, text: &str) {
        let client = self.open_session(&session.agent, &session.session_id).await;
        let client = client.with_external_admission().with_steering_admission();
        // harnx refuses a prompt for a moment while a turn ends.
        until("the prompt is taken", async || {
            let sent = client.clone().enqueue_text(text).await;
            sent.and_then(|sent| sent.into_activation_result()).is_ok()
        })
        .await;
    }

    /// Send a prompt from another client and wait until the thread shows it. From then on no live
    /// text is missed.
    pub async fn show_prompt(&self, session: &ThreadRecord, text: &str) {
        self.prompt(session, text).await;
        let shown = quoted(text);
        let is_shown = async || self.answers().concat().ends_with(&shown);
        until("the thread shows the prompt", is_shown).await;
    }

    /// Wait until somebody gets the session's live events.
    pub async fn wait_for_follower(&self, storage_key: &str) {
        let is_followed = async || self.is_followed(storage_key).await;
        until("a replica follows the session", is_followed).await;
    }

    pub async fn is_followed(&self, storage_key: &str) -> bool {
        let question = async_nats::Request::new()
            .payload("not an event".into())
            .timeout(Some(Duration::from_millis(100)));
        let client = self.harnx.js.client();
        let answer = client.send_request(events_subject(storage_key), question);
        // Nobody answers, but only without a subscriber does NATS say so.
        let error = answer.await.unwrap_err();
        error.kind() != async_nats::client::RequestErrorKind::NoResponders
    }

    /// Wait until the thread's messages are these.
    pub async fn wait_for_answers(&self, expected: &[&str]) {
        self.wait_for_text_of(&thread(), expected).await;
    }

    pub async fn wait_for_text_of(&self, thread: &ThreadRef, expected: &[&str]) {
        let arrived = async || self.slack.thread_text(thread) == expected;
        let waiting = async {
            while !arrived().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(60), waiting)
            .await
            .is_err()
        {
            assert_eq!(self.slack.thread_text(thread), expected);
        }
    }

    /// Wait until the sync record says that this much of a passage was sent.
    pub async fn wait_for_saved_passage(&self, passage: &str) {
        until("the passage is saved", async || {
            self.sync_records().await[0].passage == passage
        })
        .await;
    }

    pub async fn notify(&self, storage_key: &str) {
        let js = &self.harnx.js;
        let sent = session_notices::publish(js, 1, LISTENER, storage_key);
        sent.await.unwrap();
    }

    /// How many notices are waiting, or being worked on.
    pub async fn open_notices(&self) -> u64 {
        let consumer = session_notices::consumer(&self.harnx.js, 1, LISTENER).await;
        let info = consumer.unwrap().get_info().await.unwrap();
        info.num_pending + info.num_ack_pending as u64
    }

    /// The number of the last notice that was answered for good, like all before it.
    pub async fn last_handled_notice(&self) -> u64 {
        let consumer = session_notices::consumer(&self.harnx.js, 1, LISTENER).await;
        let info = consumer.unwrap().get_info().await.unwrap();
        info.ack_floor.stream_sequence
    }

    /// Wait until every notice was answered for good.
    pub async fn wait_until_done(&self) {
        let is_done = async || self.open_notices().await == 0;
        until("every notice is acked", is_done).await;
    }

    pub async fn deps(&self, timings: SyncTimings) -> SyncDeps {
        deps(self.slack.url.clone(), timings).await
    }

    pub async fn replica(&self) -> Replica {
        self.replica_with(quick(), 50).await
    }

    pub async fn replica_with(&self, timings: SyncTimings, max_threads: usize) -> Replica {
        Replica::start(self.slack.url.clone(), timings, max_threads).await
    }

    /// Wait until this many turns of the session are over.
    pub async fn wait_for_turn(&self, session: &ThreadRecord, count: usize) {
        let log = self.log(&session.storage_key);
        until("the turn is over", async || {
            let entries = log.load_events_latest_async().await.unwrap();
            let ends = entries.iter().filter(|(_, entry)| is_turn_end(entry));
            ends.count() == count
        })
        .await;
    }

    /// Undo [`Gateway::refuse_records`].
    pub async fn accept_records(&self) {
        let stream = self.harnx.js.get_stream(format!("KV_{BUCKET}")).await;
        let mut config = stream.unwrap().cached_info().config.clone();
        config.max_message_size = -1;
        self.harnx.js.update_stream(config).await.unwrap();
    }

    /// How often the thread's status was set to this.
    pub fn times_set(&self, status: &str) -> usize {
        let statuses = self.statuses();
        statuses.iter().filter(|set| *set == status).count()
    }

    /// The calls that wrote text to Slack.
    pub fn writes(&self) -> usize {
        let methods = [
            "chat.startStream",
            "chat.appendStream",
            "chat.stopStream",
            "chat.postMessage",
        ];
        methods
            .iter()
            .map(|method| self.slack.calls(method).len())
            .sum()
    }
}

fn is_turn_end(entry: &SessionLogEntry) -> bool {
    matches!(entry, SessionLogEntry::TurnEnd { .. })
}

/// How the thread shows another client's prompt.
pub fn quoted(text: &str) -> String {
    format!("> *From another client:* {text}")
}

/// The same, followed by the answer.
pub fn answered(prompt: &str, answer: &str) -> String {
    format!("{}\n\n{answer}", quoted(prompt))
}

pub fn another_thread(number: u32) -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: format!("1700000500.{number:06}"),
    }
}

async fn start_worker(gateway: &Gateway, model: &Arc<Model>) -> JoinHandle<anyhow::Result<()>> {
    let config = Config::load_from_file(&Config::config_file()).unwrap();
    let config = Arc::new(ConfigLock::new(config));
    let client = gateway.harnx.js.client();
    let mut ready = client
        .subscribe(worker_ready_subject("shared"))
        .await
        .unwrap();
    client.flush().await.unwrap();
    // A worker that starts tool servers itself looks for no others.
    let daemon = match std::env::var_os(HARNX_SERVER_SCOPE) {
        Some(_) => WorkerDaemonConfig::new("shared", "worker-1"),
        None => WorkerDaemonConfig::managing("shared", "worker-1"),
    };
    let running = run_worker_daemon(config, daemon, Some(model.call_fn()), None);
    let worker = tokio::spawn(running);
    let is_ready = tokio::time::timeout(Duration::from_secs(60), ready.next()).await;
    is_ready.expect("the worker starts").unwrap();
    worker
}

async fn deps(slack_url: url::Url, timings: SyncTimings) -> SyncDeps {
    let settings = Settings {
        slack_api_url: Some(slack_url),
        ..settings()
    };
    let harnx = Harnx::connect(&settings, create_abort_signal()).await;
    let harnx = Arc::new(harnx.unwrap());
    SyncDeps {
        records: Records::open(&harnx.js, 1).await.unwrap(),
        people: people(&harnx),
        slack: Slack::new(&settings).unwrap(),
        web_url: Some("https://harnx.example".into()),
        timings,
        harnx,
    }
}

/// The subject and the number of tokens after it of what saves how far a thread is.
pub const SAVES: (&str, usize) = ("$KV.harnx_slack.sync", 3);

const HELD: &str = "harnx.test.held";
const PASSED_ON: &str = "harnx.test.passed_on";
/// An answer after which nobody tries the same again at once.
const REFUSAL: &str = r#"{"error": {"code": 400, "err_code": 10071,
    "description": "wrong last sequence: 1"}}"#;

async fn refusing_gateway(subject: &str, tokens: usize) -> Option<(Gateway, Arc<Refusals>)> {
    let any = ".*".repeat(tokens);
    let rest: String = (1..=tokens).map(|token| format!(".${token}")).collect();
    let broker_config = format!(
        "mappings: {{ \"{subject}{any}\": \"{HELD}{rest}\", \
         \"{PASSED_ON}{any}\": \"{subject}{rest}\" }}"
    );
    let setup = Setup {
        broker_config,
        ..Default::default()
    };
    let refusals = Arc::new(Refusals::default());
    let relay = async |client| refusals.clone().start(client).await;
    Some((Gateway::with_relay(setup, relay).await?, refusals))
}

/// Passes on what the broker diverts, or refuses it.
#[derive(Default)]
pub struct Refusals {
    are_on: AtomicBool,
    count: AtomicUsize,
}

impl Refusals {
    pub fn switch(&self, on: bool) {
        self.are_on.store(on, Ordering::SeqCst);
    }

    /// How many messages were refused.
    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    async fn start(self: Arc<Self>, client: async_nats::Client) {
        let mut messages = client.subscribe(format!("{HELD}.>")).await.unwrap();
        client.flush().await.unwrap();
        tokio::spawn(async move {
            while let Some(message) = messages.next().await {
                if self.are_on.load(Ordering::SeqCst) {
                    let refused = client.publish(message.reply.unwrap(), REFUSAL.into());
                    refused.await.unwrap();
                    self.count.fetch_add(1, Ordering::SeqCst);
                } else {
                    pass_on(&client, message, HELD, PASSED_ON).await;
                }
            }
        });
    }
}

/// A running `run_sync` with its own runtime and connection, so that it can die like a process.
// qual:allow(srp, god_struct) reason: "test fixture: a replica is stopped or dropped, and each needs other parts."
pub struct Replica {
    runtime: Option<Runtime>,
    shutdown: CancellationToken,
    task: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Replica {
    async fn start(slack_url: url::Url, timings: SyncTimings, max_threads: usize) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let shutdown = CancellationToken::new();
        let deps = runtime.spawn(deps(slack_url, timings)).await.unwrap();
        let running = run_sync(Arc::new(deps), max_threads, shutdown.clone());
        Self {
            task: Some(runtime.spawn(running)),
            runtime: Some(runtime),
            shutdown,
        }
    }

    /// Die at once, without letting go of anything.
    pub fn kill(self) {}

    pub fn begin_shutdown(&self) {
        self.shutdown.cancel();
    }

    pub async fn stop(mut self) {
        self.begin_shutdown();
        self.task.take().unwrap().await.unwrap().unwrap();
    }
}

impl Drop for Replica {
    fn drop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }
}

/// Fails when the log has any of these.
pub fn assert_not_logged(log: &Log, secrets: &[&str]) {
    let text = log.text();
    for secret in secrets {
        assert!(!text.contains(secret), "{secret} was logged");
    }
}
