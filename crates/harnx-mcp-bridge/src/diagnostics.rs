//! The bridge's one-shot diagnostic modes, `--list-tools` and `--call-tool`,
//! which start the wrapped server, do one thing and exit without NATS.

use anyhow::{Context, Result};
use harnx_mcp_bridge::{filtered_listing, Args, BridgeToolset, ListingFormatArg, MessagePatches};
use harnx_toolset_server::result_limits::ResultLimits;
use std::process::ExitCode;
use tokio_util::sync::CancellationToken;

pub(crate) async fn list_tools(
    args: &Args,
    filter: Option<&harnx_toolset_server::globset::GlobSet>,
    patches: MessagePatches,
) -> anyhow::Result<ExitCode> {
    let name = args.name.as_deref().unwrap_or("mcp-diagnostic");
    let mut bridge = BridgeToolset::new_with_patches(name, args.child.clone(), patches).await?;
    let listing = filtered_listing(&bridge, filter);
    bridge.shutdown().await?;
    print!("{}", render_listing(&listing, args.format)?);
    Ok(ExitCode::SUCCESS)
}

fn render_listing(
    listing: &harnx_toolset::listing::ToolListing,
    format: ListingFormatArg,
) -> anyhow::Result<String> {
    Ok(match format {
        ListingFormatArg::Text => listing.render_text(),
        ListingFormatArg::Json => format!("{}\n", serde_json::to_string_pretty(listing)?),
    })
}

pub(crate) async fn call_tool_direct(
    tool: &str,
    args: &Args,
    patches: MessagePatches,
) -> Result<ExitCode> {
    let raw = args.tool_args.as_deref().unwrap_or("{}");
    let tool_args: serde_json::Value =
        serde_json::from_str(raw).context("invalid JSON in --tool-args")?;
    anyhow::ensure!(tool_args.is_object(), "--tool-args must be a JSON object");

    let name = args.name.as_deref().unwrap_or("mcp-diagnostic");
    // No NATS here, so nothing is retained: an oversized result becomes a
    // bounded preview marked "original not retained".
    let policies = args.output_policies();
    let effective = policies.for_tool(tool);
    log::info!(
        "tool result output policy: {} (direct call: originals are not retained); \
         effective for '{tool}': max_bytes={} shape={} outline={}",
        policies.describe(),
        effective.max_bytes,
        effective.shape.name(),
        effective.outline,
    );
    let mut bridge = BridgeToolset::new_with_patches(name, args.child.clone(), patches)
        .await
        .context("failed to connect to MCP child server")?
        .with_result_limits(ResultLimits::from_policies(policies));
    // Always reap after discovery, including unknown tools and protocol failures.
    let result = invoke_direct(&bridge, tool, tool_args).await;
    let cleanup = bridge.shutdown().await;
    match (result, cleanup) {
        (Ok(result), Ok(())) => {
            println!("{}", serde_json::to_string(&result)?);
            anyhow::ensure!(
                result.get("isError").and_then(serde_json::Value::as_bool) != Some(true),
                "tool '{tool}' reported isError: true"
            );
            anyhow::ensure!(
                result
                    .get("resultType")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|kind| kind == "complete"),
                "tool '{tool}' did not return a completed result"
            );
            Ok(ExitCode::SUCCESS)
        }
        (Ok(result), Err(error)) => {
            // Cleanup failure must not discard an otherwise complete tool payload.
            println!("{}", serde_json::to_string(&result)?);
            Err(error.context("failed to clean up MCP child"))
        }
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("MCP child cleanup also failed: {cleanup:#}")))
        }
        (Err(error), Ok(())) => Err(error),
    }
}

async fn invoke_direct(
    bridge: &BridgeToolset,
    tool_name: &str,
    arguments: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    anyhow::ensure!(
        bridge
            .cached_tools()
            .iter()
            .any(|tool| tool.name == tool_name),
        "tool '{tool_name}' not found in server '{}'",
        bridge.server_name()
    );
    harnx_toolset::Toolset::invoke(bridge, tool_name, arguments, CancellationToken::new())
        .await
        .map_err(anyhow::Error::new)
        .context("tool invocation failed")
}
