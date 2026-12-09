//! harnx-fetch-tools: native URL fetch toolset server.

mod cli;
mod help;

use harnx_fetch_tools::FetchToolset;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    let cli = cli::parse_args()?;
    if cli.help {
        help::print_help();
        return Ok(());
    }

    log::info!("harnx-fetch-tools v{}: starting", env!("CARGO_PKG_VERSION"));
    let toolset = FetchToolset::new().with_output_policies(cli.output_policies);
    // Only NATS serving has a client, and with it attachment storage for
    // oversized results; MCP modes return previews alone.
    harnx_toolset_server::run_toolset_main_with_factory(move |client| match client {
        Some(client) => {
            let replicas = harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1);
            Ok(toolset.with_result_storage(async_nats::jetstream::new(client), replicas))
        }
        None => Ok(toolset),
    })
    .await
}
