//! A running worker keeps receiving activations after its JetStream stream or
//! consumer is deleted, or after the consumer is left past the stream's end.

use super::support::WorkerDaemonHandle;
use super::*;
use anyhow::Context;
use async_nats::jetstream;
use futures_util::StreamExt;
use harnx_runtime::nats_worker::{
    publish_session_activate, run_worker_daemon, SessionActivate, WorkerDaemonConfig,
};
use tokio_util::task::AbortOnDropHandle;

const STREAM: &str = "WORK_NOTIFY_local";
const CONSUMER: &str = "workers";
/// Longer than any test here waits, so only the other checks can find a fault.
const NO_PERIODIC_CHECK: Duration = Duration::from_secs(3600);

struct Fixture {
    server: crate::common::NatsServerHandle,
    jetstream: jetstream::Context,
    worker: WorkerDaemonHandle,
    turns: Arc<AtomicUsize>,
}

impl Fixture {
    /// A worker that has already handled an activation, so its pull stream is
    /// known to be open.
    async fn start() -> Result<Option<Self>> {
        let Some(server) = require_nats_server().await? else {
            return Ok(None);
        };
        Self::start_and_run_a_turn(server, NO_PERIODIC_CHECK)
            .await
            .map(Some)
    }

    async fn start_and_run_a_turn(
        server: crate::common::NatsServerHandle,
        check_interval: Duration,
    ) -> Result<Self> {
        let mut fixture = Self::start_on(server, check_interval).await?;
        fixture.prompt("before-the-fault").await?;
        fixture.wait_for_turns(1).await?;
        Ok(fixture)
    }

    async fn start_on(
        server: crate::common::NatsServerHandle,
        check_interval: Duration,
    ) -> Result<Self> {
        let turns = Arc::new(AtomicUsize::new(0));
        let readiness = harnx_healthz::Readiness::default();
        let worker = AbortOnDropHandle::new(tokio::spawn(run_worker_daemon(
            local_nats_runtime_config(server.url()),
            WorkerDaemonConfig::managing("local", "recovering-worker")
                .with_activation_consumer_check_interval_for_test(check_interval),
            Some(counting_stub_call_fn(Arc::clone(&turns))),
            Some(readiness.clone()),
        )));
        wait_until(CI_SAFE_TIMEOUT, move || readiness.is_ready()).await?;
        let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
        Ok(Self {
            server,
            jetstream,
            worker,
            turns,
        })
    }

    /// Queue one prompt for the worker in a session of its own.
    async fn prompt(&self, session_id: &str) -> Result<()> {
        queue_prompt(&self.jetstream, session_id).await
    }

    async fn wait_for_turns(&mut self, expected: usize) -> Result<()> {
        let turns = Arc::clone(&self.turns);
        tokio::select! {
            waited = wait_until(CI_SAFE_TIMEOUT, move || {
                turns.load(Ordering::SeqCst) >= expected
            }) => waited.with_context(|| format!("turn {expected} never ran")),
            stopped = &mut self.worker => anyhow::bail!("worker stopped: {stopped:?}"),
        }
    }

    /// The queue drains once the worker acknowledges what it handled.
    async fn assert_each_prompt_ran_once(&self, expected: usize) -> Result<()> {
        poll_until(async || {
            let stream = self.jetstream.get_stream(STREAM).await?;
            Ok(stream.cached_info().state.messages == 0)
        })
        .await
        .context("an activation was left in the queue")?;
        assert_eq!(self.turns.load(Ordering::SeqCst), expected);
        Ok(())
    }
}

