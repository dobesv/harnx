use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::oneshot;

/// Only stops a hung server from hanging the test: a server that exits
/// early is noticed at once, and a loaded machine can take many seconds to
/// start one.
// qual:test_helper
const HANG_GUARD: Duration = Duration::from_secs(120);

/// What the shared toolset runner logs, before the URL, once it has bound its
/// listener.
const SERVING: &str = "serving MCP HTTP at ";

/// A tool server running with `--mcp-http` on a port it bound itself.
///
/// Dropping the handle kills the server and waits for it to exit.
// qual:test_helper
pub struct McpHttpServer {
    url: String,
    _child: KillOnDrop,
}

impl McpHttpServer {
    /// Start `command`, a tool server built on `harnx-toolset-server`, with
    /// the flags that serve MCP over HTTP on a free loopback port, and wait
    /// until it accepts connections.
    pub async fn spawn(mut command: Command) -> Result<Self> {
        command
            .args(["--mcp-http", "--host", "127.0.0.1", "--port", "0"])
            // The address comes from an info-level text record.
            .env("HARNX_LOG_LEVEL", "info")
            .env("HARNX_LOG_FORMAT", "text")
            .env("HARNX_LOG_FILTER", "harnx")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = KillOnDrop(
            command
                .spawn()
                .with_context(|| format!("spawn {command:?}"))?,
        );
        let stderr = child.0.stderr.take().context("server stderr is piped")?;
        let (serving, url) = oneshot::channel();
        std::thread::spawn(move || forward_stderr(stderr, serving));
        let url = tokio::time::timeout(HANG_GUARD, url)
            .await
            .context("the server never logged its MCP HTTP address")?
            .context("the server exited before serving MCP HTTP; its stderr is above")?;
        Ok(Self { url, _child: child })
    }

    /// The server's MCP endpoint, such as `http://127.0.0.1:41234/mcp`.
    pub fn url(&self) -> &str {
        &self.url
    }
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Copies the server's stderr to the test's until it closes, so the server
/// never blocks on a full pipe, and sends the URL when it comes by. Dropping
/// `serving` unsent tells the test that the server is gone.
fn forward_stderr(stderr: ChildStderr, serving: oneshot::Sender<String>) {
    let mut serving = Some(serving);
    let mut stderr = BufReader::new(stderr);
    let mut line = Vec::new();
    while stderr
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let text = String::from_utf8_lossy(&line);
        eprint!("{text}");
        if let Some((_, url)) = text.split_once(SERVING) {
            if let Some(serving) = serving.take() {
                let _ = serving.send(url.trim().to_string());
            }
        }
        line.clear();
    }
}
