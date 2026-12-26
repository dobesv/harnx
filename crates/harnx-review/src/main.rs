// SPDX-License-Identifier: MIT OR Apache-2.0

use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use futures_util::future::BoxFuture;
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    config::Cli,
    plan_source::PlanRoots,
    reviews::{bucket::files::FileStore, ReviewStore},
    runtime::{self, Runtime},
    tools::{self, ReviewTools, ToolDeps},
    wait::{self, WaitArgs},
    Service,
};
use harnx_toolset::listing::ListingFormat;
use std::{ffi::OsString, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
/// How long work that is still running with --mcp-stdio may take once serving has ended.
const STDIO_TEARDOWN: Duration = Duration::from_millis(250);

fn main() -> ExitCode {
    // Before askpass: the supervised git's environment also carries the askpass variable.
    #[cfg(unix)]
    if let Some(code) = harnx_review::git::supervise() {
        return code;
    }
    if let Some(code) = harnx_review::git::askpass() {
        return code;
    }
    let result = std::thread::Builder::new()
        .name("harnx-review".into())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(|| -> anyhow::Result<ExitCode> {
            let command = Command::from_args()?;
            let bounded = command.serves_stdio();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let result = runtime.block_on(Box::pin(run(command)));
            if bounded {
                // Dropping it would wait for file work, such as a write that waits for a lock.
                runtime.shutdown_timeout(STDIO_TEARDOWN);
            }
            result
        })
        .and_then(|thread| {
            thread
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("review service panicked")))
                .map_err(|error| std::io::Error::other(format!("{error:#}")))
        });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// What the arguments ask for.
enum Command {
    Wait(Box<WaitArgs>),
    ListTools(ListingFormat),
    Serve(Box<Cli>),
}

impl Command {
    /// Exits the process if the arguments are wrong.
    fn from_args() -> anyhow::Result<Self> {
        let args = std::env::args_os().collect::<Vec<_>>();
        match args.get(1).and_then(|arg| arg.to_str()) {
            Some("wait") => Ok(Self::Wait(Box::new(WaitArgs::parse_from(&args[1..])))),
            _ => Self::for_service(args),
        }
    }

    fn for_service(args: Vec<OsString>) -> anyhow::Result<Self> {
        // An argument that isn't UTF-8 is none of the flags this looks for.
        let text: Vec<_> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into())
            .collect();
        Ok(match tools::requested_listing(&text)? {
            Some(format) => Self::ListTools(format),
            None => Self::Serve(Box::new(Cli::parse_from(args))),
        })
    }

    /// Whether an MCP client on stdin and stdout waits for this process to end.
    fn serves_stdio(&self) -> bool {
        matches!(self, Self::Serve(cli) if cli.mcp_stdio)
    }
}

async fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Wait(args) => return wait_for_feedback(*args).await,
        Command::ListTools(format) => print!("{}", tools::render_listing(format)?),
        Command::Serve(cli) => serve(*cli).await?,
    }
    Ok(ExitCode::SUCCESS)
}

const WAIT_POLL: Duration = Duration::from_secs(1);

async fn wait_for_feedback(args: WaitArgs) -> anyhow::Result<ExitCode> {
    // Before the wait: if the program is replaced meanwhile, Linux no longer reports its path.
    let exe = std::env::current_exe()?;
    let outcome = wait::wait(&args, WAIT_POLL).await?;
    let (printed, code) = wait::report(&args, &exe, &outcome);
    print!("{printed}");
    Ok(code.into())
}

/// How to serve the `reviews` tools until cancelled.
type ToolServer =
    Box<dyn FnOnce(CancellationToken) -> BoxFuture<'static, anyhow::Result<()>> + Send>;

