//! `--help` text.

pub(crate) fn print_help() {
    eprintln!("harnx-fetch-tools - native URL fetching and extraction toolset server");
    eprintln!();
    eprintln!("Usage: harnx-fetch-tools [OPTIONS]");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --allow-private-ip      Allow private/special IPs and proxy tool arguments");
    eprintln!("  --mcp-stdio             Serve MCP over stdio instead of toolset mode");
    eprintln!("  --mcp-http              Serve MCP over Streamable HTTP instead of toolset mode");
    eprintln!("  --host <HOST>           MCP HTTP bind host (default: 0.0.0.0)");
    eprintln!("  --port <PORT>           MCP HTTP bind port (default: 3006)");
    eprintln!("  --name <NAME>           Override the registered toolset name");
    eprintln!("  --list-tools            Print the advertised tools and exit");
    eprintln!("  --format <text|json>    Output shape for --list-tools");
    eprintln!(
        "  --enable-tool <glob>    Enable only tools matching the glob pattern (repeatable)."
    );
    eprintln!("                          If set, only enabled tools are registered and invocable.");
    eprintln!("  --metrics-addr <ADDR>   Serve Prometheus metrics at http://ADDR/metrics.");
    eprintln!("                          Blank host binds 0.0.0.0, e.g. :8456. Unset disables.");
    eprintln!("                          Also honors HARNX_METRICS_ADDR env.");
    eprintln!("  --healthz-addr <ADDR>   Serve readiness checks at http://ADDR/healthz.");
    eprintln!("                          Blank host binds 0.0.0.0, e.g. :8457. Unset disables.");
    eprintln!("                          Also honors HARNX_HEALTHZ_ADDR env.");
    eprintln!("  --help, -h              Show this help message");
    eprintln!();
    eprintln!("Output policy (all model text calls, including explicit windows):");
    eprintln!("  Window arguments select an excerpt; policy bounds the serialized reply.");
    eprintln!("  Omitted content retains the full transformed source when storage permits.");
    eprintln!("  Derived windows have no full-source structural IDs or byte coordinates.");
    eprintln!("  Without retention, continuation uses only known original character ends.");
    eprintln!("  Tiny excerpt limits may show only a notice. Script/image output unchanged.");
    eprintln!("  --max-result-bytes <N>  Serialized result cap (min 1024, default 131072).");
    eprintln!("                          Keep it under the broker's max_payload.");
    eprintln!("  --result-shape <SHAPE>  auto (default), json, ndjson, markdown, text or raw");
    eprintln!("  --no-retain-result      Don't keep the full result as a session attachment");
    eprintln!("  --no-result-outline     Head/tail previews instead of structural outlines");
    eprintln!("  --tool-result-policy <GLOB=KEY:VALUE,...>");
    eprintln!("                          Per-tool override; keys max_bytes, shape, retain,");
    eprintln!("                          outline. Repeatable; the first match wins.");
}
