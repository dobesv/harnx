// SPDX-License-Identifier: MIT OR Apache-2.0

//! The review tools over MCP, for one client.

use super::{ReviewTools, StandaloneHost};
use anyhow::Context;
use harnx_toolset_server::McpToolsetAdapter;
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerConfig,
    },
    service::{QuitReason, RequestContext, ServerInitializeError},
    transport::IntoTransport,
    ErrorData, RoleServer, ServerHandler, ServiceExt,
};
use std::{
    io::{self, ErrorKind, Read, Write},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    sync::{mpsc, oneshot},
};
use tokio_util::{io::SyncIoBridge, sync::CancellationToken};

const SERVER_NAME: &str = "harnx-review";
const INSTRUCTIONS: &str = "Review tools. After pushing a branch, call reviews_link (or reviews_link_plan for plan files), give the user the URL, and run the returned wait_command in the background. When it exits with comments, act on them, answer each with reviews_reply and reviews_resolve, then run the command it printed to wait again.";
/// How much of stdin may wait for the session to take it. A client that sends more while it leaves
/// replies unread has its session ended.
const REQUEST_BACKLOG_BYTES: usize = 8 * 1024 * 1024;
/// What each read of stdin counts for on top of its bytes while it waits. A read is held as an
/// allocation and a queue entry of its own, and a client that writes a byte at a time would
/// otherwise have many times the limit held for it.
const CHUNK_OVERHEAD_BYTES: usize = 64;
const BRIDGE_BUFFER_BYTES: usize = 64 * 1024;
/// How long replies may still be written, and other work may go on, once the session is ending.
pub(super) const EXIT_GRACE: Duration = Duration::from_secs(3);

/// The shared adapter, for a session that is known by its client's name.
struct Handler {
    adapter: McpToolsetAdapter,
    host: Arc<StandaloneHost>,
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        self.adapter
            .get_info()
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.adapter.list_tools(request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Set here and not in `initialize`: newer clients skip that request and name themselves
        // in each call instead.
        if let Some(client) = context.client_info() {
            self.host.set_client(&client.name);
        }
        self.adapter.call_tool(request, context).await
    }
}

/// Serves `tools` to one MCP client over `transport` until the client disconnects or `stop`
/// is cancelled. Records the client's name in `host`.
pub async fn serve_mcp<T, E, A>(
    tools: Arc<ReviewTools>,
    host: Arc<StandaloneHost>,
    transport: T,
    stop: CancellationToken,
) -> anyhow::Result<()>
where
    T: IntoTransport<RoleServer, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let handler = Handler {
        adapter: McpToolsetAdapter { toolset: tools },
        host,
    };
    let session = match handler.serve_with_ct(transport, stop.child_token()).await {
        Ok(session) => session,
        // It ended before the client sent its first request.
        Err(ServerInitializeError::ConnectionClosed(_) | ServerInitializeError::Cancelled) => {
            return Ok(())
        }
        // Its first reply could not be written, so the client has gone.
        Err(error @ ServerInitializeError::TransportError { .. }) => {
            eprintln!("harnx-review: the MCP client left while the session started: {error}");
            return Ok(());
        }
        Err(error) => return Err(error).context("start the MCP session"),
    };
    match session.waiting().await.context("run the MCP session")? {
        QuitReason::JoinError(error) => Err(error).context("run the MCP session"),
        _ => Ok(()),
    }
}

/// `serve_mcp` on this process's stdin and stdout. Also ends when a reply can't be written, since
/// the client then gets no other either. That is an error unless the client closed the pipe, and so
/// is a failure to read stdin.
///
/// Cancels `ending` as soon as the session starts to end: when stdin closes, `stop` is cancelled or
/// this returns. The client may leave replies unread, so [`super::serve_with_http`] bounds what
/// follows.
pub async fn serve_stdio(
    tools: Arc<ReviewTools>,
    host: Arc<StandaloneHost>,
    stop: CancellationToken,
    ending: CancellationToken,
) -> anyhow::Result<()> {
    let (requests, taken) = tokio::io::duplex(BRIDGE_BUFFER_BYTES);
    let (stdout, replies) = tokio::io::duplex(BRIDGE_BUFFER_BYTES);
    let stdout = SyncIoBridge::new(stdout);
    let (mut backlog, read_ahead) = Backlog::new(REQUEST_BACKLOG_BYTES);
    let stdin_closed = ending.clone().drop_guard();
    let read = on_thread("mcp-stdin", move || {
        let _closed = stdin_closed;
        // A failure takes `backlog` with it, so that the session doesn't end first as if the
        // client had closed stdin.
        copy(io::stdin(), &mut backlog).map_err(|error| (error, backlog))
    })?;
    let taken = async {
        read_ahead.feed(taken).await;
        std::future::pending().await
    };
    let mut written = on_thread("mcp-stdout", move || copy(stdout, io::stdout()))?;
    let session = async {
        tokio::select! {
            // First, because the writer also ends once serving has, and the result must not be
            // lost then.
            biased;
            served = serve_mcp(tools, host, (requests, replies), stop.clone()) => {
                let written = tokio::time::timeout(EXIT_GRACE, written).await;
                served.and(written.map_or(Ok(()), replies_written))
            }
            written = &mut written => replies_written(written),
        }
    };
    let _returned = ending.clone().drop_guard();
    let stopped = async {
        stop.cancelled().await;
        ending.cancel();
        std::future::pending().await
    };
    tokio::select! {
        served = session => served,
        served = stopped => served,
        served = taken => served,
        Ok(Err((error, _backlog))) = read => Err(error).context("read MCP requests from stdin"),
    }
}

