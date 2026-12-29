// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::nats_auth::fixture::AuthFixture;
use axum::http::StatusCode;
use harnx_review::auth::config::OAuthProvider;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStderr, ChildStdout, Command},
};

pub(crate) fn command(root: &Path) -> Command {
    configure(Command::new(env!("CARGO_BIN_EXE_harnx-review")), root)
}

/// Applies the harness environment to `command`: clears inherited `HARNX_REVIEW_*` and
/// `HARNX_NATS_*` variables, points `HOME` and the config directory at `root`, and kills the
/// child on drop.
pub(crate) fn configure(mut command: Command, root: &Path) -> Command {
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|k| k.starts_with("HARNX_REVIEW_") || k.starts_with("HARNX_NATS_"))
        {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", root)
        // Else the default token file could be the developer's own.
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    command
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

type StderrLines = Lines<BufReader<ChildStderr>>;

fn stderr_lines(child: &mut Child) -> StderrLines {
    BufReader::new(child.stderr.take().unwrap()).lines()
}

/// Reads until the line starting with `prefix` and returns the rest of that line.
async fn next_line_after(lines: &mut StderrLines, prefix: &str) -> String {
    tokio::time::timeout(Duration::from_secs(120), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(rest) = line.strip_prefix(prefix) {
                return rest.to_owned();
            }
        }
        panic!("process exited before printing {prefix:?}");
    })
    .await
    .unwrap()
}

/// [`next_line_after`] on the child's stderr, which is drained from then on.
async fn listening_line(child: &mut Child, prefix: &str) -> String {
    let mut lines = stderr_lines(child);
    let rest = next_line_after(&mut lines, prefix).await;
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    rest
}

const LOCAL_LISTENING: &str = "harnx-review local mode listening on ";

/// Reads stderr until the local-mode listening line and returns the base URL it names.
pub(crate) async fn listening_base(child: &mut Child) -> String {
    listening_line(child, LOCAL_LISTENING).await
}

/// Reads stderr until the hosted listening line and returns the base URL of its bound address.
#[cfg(unix)]
pub(crate) async fn hosted_listening_base(child: &mut Child) -> String {
    let rest = listening_line(child, "harnx-review listening on ").await;
    let addr = rest.split(';').next().unwrap();
    format!("http://{addr}/")
}

