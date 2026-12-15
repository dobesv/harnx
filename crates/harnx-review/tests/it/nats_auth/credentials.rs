// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::AuthFixture;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use harnx_review::auth::{config::AuthConfig, config::OAuthProvider, Auth};
use nkeys::KeyPair;
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::{Child, Command};

pub(super) struct CredentialsBroker {
    pub root: tempfile::TempDir,
    pub url: String,
    pub credentials: PathBuf,
    jwt: String,
    seed: String,
    _child: Child,
}

impl CredentialsBroker {
    pub async fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("review-nats-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let root = builder.tempdir().unwrap();
        let operator = KeyPair::new_operator();
        let system = KeyPair::new_account();
        let account = KeyPair::new_account();
        let user = KeyPair::new_user();
        let operator_jwt = signed_claim(
            &operator,
            &operator,
            json!({
                "type":"operator", "system_account":system.public_key()
            }),
        );
        let system_jwt = signed_claim(&operator, &system, json!({"type":"account"}));
        let account_jwt = signed_claim(
            &operator,
            &account,
            json!({
                "type":"account", "limits": {
                    "mem_storage": 134217728, "disk_storage": 1073741824,
                    "streams": -1, "consumer": -1, "conn": -1,
                    "subs": -1, "data": -1, "payload": -1
                }
            }),
        );
        let jwt = signed_claim(
            &account,
            &user,
            json!({
                "type":"user", "pub":{}, "sub":{}, "subs":-1, "data":-1, "payload":-1
            }),
        );
        let seed = user.seed().unwrap();
        let credentials = root.path().join("private-user.creds");
        tokio::fs::write(&credentials, creds(&jwt, &seed))
            .await
            .unwrap();
        let config = root.path().join("nats.conf");
        tokio::fs::write(&config, format!(
            "operator: {operator_jwt}\nresolver: MEMORY\nresolver_preload: {{ {}: {account_jwt}, {}: {system_jwt} }}\n",
            account.public_key(), system.public_key()
        )).await.unwrap();
        let stderr_path = root.path().join("nats.stderr");
        let stderr = std::fs::File::create(&stderr_path).unwrap();
        let binary = std::env::var_os("NATS_SERVER_BIN").unwrap_or_else(|| "nats-server".into());
        let mut child = Command::new(binary)
            .arg("-c")
            .arg(config)
            .arg("-js")
            .arg("-sd")
            .arg(root.path().join("store"))
            .arg("-a")
            .arg("127.0.0.1")
            .arg("-p")
            .arg("-1")
            .arg("--ports_file_dir")
            .arg(root.path())
            .stdout(Stdio::null())
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn()
            .expect("pinned nats-server required");
        // The shared broker helper probes anonymously, which this broker must reject.
        let url = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "{}",
                    tokio::fs::read_to_string(&stderr_path).await.unwrap()
                );
                let mut files = tokio::fs::read_dir(root.path()).await.unwrap();
                while let Some(file) = files.next_entry().await.unwrap() {
                    if !file.file_name().to_string_lossy().ends_with(".ports") {
                        continue;
                    }
                    let bytes = tokio::fs::read(file.path()).await.unwrap();
                    let Ok(ports) = serde_json::from_slice::<Value>(&bytes) else {
                        continue;
                    };
                    if let Some(url) = ports["nats"][0].as_str() {
                        return url.to_owned();
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("credentialed broker must start");
        let probe = async_nats::ConnectOptions::new()
            .credentials_file(&credentials)
            .await
            .unwrap()
            .connect(&url)
            .await;
        assert!(
            probe.is_ok(),
            "broker credential readiness: {:?}\n{}",
            probe.err(),
            tokio::fs::read_to_string(&stderr_path).await.unwrap()
        );
        Self {
            root,
            url,
            credentials,
            jwt,
            seed,
            _child: child,
        }
    }

    pub async fn auth_config(&self, f: &AuthFixture, credentials: Option<PathBuf>) -> PathBuf {
        let config = f.config();
        let path = self.root.path().join("auth.json");
        tokio::fs::write(
            &path,
            json!({
                "nats_url":self.url, "nats_credentials_file":credentials,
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
        for secret in [
            &self.jwt,
            &self.seed,
            &self.url,
            &self.root.path().display().to_string(),
        ] {
            assert!(
                !text.contains(secret),
                "NATS credentials or private endpoint/path leaked"
            );
        }
    }
}

fn signed_claim(issuer: &KeyPair, subject: &KeyPair, mut nats: Value) -> String {
    nats["version"] = json!(2);
    let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ed25519-nkey"}"#);
    let body = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "iss":issuer.public_key(), "sub":subject.public_key(),
            "iat":chrono::Utc::now().timestamp(), "nats":nats
        }))
        .unwrap(),
    );
    let input = format!("{header}.{body}");
    format!(
        "{input}.{}",
        URL_SAFE_NO_PAD.encode(issuer.sign(input.as_bytes()).unwrap())
    )
}

fn creds(jwt: &str, seed: &str) -> String {
    format!("-----BEGIN NATS USER JWT-----\n{jwt}\n------END NATS USER JWT------\n\n-----BEGIN USER NKEY SEED-----\n{seed}\n------END USER NKEY SEED------\n")
}

async fn connection_error(path: &std::path::Path) -> String {
    let mut config = AuthConfig::load(path).await.unwrap();
    let error = match Auth::storage_connection(&mut config).await {
        Ok(_) => panic!("invalid credentials unexpectedly authenticated"),
        Err(error) => error,
    };
    format!("{error:#}")
}

#[tokio::test]
async fn configured_nats_credentials_reject_anonymous_and_wrong_seed() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let broker = CredentialsBroker::new().await;
    let wrong = broker.root.path().join("wrong-seed.creds");
    tokio::fs::write(
        &wrong,
        creds(&broker.jwt, &KeyPair::new_user().seed().unwrap()),
    )
    .await
    .unwrap();
    for credentials in [None, Some(wrong)] {
        let path = broker.auth_config(&f, credentials).await;
        let error = connection_error(&path).await;
        assert_eq!(error, "connect review NATS");
        broker.assert_sanitized(&error);
    }
}

#[tokio::test]
async fn configured_nats_credentials_missing_and_invalid_files_are_sanitized() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let broker = CredentialsBroker::new().await;
    let invalid = broker.root.path().join("invalid-private-marker.creds");
    let marker = "invalid-file-secret-content-marker";
    tokio::fs::write(&invalid, marker).await.unwrap();
    for credentials in [
        broker.root.path().join("missing-private-marker.creds"),
        invalid,
    ] {
        let path = broker.auth_config(&f, Some(credentials)).await;
        let error = connection_error(&path).await;
        assert_eq!(error, "read review NATS credentials");
        assert!(!error.contains(marker));
        broker.assert_sanitized(&error);
    }
}
