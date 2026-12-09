//! Exercise native mode's clap-resolved observability addresses through real HTTP listeners.

use anyhow::{Context, Result};
use std::{
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::time::Instant;

const DEADLINE: Duration = Duration::from_secs(90);

struct NativeObservabilityProcess {
    child: Child,
    log_path: PathBuf,
    _dir: tempfile::TempDir,
}

impl NativeObservabilityProcess {
    fn spawn(configure: impl FnOnce(&mut Command)) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let key_file = crate::native_common::write_key_file(&dir);
        let log_path = dir.path().join("native.log");
        let mut command = Command::new(
            crate::common::proxy_binary_path().context("build harnx-mcp-remote first")?,
        );
        command
            .env_clear()
            .args(["--url", "http://127.0.0.1:1/mcp", "--name", "observability"])
            .arg("--credentials-key-file")
            .arg(key_file)
            .args(["--auth-methods", "token", "--http-bind", "127.0.0.1:0"])
            .env("HARNX_SERVER_SCOPE", "native-observability")
            .env("HARNX_NATS_REPLICAS", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log_path)?);
        // Winsock needs SystemRoot to load providers; Windows env lookup ignores key case.
        #[cfg(windows)]
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        configure(&mut command);
        let child = command
            .spawn()
            .context("spawn native observability process")?;
        Ok(Self {
            child,
            log_path,
            _dir: dir,
        })
    }

    fn logs(&self) -> String {
        std::fs::read_to_string(&self.log_path).expect("read native logs")
    }

    async fn wait_http(&mut self, url: &str) -> Result<reqwest::Response> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = self.child.try_wait()? {
                anyhow::bail!("native process exited ({status}):\n{}", self.logs());
            }
            if let Ok(response) = client.get(url).send().await {
                if response.status() == reqwest::StatusCode::OK {
                    return Ok(response);
                }
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "waiting for {url} to return 200:\n{}",
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn assert_invalid_address(mut self, kind: &str) -> Result<()> {
        let deadline = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            anyhow::ensure!(Instant::now() < deadline, "native process failed to exit");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(!status.success(), "invalid CLI address accepted");
        let logs = self.logs();
        assert!(
            logs.contains(&format!("invalid {kind} address `not-an-address`")),
            "unexpected startup error:\n{logs}"
        );
        Ok(())
    }
}

impl Drop for NativeObservabilityProcess {
    fn drop(&mut self) {
        // Reap on success and assertion failure, including on Windows where SIGTERM isn't available.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn reserve_ports() -> Result<[TcpListener; 2]> {
    Ok([
        TcpListener::bind("127.0.0.1:0")?,
        TcpListener::bind("127.0.0.1:0")?,
    ])
}

fn addresses(ports: &[TcpListener; 2]) -> Result<[SocketAddr; 2]> {
    Ok([ports[0].local_addr()?, ports[1].local_addr()?])
}

enum AddressSource {
    CliOverConflictingEnv,
    CliOverInvalidEnv,
    EnvOnly,
}

async fn assert_native_endpoints(source: AddressSource) -> Result<()> {
    harnx_core::require_nextest();
    let nats = harnx_test_bins::spawn_nats_server()
        .await?
        .context("NATS tests require nats-server; set NATS_SERVER_BIN")?;
    // Hold both reservations together so healthz and metrics use distinct ports.
    let ports = reserve_ports()?;
    let [healthz, metrics] = addresses(&ports)?;
    let conflicting_ports = reserve_ports()?;
    let [env_healthz, env_metrics] = addresses(&conflicting_ports)?;
    drop(ports);
    let mut process = NativeObservabilityProcess::spawn(|command| {
        command.env("HARNX_NATS_URL", nats.url());
        match source {
            AddressSource::EnvOnly => {
                command
                    .env("HARNX_HEALTHZ_ADDR", healthz.to_string())
                    .env("HARNX_METRICS_ADDR", metrics.to_string());
            }
            AddressSource::CliOverConflictingEnv | AddressSource::CliOverInvalidEnv => {
                command
                    .arg("--healthz-addr")
                    .arg(healthz.to_string())
                    .arg("--metrics-addr")
                    .arg(metrics.to_string());
                let (healthz_env, metrics_env) = match source {
                    AddressSource::CliOverConflictingEnv => {
                        (env_healthz.to_string(), env_metrics.to_string())
                    }
                    _ => (
                        "invalid-healthz-env".to_owned(),
                        "invalid-metrics-env".to_owned(),
                    ),
                };
                // Conflicting ports stay occupied: rereading env would fail binding.
                command
                    .env("HARNX_HEALTHZ_ADDR", healthz_env)
                    .env("HARNX_METRICS_ADDR", metrics_env);
            }
        }
    })?;
    let healthz_response = process
        .wait_http(&format!("http://{healthz}/healthz"))
        .await?;
    assert!(healthz_response.bytes().await?.is_empty());
    let metrics_response = process
        .wait_http(&format!("http://{metrics}/metrics"))
        .await?;
    assert!(metrics_response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .context("metrics content type")?
        .to_str()?
        .starts_with("text/plain"));
    Ok(())
}

#[tokio::test]
async fn cli_addresses_override_conflicting_env() -> Result<()> {
    assert_native_endpoints(AddressSource::CliOverConflictingEnv).await
}

#[tokio::test]
async fn cli_addresses_override_invalid_env() -> Result<()> {
    assert_native_endpoints(AddressSource::CliOverInvalidEnv).await
}

#[tokio::test]
async fn env_only_addresses_serve_native_endpoints() -> Result<()> {
    assert_native_endpoints(AddressSource::EnvOnly).await
}

#[tokio::test]
async fn invalid_cli_healthz_address_rejected_despite_valid_env() -> Result<()> {
    assert_invalid_cli("healthz").await
}

#[tokio::test]
async fn invalid_cli_metrics_address_rejected_despite_valid_env() -> Result<()> {
    assert_invalid_cli("metrics").await
}

async fn assert_invalid_cli(kind: &str) -> Result<()> {
    harnx_core::require_nextest();
    let process = NativeObservabilityProcess::spawn(|command| {
        command
            .arg(format!("--{kind}-addr"))
            .arg("not-an-address")
            .env("HARNX_HEALTHZ_ADDR", "127.0.0.1:0")
            .env("HARNX_METRICS_ADDR", "127.0.0.1:0")
            .env("HARNX_NATS_URL", "not-a-nats-url");
    })?;
    process.assert_invalid_address(kind).await
}
