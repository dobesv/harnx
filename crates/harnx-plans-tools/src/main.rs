//! harnx-plans-tools: NATS-backed plan/task/note toolset server.

use harnx_plans_tools::PlansToolset;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    log::info!("harnx-plans-tools v{}: starting", env!("CARGO_PKG_VERSION"));
    // NATS mode hands over the hosting client, so tool calls share it rather
    // than opening a second connection; MCP modes connect on the first call.
    harnx_toolset_server::run_toolset_main_with_factory(|client| match client {
        Some(client) => {
            let replicas = harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1);
            Ok(PlansToolset::with_client(client, replicas))
        }
        None => Ok(PlansToolset::new()),
    })
    .await
}