#[tokio::test]
async fn local_mode_rejects_hosted_only_options() {
    let root = tempfile::tempdir().unwrap();
    let token = root.path().join("token");
    std::fs::write(&token, "x").unwrap();
    let cases: [(&[&str], &str); 4] = [
        (&["--local-cache-base", "b"], "unexpected argument"),
        (&["--public-base", "http://127.0.0.1:9/"], "--public-base"),
        (
            &[
                "--github-app-id",
                "1",
                "--github-installation-id",
                "2",
                "--github-private-key-file",
                "key.pem",
            ],
            "GitHub App",
        ),
        (
            &["--store", "files", "--auth-config", "auth.json"],
            "--auth-config",
        ),
    ];
    for (args, message) in cases {
        let output = command(root.path())
            .args(args)
            .env("HARNX_NATS_URL", "nats://127.0.0.1:1")
            .stderr(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

/// `--addr` only applies to OAuth mode, so without an auth config clap rejects it before
/// anything starts, whether it comes from the flag or the environment.
#[tokio::test]
async fn addr_without_an_auth_config_fails_at_argument_parsing() {
    let root = tempfile::tempdir().unwrap();
    for (args, env) in [
        (&["--addr", "0.0.0.0:8086"][..], None),
        (&["--addr", "127.0.0.1:0"][..], None),
        (&[][..], Some("0.0.0.0:8086")),
    ] {
        let mut command = command(root.path());
        command
            .args(args)
            .env("HARNX_NATS_URL", "nats://127.0.0.1:1")
            .stderr(Stdio::piped());
        if let Some(addr) = env {
            command.env("HARNX_REVIEW_ADDR", addr);
        }
        let output = command.output().await.unwrap();
        // clap exits with 2 on usage errors.
        assert_eq!(output.status.code(), Some(2), "{args:?} {env:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("--auth-config"),
            "{args:?} {env:?}: {stderr}"
        );
    }
}

#[tokio::test]
async fn local_process_starts_without_a_token_and_names_the_variable() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut child = command(f.git.root.path())
        .env(
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            f.git.root.path().join("missing-token"),
        )
        .env("HARNX_NATS_URL", f.nats_url())
        .env(
            "HARNX_REVIEW_CACHE_ROOT",
            f.git.root.path().join("local-cache"),
        )
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = listening_base(&mut child).await;
    assert!(base.starts_with("http://127.0.0.1:"), "{base}");
    let client = client();
    let config: serde_json::Value = client
        .get(format!("{base}api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["public_base"], base);
    for path in [
        "api/auth/session",
        "api/compare?owner=owner&repo=repo&head=main",
    ] {
        // The listening line precedes the identity probe's result: until it lands, session
        // requests answer 503 `initializing`. Retry only that, then assert the final error.
        let error = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let response = client.get(format!("{base}{path}")).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
                let error: serde_json::Value = response.json().await.unwrap();
                if error["error"] != "initializing" {
                    return error;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{path}: still initializing after 30s"));
        assert_eq!(error["error"], "github_token_unavailable", "{path}");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"));
    }
    let shared = f.git.root.path().join("local-cache");
    assert!(shared.is_dir());
    assert!(!shared.join("instances").exists());
}

/// With no arguments at all the binary runs local mode on a random loopback port.
#[tokio::test]
async fn bare_process_starts_local_mode_on_a_random_loopback_port() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut child = command(f.git.root.path())
        .env("HARNX_NATS_URL", f.nats_url())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let base = listening_base(&mut child).await;
    let url = url::Url::parse(&base).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"), "{base}");
    let port = url.port().unwrap();
    assert!(port != 0 && port != 8086, "{base}");
    let config: serde_json::Value = client()
        .get(format!("{base}api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["public_base"], base);
    assert_eq!(config["auth_required"], false);
}

/// `command` cleared every `HARNX_NATS_*` variable, so a NATS connection would fail startup.
#[tokio::test]
async fn file_store_starts_without_nats_and_serves_http() {
    let root = tempfile::tempdir().unwrap();
    let token = root.path().join("token");
    std::fs::write(&token, "x").unwrap();
    let store = root.path().join("store");
    let mut child = command(root.path())
        .args(["--store", "files", "--store-dir"])
        .arg(&store)
        .env("HARNX_REVIEW_GITHUB_TOKEN_FILE", &token)
        .env("HARNX_REVIEW_CACHE_ROOT", root.path().join("cache"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = stderr_lines(&mut child);
    let base = next_line_after(&mut lines, LOCAL_LISTENING).await;
    let rest = next_line_after(&mut lines, "harnx-review file store at ").await;
    assert_eq!(
        rest,
        format!(
            "{}; the reviews tools are not served in this mode",
            store.display()
        )
    );
    let response = client().get(format!("{base}healthz")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(store.join("documents/.lock").is_file());
}

/// The `documents` bucket exists before the process starts and holds a record from 2020, far
/// past any retention.
#[tokio::test]
async fn startup_sweeps_expired_records_from_the_file_store() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let documents = store.join("documents");
    std::fs::create_dir_all(&documents).unwrap();
    std::fs::write(documents.join(".lock"), "").unwrap();
    let old = documents.join("k-old.rec");
    std::fs::write(
        &old,
        "{\"revision\":1,\"written_at\":\"2020-01-01T00:00:00Z\"}\nvalue",
    )
    .unwrap();
    let mut child = command(root.path())
        .args(["--store", "files", "--store-dir"])
        .arg(&store)
        .env("HARNX_REVIEW_CACHE_ROOT", root.path().join("cache"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    listening_base(&mut child).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while old.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the expired record was not swept");
}

#[tokio::test]
async fn unusable_store_dir_fails_startup_naming_the_flag() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let output = command(root.path())
        .args(["--store", "files", "--store-dir"])
        .arg(&file)
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--store-dir"), "{stderr}");
    assert!(stderr.contains(&file.display().to_string()), "{stderr}");
}

/// Runs `wait` on `store` for a review it doesn't hold, with a 1 second timeout.
async fn wait_on(root: &Path, store: &Path) -> std::process::Output {
    command(root)
        .args(["wait", "--url-base", "http://127.0.0.1:1/"])
        .args(["--repo-id", "1", "--head-sha", &"a".repeat(40)])
        .args(["--timeout-seconds", "1", "--store-dir"])
        .arg(store)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap()
}

#[tokio::test]
async fn wait_on_a_missing_store_directory_fails_and_creates_nothing() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let output = wait_on(root.path(), &missing).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--store-dir"), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!missing.exists());
}

#[tokio::test]
async fn wait_on_an_empty_store_times_out() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let output = wait_on(root.path(), &store).await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Run the same command again"), "{stdout}");
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn wait_refuses_an_argument_that_is_not_utf_8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let root = tempfile::tempdir().unwrap();
    let output = command(root.path())
        .args(["wait", "--store-dir", "/s", "--plan-url", "p", "--url-base"])
        .arg(OsStr::from_bytes(b"\xff"))
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_plan_dir_that_is_not_utf_8_does_not_crash_startup() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let root = tempfile::tempdir().unwrap();
    let mut command = mcp_command(root.path());
    command
        .arg("--plan-dir")
        .arg(OsStr::from_bytes(b"missing-\xff"))
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(60), command.output());
    let output = output.await.expect("the process exits").unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--plan-dir missing-"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// `--mcp-stdio` on a store directory under `root`, with piped stdout.
fn mcp_command(root: &Path) -> Command {
    let mut command = command(root);
    command
        .args(["--mcp-stdio", "--store", "files", "--store-dir"])
        .arg(root.join("store"))
        .env("HARNX_REVIEW_CACHE_ROOT", root.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

/// A `--mcp-stdio` process, and what it has written to stdout.
struct McpProcess {
    child: Child,
    stdin: Box<dyn AsyncWrite + Send + Unpin>,
    stdout: Lines<BufReader<ChildStdout>>,
    written: Vec<String>,
}

impl McpProcess {
    /// Starts the process and sends the `initialize` handshake.
    async fn start(root: &Path) -> Self {
        let mut process = Self::spawn(root);
        process.initialize().await;
        process
    }

    fn spawn(root: &Path) -> Self {
        Self::new(mcp_command(root).spawn().unwrap())
    }

    /// `child` has a pipe for stdin.
    fn new(mut child: Child) -> Self {
        let stdin = child.stdin.take().unwrap();
        Self::with_stdin(child, Box::new(stdin))
    }

    /// `child` reads what is written to `stdin`.
    fn with_stdin(mut child: Child, stdin: Box<dyn AsyncWrite + Send + Unpin>) -> Self {
        Self {
            stdin,
            stdout: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            written: Vec::new(),
        }
    }

    async fn initialize(&mut self) {
        let params = json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "1.0.0"},
        });
        self.request(1, "initialize", params).await;
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.send(initialized).await;
    }

    /// Asks for far more than the pipe and the process's own buffers hold, and reads one reply:
    /// the process is then writing the others, which nobody reads.
    async fn leave_replies_unread(&mut self) {
        for id in 100..300 {
            let request = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
            self.send(request).await;
        }
        self.stdout.next_line().await.unwrap().unwrap();
    }

    /// Sends SIGTERM and returns the exit code.
    #[cfg(target_os = "linux")]
    async fn terminate(&mut self) -> Option<i32> {
        let pid = self.child.id().unwrap();
        handles_sigterm(pid).await;
        let kill = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        assert!(kill.await.unwrap().success());
        exit_code(&mut self.child).await
    }

    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.stdin.write_all(line.as_bytes()).await.unwrap();
    }

    /// The result of a request, which is the next line the process writes.
    async fn request(&mut self, id: u32, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(request).await;
        let line = tokio::time::timeout(Duration::from_secs(60), self.stdout.next_line());
        let line = line.await.expect("a response").unwrap();
        let line = line.expect("stdout is open");
        let mut response: Value = serde_json::from_str(&line).unwrap();
        self.written.push(line);
        assert_eq!(response["id"], id, "{response}");
        response["result"].take()
    }

    /// Lists the tools as a client of protocol 2026-07-28 does: `initialize` can't agree on that
    /// version, so each request names it.
    async fn list_tools(&mut self) -> Value {
        let meta = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "claude-code", "version": "1.0.0"},
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        self.request(2, "tools/list", json!({"_meta": meta})).await
    }

    /// Closes stdin and returns every line written to stdout, once the process has exited with
    /// code 0.
    async fn close(mut self) -> Vec<String> {
        drop(self.stdin);
        assert_eq!(exit_code(&mut self.child).await, Some(0));
        while let Some(line) = self.stdout.next_line().await.unwrap() {
            self.written.push(line);
        }
        self.written
    }
}

async fn exit_code(child: &mut Child) -> Option<i32> {
    let exit = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    exit.expect("the process exits").unwrap().code()
}

/// Claude Code drops a server whose `tools/list` result lacks them.
#[tokio::test]
async fn tools_list_carries_the_cache_fields_claude_code_requires() {
    let root = tempfile::tempdir().unwrap();
    let mut initialized = McpProcess::start(root.path()).await;
    assert_listed(&initialized.list_tools().await);
    // Clients of that protocol version may open the session with any request.
    let mut uninitialized = McpProcess::spawn(root.path());
    assert_listed(&uninitialized.list_tools().await);
}

fn assert_listed(listed: &Value) {
    assert!(listed["ttlMs"].is_number(), "{listed}");
    let scope = listed["cacheScope"].as_str();
    assert!(matches!(scope, Some("public" | "private")), "{listed}");
    assert!(!listed["tools"].as_array().unwrap().is_empty(), "{listed}");
}

#[tokio::test]
async fn stdout_carries_only_json_rpc() {
    let root = tempfile::tempdir().unwrap();
    let mut process = McpProcess::start(root.path()).await;
    process.list_tools().await;
    assert_json_rpc(&process.close().await);
}

/// `written` is the replies to two requests.
fn assert_json_rpc(written: &[String]) {
    assert_eq!(written.len(), 2, "{written:?}");
    for line in written {
        let message: Value = serde_json::from_str(line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
}

#[tokio::test]
async fn the_process_exits_when_stdin_closes() {
    let root = tempfile::tempdir().unwrap();
    McpProcess::start(root.path()).await.close().await;

    // Also when the client never said anything.
    let mut child = mcp_command(root.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let served = listening_line(&mut child, "harnx-review file store at ").await;
    assert!(served.ends_with("over MCP on stdio"), "{served}");
    drop(child.stdin.take());
    assert_eq!(exit_code(&mut child).await, Some(0));
}

/// A page request that is never finished, on a connection that stays open until it is dropped.
async fn unfinished_request(base: &str) -> tokio::net::TcpStream {
    let addr = base.trim_start_matches("http://").trim_end_matches('/');
    let mut request = tokio::net::TcpStream::connect(addr).await.unwrap();
    request.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    // The server has to have begun reading it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    request
}

/// As when a client closes stdin while the server is busy. Both would take at least 10 seconds.
#[tokio::test]
async fn unfinished_work_does_not_keep_the_process() {
    let root = tempfile::tempdir().unwrap();
    // The sweep at startup waits for this lock.
    let bucket = root.path().join("store/registrations");
    std::fs::create_dir_all(&bucket).unwrap();
    let lock = std::fs::File::create(bucket.join(".lock")).unwrap();
    lock.lock().unwrap();
    let mut command = mcp_command(root.path());
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let base = listening_base(&mut child).await;
    let mut process = McpProcess::new(child);
    process.initialize().await;

    let _request = unfinished_request(&base).await;

    let closed = Instant::now();
    drop(process.stdin);
    assert_eq!(exit_code(&mut process.child).await, Some(0));
    let took = closed.elapsed();
    assert!(took < Duration::from_secs(6), "{took:?}");
}

/// Unlike a client that closed the pipe, one that can't be written to has lost replies it wants.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_failed_write_to_stdout_fails_the_process() {
    for page_request_open in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let full = std::fs::File::options().write(true).open("/dev/full");
        let mut command = mcp_command(root.path());
        command.stdout(full.unwrap()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut stderr = stderr_lines(&mut child);
        let base = next_line_after(&mut stderr, LOCAL_LISTENING).await;
        let _request = if page_request_open {
            Some(unfinished_request(&base).await)
        } else {
            None
        };

        let started = Instant::now();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let mut printed = String::new();
        while let Some(line) = stderr.next_line().await.unwrap() {
            printed.push_str(&line);
        }
        assert_eq!(exit_code(&mut child).await, Some(1), "{printed}");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(6), "{took:?}");
        let full = std::io::Error::from_raw_os_error(libc::ENOSPC).to_string();
        assert!(printed.contains(&full), "{printed}");
    }
}

/// Waits until the process has a SIGTERM handler, which it installs while it starts serving: an
/// answered request doesn't show that. Linux lists the signals a process handles.
#[cfg(target_os = "linux")]
async fn handles_sigterm(pid: u32) {
    const SIGTERM_BIT: u64 = 1 << (libc::SIGTERM - 1);
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            let caught = status.lines().find_map(|line| line.strip_prefix("SigCgt:"));
            let caught = u64::from_str_radix(caught.unwrap().trim(), 16).unwrap();
            if caught & SIGTERM_BIT != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the process handles SIGTERM");
}

/// Some clients, such as those on Node, connect a socket and keep it open while they stop the
/// server.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn sigterm_stops_the_process_while_stdin_is_open() {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    let root = tempfile::tempdir().unwrap();
    let (client, stdin) = UnixStream::pair().unwrap();
    client.set_nonblocking(true).unwrap();
    let client = tokio::net::UnixStream::from_std(client).unwrap();
    let mut command = mcp_command(root.path());
    let child = command.stdin(OwnedFd::from(stdin)).spawn().unwrap();
    let mut process = McpProcess::with_stdin(child, Box::new(client));
    process.initialize().await;
    assert_eq!(process.terminate().await, Some(0));
}

#[tokio::test]
async fn unread_replies_do_not_keep_the_process_after_stdin_closes() {
    let root = tempfile::tempdir().unwrap();
    let mut process = McpProcess::start(root.path()).await;
    process.leave_replies_unread().await;
    drop(process.stdin);
    assert_eq!(exit_code(&mut process.child).await, Some(0));
}

/// The process answers a malformed request before it takes another one, so with replies unread it
/// takes none of those that follow.
#[tokio::test]
async fn requests_that_are_not_taken_do_not_hide_that_stdin_closed() {
    let root = tempfile::tempdir().unwrap();
    let mut process = McpProcess::start(root.path()).await;
    process.leave_replies_unread().await;
    process
        .send(json!({"jsonrpc": "2.0", "id": 300, "method": 5}))
        .await;
    // More than the 64 KiB that the process once held back, and little enough to be written here
    // even if it reads no more than that.
    let padding = "x".repeat(1000);
    for id in 301..401 {
        process
            .send(json!({"jsonrpc": "2.0", "id": id, "method": "ping", "params": {"padding": padding}}))
            .await;
    }
    let closed = Instant::now();
    drop(process.stdin);
    assert_eq!(exit_code(&mut process.child).await, Some(0));
    assert!(closed.elapsed() < Duration::from_secs(6));
}

/// Stdin is read ahead of the session so that its end is seen, but not without limit.
#[tokio::test]
async fn more_requests_than_are_held_for_the_session_fail_the_process() {
    let root = tempfile::tempdir().unwrap();
    let mut command = mcp_command(root.path());
    let child = command.stderr(Stdio::piped()).spawn().unwrap();
    let mut process = McpProcess::new(child);
    process.initialize().await;
    process.leave_replies_unread().await;
    process
        .send(json!({"jsonrpc": "2.0", "id": 300, "method": 5}))
        .await;
    let mut stdin = process.stdin;
    // Stdin stays open. Writing fails once the process has gone.
    let sent = tokio::spawn(async move {
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..160 {
            if stdin.write_all(&chunk).await.is_err() {
                break;
            }
        }
        stdin
    });
    let mut stderr = process.child.stderr.take().unwrap();
    let mut printed = String::new();
    let ended = tokio::time::timeout(Duration::from_secs(30), stderr.read_to_string(&mut printed));
    ended.await.expect("the process exits").unwrap();
    assert_eq!(exit_code(&mut process.child).await, Some(1), "{printed}");
    assert!(printed.contains("replies unread"), "{printed}");
    drop(sent.await.unwrap());
}

/// A client whose requests can't be read hasn't closed the session.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_read_from_stdin_fails_the_process() {
    let root = tempfile::tempdir().unwrap();
    let mut command = mcp_command(root.path());
    command
        .stdin(std::fs::File::open(root.path()).unwrap())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut printed = String::new();
    stderr.read_to_string(&mut printed).await.unwrap();
    assert_eq!(exit_code(&mut child).await, Some(1), "{printed}");
    assert!(printed.contains("from stdin"), "{printed}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn unread_replies_do_not_keep_the_process_after_sigterm() {
    let root = tempfile::tempdir().unwrap();
    let mut process = McpProcess::start(root.path()).await;
    process.leave_replies_unread().await;
    assert_eq!(process.terminate().await, Some(0));
}

/// Stdin stays open: such a client can't get another reply, so there is nothing left to serve.
#[tokio::test]
async fn the_process_exits_when_only_stdout_is_closed() {
    let root = tempfile::tempdir().unwrap();
    let McpProcess {
        mut child,
        mut stdin,
        stdout,
        ..
    } = McpProcess::start(root.path()).await;
    drop(stdout);
    // The closed pipe is noticed when a reply is written to it.
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
        .await
        .unwrap();
    assert_eq!(exit_code(&mut child).await, Some(0));
}

/// Linking needs GitHub to accept the token, which a child process can't get from the fixture, so
/// the call ends in the token error.
#[tokio::test]
async fn a_tool_call_writes_only_json_rpc_to_stdout() {
    let root = tempfile::tempdir().unwrap();
    let plan = root.path().join("plan.md");
    std::fs::write(&plan, "# Ship it\n").unwrap();
    let mut process = McpProcess::start(root.path()).await;
    let params = json!({"name": "reviews_link_plan", "arguments": {"paths": [plan]}});
    let called = process.request(2, "tools/call", params).await;
    assert_eq!(called["isError"], true, "{called}");
    let text = called["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("github_token_unavailable"), "{text}");
    assert!(text.contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"), "{text}");
    let default = Path::new("harnx-review").join("github-token");
    assert!(text.contains(default.to_str().unwrap()), "{text}");
    assert_json_rpc(&process.close().await);
}

#[tokio::test]
async fn mcp_stdio_without_the_file_store_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut child = command(root.path())
        .arg("--mcp-stdio")
        .env("HARNX_NATS_URL", "nats://127.0.0.1:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(exit_code(&mut child).await, Some(1));
    let (mut stdout, mut stderr) = (String::new(), String::new());
    let pipes = (child.stdout.as_mut(), child.stderr.as_mut());
    pipes.0.unwrap().read_to_string(&mut stdout).await.unwrap();
    pipes.1.unwrap().read_to_string(&mut stderr).await.unwrap();
    assert_eq!(stdout, "");
    let message = "--mcp-stdio needs --store files (HARNX_REVIEW_STORE)";
    assert!(stderr.contains(message), "{stderr}");
}

#[tokio::test]
async fn a_plan_dir_that_is_a_file_fails_startup_and_is_named() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let mut command = mcp_command(root.path());
    command.arg("--plan-dir").arg(&file).stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(60), command.output());
    let output = output.await.expect("the process exits").unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let named = format!("--plan-dir {}", file.display());
    assert!(stderr.contains(&named), "{stderr}");
    // Nothing was created before the check.
    assert!(!root.path().join("store").exists());
}

#[tokio::test]
async fn a_missing_plan_dir_is_named_and_the_server_starts() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let mut command = mcp_command(root.path());
    command.arg("--plan-dir").arg(&missing);
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = stderr_lines(&mut child);
    let warning = next_line_after(&mut lines, "harnx-review skipped --plan-dir ").await;
    assert!(warning.starts_with(missing.to_str().unwrap()), "{warning}");
    next_line_after(&mut lines, LOCAL_LISTENING).await;
}

#[tokio::test]
async fn startup_names_the_directories_plans_may_come_from() {
    let root = tempfile::tempdir().unwrap();
    let plans = root.path().join("plans");
    std::fs::create_dir(&plans).unwrap();
    let mut command = mcp_command(root.path());
    command
        .current_dir(root.path())
        .arg("--plan-dir")
        .arg(&plans);
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let named = listening_line(&mut child, "harnx-review plan files may come from ").await;
    let canonical = |dir: &Path| dir.canonicalize().unwrap().display().to_string();
    assert_eq!(
        named,
        format!("{}, {}", canonical(root.path()), canonical(&plans))
    );
}

/// Runs the `reviews` tool server in a child process. Unix-only: stopping it cleanly takes
/// SIGTERM.
#[cfg(unix)]
pub(crate) mod served {
    use super::{command, listening_base};
    use crate::nats_auth::fixture::AuthFixture;
    use futures_util::TryStreamExt;
    use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE};
    use harnx_review::auth::config::OAuthProvider;
    use harnx_toolset::{ToolErrorPayload, ToolReply, HDR_CALL_ID, HDR_IDEMPOTENCY_KEY};
    use std::{process::Stdio, time::Duration};
    use tokio::process::{Child, Command};

    /// A `reviews` tool server running in a child process, reached over NATS.
    pub(crate) struct ServedTools {
        pub client: async_nats::Client,
        pub scope: ServerScope,
        identity: String,
    }

    impl ServedTools {
        /// Waits for the tool server to register under `scope`.
        pub(crate) async fn registered(client: async_nats::Client, scope: ServerScope) -> Self {
            let js = async_nats::jetstream::new(client.clone());
            let prefix = format!("{scope}.");
            let identity = tokio::time::timeout(Duration::from_secs(120), async {
                loop {
                    if let Ok(registry) = js
                        .get_key_value(harnx_toolset_server::TOOL_REGISTRY_BUCKET)
                        .await
                    {
                        let keys: Vec<String> =
                            registry.keys().await.unwrap().try_collect().await.unwrap();
                        if let Some(identity) =
                            keys.iter().find_map(|key| key.strip_prefix(&prefix))
                        {
                            return identity.to_owned();
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("reviews tools registered");
            Self {
                client,
                scope,
                identity,
            }
        }

        /// The tool server identity it registered under.
        pub(crate) fn identity(&self) -> &str {
            &self.identity
        }

        /// Calls `tool` the way a worker does, as session `storage_key` of `pantheon/atlas`.
        pub(crate) async fn call(
            &self,
            storage_key: &str,
            tool: &str,
            args: serde_json::Value,
        ) -> ToolReply {
            static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let call_id = format!(
                "review-test-{}",
                CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let request = serde_json::json!({
                "operation_id": call_id,
                "call_id": call_id,
                "tool": tool,
                "args": args,
                "parent_session_id": storage_key,
                "parent_agent": "pantheon/atlas",
                "parent_local_session_id": "abc123",
            });
            let mut headers = async_nats::HeaderMap::new();
            headers.insert(HDR_CALL_ID, call_id.as_str());
            headers.insert(HDR_IDEMPOTENCY_KEY, call_id.as_str());
            let message = tokio::time::timeout(
                Duration::from_secs(30),
                self.client.request_with_headers(
                    self.scope.tool_subject(&self.identity, tool),
                    headers,
                    serde_json::to_vec(&request).unwrap().into(),
                ),
            )
            .await
            .expect("tool reply in time")
            .unwrap();
            serde_json::from_slice(&message.payload).unwrap()
        }

        /// Calls `link` until the service finishes its startup identity check, and returns the
        /// first other error.
        pub(crate) async fn link_until_ready(&self, storage_key: &str) -> String {
            let args = serde_json::json!({"repo": "owner/repo", "head": "feature/name"});
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let error = recoverable(self.call(storage_key, "link", args.clone()).await);
                    if !error.starts_with("initializing") {
                        return error;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("the service finishes initializing")
        }

        /// Sends SIGTERM, then checks the process exits cleanly, which it only does after joining
        /// the tool server, and that nothing answers on the tool subjects any more.
        pub(crate) async fn terminate_and_check_stopped(&self, child: &mut Child) {
            let pid = child.id().unwrap().to_string();
            let status = Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .await
                .unwrap();
            assert!(status.success());
            let exit = tokio::time::timeout(Duration::from_secs(60), child.wait())
                .await
                .expect("process exits after SIGTERM")
                .unwrap();
            assert!(exit.success(), "{exit:?}");
            let error = self
                .client
                .request(self.scope.tool_subject(&self.identity, "link"), "{}".into())
                .await
                .unwrap_err();
            assert_eq!(
                error.kind(),
                async_nats::client::RequestErrorKind::NoResponders,
                "{error}"
            );
        }
    }

    /// Errors only the reviews toolset gives for a `link` from an unleased session.
    pub(crate) fn reviews_tool_error(error: &str) -> bool {
        ["session_not_leased", "github_"]
            .iter()
            .any(|prefix| error.starts_with(prefix))
    }

    fn recoverable(reply: ToolReply) -> String {
        match reply.result {
            Err(ToolErrorPayload::Recoverable(message)) => message,
            other => panic!("expected a recoverable tool error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_process_serves_the_reviews_tools_under_its_scope() {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let scope = ServerScope::new();
        let mut child = command(f.git.root.path())
            .env(
                "HARNX_REVIEW_GITHUB_TOKEN_FILE",
                f.git.root.path().join("token"),
            )
            .env("HARNX_NATS_URL", f.nats_url())
            .env(
                "HARNX_REVIEW_CACHE_ROOT",
                f.git.root.path().join("local-cache"),
            )
            .env(HARNX_SERVER_SCOPE, scope.as_str())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        listening_base(&mut child).await;
        let client = async_nats::connect(f.nats_url()).await.unwrap();
        let tools = ServedTools::registered(client, scope).await;

        // The call reaches the ReviewTools behind the process's NATS connection. Child processes
        // can't use the fixture's GitHub, so the answer is the token check's verdict or, once that
        // passes, the missing lease.
        let error = tools.link_until_ready(&"ab".repeat(32)).await;
        assert!(reviews_tool_error(&error), "{error}");

        tools.terminate_and_check_stopped(&mut child).await;
    }
}
