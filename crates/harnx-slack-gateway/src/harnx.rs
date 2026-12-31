// SPDX-License-Identifier: MIT OR Apache-2.0

//! The gateway's connection to harnx: configuration, NATS and the workers that run its sessions.

use crate::cli::Settings;
use anyhow::{ensure, Context, Result};
use async_nats::jetstream;
use harnx_core::abort::AbortSignal;
use harnx_runtime::{
    config::{list_agents, Config, NatsRouting, LOCAL_CLUSTER_KEY},
    local_orchestrator::{activation_route_for_cluster, LocalWorkerSupervisor},
    nats_session_metadata::SessionMetadataStore,
    nats_worker::SessionActivationRoute,
};
use tokio::sync::Mutex;

pub struct Harnx {
    pub js: jetstream::Context,
    pub replicas: usize,
    pub cluster: String,
    pub metadata: SessionMetadataStore,
    /// On the local cluster, the worker this process started. Dropping it stops the worker.
    local_worker: Mutex<Option<LocalWorkerSupervisor>>,
    abort: AbortSignal,
}

impl Harnx {
    /// Check the settings against the harnx config, then connect to their cluster. On the local
    /// cluster this starts a worker first, and the shared broker when none is running.
    pub async fn connect(settings: &Settings, abort: AbortSignal) -> Result<Self> {
        let cluster = settings.cluster.clone();
        let config = load_config(&cluster)?;
        // A broken config offers no agents, so this has to come after loading it.
        ensure!(
            agent_exists(&cluster, &settings.default_agent),
            "there is no agent called `{}` for --default-agent{}",
            settings.default_agent,
            did_you_mean(&package_agents_like(&cluster, &settings.default_agent))
        );

        let local_worker = Mutex::new(None);
        activation_route_for_cluster(&cluster, &local_worker, abort.clone()).await?;
        let replicas = config.resolve_nats_replicas(&cluster).await?;
        let js = config.nats_jetstream(&cluster).await?;
        let metadata = SessionMetadataStore::ensure(&js, replicas).await?;
        Ok(Self {
            js,
            replicas,
            cluster,
            metadata,
            local_worker,
            abort,
        })
    }

    /// How to wake a session's worker. Ask before each prompt: on the local cluster this also
    /// starts the worker again if it has stopped.
    pub async fn route(&self) -> Result<SessionActivationRoute> {
        activation_route_for_cluster(&self.cluster, &self.local_worker, self.abort.clone()).await
    }

    /// Whether the gateway's cluster can run an agent called `name`.
    pub async fn agent_exists(&self, name: &str) -> Result<bool> {
        let (cluster, name) = (self.cluster.clone(), name.to_owned());
        // It reads files, which may be on a slow disk.
        let asking = tokio::task::spawn_blocking(move || agent_exists(&cluster, &name));
        asking.await.context("look for the agent")
    }
}

/// The harnx config, set to use `cluster`. A named cluster must be in it.
// qual:allow(iosp) — the only logic is that the local cluster has no file to look for.
fn load_config(cluster: &str) -> Result<Config> {
    let mut config =
        Config::load_from_file(&Config::config_file()).context("load the harnx config")?;
    if cluster != LOCAL_CLUSTER_KEY {
        config.nats_server(cluster)?;
    }
    config.nats_routing = nats_routing(cluster);
    Ok(config)
}

fn nats_routing(cluster: &str) -> NatsRouting {
    if cluster == LOCAL_CLUSTER_KEY {
        NatsRouting::FrontendLocal
    } else {
        NatsRouting::Cluster(cluster.to_owned())
    }
}

/// Whether `cluster` can run an agent called `name`: one in this configuration directory or its
/// packages, or one the cluster's `nats_servers` file lists.
fn agent_exists(cluster: &str, name: &str) -> bool {
    // `name@cluster` picks a cluster, and a gateway serves only its own.
    if name.contains('@') {
        return false;
    }
    let offered = format!("{name}@{cluster}");
    list_agents()
        .iter()
        .any(|agent| agent == name || *agent == offered)
}

/// The agents from packages that `cluster` can run and that are called `name` in their package.
fn package_agents_like(cluster: &str, name: &str) -> Vec<String> {
    let last_part = |name: &str| name.rsplit('/').next().map(str::to_owned);
    let mut names: Vec<_> = list_agents()
        .iter()
        .filter_map(|agent| match agent.split_once('@') {
            Some((name, of)) => (of == cluster).then(|| name.to_owned()),
            None => Some(agent.clone()),
        })
        .filter(|agent| agent.contains('/') && last_part(agent) == last_part(name))
        .collect();
    names.sort();
    // One that is installed here can be offered by the cluster too.
    names.dedup();
    names
}

/// The end of the message about a missing agent.
fn did_you_mean(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let names: Vec<_> = names.iter().map(|name| format!("`{name}`")).collect();
    format!(". Did you mean {}?", names.join(" or "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn an_agent_exists_when_it_is_installed_here_or_offered_by_the_cluster() {
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HARNX_CONFIG_DIR", dir.path());
        write(&dir.path().join("agents/helper.md"), "Help.\n");
        write(&dir.path().join("packages/dev/agents/coder.md"), "Code.\n");
        write(
            &dir.path().join("nats_servers/shared.yaml"),
            "url: nats://127.0.0.1:4222\nagents:\n  - name: remote\n",
        );

        for (cluster, name, expected) in [
            (LOCAL_CLUSTER_KEY, "helper", true),
            (LOCAL_CLUSTER_KEY, "dev/coder", true),
            (LOCAL_CLUSTER_KEY, "coder", false),
            (LOCAL_CLUSTER_KEY, "remote", false),
            (LOCAL_CLUSTER_KEY, "remote@shared", false),
            (LOCAL_CLUSTER_KEY, "../agents/helper", false),
            (LOCAL_CLUSTER_KEY, "", false),
            ("shared", "remote", true),
            ("shared", "helper", true),
            ("other", "remote", false),
        ] {
            assert_eq!(agent_exists(cluster, name), expected, "{name} on {cluster}");
        }
    }

    #[test]
    fn a_missing_agent_may_be_one_from_a_package() {
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HARNX_CONFIG_DIR", dir.path());
        write(&dir.path().join("agents/helper.md"), "Help.\n");
        write(&dir.path().join("packages/dev/agents/coder.md"), "Code.\n");
        write(
            &dir.path().join("nats_servers/shared.yaml"),
            "url: nats://127.0.0.1:4222\nagents:\n  - name: dev/coder\n  - name: ops/coder\n",
        );

        for (cluster, name, expected) in [
            (LOCAL_CLUSTER_KEY, "coder", ". Did you mean `dev/coder`?"),
            (
                LOCAL_CLUSTER_KEY,
                "ops/coder",
                ". Did you mean `dev/coder`?",
            ),
            (
                "shared",
                "coder",
                ". Did you mean `dev/coder` or `ops/coder`?",
            ),
            ("shared", "code", ""),
            ("shared", "dev/helper", ""),
            ("shared", "", ""),
        ] {
            let hint = did_you_mean(&package_agents_like(cluster, name));
            assert_eq!(hint, expected, "{name} on {cluster}");
        }
    }
}
