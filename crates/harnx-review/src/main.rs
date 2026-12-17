// SPDX-License-Identifier: MIT OR Apache-2.0

use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    config::Cli,
    github::Github,
    reviews::ReviewStore,
    tools::{self, ReviewTools, ToolDeps},
    Service,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
mod startup;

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

// qual:allow(iosp) reason: "the local-mode branch only picks which server to run; the hosted path is unchanged"
async fn run() -> anyhow::Result<()> {
    let args = std::env::args().collect::<Vec<_>>();
    if let Some(format) = harnx_review::tools::requested_listing(&args)? {
        print!("{}", harnx_review::tools::render_listing(format)?);
        return Ok(());
    }
    let mut cli = Cli::parse();
    if cli.local_mode {
        return run_local(cli).await;
    }
    let addr = cli.addr;
    let auth_config = cli.auth_config.take();
    let review_policy = cli.review.policy();
    let tools = startup::ToolOptions {
        enabled: cli.harnx_tools,
        session_cluster: cli.session_cluster.take(),
    };
    let backend = std::mem::take(&mut cli.github).into_backend()?;
    let config = cli.service_config()?;
    let github = Github::new(backend)?;
    let service = Service::new(config, github).await?;
    let configured = startup::configure(auth_config, service.clone(), review_policy, tools).await?;
    let reviews = configured.reviews;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("bind review listener")?;
    eprintln!(
        "harnx-review listening on {}; content routes require browser authorization",
        listener.local_addr()?
    );
    let sweeper = startup::maintenance(service, reviews.clone());
    let result = serve(listener, configured.router, reviews, configured.tools).await;
    sweeper.abort();
    result
}

async fn run_local(mut cli: Cli) -> anyhow::Result<()> {
    let session_cluster = cli.session_cluster.take();
    let settings = harnx_review::local::settings_from_cli(cli)?;
    let replicas = settings.nats.resolved_replicas();
    let retention = settings.policy.retention;
    let (runtime, listener) = harnx_review::local::LocalRuntime::start(settings).await?;
    let tools = ReviewTools::open(ToolDeps {
        service: runtime.service.clone(),
        store: runtime.store.clone(),
        nats: runtime.nats.clone(),
        replicas,
        retention,
        local: Some(runtime.access.clone()),
        session_cluster,
        plans: Some(runtime.plans.clone()),
    })
    .await?;
    let connection = NatsConnection {
        client: runtime.nats.clone(),
        replicas,
    };
    eprintln!(
        "harnx-review local mode listening on http://{}/",
        runtime.addr
    );
    let sweeper = startup::maintenance(runtime.service.clone(), Some(runtime.store.clone()));
    let result = serve(
        listener,
        runtime.router(),
        Some(runtime.store.clone()),
        Some((tools, connection)),
    )
    .await;
    sweeper.abort();
    result
}

/// Serves HTTP, and the harnx tools when enabled, until a shutdown signal or a tool server
/// failure.
async fn serve(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    reviews: Option<Arc<ReviewStore>>,
    tools: Option<(Arc<ReviewTools>, NatsConnection)>,
) -> anyhow::Result<()> {
    let tool_server = tools.map(|(tools, connection)| {
        move |stop: CancellationToken| {
            tools::serve(tools, connection, tools::scope_from_env(), stop)
        }
    });
    tools::serve_with_http(listener, router, reviews, tool_server, shutdown()).await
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
