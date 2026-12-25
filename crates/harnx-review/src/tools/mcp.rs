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
    sync::Arc,
    time::Duration,
};
use tokio::sync::oneshot;
use tokio_util::{io::SyncIoBridge, sync::CancellationToken};

const SERVER_NAME: &str = "harnx-review";
const INSTRUCTIONS: &str = "Review tools. After pushing a branch, call reviews_link (or reviews_link_plan for plan files), give the user the URL, and run the returned wait_command in the background. When it exits with comments, act on them, answer each with reviews_reply and reviews_resolve, then run the command it printed to wait again.";
/// How much of stdin is read ahead of the session. The session stops taking requests while the client
/// leaves replies unread, and stdin's end is only seen once everything before it has been read.
const REQUEST_BUFFER_BYTES: usize = 8 * 1024 * 1024;
const REPLY_BUFFER_BYTES: usize = 64 * 1024;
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
    let (requests, stdin) = tokio::io::duplex(REQUEST_BUFFER_BYTES);
    let (stdout, replies) = tokio::io::duplex(REPLY_BUFFER_BYTES);
    let (mut stdin, stdout) = (SyncIoBridge::new(stdin), SyncIoBridge::new(stdout));
    let stdin_closed = ending.clone().drop_guard();
    let read = on_thread("mcp-stdin", move || {
        let _closed = stdin_closed;
        // A failure takes `stdin` with it, so that the session doesn't end first as if the client
        // had closed it.
        copy(io::stdin(), &mut stdin).map_err(|error| (error, stdin))
    })?;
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
        Ok(Err((error, _stdin))) = read => Err(error).context("read MCP requests from stdin"),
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