/// What was read from stdin and the session hasn't taken yet.
///
/// The session stops taking requests while the client leaves a reply to a malformed one unread.
/// Stdin is read all the same, into this, or its end would not be seen until the client read on.
struct Backlog {
    chunks: mpsc::UnboundedSender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
    max: usize,
}

/// The session's end of a [`Backlog`].
struct ReadAhead {
    chunks: mpsc::UnboundedReceiver<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
}

impl Backlog {
    /// Holds at most `max` bytes, counting [`CHUNK_OVERHEAD_BYTES`] for each read of stdin.
    fn new(max: usize) -> (Self, ReadAhead) {
        let (sender, chunks) = mpsc::unbounded_channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let backlog = Self {
            chunks: sender,
            waiting: waiting.clone(),
            max,
        };
        (backlog, ReadAhead { chunks, waiting })
    }
}

/// What a chunk of `len` bytes counts for in a [`Backlog`].
const fn held(len: usize) -> usize {
    len.saturating_add(CHUNK_OVERHEAD_BYTES)
}

impl Write for Backlog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let held = held(bytes.len());
        let waiting = self.waiting.fetch_add(held, Ordering::Relaxed) + held;
        if waiting > self.max {
            return Err(io::Error::other(format!(
                "over {} bytes of requests wait while the client leaves replies unread",
                self.max
            )));
        }
        // The session has ended.
        let sent = self.chunks.send(bytes.to_vec());
        sent.map_err(|_| ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ReadAhead {
    /// Writes what was read to `session` as it takes it, until stdin ends or the session does.
    /// Closes `session` then.
    async fn feed(mut self, mut session: DuplexStream) {
        while let Some(chunk) = self.chunks.recv().await {
            if session.write_all(&chunk).await.is_err() {
                return;
            }
            self.waiting.fetch_sub(held(chunk.len()), Ordering::Relaxed);
        }
    }
}

/// Runs `work` on a thread of its own and sends what it returns.
///
/// Tokio's stdin and stdout work on the runtime's blocking pool, and the runtime waits for a
/// pending read or write when it shuts down. The process would then stay for as long as the
/// client keeps stdin open or leaves stdout unread. It doesn't wait for this thread.
fn on_thread<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<oneshot::Receiver<T>> {
    let (done, finished) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = done.send(work());
        })
        .with_context(|| format!("start the {name} thread"))?;
    Ok(finished)
}

/// Copies `from` to `to` until `from` ends. A closed pipe is a normal end.
fn copy(mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    match io::copy(&mut from, &mut to) {
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(error),
        _ => Ok(()),
    }
}

/// The outcome of the thread that writes the replies.
fn replies_written(
    written: Result<io::Result<()>, oneshot::error::RecvError>,
) -> anyhow::Result<()> {
    written
        .context("the thread that writes MCP replies panicked")?
        .context("write MCP replies to stdout")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn a_backlog_holds_what_the_session_has_not_taken_up_to_its_limit() {
        let max = held(8) + held(2);
        let (mut backlog, read_ahead) = Backlog::new(max);
        backlog.write_all(b"12345678").unwrap();
        let full = backlog.write_all(b"123").unwrap_err();
        assert!(full.to_string().contains(&format!("{max} bytes")), "{full}");

        // Every read counts for more than its bytes, so many small ones are held no longer than
        // a few large ones.
        let (mut backlog, _read_ahead) = Backlog::new(max);
        backlog.write_all(b"1").unwrap();
        backlog.write_all(b"2").unwrap();
        assert!(backlog.write_all(b"3").is_err());

        let (mut backlog, read_ahead_taken) = Backlog::new(max);
        drop(read_ahead);
        let (mut session, taken) = tokio::io::duplex(4);
        let fed = tokio::spawn(read_ahead_taken.feed(taken));
        // More than the limit in all, but never at once.
        for _ in 0..3 {
            backlog.write_all(b"12345678").unwrap();
            let mut read = [0; 8];
            session.read_exact(&mut read).await.unwrap();
            assert_eq!(&read, b"12345678");
            while backlog.waiting.load(Ordering::Relaxed) > 0 {
                tokio::task::yield_now().await;
            }
        }
        // The end of stdin is the end of what the session reads.
        drop(backlog);
        fed.await.unwrap();
        assert_eq!(session.read(&mut [0; 8]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_backlog_whose_session_ended_reads_as_a_closed_pipe() {
        let (mut backlog, read_ahead) = Backlog::new(2 * held(1));
        drop(read_ahead);
        let error = backlog.write_all(b"1").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
        assert!(copy(&b"1"[..], backlog).is_ok());
    }
}
