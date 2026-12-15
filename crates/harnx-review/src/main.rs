// SPDX-License-Identifier: MIT OR Apache-2.0

use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use harnx_review::{config::Cli, github::Github, Service};

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
mod startup;

fn main() -> ExitCode {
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
                .map_err(std::io::Error::other)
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
    let mut cli = Cli::parse();
    if cli.local_mode {
        return run_local(cli).await;
    }
    let addr = cli.addr;
    let auth_config = cli.auth_config.take();
    let review_policy = cli.review.policy();
    let backend = std::mem::take(&mut cli.github).into_backend()?;
    let config = cli.service_config()?;
    let github = Github::new(backend)?;
    let service = Service::new(config, github).await?;
    let configured = startup::configure(auth_config, service.clone(), review_policy).await?;
    let reviews = configured.reviews;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("bind review listener")?;
    eprintln!(
        "harnx-review listening on {}; content routes require browser authorization",
        listener.local_addr()?
    );
    let sweeper = startup::maintenance(service, reviews.clone());
    axum::serve(listener, configured.router)
        .with_graceful_shutdown(async move {
            shutdown().await;
            if let Some(store) = reviews {
                store.events.stop();
            }
        })
        .await?;
    sweeper.abort();
    Ok(())
}

async fn run_local(cli: Cli) -> anyhow::Result<()> {
    let settings = harnx_review::local::settings_from_cli(cli)?;
    let (runtime, listener) = harnx_review::local::LocalRuntime::start(settings).await?;
    eprintln!(
        "harnx-review local mode listening on http://{}/",
        runtime.addr
    );
    let sweeper = startup::maintenance(runtime.service.clone(), Some(runtime.store.clone()));
    let store = runtime.store.clone();
    axum::serve(listener, runtime.router())
        .with_graceful_shutdown(async move {
            shutdown().await;
            store.events.stop();
        })
        .await?;
    sweeper.abort();
    Ok(())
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
