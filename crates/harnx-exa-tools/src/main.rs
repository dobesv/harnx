//! harnx-exa-tools: Exa web tools server, with MCP transport support.

mod cli;
mod help;

use harnx_exa_tools::ExaToolset;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    let cli = cli::parse_args()?;
    if cli.help {
        help::print_help();
        return Ok(());
    }

    log::info!("harnx-exa-tools v{}: starting", env!("CARGO_PKG_VERSION"));
    // Reuse the hosting connection; MCP modes have no session-owned storage.
    harnx_toolset_server::run_toolset_main_with_factory(move |client| {
        let toolset = ExaToolset::new().with_output_policies(cli.output_policies);
        if let Some(client) = client {
            let replicas = harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1);
            return Ok(toolset.with_result_storage(async_nats::jetstream::new(client), replicas));
        }
        Ok(toolset)
    })
    .await
}
