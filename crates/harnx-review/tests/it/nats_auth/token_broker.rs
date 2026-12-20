// SPDX-License-Identifier: MIT OR Apache-2.0

//! A token-protected `nats-server` (`--auth <token>`) for OAuth-mode process tests.

use super::fixture::AuthFixture;
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

/// `HARNX_NATS_*` variables a test process must not inherit from the test runner.
const INHERITED_NATS_ENV: &[&str] = &[
    "HARNX_NATS_URL",
    "HARNX_NATS_TOKEN",
    "HARNX_NATS_TLS",
    "HARNX_NATS_TLS_CERT",
    "HARNX_NATS_TLS_KEY",
    "HARNX_NATS_TLS_CA",
    "HARNX_NATS_REPLICAS",
    "HARNX_NATS_IGNORE_DISCOVERED_SERVERS",
];

/// Kills and reaps the broker, so nothing still holds the store directory when it is removed
/// (Windows can't delete an open file).
struct BrokerProcess(std::process::Child);

impl Drop for BrokerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) struct TokenBroker {
    // Declared before `root`: fields drop in order, and the broker must be gone first.
    _child: BrokerProcess,
    pub root: tempfile::TempDir,
    pub url: String,
    pub token: String,
}

impl TokenBroker {
    pub async fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("review-nats-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let root = builder.tempdir().unwrap();
        let token = format!("review-nats-token-{}", random_hex());
        let stderr_path = root.path().join("nats.stderr");
        let stderr = std::fs::File::create(&stderr_path).unwrap();
        let binary = std::env::var_os("NATS_SERVER_BIN").unwrap_or_else(|| "nats-server".into());
        let mut child = std::process::Command::new(binary)
            .arg("-js")
            .arg("-sd")
            .arg(root.path().join("store"))
            .arg("-a")
            .arg("127.0.0.1")
            .arg("-p")
            .arg("-1")
            .arg("--auth")
            .arg(&token)
            .arg("--ports_file_dir")
            .arg(root.path())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .map(BrokerProcess)
            .expect("pinned nats-server required");
        // The shared broker helper probes anonymously, which this broker must reject, so
        // readiness is an authenticated connect.
        let url = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                assert!(
                    child.0.try_wait().unwrap().is_none(),
                    "{}",
                    tokio::fs::read_to_string(&stderr_path).await.unwrap()
                );
                if let Some(url) = ports_url(&root).await {
                    if connect(&url, &token).await.is_ok() {
                        return url;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("token-protected broker must start");
        assert!(
            async_nats::connect(&url).await.is_err(),
            "the broker must reject anonymous clients"
        );
        Self {
            _child: child,
            root,
            url,
            token,
        }
    }

    /// A client authenticated with the broker's token.
    pub async fn client(&self) -> async_nats::Client {
        connect(&self.url, &self.token).await.unwrap()
    }

    /// Leaves `command` with no `HARNX_NATS_*` variables at all.
    pub fn clear_nats_env(command: &mut Command) {
        for name in INHERITED_NATS_ENV {
            command.env_remove(name);
        }
    }

    /// Gives `command` exactly `HARNX_NATS_URL=url` and `HARNX_NATS_TOKEN=token`.
    pub fn nats_env(command: &mut Command, url: &str, token: &str) {
        Self::clear_nats_env(command);
        command
            .env("HARNX_NATS_URL", url)
            .env("HARNX_NATS_TOKEN", token);
    }

    /// Points `command` at this broker with the right token.
    pub fn authenticated_env(&self, command: &mut Command) {
        Self::nats_env(command, &self.url, &self.token);
    }

    /// An auth config with no NATS settings: OAuth mode reads them from `HARNX_NATS_*`.
    pub async fn auth_config(&self, f: &AuthFixture) -> PathBuf {
        let config = f.config();
        let path = self.root.path().join("auth.json");
        tokio::fs::write(
            &path,
            json!({
                "keyring_file":config.keyring_file, "provider":"oauth-app",
                "client_id":"test-client-id", "client_secret_file":config.client_secret_file
            })
            .to_string(),
        )
        .await
        .unwrap();
        path
    }

    pub fn assert_sanitized(&self, text: &str) {
        for secret in [&self.token, &self.url] {
            assert!(
                !text.contains(secret.as_str()),
                "NATS token or endpoint leaked"
            );
        }
    }
}

async fn connect(url: &str, token: &str) -> Result<async_nats::Client, async_nats::ConnectError> {
    async_nats::ConnectOptions::new()
        .token(token.to_owned())
        .connect(url)
        .await
}

async fn ports_url(root: &tempfile::TempDir) -> Option<String> {
    let mut files = tokio::fs::read_dir(root.path()).await.ok()?;
    while let Some(file) = files.next_entry().await.ok()? {
        if !file.file_name().to_string_lossy().ends_with(".ports") {
            continue;
        }
        let bytes = tokio::fs::read(file.path()).await.ok()?;
        // nats-server writes the file in place, so a partial read just means "not yet".
        let Ok(ports) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if let Some(url) = ports["nats"][0].as_str() {
            return Some(url.to_owned());
        }
    }
    None
}

fn random_hex() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
