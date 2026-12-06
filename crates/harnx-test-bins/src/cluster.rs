//! Three `nats-server`s routed into one JetStream cluster, for tests about
//! replica counts above 1: a single server refuses any.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_nats::jetstream::{self, stream};

use crate::{spawn_configured_nats_server, NatsServerHandle};

const CLUSTER_SIZE: usize = 3;

/// Each attempt reserves new route ports. A port is free when it is
/// reserved but released before nats-server binds it, so another process can
/// take it in between; the server then exits and the attempt fails.
const MAX_CLUSTER_ATTEMPTS: usize = 3;

/// How long the servers get to form a cluster that can place a stream.
const PLACEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Before a meta leader exists nobody answers, so a placement probe gives up
/// well before the client's own request timeout.
const PLACEMENT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

const PLACEMENT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Clusters this process has started, to name each attempt.
static CLUSTERS_STARTED: AtomicUsize = AtomicUsize::new(0);

/// A cluster name no other attempt on this machine uses. A server left over
/// from a failed attempt, or another test's cluster that reused a released
/// route port, would otherwise join this cluster under the shared name.
fn unique_cluster_name() -> String {
    let attempt = CLUSTERS_STARTED.fetch_add(1, Ordering::Relaxed);
    format!("harnx_test_{}_{attempt}", std::process::id())
}

/// Spawn a three-server JetStream cluster that can already place a stream on
/// every server. Returns `None` when `nats-server` isn't installed. Dropping
/// the handles stops the servers.
// qual:test_helper
pub async fn spawn_nats_cluster() -> Result<Option<Vec<NatsServerHandle>>> {
    let mut attempt = 1;
    loop {
        match try_spawn_nats_cluster().await {
            Err(error) if attempt < MAX_CLUSTER_ATTEMPTS => {
                eprintln!("NATS test cluster attempt {attempt} failed; retrying with new route ports: {error:#}");
                attempt += 1;
            }
            result => {
                return result.with_context(|| {
                    format!("start a NATS test cluster after {attempt} attempt(s)")
                })
            }
        }
    }
}

async fn try_spawn_nats_cluster() -> Result<Option<Vec<NatsServerHandle>>> {
    let ports = reserve_route_ports()?;
    let name = unique_cluster_name();
    let routes = ports
        .iter()
        .map(|port| format!("\"nats://127.0.0.1:{port}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut servers = Vec::with_capacity(ports.len());
    for (index, port) in ports.iter().enumerate() {
        let config = format!(
            "server_name: n{index}\ncluster {{\n  name: {name}\n  listen: \"127.0.0.1:{port}\"\n  routes: [{routes}]\n}}\n"
        );
        let Some(server) = spawn_configured_nats_server(&config).await? else {
            return Ok(None);
        };
        servers.push(server);
    }
    wait_for_cluster_placement(&servers[0].url, servers.len()).await?;
    Ok(Some(servers))
}

/// Reserve the route ports together so the three configs agree on them.
fn reserve_route_ports() -> Result<Vec<u16>> {
    let listeners = (0..CLUSTER_SIZE)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0"))
        .collect::<std::io::Result<Vec<_>>>()
        .context("reserve cluster route ports")?;
    listeners
        .iter()
        .map(|listener| listener.local_addr().map(|address| address.port()))
        .collect::<std::io::Result<Vec<_>>>()
        .context("read reserved route ports")
}

/// Wait until the cluster can place a stream on every server. A meta leader
/// alone isn't enough: until all peers have joined, a replicated stream is
/// refused for lack of peers.
async fn wait_for_cluster_placement(url: &str, replicas: usize) -> Result<()> {
    let jetstream = jetstream::new(
        async_nats::connect(url)
            .await
            .context("connect to the NATS test cluster")?,
    );
    let deadline = Instant::now() + PLACEMENT_TIMEOUT;
    loop {
        let probe = tokio::time::timeout(
            PLACEMENT_PROBE_TIMEOUT,
            jetstream.create_stream(stream::Config {
                name: "CLUSTER_READY".to_string(),
                subjects: vec!["cluster.ready".to_string()],
                num_replicas: replicas,
                storage: stream::StorageType::Memory,
                ..Default::default()
            }),
        )
        .await
        .map_err(anyhow::Error::from)
        .and_then(|created| created.map_err(anyhow::Error::from));
        match probe {
            Ok(_) => {
                return jetstream
                    .delete_stream("CLUSTER_READY")
                    .await
                    .map(drop)
                    .context("delete the cluster readiness probe");
            }
            Err(error) if Instant::now() >= deadline => {
                return Err(error).context("NATS test cluster never placed a replicated stream");
            }
            Err(_) => tokio::time::sleep(PLACEMENT_RETRY_DELAY).await,
        }
    }
}
