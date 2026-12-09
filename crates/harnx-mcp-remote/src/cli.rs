use std::path::PathBuf;

use clap::{ArgAction, Parser};
use harnx_toolset_server::output_policy::OutputPolicyArgs;

#[derive(Debug, Clone, Parser)]
#[command(name = "harnx-mcp-remote")]
#[command(
    about = "Serve a remote HTTP MCP server's tools to harnx over NATS (or as a stdio MCP proxy with --mcp-stdio)"
)]
pub struct Cli {
    #[arg(long, env = "MCP_REMOTE_URL", required = true)]
    pub url: String,

    #[arg(long, env = "MCP_REMOTE_BEARER_TOKEN", hide_env_values = true)]
    pub bearer_token: Option<String>,

    #[arg(
        long,
        env = "MCP_REMOTE_INSECURE",
        help = "Allow credentials over plaintext HTTP for non-loopback endpoints (does not disable TLS certificate verification)"
    )]
    pub insecure: bool,

    #[arg(long, action = ArgAction::Append)]
    pub header: Vec<String>,

    #[arg(long, env = "MCP_REMOTE_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,

    #[arg(long, env = "MCP_REMOTE_TLS_KEY")]
    pub tls_key: Option<PathBuf>,

    #[arg(long, env = "MCP_REMOTE_TLS_CA")]
    pub tls_ca: Option<PathBuf>,

    /// Serve the remote server as a stdio MCP proxy (for stdio MCP hosts such
    /// as Claude Desktop) instead of registering its tools on NATS. Without
    /// this flag and without --credentials-key-file, the tools are registered
    /// directly as one harnx tool server that every caller shares. Conflicts
    /// with --credentials-key-file and --enable-tool.
    #[arg(long, conflicts_with = "credentials_key_file")]
    pub mcp_stdio: bool,

    /// Publish only upstream tools whose names match this glob; calls to
    /// other tools are rejected. Repeatable. Shared NATS mode only: a usage
    /// error with --mcp-stdio or --credentials-key-file.
    #[arg(
        long = "enable-tool",
        value_name = "GLOB",
        action = ArgAction::Append,
        conflicts_with_all = ["mcp_stdio", "credentials_key_file"]
    )]
    pub enable_tool: Vec<String>,

    #[arg(
        long,
        env = "MCP_REMOTE_STRICT_SESSION",
        help = "Require stateful remote MCP sessions and disable stateless fallback"
    )]
    pub strict_session: bool,

    /// jaq expression that rewrites each `tools/list` result page received
    /// from the upstream (repeatable; applied in order). Native and proxy
    /// modes. The output must still be a valid MCP `ListToolsResult`.
    #[arg(long = "tools-list-patch", value_name = "JAQ", action = ArgAction::Append)]
    pub tools_list_patch: Vec<String>,

    /// jaq expression that rewrites each outgoing `tools/call` request params
    /// object (`{name, arguments, _meta, ...}`) just before it is sent
    /// upstream (repeatable; applied in order). An error blocks the call.
    #[arg(long = "tool-call-patch", value_name = "JAQ", action = ArgAction::Append)]
    pub tool_call_patch: Vec<String>,

    /// jaq expression that rewrites each completed `tools/call` result
    /// received from the upstream, after credential protections run
    /// (repeatable; applied in order). The output must still be a valid MCP
    /// `CallToolResult`.
    #[arg(long = "tool-result-patch", value_name = "JAQ", action = ArgAction::Append)]
    pub tool_result_patch: Vec<String>,

    /// How oversized tool results are bounded, previewed and retained:
    /// `--max-result-bytes` (or HARNX_MCP_MAX_RESULT_BYTES), `--result-shape`,
    /// `--no-retain-result`, `--no-result-outline` and per-tool
    /// `--tool-result-policy`. All modes; `--mcp-stdio` has no attachment
    /// storage, so it never retains originals.
    #[command(flatten)]
    pub output: OutputPolicyArgs,

    /// Prometheus metrics endpoint address (e.g., "0.0.0.0:9090").
    /// Also reads from HARNX_METRICS_ADDR env.
    #[arg(long, env = "HARNX_METRICS_ADDR")]
    pub metrics_addr: Option<String>,

    /// Healthz readiness endpoint address (e.g., "0.0.0.0:8080").
    /// Also reads from HARNX_HEALTHZ_ADDR env.
    #[arg(long, env = "HARNX_HEALTHZ_ADDR")]
    pub healthz_addr: Option<String>,

    // ---- Native NATS mode (user-credentials plan, T5). Supplying
    // --credentials-key-file selects this mode; without it the shared NATS
    // mode (or, with --mcp-stdio, the stdio proxy) runs. ----
    /// Enables native NATS mode: encrypted per-user credentials, connect
    /// pages and per-user tool registrations.
    #[arg(long, env = "HARNX_CREDENTIALS_KEY_FILE")]
    pub credentials_key_file: Option<PathBuf>,

    /// Tool server name used for the NATS registration (and, in native mode,
    /// the `<server>_connect` tools). Required in native and shared NATS
    /// modes; not used with --mcp-stdio. Also reads from HARNX_MCP_REMOTE_NAME.
    #[arg(long, env = "HARNX_MCP_REMOTE_NAME")]
    pub name: Option<String>,

    /// Connect methods offered on the page: comma-separated `oauth`, `token`.
    /// Also reads from HARNX_MCP_REMOTE_AUTH_METHODS.
    #[arg(
        long,
        env = "HARNX_MCP_REMOTE_AUTH_METHODS",
        default_value = "oauth,token"
    )]
    pub auth_methods: String,

    /// OAuth client ID (required in client-credentials mode; optional in
    /// native mode, where dynamic client registration is attempted when omitted).
    #[arg(long)]
    pub oauth_client_id: Option<String>,

    /// File holding the OAuth client secret (required in client-credentials
    /// mode; optional for a pre-registered confidential client in native
    /// mode). Trailing CR/LF is stripped; no environment variable is supported.
    #[arg(long)]
    pub oauth_client_secret_file: Option<PathBuf>,

    /// OAuth scope to request. Repeatable (sent space-joined in
    /// client-credentials mode).
    #[arg(long, action = ArgAction::Append)]
    pub oauth_scope: Vec<String>,

    /// OAuth 2.0 token endpoint for client-credentials authentication. Also
    /// reads from MCP_REMOTE_OAUTH_TOKEN_URL. Selects client-credentials mode
    /// for the shared NATS mode (the default) and the stdio proxy; requires
    /// --oauth-client-id and --oauth-client-secret-file, and conflicts with
    /// --bearer-token, native mode (--credentials-key-file), and custom
    /// Authorization headers.
    #[arg(long, env = "MCP_REMOTE_OAUTH_TOKEN_URL", hide_env_values = true)]
    pub oauth_token_url: Option<String>,

    /// Maximum and default absolute credential lifetime (e.g. `365d`).
    /// Also reads from HARNX_CREDENTIAL_TTL.
    #[arg(long, env = "HARNX_CREDENTIAL_TTL", default_value = "365d")]
    pub credential_ttl: String,

    /// Header that carries a pasted token upstream (default `Authorization`).
    #[arg(long, default_value = "Authorization")]
    pub token_header: String,

    /// Scheme prepended to a pasted token (default `Bearer`); pass an empty
    /// value to send the raw token.
    #[arg(long, default_value = "Bearer")]
    pub token_scheme: String,

    /// Public base URL of the connect pages (default `http://127.0.0.1:{port}`).
    /// All links and the OAuth redirect URI derive from it.
    #[arg(long, env = "HARNX_MCP_REMOTE_PUBLIC_BASE_URL")]
    pub public_base_url: Option<String>,

    /// Bind address for the connect HTTP pages (default loopback, random port).
    #[arg(
        long,
        env = "HARNX_MCP_REMOTE_HTTP_BIND",
        default_value = "127.0.0.1:0"
    )]
    pub http_bind: String,

    /// Trusted request header that must carry the connecting user's identity.
    #[arg(long)]
    pub trusted_user_header: Option<String>,

    /// Serve only sessions without a harnx user identity (local use); stores
    /// the one credential under the ownerless principal.
    #[arg(long)]
    pub single_user: bool,
}
