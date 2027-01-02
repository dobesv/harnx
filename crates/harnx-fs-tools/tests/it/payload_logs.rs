//! RMCP traces whole messages. On the sandbox transport those carry file
//! contents, which must reach neither the pod's log nor its trace collector.
use crate::mcp_http_client::{connect_client, try_connect_client};
use axum::{body::Bytes, extract::State, routing::post, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SENTINEL: &[u8] = b"sentinel file contents that no log may hold";
/// Stops a hung server from hanging the test; a slow machine needs far less.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// Accepts OTLP/HTTP exports and keeps their undecoded bodies. Strings are
/// stored verbatim in protobuf, so a byte search finds them in any field.
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<u8>>>);

impl Collector {
    async fn serve(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let keep = |State(collector): State<Collector>, body: Bytes| async move {
            collector.0.lock().unwrap().extend_from_slice(&body);
        };
        let app = Router::new()
            .route("/v1/traces", post(keep))
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        endpoint
    }

    fn contains(&self, text: &str) -> bool {
        contains(&self.0.lock().unwrap(), text)
    }
}

fn contains(haystack: &[u8], text: &str) -> bool {
    haystack
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < HANG_GUARD, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A server that logs every RMCP record it is allowed to, into a file.
struct VerboseServer {
    dir: tempfile::TempDir,
    url: String,
    _child: tokio::process::Child,
}

impl VerboseServer {
    async fn start(sandbox_transport: bool, otlp_endpoint: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sentinel.bin"), SENTINEL).unwrap();
        std::fs::write(dir.path().join("encoded.txt"), STANDARD.encode(SENTINEL)).unwrap();
        // The verbose filter hides the server's "serving at" line, so the test
        // has to pick the port. Another process can take it first, and then the
        // server exits.
        for _ in 0..5 {
            let port = free_port();
            let url = format!("http://127.0.0.1:{port}/mcp");
            let mut child = server_command(dir.path(), port, sandbox_transport, otlp_endpoint)
                .spawn()
                .expect("start fs-tools");
            tokio::select! {
                _ = child.wait() => continue,
                () = until_serving(&url, dir.path()) => {}
                () = tokio::time::sleep(HANG_GUARD) => panic!("timed out: {}", read_log(dir.path())),
            }
            return Self {
                dir,
                url,
                _child: child,
            };
        }
        panic!("the server keeps exiting: {}", read_log(dir.path()));
    }

    async fn call(&self, tool: &'static str, args: serde_json::Value) -> CallToolResult {
        let service = connect_client(&self.url).await;
        let request =
            CallToolRequestParams::new(tool).with_arguments(serde_json::from_value(args).unwrap());
        let result = service.peer().call_tool(request).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        service.cancel().await.unwrap();
        result
    }

    /// Move the sentinel both ways through the private byte tools.
    async fn transfer_sentinel(&self) {
        let path = self.dir.path().join("sentinel.bin");
        let reply = self
            .call("read_bytes", serde_json::json!({"path": path}))
            .await;
        let encoded = STANDARD.encode(SENTINEL);
        assert_eq!(reply.structured_content.unwrap()["data_base64"], encoded);
        let args = serde_json::json!({"path": path, "data_base64": encoded});
        self.call("write_bytes", args).await;
    }

    /// Return the same text through an ordinary tool, which is traced in full.
    async fn read_encoded_text(&self) {
        let path = self.dir.path().join("encoded.txt");
        self.call("read", serde_json::json!({"path": path})).await;
    }

    fn log_contains(&self, text: &str) -> bool {
        contains(
            &std::fs::read(self.dir.path().join("server.log")).unwrap(),
            text,
        )
    }
}

fn read_log(dir: &Path) -> String {
    let log = std::fs::read(dir.join("server.log")).unwrap();
    String::from_utf8_lossy(&log).into_owned()
}

fn server_command(
    dir: &Path,
    port: u16,
    sandbox_transport: bool,
    otlp_endpoint: Option<&str>,
) -> tokio::process::Command {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-fs-tools")
        .expect("CARGO_BIN_EXE_harnx-fs-tools must be set");
    let mut command = tokio::process::Command::new(bin);
    command
        .args(["--mcp-http", "--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .arg("--allow-rwx")
        .arg(dir)
        .env("HARNX_LOG_LEVEL", "trace")
        .env("HARNX_LOG_FILTER", "rmcp")
        .env("RUST_LOG", "trace")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env(
            "HARNX_FS_SANDBOX_TRANSPORT",
            if sandbox_transport { "1" } else { "0" },
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.join("server.log")).unwrap())
        .kill_on_drop(true);
    if let Some(endpoint) = otlp_endpoint {
        command
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint)
            .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
            .env("OTEL_BSP_SCHEDULE_DELAY", "50");
    }
    command
}

/// Wait for the server that may read `dir`. An open port isn't enough: it could
/// belong to whichever process took it.
async fn until_serving(url: &str, dir: &Path) {
    while !lists_directory(url, dir).await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn lists_directory(url: &str, dir: &Path) -> bool {
    let Ok(service) = try_connect_client(url).await else {
        return false;
    };
    let args = serde_json::json!({"path": dir});
    let request =
        CallToolRequestParams::new("ls").with_arguments(serde_json::from_value(args).unwrap());
    let listed = service.peer().call_tool(request).await;
    let _ = service.cancel().await;
    listed.is_ok_and(|result| result.is_error != Some(true))
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn pod_log_without_otlp_omits_transferred_files() {
    let encoded = STANDARD.encode(SENTINEL);
    let server = VerboseServer::start(true, None).await;
    server.transfer_sentinel().await;
    assert!(!server.log_contains(&encoded));

    // The same logging does show payloads where nothing is excluded, so the
    // assertion above isn't passing because nothing is logged.
    let control = VerboseServer::start(false, None).await;
    control.read_encoded_text().await;
    wait_until("the control log shows the payload", || {
        control.log_contains(&encoded)
    })
    .await;
}

#[tokio::test]
async fn pod_log_and_trace_export_with_otlp_omit_transferred_files() {
    let encoded = STANDARD.encode(SENTINEL);
    let collector = Collector::default();
    let endpoint = collector.serve().await;
    let server = VerboseServer::start(true, Some(&endpoint)).await;
    server.transfer_sentinel().await;
    // write_bytes ran last, so by now the read_bytes reply has been through
    // the exporter as well.
    wait_until("both byte tools are exported", || {
        collector.contains("read_bytes") && collector.contains("write_bytes")
    })
    .await;
    assert!(!collector.contains(&encoded));
    assert!(!server.log_contains(&encoded));

    let collector = Collector::default();
    let endpoint = collector.serve().await;
    let control = VerboseServer::start(false, Some(&endpoint)).await;
    control.read_encoded_text().await;
    wait_until("the control export shows the payload", || {
        collector.contains(&encoded)
    })
    .await;
}
