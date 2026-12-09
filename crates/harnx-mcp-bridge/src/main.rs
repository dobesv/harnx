mod diagnostics;

use anyhow::Context;
use diagnostics::{call_tool_direct, list_tools};
use harnx_mcp_bridge::{Args, BridgeToolset};
use harnx_nats_common::connect::{NatsConnection, NatsEndpoint};
use harnx_toolset_server::result_limits::ResultLimits;
use harnx_toolset_server::{
    compile_enable_globs, serve_with_config, FilteredToolset, ServeConfig, ServeLifecycle,
};
use std::process::ExitCode;
use std::sync::Arc;

#[tokio::main]
async fn main() -> ExitCode {
    // Before spawning the child: its stderr is forwarded to `log::debug!`, which
    // goes nowhere until a logger exists.
    let _ = harnx_core::logging::init(harnx_core::logging::LogSink::Stderr);
    let telemetry = harnx_telemetry::init_telemetry("harnx-mcp-bridge");

    let result = run().await;
    if let Ok(t) = telemetry {
        t.shutdown().await;
    }
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(1)
        }
    }
}

/// The output policies, storing oversized originals through the serving
/// connection's JetStream.
fn stored_result_limits(
    policies: harnx_toolset_server::output_policy::OutputPolicies,
    connection: &NatsConnection,
) -> ResultLimits {
    ResultLimits::from_policies(policies).with_storage(
        async_nats::jetstream::new(connection.client.clone()),
        connection.replicas,
    )
}

async fn run() -> anyhow::Result<ExitCode> {
    let args = Args::parse();
    // Clap can waive a required argument when it conflicts with another mode.
    anyhow::ensure!(
        args.tool_args.is_none() || args.call_tool.is_some(),
        "--tool-args requires --call-tool"
    );
    let patches = args.message_patches()?; // A bad expression must not spawn the child.

    harnx_metrics::init(&args.metrics)?;
    let readiness = harnx_healthz::init(&args.healthz).await?;

    let filter_set = compile_enable_globs(&args.enable_tool)?;
    let filter: Option<Arc<harnx_toolset_server::globset::GlobSet>> =
        filter_set.as_ref().map(|s| Arc::new(s.clone()));

    if args.list_tools {
        return list_tools(&args, filter_set.as_ref(), patches).await;
    }

    if let Some(tool_name) = &args.call_tool {
        anyhow::ensure!(
            filter_set
                .as_ref()
                .is_none_or(|set| set.is_match(tool_name)),
            "tool '{tool_name}' is excluded by --enable-tool"
        );
        return call_tool_direct(tool_name, &args, patches).await;
    }

    let policies = args.output_policies();
    log::info!("tool result output policy: {}", policies.describe());
    let name = args
        .name
        .context("--name is required when serving over NATS")?;
    let bridge = BridgeToolset::new_with_patches(name, args.child, patches).await?;
    let child_died = bridge.child_died_token();
    let scope =
        harnx_core::instance::scope_from_env(harnx_core::instance::StandaloneMode::ListTools)?;
    log::info!("serving under scope '{}'", scope.as_str());
    // SIGTERM/Ctrl+C get a chance to deregister before the process exits, the
    // same as the toolset/hookset binaries this bridge otherwise mirrors: an
    // independently deployed bridge pod has no parent supervisor to clean up
    // after it, and Kubernetes terminates pods with SIGTERM.
    let shutdown = harnx_nats_common::shutdown::cancel_token_on_shutdown_signal();

    // Keep the connect attempt inside the same race as the signal above:
    // a slow/unreachable NATS cluster (bad DNS, stalled TLS handshake) must
    // not block the bridge from noticing the wrapped child has already died.
    let serve = async {
        let endpoint = NatsEndpoint::from_env()?;
        let client = endpoint.connect().await?;
        let connection = NatsConnection {
            client,
            replicas: endpoint.resolved_replicas(),
        };
        let bridge = bridge.with_result_limits(stored_result_limits(policies, &connection));
        // Apply filter to bridge toolset if specified
        let toolset: Arc<dyn harnx_toolset::Toolset> = match &filter_set {
            Some(set) => Arc::new(FilteredToolset::new(bridge, set.clone())),
            None => Arc::new(bridge),
        };

        serve_with_config(
            toolset,
            ServeConfig {
                instance_id: scope,
                connection,
                lifecycle: ServeLifecycle::new(shutdown, readiness),
                filter,
            },
        )
        .await
    };

    tokio::select! {
        result = serve => result?,
        _ = child_died.cancelled() => {
            log::warn!("wrapped MCP child exited; shutting down bridge");
            anyhow::bail!("wrapped MCP child exited")
        }
    };

    Ok(ExitCode::SUCCESS)
}
