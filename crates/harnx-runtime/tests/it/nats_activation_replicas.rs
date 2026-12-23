use crate::common;

use anyhow::{Context, Result};
use async_nats::jetstream::{self, consumer::pull, stream};
use common::spawn_nats_server;
use futures_util::StreamExt;
use harnx_core::require_nextest;
use harnx_runtime::nats_worker::{
    publish_session_activate, run_worker_daemon, SessionActivate, WorkerDaemonConfig,
};
use std::time::Duration;
use tokio_util::task::AbortOnDropHandle;

fn stream_name(cluster: &str) -> String {
    format!("WORK_NOTIFY_{cluster}")
}

/// Create `cluster`'s activation stream with one replica, as a process
/// configured without `replicas` would. The message limit isn't one harnx
/// sets, so a test can tell whether an update kept it.
async fn create_single_replica_stream(
    jetstream: &jetstream::Context,
    cluster: &str,
) -> Result<stream::Config> {
    let created = jetstream
        .create_stream(stream::Config {
            name: stream_name(cluster),
            subjects: vec![format!("cluster.{cluster}.sessions.notify")],
            retention: stream::RetentionPolicy::WorkQueue,
            storage: stream::StorageType::File,
            num_replicas: 1,
            max_messages: 1000,
            ..Default::default()
        })
        .await
        .context("create a one-replica activation stream")?;
    Ok(created.cached_info().config.clone())
}

async fn live_stream_info(jetstream: &jetstream::Context, cluster: &str) -> Result<stream::Info> {
    Ok(jetstream
        .get_stream(stream_name(cluster))
        .await?
        .cached_info()
        .clone())
}

async fn publish(
    jetstream: &jetstream::Context,
    cluster: &str,
    session: &str,
    replicas: usize,
) -> Result<u64> {
    publish_session_activate(jetstream, cluster, &SessionActivate::new(session), replicas).await
}

/// Watch the requests that ask the server to update `cluster`'s stream.
async fn watch_updates(
    server_url: &str,
    cluster: &str,
) -> Result<(jetstream::Context, async_nats::Subscriber)> {
    let observer = jetstream::new(async_nats::connect(server_url).await?);
    let updates = observer
        .client()
        .subscribe(format!("$JS.API.STREAM.UPDATE.{}", stream_name(cluster)))
        .await?;
    // A round trip on the observer's connection, so the server has
    // registered the subscription before the first update.
    observer.query_account().await?;
    Ok((observer, updates))
}

async fn count_updates(
    observer: &jetstream::Context,
    updates: &mut async_nats::Subscriber,
) -> Result<usize> {
    // Every update already sent reaches the subscriber before this answer.
    observer.query_account().await?;
    let mut sent = 0;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(100), updates.next()).await {
        sent += 1;
    }
    Ok(sent)
}

#[tokio::test]
async fn activation_work_queue_uses_configured_replicas() -> Result<()> {
    require_nextest();

    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client);

    let single_replica_cluster = "activation_replicas_one";
    publish_session_activate(
        &jetstream,
        single_replica_cluster,
        &SessionActivate::new("activation-session-one"),
        1,
    )
    .await?;
    let mut stream = jetstream
        .get_stream("WORK_NOTIFY_activation_replicas_one")
        .await?;
    let info = stream.info().await?;
    assert_eq!(
        info.config.num_replicas, 1,
        "configured replica count must reach the activation work queue"
    );

    let error = publish_session_activate(
        &jetstream,
        "activation_replicas_three",
        &SessionActivate::new("activation-session-three"),
        3,
    )
    .await
    .expect_err("a three-replica work queue must fail on a non-clustered server");
    let error = format!("{error:#}");
    assert!(
        error.contains("with 3 replicas"),
        "creation context must report the requested replica count: {error}"
    );
    assert!(
        error.contains("replicas > 1 not supported in non-clustered mode"),
        "server must reject three replicas rather than silently creating R1: {error}"
    );

    Ok(())
}

/// A single server can't host the configured count, so it refuses the raise.
/// The activation must still be queued on the stream as it is.
#[tokio::test]
async fn refused_replica_raise_leaves_the_activation_stream_usable() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    let cluster = "refused_raise";
    let before = create_single_replica_stream(&jetstream, cluster).await?;
    let (observer, mut updates) = watch_updates(server.url(), cluster).await?;

    publish(&jetstream, cluster, "equal-count", 1).await?;
    assert_eq!(
        count_updates(&observer, &mut updates).await?,
        0,
        "an equal count must not update the stream"
    );

    publish(&jetstream, cluster, "higher-count", 3)
        .await
        .context("a refused raise must not fail the publish")?;
    assert_eq!(
        count_updates(&observer, &mut updates).await?,
        1,
        "a higher count must ask the server to raise the stream"
    );
    let info = live_stream_info(&jetstream, cluster).await?;
    assert_eq!(info.config, before);
    assert_eq!(info.state.messages, 2, "both activations are queued");
    Ok(())
}

