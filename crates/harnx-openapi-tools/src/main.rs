//! `harnx-openapi-tools` binary: parse operator flags, build the prepared
//! dispatcher offline, then host it through the existing toolset runner.

use anyhow::Result;
use harnx_openapi_tools::cli::{print_help, ServerCli};

#[tokio::main]
async fn main() -> Result<()> {
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    let argv = std::env::args().collect::<Vec<_>>();
    let cli = ServerCli::parse(&argv)?;
    if cli.help {
        print_help();
        return Ok(());
    }
    // Build before handing control to the runner: a spec or configuration
    // failure exits with a clear diagnostic before any broker connection or
    // listener is opened, and `--list-tools` never connects anywhere.
    let dispatcher = cli.build_dispatcher().await?;
    harnx_toolset_server::run_toolset_main(dispatcher).await
}
