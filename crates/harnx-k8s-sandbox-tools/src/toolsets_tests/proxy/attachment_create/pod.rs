//! `create_attachment` against a real fs server over HTTP, through the
//! production MCP caller.
use super::*;
use harnx_toolset_server::McpToolsetAdapter;
use rmcp::transport::streamable_http_server::{
    session::never::NeverSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use std::path::PathBuf;

/// An fs server configured the way `harnx-fs-tools --mcp-http` configures it.
struct Pod {
    port: u16,
    root: tempfile::TempDir,
    _server: tokio::task::JoinHandle<()>,
}

impl Pod {
    async fn start(sandbox_transport: bool) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let mut allowlist = harnx_tool_allow::ResolvedAllowlist::new();
        allowlist.insert_rwx(root.path());
        let mut toolset = FsToolset::new(allowlist);
        if sandbox_transport {
            toolset = toolset.with_sandbox_transport();
        }
        let adapter = McpToolsetAdapter {
            toolset: Arc::new(toolset),
        };
        let service = StreamableHttpService::new(
            move || Ok(adapter.clone()),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true)
                .disable_allowed_hosts(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let router = axum::Router::new().nest_service("/mcp", service);
        Ok(Self {
            port,
            root,
            _server: tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
        })
    }

    async fn gateway(&self) -> Result<ToolsetFixture> {
        gateway_to(self.port).await
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        let path = self.root.path().join(name);
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    /// A file of zeros that takes no disk space.
    fn write_sparse(&self, name: &str, size: usize) -> Result<PathBuf> {
        let path = self.root.path().join(name);
        std::fs::File::create(&path)?.set_len(size as u64)?;
        Ok(path)
    }
}

/// Bytes that differ along the file, so a truncated or reordered copy fails.
fn patterned(size: usize) -> Vec<u8> {
    (0..size)
        .map(|index| (index * 31 + (index >> 12)) as u8)
        .collect()
}

async fn round_trip(size: usize) -> Result<()> {
    let pod = Pod::start(true).await?;
    let gateway = pod.gateway().await?;
    let bytes = patterned(size);
    let path = pod.write("large.bin", &bytes)?;
    let result = gateway.create(json!({"path": path})).await?;
    let (url, stored, mime_type) = gateway.read_back(&result).await?;
    assert!(stored == bytes, "stored bytes differ from the file");
    assert_eq!(mime_type, "application/octet-stream");
    assert_eq!(digest(&url), worker_digest(&mime_type, &bytes));
    assert!(result.to_string().len() < 8192);
    Ok(())
}

/// Over the 16 MiB reply limit that every other connection keeps.
#[tokio::test(flavor = "multi_thread")]
async fn nats_pod_file_over_the_default_reply_limit_round_trips() -> Result<()> {
    round_trip(17 * 1024 * 1024).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "full 100 MiB payload; run explicitly to check the transport boundary"]
async fn nats_pod_file_at_the_size_limit_round_trips() -> Result<()> {
    round_trip(WRITE_MAX_BYTES).await
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_pod_rejects_a_file_one_byte_over_the_limit() -> Result<()> {
    let pod = Pod::start(true).await?;
    let gateway = pod.gateway().await?;
    let path = pod.write_sparse("sparse.bin", WRITE_MAX_BYTES + 1)?;
    let message = recoverable_message(gateway.create(json!({"path": path})).await);
    assert!(
        message.contains("larger than the 100.0MB limit"),
        "{message}"
    );
    assert_eq!(gateway.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_pod_path_errors_are_recoverable_and_store_nothing() -> Result<()> {
    let pod = Pod::start(true).await?;
    let gateway = pod.gateway().await?;
    let outside = tempfile::NamedTempFile::new()?;
    for (path, expected) in [
        (outside.path().to_path_buf(), "outside allowed read paths"),
        (pod.root.path().join("missing.txt"), "missing.txt"),
        (pod.root.path().to_path_buf(), "regular file"),
    ] {
        let message = recoverable_message(gateway.create(json!({"path": path})).await);
        assert!(message.contains(expected), "{message}");
    }
    assert_eq!(gateway.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_pod_without_read_bytes_names_the_rollout_step() -> Result<()> {
    let pod = Pod::start(false).await?;
    let gateway = pod.gateway().await?;
    let path = pod.write("a.txt", b"a")?;
    let message = recoverable_message(gateway.create(json!({"path": path})).await);
    assert!(message.contains("does not support read_bytes"), "{message}");
    assert!(message.contains("--sandbox-transport"), "{message}");
    assert_eq!(gateway.stored_files(SESSION).await?, 0);
    Ok(())
}

/// The same server and reply, reached through a caller that takes its port for
/// another server's, keeps RMCP's own limit.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_fs_port_accepts_replies_over_the_default_limit() -> Result<()> {
    harnx_core::require_nextest();
    let pod = Pod::start(true).await?;
    let path = pod.write_sparse("large.bin", 17 * 1024 * 1024)?;
    let endpoint = format!("http://127.0.0.1:{}/mcp", pod.port);
    let read = |fs_port: u16| {
        let (args, endpoint) = (json!({"path": path}), endpoint.clone());
        async move {
            let config = McpCallerConfig {
                fs_port,
                ..Default::default()
            };
            let caller = StreamableHttpMcpCaller::with_config(config).unwrap();
            let args = args.as_object().unwrap().clone();
            let cancel = CancellationToken::new();
            caller
                .call(
                    CLAIM,
                    &endpoint,
                    "read_bytes",
                    args,
                    BTreeSet::new(),
                    cancel,
                )
                .await
        }
    };
    assert!(read(pod.port).await.is_ok());
    let error = read(1).await.unwrap_err();
    assert!(error.to_string().contains("16777216"), "{error}");
    Ok(())
}
