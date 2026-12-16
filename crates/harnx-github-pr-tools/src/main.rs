// SPDX-License-Identifier: MIT OR Apache-2.0

//! `harnx-github-pr-tools`: host the `github_pr` toolset through the shared toolset
//! runner (NATS by default, `--mcp-stdio`/`--mcp-http` on port 3012, offline
//! `--list-tools`) and, over NATS, run the lease-gated PR watch poller.

use anyhow::Result;
use harnx_github_pr_tools::{cli, server};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = cli::parse(&args, &|name| std::env::var(name).ok())?;
    if cli.help {
        print!("{}", cli::HELP);
        return Ok(());
    }
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    harnx_toolset_server::run_toolset_main_with_factory(move |client| {
        server::build(client, cli.options)
    })
    .await
}
