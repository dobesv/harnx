// SPDX-License-Identifier: MIT OR Apache-2.0

//! The worker the gateway starts on the local cluster. A script in its place notes each start
//! and then becomes the real worker.

use crate::support::{settings, ConfigDir};
use harnx_core::abort::create_abort_signal;
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use harnx_slack_gateway::{cli::Settings, harnx::Harnx};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

const GATEWAY: &str = env!("CARGO_BIN_EXE_harnx-slack-gateway");

struct LocalCluster {
    config: ConfigDir,
}

impl LocalCluster {
    /// `None` when `nats-server` or the worker binary is missing.
    fn new() -> Option<Self> {
        let worker = Path::new(GATEWAY).with_file_name("harnx-worker");
        if which::which("nats-server").is_err() || !worker.is_file() {
            eprintln!("skipping local worker test: nats-server or harnx-worker not found");
            return None;
        }
        let config = ConfigDir::new();
        config.write("agents/helper.md", "Help.\n");
        for (name, dir) in [("HARNX_DATA_DIR", "data"), ("HARNX_STATE_DIR", "state")] {
            std::env::set_var(name, config.path().join(dir));
        }
        let cluster = Self { config };
        cluster.install_worker_script(&worker);
        Some(cluster)
    }

    fn install_worker_script(&self, worker: &Path) {
        let quote = |path: &Path| shell_words::quote(path.to_str().unwrap()).into_owned();
        self.config.write(
            "worker.sh",
            &format!(
                "#!/bin/sh\nenv > {environment}\necho $$ >> {pids}\nexec {worker} \"$@\"\n",
                environment = quote(&self.environment_file()),
                pids = quote(&self.pids_file()),
                worker = quote(worker),
            ),
        );
        let script = self.config.path().join("worker.sh");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("HARNX_WORKER_BIN", script);
    }

    fn environment_file(&self) -> PathBuf {
        self.config.path().join("worker-environment")
    }

    fn pids_file(&self) -> PathBuf {
        self.config.path().join("worker-pids")
    }

    /// The process ID of each worker started so far.
    fn worker_pids(&self) -> Vec<String> {
        let pids = std::fs::read_to_string(self.pids_file()).unwrap_or_default();
        pids.lines().map(str::to_owned).collect()
    }
}

/// A running gateway. Dropping it stops it, so that a failed test leaves neither the gateway nor
/// its worker behind.
struct Gateway(Child);

impl Gateway {
    fn has_stopped(&mut self) -> bool {
        self.0.try_wait().unwrap().is_some()
    }

    /// Ask the gateway to stop, which lets it stop its worker too. `None` when it had to be killed.
    fn stop(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(10);
        if !self.has_stopped() {
            let pid = self.0.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
        }
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.0.try_wait() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
        None
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop();
    }
}

fn signal(signal: &str, pid: &str) {
    let status = Command::new("kill").args([signal, pid]).status().unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn a_crashed_worker_is_started_again_for_the_next_prompt() {
    let Some(cluster) = LocalCluster::new() else {
        return;
    };
    let harnx = Harnx::connect(
        &Settings {
            cluster: LOCAL_CLUSTER_KEY.into(),
            ..settings()
        },
        create_abort_signal(),
    )
    .await
    .unwrap();
    let route = harnx.route().await.unwrap();
    assert_eq!(cluster.worker_pids().len(), 1);

    signal("-KILL", &cluster.worker_pids()[0]);
    assert_eq!(harnx.route().await.unwrap(), route);
    assert_eq!(cluster.worker_pids().len(), 2);
}

#[tokio::test]
async fn the_worker_does_not_get_the_slack_tokens() {
    let Some(cluster) = LocalCluster::new() else {
        return;
    };
    // The worker reads `.env` too, and would take a token from there if the variable were unset.
    cluster
        .config
        .write("data/.env", "HARNX_SLACK_BOT_TOKEN=xoxb-secret\n");
    let mut gateway = Gateway(
        Command::new(GATEWAY)
            .args(["--default-agent", "helper", "--allow-everyone"])
            .args(["--slack-api-url", "http://127.0.0.1:9/api"])
            .env("HARNX_SLACK_APP_TOKEN", "xapp-secret")
            .spawn()
            .unwrap(),
    );
    while cluster.worker_pids().is_empty() {
        assert!(!gateway.has_stopped(), "the gateway stopped");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = gateway.stop().expect("the gateway ignored SIGTERM");
    assert!(status.success(), "{status}");

    let environment = std::fs::read_to_string(cluster.environment_file()).unwrap();
    for expected in ["HARNX_SLACK_BOT_TOKEN=", "HARNX_SLACK_APP_TOKEN="] {
        let found = environment.lines().any(|line| line == expected);
        assert!(found, "no empty {expected} in the worker's environment");
    }
    for token in ["xoxb-secret", "xapp-secret"] {
        assert!(!environment.contains(token), "the worker got {token}");
    }
}
