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
        if SHARED_VALUE_FLAGS.contains(&flag) || OWN_VALUE_FLAGS.contains(&flag) {
            return Some((flag, Some(value.to_string())));
        }
        return None;
    }
    if SHARED_VALUE_FLAGS.contains(&arg) || OWN_VALUE_FLAGS.contains(&arg) {
        return Some((arg, None));
    }
    None
}
