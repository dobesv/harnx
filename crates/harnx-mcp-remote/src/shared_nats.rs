//! Shared NATS mode: the default when `--credentials-key-file` is absent and
//! `--mcp-stdio` is not given.
//!
//! The process holds one process-wide upstream credential (none, bearer,
//! `--header`, mTLS or OAuth client credentials) and publishes the upstream's
//! tools as a single harnx tool server registration. Every caller shares that
//! credential, the same as the old `harnx-mcp-bridge`-wrapped setup, so the
//! bridge's `--enable-tool` filtering, result-size limiting and
//! `instructions_template` forwarding are kept.
//!
//! The tool catalog is fixed at startup. If the upstream drops its MCP session
//! mid-call, that call fails and is never replayed (it may already have run);
//! the next call reconnects in-process under a single-flight lock. Exiting is
//! not an option: the worker's supervisor doesn't respawn exited children.
//!
//! For the same reason startup doesn't exit when NATS or the upstream is
//! unavailable: it retries the NATS connect, then the upstream connect and
//! listing, with capped backoff until both succeed or a shutdown signal
//! arrives, and registers only once the catalog is known. Under the worker
//! this only helps within its 15 s registration timeout: `SupervisorLauncher`
//! kills a launch that hasn't registered by then and starts it again only on
//! a later activation. Standalone deployments get the unbounded retry.

mod retry;
mod toolset;
mod upstream;

use std::sync::Arc;

use anyhow::{anyhow, Result};
use harnx_nats_common::connect::{NatsConnection, NatsEndpoint};
use harnx_toolset::Toolset;
use harnx_toolset_server::result_limits::ResultLimits;
use harnx_toolset_server::{FilteredToolset, ServeConfig, ServeLifecycle};
use tokio_util::sync::CancellationToken;

use crate::cli::Cli;
use crate::message_patches::MessagePatches;
use crate::transport::build_shared_upstream;
use retry::{nats_retry_warning, retry_with_backoff, upstream_retry_warning};
use toolset::{CallPolicy, SharedToolset};
use upstream::{Catalog, SharedUpstream};

/// The error a call gets when it observed the upstream session go away. The
/// call is not retried because the upstream may already have executed it.
pub const SESSION_LOST_MESSAGE: &str = "remote MCP session was lost during the call; the call was not retried because it may already have run upstream. Retrying reconnects";

/// Shown when shared mode starts without a tool server name.
pub const MISSING_NAME_MESSAGE: &str = "harnx-mcp-remote registers its tools on NATS and needs a tool server name: pass --name <name> (or set HARNX_MCP_REMOTE_NAME). To serve a stdio MCP host instead, run with --mcp-stdio";

/// Run shared NATS mode until shutdown. Logging and telemetry are already
/// initialized by the caller.
///
/// Diagnostic order: the message patch flags, the eager credential preflight, then the
/// `--enable-tool` globs, then the tool server name, then `HARNX_SERVER_SCOPE` (whose message
/// carries the `--mcp-stdio` hint), then the NATS endpoint. Those exit on
/// failure. The NATS connect and then the upstream connect and listing are
/// retried until they succeed; SIGTERM or Ctrl+C during the retries exits
/// cleanly with nothing registered.
pub async fn run(cli: &Cli, log_startup: impl FnOnce()) -> Result<()> {
    // A bad message patch expression exits before anything else, as in the
    // other modes.
    let patches = MessagePatches::from_flags(cli)?;
    let parts = build_shared_upstream(cli).await?;
    let filter = harnx_toolset_server::compile_enable_globs(&cli.enable_tool)?.map(Arc::new);
    let name = server_name(cli)?;
    let scope =
        harnx_core::instance::scope_from_env(harnx_core::instance::StandaloneMode::McpStdio)?;
    let endpoint = NatsEndpoint::from_env()?;

    harnx_metrics::init(&harnx_metrics::MetricsFlags {
        metrics_addr: cli.metrics_addr.clone(),
    })?;
    let readiness = harnx_healthz::init(&harnx_healthz::HealthzFlags {
        healthz_addr: cli.healthz_addr.clone(),
    })
    .await?;
    log_startup();

    // Before any connect, so a signal during the startup retries ends them.
    let shutdown = harnx_nats_common::shutdown::cancel_token_on_shutdown_signal();
    let Some(connection) = connect_nats(&shutdown, &endpoint).await else {
        return Ok(());
    };
    let upstream = SharedUpstream::new(parts);
    let client_credentials = cli.oauth_token_url.is_some();
    let policies = cli.output.policies();
    log::info!("tool result output policy: {}", policies.describe());
    // Oversized results are stored through the serving connection's JetStream.
    let result_limits = ResultLimits::from_policies(policies).with_storage(
        async_nats::jetstream::new(connection.client.clone()),
        connection.replicas,
    );
    let Some(catalog) = load_catalog(&shutdown, &upstream, client_credentials, &patches).await
    else {
        return Ok(());
    };
    let toolset = SharedToolset::new(
        name,
        upstream,
        catalog,
        CallPolicy {
            result_limits,
            client_credentials,
            patches,
        },
    );

    harnx_toolset_server::serve_with_config(
        filtered(toolset, filter.as_deref()),
        ServeConfig {
            instance_id: scope,
            connection,
            lifecycle: ServeLifecycle::new(shutdown, readiness),
            filter,
        },
    )
    .await
}

/// Connects to NATS, retrying until it succeeds. `None` when shutdown was
/// requested first.
async fn connect_nats(
    shutdown: &CancellationToken,
    endpoint: &NatsEndpoint,
) -> Option<NatsConnection> {
    let client = retry_with_backoff(
        shutdown,
        "NATS connect",
        || endpoint.connect(),
        nats_retry_warning,
    )
    .await?;
    Some(NatsConnection {
        client,
        replicas: endpoint.resolved_replicas(),
    })
}

/// Connects to the remote MCP server and lists its tools, retrying until it
/// succeeds. `None` when shutdown was requested first.
async fn load_catalog(
    shutdown: &CancellationToken,
    upstream: &SharedUpstream,
    client_credentials: bool,
    patches: &MessagePatches,
) -> Option<Catalog> {
    let catalog = retry_with_backoff(
        shutdown,
        "remote MCP startup",
        || upstream.startup(client_credentials, patches),
        upstream_retry_warning,
    )
    .await?;
    // `serve_with_config` publishes the registration before it looks at the
    // token, so a signal that arrived as the listing finished must stop here.
    (!shutdown.is_cancelled()).then_some(catalog)
}

/// The toolset as registered: narrowed to the `--enable-tool` globs when
/// any were given.
fn filtered(
    toolset: SharedToolset,
    filter: Option<&harnx_toolset_server::globset::GlobSet>,
) -> Arc<dyn Toolset> {
    match filter {
        Some(globs) => Arc::new(FilteredToolset::new(toolset, globs.clone())),
        None => Arc::new(toolset),
    }
}

fn server_name(cli: &Cli) -> Result<String> {
    let name = cli
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow!(MISSING_NAME_MESSAGE))?;
    harnx_toolset_server::validate_toolset_name(name, "--name")?;
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_name_uses_the_shared_mode_message() {
        harnx_core::require_nextest();
        use clap::Parser;
        let cli = Cli::parse_from(["harnx-mcp-remote", "--url", "https://example.com/mcp"]);
        let error = server_name(&cli).expect_err("name required");
        assert_eq!(error.to_string(), MISSING_NAME_MESSAGE);
        assert!(!error.to_string().contains("_connect"));
    }
}