/// Starts the runtime --auth-config and --store select, then serves HTTP and the `reviews` tools,
/// on NATS or with --mcp-stdio, until shutdown.
async fn serve(cli: Cli) -> anyhow::Result<()> {
    let session_cluster = cli.session_cluster.clone();
    let mcp_stdio = cli.mcp_stdio;
    let settings = runtime::settings_from_cli(cli).await?;
    let retention = settings.policy.retention;
    let (runtime, listeners) = Runtime::start(settings).await?;
    // Cancelled when an MCP client's session on stdio starts to end, and never without one.
    let ending = CancellationToken::new();
    let tool_server = match runtime.nats.clone() {
        Some(client) => {
            let deps = ToolDeps {
                service: runtime.service.clone(),
                store: runtime.store.clone(),
                nats: client,
                replicas: runtime.replicas,
                retention,
                access: runtime.access.clone(),
                session_cluster,
                plans: runtime.plans.clone(),
            };
            Some(open_tool_server(deps).await?)
        }
        None if mcp_stdio => Some(open_stdio_tools(&runtime, retention, ending.clone())?),
        None => None,
    };
    announce(runtime.access.auth_required(), runtime.addr);
    announce_attachments(runtime.attachments.as_ref().map(|serving| serving.addr));
    announce_file_store(runtime.file_store.as_deref(), mcp_stdio);
    announce_plan_roots(runtime.plan_roots.as_ref());
    let sweeper = maintenance(
        runtime.service.clone(),
        runtime.store.clone(),
        runtime.file_store.clone(),
    );
    let result = tools::serve_with_http(
        runtime.servers(listeners),
        Some(runtime.store.clone()),
        tool_server,
        shutdown(),
        ending,
    )
    .await;
    sweeper.abort();
    result
}

/// Opens the `reviews` tools for harnx sessions.
async fn open_tool_server(deps: ToolDeps) -> anyhow::Result<ToolServer> {
    let connection = NatsConnection {
        client: deps.nats.clone(),
        replicas: deps.replicas,
    };
    let tools = ReviewTools::open(deps).await?;
    Ok(Box::new(move |stop| {
        Box::pin(tools::serve(
            tools,
            connection,
            tools::scope_from_env(),
            stop,
        ))
    }))
}

/// Opens the `reviews` tools for the MCP client on stdin and stdout.
fn open_stdio_tools(
    runtime: &Runtime,
    retention: Duration,
    ending: CancellationToken,
) -> anyhow::Result<ToolServer> {
    let deps = runtime.standalone_deps(&std::env::current_dir()?, retention)?;
    let host = deps.host.clone();
    let tools =
        ReviewTools::open_standalone(deps).context("open the reviews tools for --mcp-stdio")?;
    Ok(Box::new(move |stop| {
        Box::pin(tools::serve_stdio(tools, host, stop, ending))
    }))
}

/// Where reviews are kept, when that is a directory.
fn announce_file_store(store: Option<&FileStore>, mcp_stdio: bool) {
    if let Some(store) = store {
        let tools = if mcp_stdio {
            "serving the reviews tools over MCP on stdio"
        } else {
            "the reviews tools are not served in this mode"
        };
        eprintln!(
            "harnx-review file store at {}; {tools}",
            store.root().display()
        );
    }
}

/// Where plan files may come from, so that a server started in a directory that holds too much shows.
fn announce_plan_roots(roots: Option<&PlanRoots>) {
    if let Some(roots) = roots {
        eprintln!("harnx-review plan files may come from {roots}");
    }
}

/// Where plan attachments are served, when they are.
fn announce_attachments(addr: Option<std::net::SocketAddr>) {
    if let Some(addr) = addr {
        eprintln!("harnx-review plan attachments listening on {addr}");
    }
}

/// Process tests and harnx read these lines for the bound address.
fn announce(oauth: bool, addr: std::net::SocketAddr) {
    if oauth {
        eprintln!("harnx-review listening on {addr}; content routes require browser authorization");
    } else {
        eprintln!("harnx-review local mode listening on http://{addr}/");
    }
}

const CACHE_SWEEP_SECONDS: u64 = 3600;

fn maintenance(
    service: Arc<Service>,
    reviews: Arc<ReviewStore>,
    files: Option<Arc<FileStore>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(CACHE_SWEEP_SECONDS));
        loop {
            interval.tick().await;
            if service.cache.sweep().await.is_err() {
                eprintln!("harnx-review cache cleanup failed");
            }
            if reviews.sweep().await.is_err() {
                eprintln!("harnx-review annotation cleanup failed");
            }
            if let Some(files) = &files {
                if files.sweep().await.is_err() {
                    eprintln!("harnx-review store cleanup failed");
                }
            }
        }
    })
}

async fn shutdown() {
    #[cfg(unix)]
    {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! { _ = tokio::signal::ctrl_c() => (), _ = signal.recv() => () }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
