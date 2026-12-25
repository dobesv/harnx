// SPDX-License-Identifier: MIT OR Apache-2.0

use std::process::ExitCode;

use clap::Parser;
use futures_util::future::BoxFuture;
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    config::Cli,
    reviews::{bucket::files::FileStore, ReviewStore},
    runtime::{self, Runtime},
    tools::{self, ReviewTools, ToolDeps},
    Service,
};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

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
        .spawn(|| -> anyhow::Result<()> {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(Box::pin(run()))
        })
        .and_then(|thread| {
            thread
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("review service panicked")))
                .map_err(|error| std::io::Error::other(format!("{error:#}")))
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

// qual:allow(iosp) reason: "only dispatches: --list-tools, else the review service"
async fn run() -> anyhow::Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    if let Some(format) = harnx_review::tools::requested_listing(&args)? {
        print!("{}", harnx_review::tools::render_listing(format)?);
        return Ok(());
    }
    serve(Cli::parse()).await
}

/// Starts the runtime --auth-config and --store select, then serves HTTP and, on NATS, the
/// `reviews` tools until shutdown.
async fn serve(cli: Cli) -> anyhow::Result<()> {
    let session_cluster = cli.session_cluster.clone();
    let settings = runtime::settings_from_cli(cli).await?;
    let retention = settings.policy.retention;
    let (runtime, listeners) = Runtime::start(settings).await?;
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
        None => None,
    };
    announce(runtime.access.auth_required(), runtime.addr);
    announce_attachments(runtime.attachments.as_ref().map(|serving| serving.addr));
    announce_file_store(runtime.file_store.as_deref());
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
    )
    .await;
    sweeper.abort();
    result
}

/// Opens the `reviews` tools and returns how to serve them until cancelled.
async fn open_tool_server(
    deps: ToolDeps,
) -> anyhow::Result<impl FnOnce(CancellationToken) -> BoxFuture<'static, anyhow::Result<()>>> {
    let connection = NatsConnection {
        client: deps.nats.clone(),
        replicas: deps.replicas,
    };
    let tools = ReviewTools::open(deps).await?;
    Ok(move |stop: CancellationToken| -> BoxFuture<'static, _> {
        Box::pin(tools::serve(
            tools,
            connection,
            tools::scope_from_env(),
            stop,
        ))
    })
}

/// Where reviews are kept, when that is a directory.
fn announce_file_store(store: Option<&FileStore>) {
    if let Some(store) = store {
        eprintln!(
            "harnx-review file store at {}; the reviews tools are not served in this mode",
            store.root().display()
        );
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
