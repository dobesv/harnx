use anyhow::Result;

use crate::dispatch::{DispatchConfig, DispatchLimits};

/// Flags the shared runner consumes after this front parser has accepted
/// them. Each takes one value, spelled `--flag VALUE` or `--flag=VALUE`.
const SHARED_VALUE_FLAGS: &[&str] = &[
    "--name",
    "--format",
    "--host",
    "--port",
    "--enable-tool",
    "--metrics-addr",
    "--healthz-addr",
];

/// This server's own value-taking flags.
const OWN_VALUE_FLAGS: &[&str] = &[
    "--spec",
    "--spec-url",
    "--spec-tls-cert",
    "--spec-tls-key",
    "--base-url",
    "--spec-patch",
    "--tool-call-patch",
    "--tool-result-patch",
    "--include-operation",
    "--allow-header",
    "--header",
    "--session-id-header",
    "--user-id-header",
    "--bearer-token",
    "--oauth-token-url",
    "--oauth-client-id",
    "--oauth-client-secret-file",
    "--oauth-scope",
    "--tls-cert",
    "--tls-key",
    "--tls-ca",
    "--allow-destination",
    "--host-payload-limit",
];

/// Split `--flag=value` into its parts only for known value-taking flags.
/// Unknown names return `None` so the caller can report a value-free error.
pub(super) fn split_value_flag(arg: &str) -> Option<(&str, Option<String>)> {
    if let Some((flag, value)) = arg.split_once('=') {
        if takes_value(flag) {
            return Some((flag, Some(value.to_string())));
        }
        return None;
    }
    takes_value(arg).then_some((arg, None))
}

fn takes_value(flag: &str) -> bool {
    [
        SHARED_VALUE_FLAGS,
        OWN_VALUE_FLAGS,
        super::OutputPolicyFlags::VALUE_FLAGS,
    ]
    .iter()
    .any(|flags| flags.contains(&flag))
}

/// Apply `--allow-destination` permissions and the optional payload cap to a
/// freshly constructed config. Errors keep this server's diagnostic prefix.
// qual:allow(iosp) — apply the operator's two optional controls in sequence,
// like DispatchLimits::with_host_payload_limit: parsing and applying each
// control in one place names the offending flag in its own diagnostic.
pub(super) fn apply_operator_controls(
    config: &mut DispatchConfig,
    destinations: &[String],
    host_payload_limit: Option<usize>,
) -> Result<()> {
    for (host, port) in parsed_destinations(destinations) {
        config.allow_destination(&host, port);
    }
    if let Some(bytes) = host_payload_limit {
        config.limits = DispatchLimits::with_host_payload_limit(bytes)
            .map_err(|error| anyhow::anyhow!("harnx-openapi-tools: {error}"))?;
    }
    Ok(())
}

/// Parse each `--allow-destination HOST[:PORT]` value once.
pub(super) fn parsed_destinations(values: &[String]) -> Vec<(String, Option<u16>)> {
    values
        .iter()
        .map(|value| split_destination(value))
        .collect()
}

/// Parse `host` or `host:port`. Bracketed IPv6 hosts with an explicit port
/// (`[::1]:8080`) split on the last colon; a trailing segment that does not
/// parse as a port leaves the whole value as the host.
pub(super) fn split_destination(value: &str) -> (String, Option<u16>) {
    match value.rsplit_once(':') {
        Some((host, port)) => match port.parse::<u16>() {
            Ok(port) => (host.to_string(), Some(port)),
            Err(_) => (value.to_string(), None),
        },
        None => (value.to_string(), None),
    }
}