async fn queue_prompt(jetstream: &jetstream::Context, session_id: &str) -> Result<()> {
    seed_session_metadata(jetstream, session_id).await?;
    let log = NatsSessionLog::new_with_replicas(jetstream.clone(), storage_key(session_id), 1);
    crate::worker::append_admitted_fixture_user(&log, &uuid::Uuid::new_v4().to_string(), "go")
        .await?;
    let activation = SessionActivate::new(storage_key(session_id));
    publish_session_activate(jetstream, "local", &activation, 1).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_receives_activations_after_its_stream_is_recreated() -> Result<()> {
    let Some(mut fixture) = Fixture::start().await? else {
        return Ok(());
    };
    fixture.jetstream.delete_stream(STREAM).await?;
    // The publish creates the stream again, without a consumer.
    fixture.prompt("after-the-stream").await?;
    fixture.wait_for_turns(2).await?;
    fixture.assert_each_prompt_ran_once(2).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_receives_activations_after_its_consumer_is_deleted() -> Result<()> {
    let Some(mut fixture) = Fixture::start().await? else {
        return Ok(());
    };
    fixture
        .jetstream
        .get_stream(STREAM)
        .await?
        .delete_consumer(CONSUMER)
        .await?;
    fixture.prompt("after-the-consumer").await?;
    fixture.wait_for_turns(2).await?;
    fixture.assert_each_prompt_ran_once(2).await
}

/// Where the test broker sends requests for the worker consumer's state.
const DIVERTED_INFO: &str = "harnx.test.consumer_info";

/// Stand in for a consumer that kept its position while its stream started
/// over, which only a recovering cluster produces: a single server moves such
/// a consumer back by itself. The consumer is paused, so like the real one it
/// delivers nothing, and the broker's answers about it report the old position
/// until something deletes it.
async fn strand_consumer(server_url: &str) -> Result<AbortOnDropHandle<()>> {
    let jetstream = jetstream::new(async_nats::connect(server_url).await?);
    let client = jetstream.client();
    let mut requests = client.subscribe(DIVERTED_INFO).await?;
    let mut deletions = client
        .subscribe(format!("$JS.API.CONSUMER.DELETE.{STREAM}.{CONSUMER}"))
        .await?;
    let stream = jetstream.get_stream(STREAM).await?;
    let until = async_nats::datetime::add_std_duration(
        async_nats::datetime::now(),
        Duration::from_secs(3600),
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    let paused = stream.pause_consumer(CONSUMER, until).await?;
    anyhow::ensure!(paused.paused, "the consumer must stop delivering");
    Ok(AbortOnDropHandle::new(tokio::spawn(async move {
        let mut stranded = true;
        loop {
            tokio::select! {
                biased;
                Some(_) = deletions.next() => stranded = false,
                Some(request) = requests.next() => {
                    let info = consumer_info(&client, stranded).await.expect("consumer info");
                    let reply = request.reply.expect("info request has a reply subject");
                    client.publish(reply, info.into()).await.expect("answer info");
                }
                else => break,
            }
        }
    })))
}

/// The consumer's real state as the broker lists it, moved to the old stream's
/// position while `stranded`.
async fn consumer_info(client: &async_nats::Client, stranded: bool) -> Result<Vec<u8>> {
    let listed = client
        .request(format!("$JS.API.CONSUMER.LIST.{STREAM}"), "{}".into())
        .await?;
    let mut listed: serde_json::Value = serde_json::from_slice(&listed.payload)?;
    let info = &mut listed["consumers"][0];
    if stranded {
        info["delivered"]["stream_seq"] = 44_834.into();
    }
    Ok(serde_json::to_vec(info)?)
}

async fn spawn_diverting_server() -> Result<Option<crate::common::NatsServerHandle>> {
    harnx_core::require_nextest();
    crate::common::spawn_configured_nats_server(&format!(
        "mappings: {{ \"$JS.API.CONSUMER.INFO.{STREAM}.{CONSUMER}\": \"{DIVERTED_INFO}\" }}"
    ))
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_worker_replaces_a_consumer_past_the_end_of_its_stream() -> Result<()> {
    let Some(server) = spawn_diverting_server().await? else {
        return Ok(());
    };
    let mut fixture = Fixture::start_and_run_a_turn(server, Duration::from_millis(200)).await?;
    let _answers = strand_consumer(fixture.server.url()).await?;
    fixture.prompt("behind-the-consumer").await?;
    fixture.wait_for_turns(2).await?;
    fixture.assert_each_prompt_ran_once(2).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_worker_replaces_a_consumer_past_the_end_of_its_stream() -> Result<()> {
    let Some(server) = spawn_diverting_server().await? else {
        return Ok(());
    };
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    queue_prompt(&jetstream, "behind-the-consumer").await?;
    let stream = jetstream.get_stream(STREAM).await?;
    stream
        .create_consumer(jetstream::consumer::pull::Config {
            durable_name: Some(CONSUMER.to_string()),
            ..Default::default()
        })
        .await?;
    let _answers = strand_consumer(server.url()).await?;

    let mut fixture = Fixture::start_on(server, NO_PERIODIC_CHECK).await?;
    fixture.wait_for_turns(1).await?;
    fixture.assert_each_prompt_ran_once(1).await?;
    // Updating the old consumer could also have resumed it, so check that this
    // one was made to start over.
    let info = stream.consumers().next().await.context("consumer")??;
    assert!(info.config.filter_subject.contains("sessions.notify"));
    assert_eq!(info.delivered.stream_sequence, 1);
    Ok(())
}