/// While the server keeps refusing, publishes must not each ask again: one
/// request per requested count, then another once the interval has passed.
#[tokio::test]
async fn refused_replica_raise_is_retried_only_after_an_interval() -> Result<()> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    let cluster = "refused_raise_retry";
    create_single_replica_stream(&jetstream, cluster).await?;
    let (observer, mut updates) = watch_updates(server.url(), cluster).await?;

    for session in ["first", "second", "third"] {
        publish(&jetstream, cluster, session, 3).await?;
    }
    assert_eq!(
        count_updates(&observer, &mut updates).await?,
        1,
        "publishes inside the interval must not repeat a refused raise"
    );
    publish(&jetstream, cluster, "other-count", 5).await?;
    assert_eq!(
        count_updates(&observer, &mut updates).await?,
        1,
        "a different count is a different raise"
    );

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(10 * 60)).await;
    tokio::time::resume();
    // The jump makes the open connections' keepalive timers fire too, so the
    // rest of the test uses new ones.
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    let (observer, mut updates) = watch_updates(server.url(), cluster).await?;
    for session in ["after-interval", "after-retry"] {
        publish(&jetstream, cluster, session, 3).await?;
    }
    assert_eq!(
        count_updates(&observer, &mut updates).await?,
        1,
        "the raise is tried once more after the interval"
    );
    let info = live_stream_info(&jetstream, cluster).await?;
    assert_eq!(info.state.messages, 6, "every activation is queued");
    Ok(())
}

/// Where the cluster can host the copies, the next publish raises the stream
/// and the workers' consumer keeps delivering. A later caller that asks for
/// fewer replicas leaves the stream alone.
#[tokio::test]
async fn activation_stream_replicas_are_raised_and_never_lowered() -> Result<()> {
    require_nextest();
    let Some(servers) = harnx_test_bins::spawn_nats_cluster().await? else {
        return Ok(());
    };
    let jetstream = jetstream::new(async_nats::connect(servers[0].url()).await?);
    let cluster = "raise";
    let before = create_single_replica_stream(&jetstream, cluster).await?;
    let stream = jetstream.get_stream(stream_name(cluster)).await?;
    let mut consumer = stream
        .create_consumer(pull::Config {
            durable_name: Some("workers".to_string()),
            ..Default::default()
        })
        .await?;

    publish(&jetstream, cluster, "raising", servers.len()).await?;
    let raised = stream::Config {
        num_replicas: servers.len(),
        ..before
    };
    assert_eq!(
        live_stream_info(&jetstream, cluster).await?.config,
        raised,
        "the raise must change the replica count and nothing else"
    );
    // The server copies the consumer onto the new peers in the background,
    // which takes it some 20 seconds, so this checks what harnx relies on
    // instead: the consumer still inherits the stream's count, and workers
    // can pull from it meanwhile.
    assert_eq!(consumer.info().await?.config.num_replicas, 0);
    let mut delivered = consumer
        .fetch()
        .max_messages(1)
        .expires(Duration::from_secs(10))
        .messages()
        .await?;
    let activation = delivered
        .next()
        .await
        .context("no activation delivered after the raise")?
        .map_err(|error| anyhow::anyhow!("pull after the raise: {error}"))?;
    assert_eq!(
        serde_json::from_slice::<SessionActivate>(&activation.payload)?.session_id,
        "raising"
    );

    publish(&jetstream, cluster, "lower-count", 1).await?;
    let info = live_stream_info(&jetstream, cluster).await?;
    assert_eq!(
        info.config, raised,
        "a lower count must not lower the stream"
    );
    assert_eq!(info.state.messages, 2, "both activations are queued");
    Ok(())
}

/// Workers may be the first to run with a new count, before anything publishes
/// an activation, so a starting worker has to raise the stream itself. It must
/// then get its consumer, which the server refuses to create right after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_worker_raises_the_activation_stream_to_its_configured_replicas() -> Result<()> {
    require_nextest();
    let Some(servers) = harnx_test_bins::spawn_nats_cluster().await? else {
        return Ok(());
    };
    let jetstream = jetstream::new(async_nats::connect(servers[0].url()).await?);
    let cluster = "local";
    let before = create_single_replica_stream(&jetstream, cluster).await?;

    let config = crate::worker::local_nats_runtime_config(servers[0].url());
    config.write().nats_servers[0].replicas = Some(servers.len());
    let readiness = harnx_healthz::Readiness::default();
    let mut worker = AbortOnDropHandle::new(tokio::spawn(run_worker_daemon(
        config,
        WorkerDaemonConfig::managing(cluster, "raising-worker"),
        None,
        Some(readiness.clone()),
    )));
    tokio::select! {
        ready = crate::worker::wait_until(crate::worker::CI_SAFE_TIMEOUT, move || {
            readiness.is_ready()
        }) => ready.context("the worker never became ready")?,
        stopped = &mut worker => anyhow::bail!("worker stopped: {stopped:?}"),
    }

    let info = live_stream_info(&jetstream, cluster).await?;
    assert_eq!(
        info.config,
        stream::Config {
            num_replicas: servers.len(),
            ..before
        },
        "a ready worker must have raised the replica count and nothing else"
    );
    assert_eq!(info.state.consumer_count, 1, "the worker has its consumer");
    Ok(())
}
