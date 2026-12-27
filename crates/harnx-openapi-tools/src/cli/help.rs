//! The `--help` text: this server's flags, then the shared runner flags
//! the binary also accepts.

use super::BEARER_TOKEN_ENV;
use crate::DEFAULT_SERVER_NAME;

pub fn print_help() {
    eprintln!("harnx-openapi-tools - Swagger 2.0 / OpenAPI 3.0–3.2 tool server");
    eprintln!();
    eprintln!(
        "Usage: harnx-openapi-tools --spec <file>|--spec-url <url> --base-url <url> [OPTIONS]"
    );
    eprintln!();
    eprintln!("Specification (exactly one source is required):");
    eprintln!(
        "  --spec <FILE>               Local Swagger 2.0 / OpenAPI 3.0–3.2 document (JSON or YAML)"
    );
    eprintln!("  --spec-url <URL>             Fetch the specification once at startup (bounded,");
    eprintln!("                              no redirects, no inherited API credentials)");
    eprintln!("  --spec-tls-cert <FILE>       Client certificate PEM for spec fetching only.");
    eprintln!("  --spec-tls-key <FILE>        Client private key PEM (requires --spec-tls-cert).");
    eprintln!("  --spec-patch <JAQ>           Ordered trusted jaq source patch, applied before");
    eprintln!("                              normalization. Repeatable (max 32).");
    eprintln!("  --include-operation <SEL>    Keep only matching operations: 'id:<glob>' against");
    eprintln!(
        "                              operationId or 'route:<METHOD> <path-glob>'. Repeatable;"
    );
    eprintln!("                              selectors union. No selectors = full catalog.");
    eprintln!();
    eprintln!("Serving:");
    eprintln!("  --base-url <URL>             API origin every request is sent to. Required to");
    eprintln!("                              serve; not needed for --list-tools.");
    eprintln!(
        "  --header <NAME: VALUE>       Fixed header on every request (credentials allowed)."
    );
    eprintln!("                              Repeatable.");
    eprintln!("  --allow-header <NAME>        Let calls supply this extra header (e.g. Range,");
    eprintln!("                              X-Atlassian-Token). Repeatable.");
    eprintln!(
        "  --session-id-header <NAME>   Opt in: send the invoking session's local correlation ID"
    );
    eprintln!(
        "                              to --base-url on API operation requests (never model args)."
    );
    eprintln!(
        "                              Omitted if absent, non-header-safe, or under MCP hosting"
    );
    eprintln!(
        "                              (--mcp-stdio / --mcp-http). Operator opt-in is not user"
    );
    eprintln!("                              consent, and disabling does not remove already-sent");
    eprintln!(
        "                              copies. NATS ACLs only limit who may send calls; when"
    );
    eprintln!("                              HTTP input supplies forwarded IDs, require verified");
    eprintln!(
        "                              identity sources with no bypass. Correlation label only,"
    );
    eprintln!("                              not unique or proof of identity. Blocks TRACE.");
    eprintln!(
        "  --user-id-header <NAME>      Opt in: send the stamped session owner/operator user_id"
    );
    eprintln!(
        "                              to --base-url on API operation requests (not necessarily"
    );
    eprintln!(
        "                              the prompt sender). Omitted if absent, non-header-safe,"
    );
    eprintln!("                              or under MCP hosting. Operator opt-in is not user");
    eprintln!("                              consent, and disabling does not remove already-sent");
    eprintln!(
        "                              copies. NATS ACLs only limit who may send calls; when"
    );
    eprintln!("                              HTTP input supplies forwarded IDs, require verified");
    eprintln!("                              identity sources with no bypass. Supplements, never");
    eprintln!("                              replaces, server credentials. Blocks TRACE.");
    eprintln!("  --bearer-token <TOKEN>       Fixed bearer token (or {BEARER_TOKEN_ENV}).");
    eprintln!("  --oauth-token-url <URL>      OAuth2 client_credentials token endpoint.");
    eprintln!("  --oauth-client-id <ID>       OAuth client ID.");
    eprintln!("  --oauth-client-secret-file <FILE>  OAuth client secret (read from file only).");
    eprintln!("  --oauth-scope <SCOPE>        Requested OAuth scope. Repeatable.");
    eprintln!("  --tls-cert <FILE>            Client certificate for API/token requests.");
    eprintln!("  --tls-key <FILE>             Client key for API/token requests.");
    eprintln!("  --tls-ca <FILE>              Extra CA bundle (also trusted for spec fetches).");
    eprintln!("  --insecure                   Allow plain HTTP for non-loopback API, token and");
    eprintln!("                              spec destinations. Never disables TLS verification.");
    eprintln!("  --allow-destination <HOST[:PORT]>  Permit a private/loopback destination for");
    eprintln!("                              self-hosted APIs, IdPs or spec servers. Repeatable.");
    eprintln!("  --tool-call-patch <JAQ>      Ordered trusted jaq patch on each call's arguments,");
    eprintln!("                              before they're validated and encoded. Input is");
    eprintln!("                              {{name, arguments}}; the last patch must return");
    eprintln!("                              the same keys and name. No time limit.");
    eprintln!("                              Repeatable (max 32).");
    eprintln!("  --tool-result-patch <JAQ>    Ordered trusted jaq patch on each 2xx/3xx response,");
    eprintln!("                              before it is sized, previewed or stored. Input is");
    eprintln!("                              {{name, status, headers, body_encoding, body}}. Also");
    eprintln!("                              withholds every HTTP error body. No time limit.");
    eprintln!("                              Repeatable (max 32).");
    eprintln!("  --host-payload-limit <BYTES> Tighten inline request/result budgets from a known");
    eprintln!("                              broker max-payload or journal row cap.");
    eprintln!();
    eprintln!("Oversized results (larger than the reply limit, up to the 256 KiB JSON download):");
    eprintln!("  --max-result-bytes <BYTES>   Per-result cap (min 1024). Clamped to the reply");
    eprintln!("                              limit, which is also the default (120 KiB, lower");
    eprintln!("                              with --host-payload-limit).");
    eprintln!("  --result-shape <SHAPE>       auto (default), json, ndjson, markdown, text or raw");
    eprintln!("  --no-retain-result           Don't keep the full result as a session attachment");
    eprintln!("  --no-result-outline          Head/tail previews instead of structural outlines");
    eprintln!("  --tool-result-policy <GLOB=KEY:VALUE,...>");
    eprintln!("                              Per-tool override matched against operation tool");
    eprintln!("                              names; keys max_bytes, shape, retain, outline.");
    eprintln!("                              Repeatable; the first match wins. max_bytes is");
    eprintln!("                              clamped like --max-result-bytes.");
    eprintln!();
    eprintln!("Shared tool-server options (see the harnx toolset runner):");
    eprintln!("  --mcp-stdio                  Serve MCP over stdio instead of NATS");
    eprintln!("  --mcp-http                   Serve MCP Streamable HTTP instead of NATS");
    eprintln!("  --host <HOST>                MCP HTTP bind host (default: 0.0.0.0)");
    eprintln!("  --port <PORT>                MCP HTTP bind port (default: 3011)");
    eprintln!("  --name <NAME>                Standalone server name tools are budgeted against");
    eprintln!("                              (default: {DEFAULT_SERVER_NAME})");
    eprintln!("  --list-tools                 Print the advertised tools and exit (no NATS, no");
    eprintln!(
        "                              API; local --spec reads no secrets; no --base-url needed)"
    );
    eprintln!("  --format <text|json>         Output shape for --list-tools (default: text)");
    eprintln!("  --enable-tool <glob>         Enable only tools matching the glob. Repeatable.");
    eprintln!("  --metrics-addr <ADDR>        Prometheus metrics endpoint (unset disables).");
    eprintln!("  --healthz-addr <ADDR>        Readiness endpoint (unset disables).");
    eprintln!("  --help, -h                   Show this help message");
}
