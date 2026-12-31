// SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Result;
use clap::Parser;
use harnx_slack_gateway::cli::{clear_token_variables, Cli, Settings};
use std::process::ExitCode;

fn main() -> ExitCode {
    let ended = start();
    // Returning the error would print a backtrace under it when the environment asks for one.
    ended.map_or_else(
        |error| {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}

fn start() -> Result<()> {
    // Two rustls providers are linked in, `ring` for NATS and `aws-lc-rs`, so rustls can't choose
    // one and panics on the first TLS connection. An error means one is installed already.
    let _ = async_nats::rustls::crypto::ring::default_provider().install_default();
    harnx_runtime::config::load_env_file()?;
    let cli = Cli::parse();
    let settings = Settings::from_cli(&cli)?;
    // The local worker inherits this environment, and so do the tools its agents run. The runtime
    // below starts threads, so this has to come first.
    clear_token_variables();
    let runtime = tokio::runtime::Runtime::new()?;
    let ended = runtime.block_on(serve(cli, settings));
    // Everything had its time to end. A DNS lookup that hangs would hold up the exit otherwise.
    runtime.shutdown_background();
    ended
}

async fn serve(cli: Cli, settings: Settings) -> Result<()> {
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    harnx_metrics::init(&cli.metrics)?;
    let readiness = harnx_healthz::init(&cli.healthz).await?;
    let readiness = readiness.unwrap_or_default();
    let telemetry = harnx_telemetry::init_telemetry("harnx-slack-gateway")?;

    let shutdown = harnx_nats_common::shutdown::cancel_token_on_shutdown_signal();
    let result = harnx_slack_gateway::run(settings, readiness, shutdown).await;
    telemetry.shutdown().await;
    result
}
