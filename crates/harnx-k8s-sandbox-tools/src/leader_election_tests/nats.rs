//! Broker fixture: let NATS allocate a port and fail on startup errors.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct NatsServer {
    pub(super) url: String,
    child: Child,
    directory: tempfile::TempDir,
}

impl Drop for NatsServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) async fn start_nats_server() -> Option<NatsServer> {
    harnx_core::require_nextest();
    let binary = which::which("nats-server").ok()?;
    let directory = tempfile::tempdir().expect("create broker directory");
    let child = Command::new(binary)
        .args(["-a", "127.0.0.1", "-p", "-1", "-js", "--store_dir"])
        .arg(directory.path())
        .arg("--ports_file_dir")
        .arg(directory.path())
        .stdout(Stdio::null())
        .spawn()
        .expect("start nats-server");
    // Install the drop guard before waiting so failed readiness also reaps it.
    let mut server = NatsServer {
        url: String::new(),
        child,
        directory,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(
            server.child.try_wait().expect("poll broker").is_none(),
            "nats-server exited during startup"
        );
        for entry in std::fs::read_dir(server.directory.path()).expect("read broker directory") {
            let path = entry.expect("read directory entry").path();
            if path
                .extension()
                .is_some_and(|extension| extension == "ports")
            {
                let bytes = std::fs::read(path).expect("read broker ports file");
                // The writer may still be finishing the file on the first poll.
                if let Some(url) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|ports| ports["nats"][0].as_str().map(str::to_string))
                {
                    server.url = url;
                }
            }
        }
        if !server.url.is_empty() {
            let ready = async {
                let client = async_nats::connect(&server.url).await?;
                let mut jetstream = async_nats::jetstream::new(client);
                jetstream.set_timeout(deadline.saturating_duration_since(Instant::now()));
                jetstream.query_account().await?;
                anyhow::Ok(())
            };
            if tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), ready)
                .await
                .is_ok_and(|result| result.is_ok())
            {
                return Some(server);
            }
        }
        assert!(Instant::now() < deadline, "broker did not become ready");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
