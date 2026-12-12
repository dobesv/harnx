// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{credentials::CredentialsBroker, fixture::AuthFixture};
use axum::http::StatusCode;
use futures_util::TryStreamExt;
use harnx_nats_common::leader_reads;
use harnx_review::auth::{
    config::{AuthConfig, OAuthProvider},
    Auth,
};
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

#[tokio::test]
async fn configured_standalone_process_starts_with_nats_and_never_serves_anonymous_repo_data() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = reserved.local_addr().unwrap();
    let base = format!("http://{addr}/review/");
    let broker = CredentialsBroker::new().await;
    let path = broker
        .auth_config(&f, Some(broker.credentials.clone()))
        .await;
    let stderr_path = f.git.root.path().join("process.stderr");
    let stderr = std::fs::File::create(&stderr_path).unwrap();
    drop(reserved);
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnx-review"))
        .arg("--addr")
        .arg(addr.to_string())
        .arg("--public-base")
        .arg(&base)
        .arg("--cache-root")
        .arg(f.git.root.path().join("process-cache"))
        .arg("--github-token-file")
        .arg(f.git.root.path().join("token"))
        .arg("--auth-config")
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "{}",
                tokio::fs::read_to_string(&stderr_path).await.unwrap()
            );
            if client
                .get(format!("{base}healthz"))
                .send()
                .await
                .is_ok_and(|r| r.status() == StatusCode::OK)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    for path in [
        "api/auth/session",
        "api/compare?owner=owner&repo=repo&head=main",
    ] {
        let response = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["error"],
            "authentication_required"
        );
    }
    let response = client
        .get(format!("{base}auth/login"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = url::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    assert_eq!(
        location.origin().ascii_serialization(),
        "https://github.com"
    );
    assert!(location
        .query_pairs()
        .any(|(k, v)| k == "redirect_uri" && v == format!("{base}auth/callback")));
    assert!(response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .contains("Path=/review/"));
    for path in [
        base.trim_end_matches('/').to_owned(),
        base.clone(),
        format!("{base}owner/repo/compare/main...feature/name"),
    ] {
        assert_eq!(
            client.get(path).send().await.unwrap().status(),
            StatusCode::OK
        );
    }
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    // Read application-created state over a fresh credentialed connection after exit.
    // A bare healthz response alone wouldn't prove authenticated durable storage.
    let mut config = AuthConfig::load(&path).await.unwrap();
    let js = async_nats::jetstream::new(Auth::storage_connection(&mut config).await.unwrap());
    let flows = js.get_key_value("harnx_review_oauth_flows").await.unwrap();
    let keys: Vec<String> = flows.keys().await.unwrap().try_collect().await.unwrap();
    assert_eq!(keys.len(), 1);
    assert!(leader_reads::get(&flows, &keys[0]).await.unwrap().is_some());
    let mut stream = js.get_stream("KV_harnx_review_oauth_flows").await.unwrap();
    assert_eq!(
        stream.info().await.unwrap().config.storage,
        async_nats::jetstream::stream::StorageType::File
    );
    let stderr = tokio::fs::read_to_string(stderr_path).await.unwrap();
    broker.assert_sanitized(&stderr);
    assert!(!stderr.contains(super::fixture::CLIENT_SECRET));
    assert!(!stderr.contains(crate::fixtures::TOKEN));
}
