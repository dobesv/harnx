// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{process::ExitCode, sync::Arc};

use anyhow::Context;
use clap::Parser;
use harnx_review::{
    auth::{config::AuthConfig, Auth},
    config::Cli,
    github::Github,
    http::{self, AppState, DenyAccess},
    Service,
};

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
const CACHE_SWEEP_SECONDS: u64 = 3600;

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

async fn run() -> anyhow::Result<()> {
    let mut cli = Cli::parse();
    let addr = cli.addr;
    let auth_config = cli.auth_config.take();
    let backend = std::mem::take(&mut cli.github).into_backend()?;
    let config = cli.service_config()?;
    let github = Github::new(backend)?;
    let auth = match auth_config {
        Some(path) => Some(
            Auth::configured(
                AuthConfig::load(&path).await?,
                config.public_base.clone(),
                github.clone(),
            )
            .await?,
        ),
        None => None,
    };
    let service = Service::new(config, github).await?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("bind review listener")?;
    eprintln!(
        "harnx-review listening on {}; content routes require browser authorization",
        listener.local_addr()?
    );
    let app = match auth {
        Some(auth) => auth.protect(http::router(AppState::new(service.clone(), auth.clone()))),
        None => http::router(AppState::new(service.clone(), Arc::new(DenyAccess))),
    };
    let sweeper = tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(CACHE_SWEEP_SECONDS));
        loop {
            interval.tick().await;
            if service.cache.sweep().await.is_err() {
                eprintln!("harnx-review cache cleanup failed");
            }
        }
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown())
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
