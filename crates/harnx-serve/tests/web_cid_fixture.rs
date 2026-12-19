// SPDX-License-Identifier: MIT OR Apache-2.0
//! Opt-in live HTTP fixture: `web_cid_fixture --web-assets web/dist`.
//! No libtest harness; ordinary nextest discovery must not start a server.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_runtime::nats_session_metadata::{
    SessionInitializer, SessionMetadata, SessionMetadataStore,
};
use serde_json::json;

const HTML: &[u8] = b"<!doctype html>\r\n<html><head><meta charset=\"utf-8\"><title>HTML attachment fixture</title></head><body><button id=\"mockup-action\" onclick=\"document.getElementById('mockup-status').textContent='clicked'\">Run mockup</button><p id=\"mockup-status\">ready</p></body></html>\n";
const RULES: &str =
    "rules:\n  - agents: [allowed]\n    scopes: [prompt]\n    users: [alice, bob]\n";

fn main() -> ExitCode {
    if !std::env::args().any(|arg| arg == "--web-assets") {
        return ExitCode::SUCCESS;
    }
    let result = fixture_assets().and_then(|assets| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(run(assets))
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("web_cid_fixture error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn fixture_assets() -> Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    ensure!(
        args.next().as_deref() == Some("--web-assets"),
        "usage: web_cid_fixture --web-assets <dir>"
    );
    let path = PathBuf::from(args.next().context("--web-assets requires a directory")?);
    ensure!(args.next().is_none(), "unexpected fixture arguments");
    ensure!(
        path.join("index.html").is_file(),
        "missing index.html in {}",
        path.display()
    );
    Ok(path.canonicalize()?)
}

async fn seed(nats_url: &str) -> Result<CidUrl> {
    let client = async_nats::connect(nats_url).await?;
    let js = async_nats::jetstream::new(client);
    let session = SessionRef::new(Some("allowed".into()), "htmlfixture".into())?;
    let store = SessionMetadataStore::ensure(&js, 1).await?;
    store
        .create(&SessionMetadata::new(
            &session.session_id,
            SessionInitializer::named("allowed", Default::default()).with_user_id("alice"),
        ))
        .await?;
    let cid = CidUrl::Media {
        session,
        hash: harnx_core::crypto::sha256(std::str::from_utf8(HTML)?),
    };
    let media = harnx_blob_store::media::ensure_attachments_bucket(&js, 1).await?;
    harnx_blob_store::media::put_media(&media, &cid, HTML, "text/html; charset=utf-8").await?;
    Ok(cid)
}

async fn write_config(root: &Path, nats_url: &str) -> Result<()> {
    for dir in [
        "config/agents",
        "config/clients",
        "config/nats_servers",
        "data",
        "state",
        "cache",
    ] {
        tokio::fs::create_dir_all(root.join(dir)).await?;
    }
    for (file, body) in [
        ("config/config.yaml", "model: openai:test\n"),
        ("config/clients/openai.yaml", "type: openai\napi_key: test\nmodels:\n  - name: test\n    type: chat\n    max_input_tokens: 4096\n"),
        ("config/agents/allowed.md", "---\nmodel: openai:test\nrole: assistant\n---\nFixture agent.\n"),
        ("config/access.yaml", RULES),
    ] {
        tokio::fs::write(root.join(file), body).await?;
    }
    tokio::fs::write(
        root.join("config/nats_servers/fixture.yaml"),
        format!("url: {nats_url}\n"),
    )
    .await?;
    Ok(())
}

struct FixtureServer(Child);

impl Drop for FixtureServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(root: &Path, assets: &Path) -> Result<FixtureServer> {
    let log = std::fs::File::create(root.join("server.log"))?;
    let child = Command::new(env!("CARGO_BIN_EXE_harnx-serve"))
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| {
            ["PATH", "HOME", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"]
                .iter()
                .any(|allowed| key.to_string_lossy().eq_ignore_ascii_case(allowed))
        }))
        .env("HARNX_CONFIG_DIR", root.join("config"))
        .env("HARNX_DATA_DIR", root.join("data"))
        .env("HARNX_STATE_DIR", root.join("state"))
        .env("HARNX_CACHE_DIR", root.join("cache"))
        .env("HARNX_NATS_SERVER", "fixture")
        .current_dir(root)
        .args([
            "--addr",
            "127.0.0.1:0",
            "--user-id-source",
            "cookie:owner",
            "--access-rules",
        ])
        .arg(root.join("config/access.yaml"))
        .arg("--web-assets")
        .arg(assets)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()
        .context("launch real harnx-serve")?;
    Ok(FixtureServer(child))
}

async fn wait_for_base(server: &mut FixtureServer, root: &Path) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = tokio::fs::read_to_string(root.join("server.log")).await?;
        if let Some(base) = log.lines().find_map(|line| line.strip_prefix("Web UI:")) {
            return Ok(base.trim().trim_end_matches('/').to_owned());
        }
        if let Some(status) = server.0.try_wait()? {
            bail!("harnx-serve exited during startup ({status}): {log}");
        }
        ensure!(
            Instant::now() < deadline,
            "harnx-serve startup timed out: {log}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn run(assets: PathBuf) -> Result<()> {
    let root = tempfile::tempdir()?;
    let broker = harnx_test_bins::spawn_nats_server().await?.context(
        "real pinned nats-server required; set NATS_SERVER_BIN to its executable, not a shim",
    )?;
    let cid = seed(broker.url()).await?;
    write_config(root.path(), broker.url()).await?;
    let mut server = start_server(root.path(), &assets)?;
    let base = wait_for_base(&mut server, root.path()).await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()?;
    let path = format!(
        "/v1/cid/{}",
        percent_encoding::utf8_percent_encode(&cid.to_string(), percent_encoding::NON_ALPHANUMERIC)
    );
    let response = client
        .get(format!("{base}{path}?preview=2"))
        .header("cookie", "owner=alice")
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "fixture preview was not authorized"
    );
    ensure!(
        response.bytes().await?.as_ref() == HTML,
        "fixture preview bytes changed"
    );
    println!(
        "READY {}",
        json!({ "base_url": base, "cid": cid.to_string(), "cookie": { "name": "owner", "value": "alice" } })
    );
    shutdown_signal().await;
    drop(server);
    drop(broker);
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => (),
                _ = signal.recv() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
