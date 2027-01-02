# Environment Variables

## Env file

Harnx can load environment variables from a `.env` file located in the data directory: `~/.local/share/harnx/.env`.

## Config-Related Envs

- **HARNX_ATTACHMENT_PICKER**: Shell command used by the TUI's `Ctrl+O` file picker (default: `fzf --multi`). The command runs with the TUI suspended and prints one selected path per line. Spaces in paths are preserved; filenames containing newlines are unsupported. `fzf` exit codes 1 and 130 mean no selection or cancellation.
- **HARNX_MODEL**: The default model to use.
- **HARNX_TEMPERATURE**: The temperature setting for the model.
- **HARNX_TOP_P**: The top_p setting for the model.
- **HARNX_STREAM**: Whether to stream the output (boolean).
- **HARNX_SAVE**: Whether to save the conversation history (boolean).
- **HARNX_EDITOR**: The editor to use for editing messages or configuration. Overrides `editor` in `config.yaml`. See [how the editor is chosen](configuration/layout.md#choosing-an-editor).
- **HARNX_WRAP**: Whether to wrap the output text (boolean).
- **HARNX_WRAP_CODE**: Whether to wrap code blocks (boolean).
- **HARNX_SAVE_SESSION**: Whether to save the session (boolean).
- **HARNX_COMPRESS_THRESHOLD**: The configured threshold for compressing session history (default `150000` tokens). When the model reports an input-token limit, the effective threshold is capped at 90% of that limit.
- **HARNX_MAX_COMPACTIONS_WITHOUT_INPUT**: Global limit on compactions in a turn with no new outside input (integer). Unset or `0` means no limit, and an agent's `max_compactions_without_input` front matter wins over it. A turn that reaches the limit stops with the termination kind `compaction_limit`. See [Configuration Guide](configuration/behavior.md#compaction-limit).
- **HARNX_TOOL_USE**: Enable or disable tool use (boolean). Note: renamed from `AICHAT_FUNCTION_CALLING`.
- **HARNX_USE_TOOLS**: Specify which tools to use.
- **HARNX_RAG_EMBEDDING_MODEL**: The model used for embeddings in RAG.
- **HARNX_RAG_RERANKER_MODEL**: The model used for reranking in RAG.
- **HARNX_RAG_TOP_K**: The number of top results to retrieve.
- **HARNX_RAG_CHUNK_SIZE**: The size of chunks for document processing.
- **HARNX_RAG_CHUNK_OVERLAP**: The overlap between chunks.
- **HARNX_RAG_TEMPLATE**: The template for RAG prompts.
- **HARNX_HIGHLIGHT**: Whether to highlight the output (boolean).
- **HARNX_LIGHT_THEME**: Whether to use a light theme (boolean).
- **HARNX_TERMINAL_STATUS**: Enable/disable terminal status emission via OSC escape codes (boolean). Defaults to `true`. Set to `0` or `false` to disable. Emission is also suppressed when stdout is not a TTY, `TERM=dumb`, or `CI` is set. See [Configuration Guide](configuration/behavior.md#terminal-status) for details on terminal support.
- **HARNX_LOOP_DETECTION**: Enable/disable loop detection (boolean). Defaults to `true`. Set to `0` or `false` to turn off all three guards: the one for repeated identical tool calls (`loop_detection.tool_calls`), the one for repeated output (`loop_detection.output`) and the one for results repeated across compactions (`loop_detection.repeated_results`). It sets the global values, so an agent whose front matter sets one of the keys to `true` keeps that guard on. See [Configuration Guide](configuration/behavior.md#loop-detection).
- **HARNX_SERVE_ADDR**: The address to serve the API on.
- **HARNX_HEALTHZ_ADDR**: Optional readiness listener address for long-running harnx binaries that support `--healthz-addr` (including `harnx-a2a-server` and `harnx-slack-gateway`); `--healthz-addr` takes precedence. See [health checks](healthz.md).
- **HARNX_SERVE_PUBLIC_URL**: The URL a browser uses to reach harnx-serve's Web UI, such as `https://harnx.example.com` (config key `serve_public_url`, flag `harnx-serve --public-url`). harnx-serve records each session's Web UI address from it, replacing addresses it inferred earlier. Workers also read this setting to record `web_session_url` for sessions they execute (such as handoffs, sub-agents, and A2A tasks) when no address exists yet. Unset, harnx-serve infers the address from each request's `X-Forwarded-Host`, `X-Forwarded-Proto` and `Host` headers, while workers record nothing. See [Session properties](nats/storage.md#session-properties).
- **HARNX_SERVE_ATTACHMENT_BASE**: Root URL of a separate origin that serves non-allowlisted `/v1/cid` previews (such as `https://harnx-files.example/`), overriding `serve_attachment_base` in `config.yaml` and overridden by `harnx-serve --attachment-base`. Must use `https://` (or loopback `http://`), path `/`, no credentials/query/fragment/wildcards, and a hostname distinct from `HARNX_SERVE_PUBLIC_URL` (which is required when this is set). Blank values count as unset. When unset, all previews stay on the primary origin. See [Deploying harnx-serve](deployment/serve.md#separate-attachment-origin).
- **HARNX_SERVE_ATTACHMENT_ADDR**: Socket address the attachment listener binds to (default `127.0.0.1:8001`), overriding `serve_attachment_addr` in `config.yaml` and overridden by `harnx-serve --attachment-addr`. Blank values count as unset. Fails startup if set without `HARNX_SERVE_ATTACHMENT_BASE`.
- **HARNX_SERVE_ATTACHMENT_SECRET**: Signing secret (at least 32 bytes after trimming, no control characters) shared across all `harnx-serve` replicas to sign and verify 10-minute attachment preview links. Blank values count as unset. Requires `HARNX_SERVE_ATTACHMENT_BASE`, and cannot be combined with `HARNX_SERVE_ATTACHMENT_SECRET_FILE` or `--attachment-secret-file`.
- **HARNX_SERVE_ATTACHMENT_SECRET_FILE**: Path to a UTF-8 file (at most 4 KiB) containing the shared attachment signing secret (trimmed on read). Overridden by `harnx-serve --attachment-secret-file`. Blank values count as unset. Requires `HARNX_SERVE_ATTACHMENT_BASE`, and cannot be combined with `HARNX_SERVE_ATTACHMENT_SECRET`.
- **HARNX_SERVE_USER_ID_SOURCES**: Comma-separated list of request identity sources for `harnx-serve` (e.g. `header:X-Forwarded-User,cookie:session_user`). `header:NAME` and bare `NAME` keep one opaque field; `header-csv:NAME` selects the first quoted-list item (legacy first-item behavior). First present source wins. Overridden by CLI `--user-id-source` flags.
- **HARNX_SERVE_GROUP_HEADERS**, **HARNX_SERVE_ROLE_HEADERS**: Comma-separated header specs for trusted memberships. `header:NAME` or bare `NAME` keeps each field as one opaque membership; `header-csv:NAME` parses every quoted-list item. **Migration:** Replace `X-Groups` with `header-csv:X-Groups` if a proxy sends comma-separated groups (similarly for roles). Overridden by CLI `--group-header` / `--role-header`. See [Group and Role Memberships](configuration/access-control.md#group-and-role-memberships) for DN quoting examples.
- **HARNX_USER_AGENT**: The user agent string for API requests.
- **HARNX_USER_ID**: Global default user identity string stored with new sessions when no request identity or cluster default is set. Also read from `.env`.
- **HARNX_SAVE_SHELL_HISTORY**: Whether to save shell history (boolean).
- **HARNX_SYNC_MODELS_URL**: The URL to sync models from.
- **HARNX_CLEANUP_REMOTE_SESSIONS_DAYS**: Retention period in days for remote NATS sessions (integer). Unset disables automatic expiry (state grows unbounded; workers log a warning at startup). `0` explicitly disables expiry. Values `>0` enable worker-owned periodic session garbage collection.
- **HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS**: Maximum seconds to wait for a worker to claim an activated NATS session. Defaults to `60`. Must be a whole number of seconds greater than zero; a malformed, fractional, negative or zero value fails startup. Applies to top-level and sub-agent sessions.

## Client-Related Envs

- **{client}_API_KEY**: API key for a specific client (e.g., `OPENAI_API_KEY`, `CLAUDE_API_KEY`).
- **HARNX_PLATFORM**: The platform to use.
- **HARNX_PATCH_{client}_CHAT_COMPLETIONS**: Patch for chat completions for a specific client.
- **HARNX_SHELL**: The shell to use for executing commands.

## Files/Dirs Envs

- **HARNX_CONFIG_DIR**: The directory for configuration files.
- **HARNX_ENV_FILE**: Path to the `.env` credentials file. Defaults to `~/.local/share/harnx/.env`.
- **HARNX_BASH_ENV_FILE**: Path to the `.env.bash` credentials file used by the bash toolset server. Defaults to `~/.local/share/harnx/.env.bash`.
- **HARNX_CONFIG_FILE**: The path to the configuration file.
- **HARNX_SESSIONS_DIR**: The directory for sessions.
- **HARNX_RAGS_DIR**: The directory for RAG data.
- **HARNX_FUNCTIONS_DIR**: The directory for functions.
- **HARNX_MESSAGES_FILE**: The path to the messages file.

## Agent-Related Envs

- **<AGENT_NAME>_FUNCTIONS_DIR**: The functions directory for a specific agent.
- **<AGENT_NAME>_DATA_DIR**: The data directory for a specific agent.
- **<AGENT_NAME>_CONFIG_FILE**: The configuration file for a specific agent.
- **Agent config env vars**: Environment variables for agent configuration.

## Local History Envs

- **HARNX_HISTORY_MAX_FILES**: Maximum number of files allowed in a single snapshot. Default: `10000`
- **HARNX_HISTORY_MAX_FILE_BYTES**: Maximum size in bytes for an individual file in a snapshot. Default: `10485760` (10 MiB)
- **HARNX_HISTORY_MAX_TOTAL_BYTES**: Maximum total size in bytes for all files in a single snapshot. Default: `104857600` (100 MiB)

## Logging Envs

Every binary in this repo reads the same five variables, and every one of them
is inherited by child processes — so setting `HARNX_LOG_LEVEL=debug` once raises
the level for the front-end, the worker, and every tool server it
starts.

- **HARNX_LOG_LEVEL**: `off`, `error`, `warn`, `info`, `debug`, or `trace`.
  Default `info`. Falls back to a bare level in `RUST_LOG` if unset.
  Periodic successes such as session lease renewals are logged at `debug`. When
  trace export is off, `debug` also adds a line for each tracing span
  (`tool_call`, `llm_request`, `agent_activation`) and each field recorded on it;
  those lines are still labelled `INFO`.
- **HARNX_LOG_FORMAT**: `text` (default) or `json`. JSON writes one object per
  line, normally `{"ts","level","pid","target","message"}`.
  `harnx-a2a-server` tracing events use `{"timestamp","level","target","fields"}`
  so request metadata remains structured; `fields.message` contains the event
  text. Parse the log leniently: it also collects raw bytes from subprocesses
  that know nothing about the format — `nats-server`'s startup banner, a panic
  message, a wrapped MCP server's stderr.
- **HARNX_LOG_FILTER**: Only log records whose target starts with this prefix.
  Default `harnx`, which matches every `harnx_*` crate. Narrow it to one crate
  with e.g. `HARNX_LOG_FILTER=harnx_mcp_bridge`.
  This is one literal prefix, not a comma-separated list: unlike `RUST_LOG`,
  a value like `harnx_a,harnx_b` matches nothing, because the whole string is
  compared as a single `starts_with` prefix. `HARNX_LOG_LEVEL` is the separate
  severity knob.
  `harnx-k8s-sandbox-tools` and `harnx-fs-tools --sandbox-transport` never log
  `rmcp` records, whatever this is set to, because those contain file contents.
- **HARNX_LOG_PATH**: Log file for the `harnx` CLI and TUI. Default
  `<state dir>/harnx.log` — `$HARNX_STATE_DIR`, else `$XDG_STATE_HOME/harnx`,
  else `~/.local/state/harnx`.
- **HARNX_LOG_MAX_BYTES**: Maximum log file size in bytes before rotation on open.
  Default `33554432` (32 MiB). Setting `0` disables rotation.

### Where logs go

`harnx` owns the terminal, so it writes to a file; log lines on the terminal
would overwrite the TUI and corrupt piped output from a one-shot invocation.

Every other binary — `harnx-serve`, `harnx-worker`, the tool servers,
the MCP bridge — writes to **stderr** and ignores `HARNX_LOG_PATH`. Whoever
spawned it decides where that goes, and one process per tree owns the file. In
practice `harnx` points the worker's stdout and stderr at its own log file and
the worker's children inherit that, so a whole session lands in one
`harnx.log`. Run a server standalone and redirect it yourself:
`harnx-worker --cluster … 2>> /var/log/harnx-worker.log`.

Harnx rotates the log file on open, by size: at process start, if the file is at
or exceeds the threshold (default 32 MiB), it is renamed to `harnx.log.1`
(replacing any previous `.1`) and a fresh file is opened. A single `.1`
generation is kept. Set `HARNX_LOG_MAX_BYTES=0` to disable rotation. If you
manage rotation externally with `logrotate`, use `copytruncate` — harnx holds
the descriptor open for the life of the process.

- **HARNX_LLM_TRACE**: Path to a file that receives one JSON line per LLM
  HTTP request and per response chunk. Independent of `HARNX_LOG_LEVEL`.
  Each line is `{ts, kind, ...}` where `kind` is `request`, `response`, or
  `stream-event`. Use this to inspect exactly what the harness sent to the
  model and what it received — for example, when the model claims tool
  results were "replayed" or "cached" and you want to confirm whether the
  message history the harness built is responsible. The file is appended,
  not truncated, so set a fresh path per session.

## Tracing / OpenTelemetry Envs

OpenTelemetry distributed tracing is off unless an OTLP endpoint environment variable (`OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set. When unset, tracing is fully inert and standard logging is unaffected. See [OpenTelemetry Tracing](tracing.md) for full operational documentation.

- **OTEL_EXPORTER_OTLP_ENDPOINT**: Base URL of the OTLP collector (`http://localhost:4318` for HTTP, `http://localhost:4317` for gRPC).
- **OTEL_EXPORTER_OTLP_TRACES_ENDPOINT**: Signal-specific direct URL for trace export (e.g. `http://localhost:4318/v1/traces` or `http://localhost:4317`). Takes precedence over `OTEL_EXPORTER_OTLP_ENDPOINT` and is used as-is without appending a signal path.
- **OTEL_EXPORTER_OTLP_PROTOCOL**: Transport protocol for OTLP export. Valid values: `http/protobuf` (default) and `grpc`. Unrecognized or unsupported values log a warning and disable trace export for that run.
- **OTEL_EXPORTER_OTLP_TRACES_PROTOCOL**: Signal-specific protocol override. Takes precedence over `OTEL_EXPORTER_OTLP_PROTOCOL`. Valid values: `http/protobuf` and `grpc`. Unrecognized or unsupported values log a warning and disable trace export for that run.
- **OTEL_SERVICE_NAME**: Service identifier for the root process (default `harnx`). Child tool servers name themselves independently (e.g. `harnx-fs-tools-server`).
- **OTEL_RESOURCE_ATTRIBUTES**: Key-value resource attributes added to exported spans (e.g. `service.version=0.30.0`).
- **OTEL_EXPORTER_OTLP_HEADERS**: Key-value header pairs for exporter authentication or routing (sent as HTTP headers or gRPC metadata).
- **OTEL_EXPORTER_OTLP_TRACES_HEADERS**: Signal-specific header pairs. Takes precedence over `OTEL_EXPORTER_OTLP_HEADERS`.
- **OTEL_TRACES_SAMPLER**: Sampling strategy (e.g. `always_on`, `always_off`, `traceidratio`, `parentbased_always_on`).
- **OTEL_TRACES_SAMPLER_ARG**: Argument for the sampler (e.g. `0.1` for 10% sampling ratio).
- **OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT**: Standard GenAI master switch for exporting prompts, replies, and tool payloads on trace spans (off by default). Case-insensitive `SPAN_ONLY`, `SPAN_AND_EVENT`, or `true` enables all three content kinds; `NO_CONTENT`, `EVENT_ONLY`, `false`, or any unrecognized value keeps capture off (unrecognized values log a warning). Harnx emits span attributes only and no GenAI log events, so `EVENT_ONLY` captures nothing and `SPAN_AND_EVENT` behaves like `SPAN_ONLY`. Forwarded to trusted children; removed from untrusted MCP children. See [Opt-In Content Capture](tracing.md#opt-in-content-capture) for the privacy warning and attribute shapes.
- **OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT**: Older name for the standard master switch, read only when `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` is unset or empty. Accepts the same values.
- **HARNX_OTEL_CAPTURE_LLM_INPUT**, **HARNX_OTEL_CAPTURE_LLM_OUTPUT**, **HARNX_OTEL_CAPTURE_TOOL_CONTENT**: Per-kind overrides for `chat` input (`gen_ai.system_instructions`, `gen_ai.input.messages`, `gen_ai.tool.definitions`), `chat` output (`gen_ai.output.messages`), and `execute_tool` payloads (`gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`). Case-insensitive `1`/`true`/`yes`/`on` enables and `0`/`false`/`no`/`off` disables, overriding the master switch; unset or empty follows the master switch; unrecognized values log a warning and disable that kind. Forwarded to trusted children; removed from untrusted children.
- **HARNX_OTEL_CAPTURE_MAX_BYTES**: Per-attribute JSON byte cap for captured content. Default `65536` (64 KiB), clamped to `[1024, 262144]`. Non-numeric or `0` falls back to `65536` with a warning; out-of-range values clamp with a warning. For every capture variable, a value that isn't valid Unicode is treated as unrecognized and fails closed with a warning.
- **HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS**: Comma-separated list of tool-name suffixes added to the built-in credential exclusion list (`proxy_auth_environment`, `aws_creds_environment`, `k8s_creds_environment`, `_connect`, `_disconnect`, `_credential_status`, `reviews_link_plan`, plus the exact names `environment` and `link_plan`, the raw aliases the credential tool servers and the review server register). Matched tools record `"[excluded]"` across all capture paths; tools renamed to drop their suffix must be listed here explicitly. A value that isn't valid Unicode (or contains U+FFFD) turns off all content capture with a warning, since the intended names can't be matched.
- **OTEL_BSP_MAX_EXPORT_BATCH_SIZE**: OpenTelemetry SDK batch export size. When any content capture kind is enabled and this variable is unset, unparseable, or `0`, harnx sets the batch size to `clamp(2 MiB / (4 × max_bytes), 1, 512)` (`8` at the default 64 KiB cap) to stay under the 4 MiB default gRPC limit. Only a positive integer here bypasses that sizing and leaves batch sizing to the operator; `0` and values the SDK can't parse (it accepts plain non-negative integers) keep the safe size, and other `OTEL_BSP_*` variables don't affect it. With capture on, a full export queue (`OTEL_BSP_MAX_QUEUE_SIZE`, default 2048 spans) can hold up to 2048 × 4 × `HARNX_OTEL_CAPTURE_MAX_BYTES` of content (about 512 MiB at the default cap). Captured content is sent unencrypted to `http://` collectors; use `https://` for any collector not on the same host.

## Prometheus Metrics Envs

Prometheus metrics serving is off unless `--metrics-addr` or `HARNX_METRICS_ADDR` is set. See [Prometheus Metrics](metrics.md) for full documentation.

- **HARNX_METRICS_ADDR**: Environment variable fallback for `--metrics-addr` on shared-entrypoint binaries (`harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`, `harnx-plans-tools`, `harnx-mcp-remote`, `harnx-mcp-bridge`). Address format is `IP:PORT` or `:PORT` (blank host binds `0.0.0.0`).

## Tool filesystem allowlist envs

`harnx-fs-tools` and `harnx-bash-tools` accept the same path lists and batch toggles. `harnx-sandbox-run` accepts the four explicit path lists but doesn't support batches.

- **HARNX_TOOLS_ALLOW_READ**: Platform-separated read-only paths.
- **HARNX_TOOLS_ALLOW_WRITE**: Platform-separated read/write paths.
- **HARNX_TOOLS_ALLOW_EXEC**: Platform-separated read/execute paths.
- **HARNX_TOOLS_ALLOW_RWX**: Platform-separated read/write/execute paths.
- **HARNX_TOOLS_ALLOW_COMMON_DEFAULT**: Enable common system and temporary paths with `1`, `true`, `yes`, or `on`.
- **HARNX_TOOLS_ALLOW_DEV_TOOLS**: Enable development toolchains and caches.
- **HARNX_TOOLS_ALLOW_REPO_WORK**: Enable detected project paths and session working directory.
- **HARNX_TOOLS_ALLOW_ALL**: Request full filesystem access, subject to the `$HOME` guard.

No allow variables or CLI options means deny-all for filesystem and bash tool servers. See [Allowlist migration](migration-allowlist.md) for removed variables.

`HARNX_BASH_ENV_PASSTHROUGH` remains a comma-separated list of host environment variable names forwarded into bash or sandbox-run child processes. Example: `HARNX_BASH_ENV_PASSTHROUGH=GITHUB_TOKEN,SSH_AUTH_SOCK`.

## GitHub PR tool server envs

Read by `harnx-github-pr-tools` at startup. See [GitHub pull request tools](github-pr-tools.md) for how watches are polled and delivered.

- **HARNX_GITHUB_PR_WATCH_POLL_SECONDS**: Seconds between polls of an active watch. Default `900` (15 minutes), minimum `60`.
- **HARNX_GITHUB_PR_WATCH_IDLE_AFTER_SECONDS**: A watch whose pull request hasn't changed for this long drops to the idle interval. Default `3600`.
- **HARNX_GITHUB_PR_WATCH_IDLE_POLL_SECONDS**: Seconds between polls of an idle watch. Default `3600`; never shorter than the active interval.
- **HARNX_GITHUB_PR_WATCH_TTL_SECONDS**: How long a watch lives after it was last registered. Default `259200` (3 days). Calling `watch_pull_request` again renews it; activity on the pull request doesn't.
- **HARNX_GITHUB_PR_WATCH_MIN_RATE_REMAINING**: Pause polling with a credential once GitHub reports fewer requests left than this, until the limit resets. Default `500`.
- **HARNX_GITHUB_API_URL**: GitHub REST API base, same as `--github-api-url`. Default `https://api.github.com`. Use `https://<host>/api/v3` for GitHub Enterprise Server, or a caching proxy such as `http://ghproxy` (plain `http` is allowed for in-cluster proxies). Credentials are sent there, so point it only at a proxy you run.
- **HARNX_GITHUB_WEB_URL**: GitHub web origin for artifact attachment downloads, same as `--github-web-url`. HTTPS, no path. Defaults to `https://github.com` only when `HARNX_GITHUB_API_URL` is the default; otherwise attachment downloads are unavailable until it's set.
- **HARNX_GITHUB_PR_SESSION_CLUSTER**: Worker cluster that watch messages are delivered through, same as `--session-cluster`. Set it to the workers' `--cluster` when sessions run on cluster workers; without it, registering from such a session returns `session_cluster_unset`. Sessions held by a local frontend don't need it.
- **HARNX_GITHUB_PR_WEBHOOK_ADDR**: `HOST:PORT` the optional GitHub webhook receiver listens on (`POST /github/webhook`), same as `--webhook-addr`. Default unset (off). Requires a full `HOST:PORT` such as `0.0.0.0:8090` (`:PORT` shorthand is not accepted), a non-empty `HARNX_GITHUB_PR_WEBHOOK_SECRET`, and configured GitHub credentials; otherwise startup fails. Ignored in `--mcp-stdio`, `--mcp-http`, and `--list-tools` modes.
- **HARNX_GITHUB_PR_WEBHOOK_SECRET**: Shared secret used to verify `X-Hub-Signature-256` (HMAC-SHA256 over the raw request body) on incoming webhook deliveries. Read only from the environment (no CLI flag). Required when `HARNX_GITHUB_PR_WEBHOOK_ADDR` or `--webhook-addr` is set; ignored when the receiver is off.
- **HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS**: Seconds after a matching webhook delivery before the watch becomes due for its next poll, so bursts of events coalesce. Default `15`, minimum `0`. Read and validated only when the webhook receiver is enabled.
- **GITHUB_APP_ID**, **GITHUB_APP_PRIVATE_KEY**, **GITHUB_APP_INSTALLATION_ID**: GitHub App credentials, preferred when set. `GITHUB_APP_PRIVATE_KEY` is the path to the PEM file. Without an installation ID the server looks up the installation for each repository.
- **GH_TOKEN**, **GITHUB_TOKEN**: Token credentials, tried in this order after the App. With neither, the server falls back to `gh auth token`; with no credential at all it still starts and its tools return `github_credentials_missing`.

## MCP Server Envs

Variables used by `harnx-mcp-server`:

- **HARNX_MCP_USE_TOOLS**: Tool selectors to expose over MCP (comma-separated, brace-expansion supported, e.g. `fs_{read,write},bash_exec`). Used when `--use-tools` is omitted; CLI values replace this value when the flag is provided.
- **HARNX_MCP_PACKAGE**: Package context for tool naming. When set, tools belonging to this package appear with package-unqualified names (e.g. `fs_read`, stripping the package prefix, not the server prefix) while cross-package tools use `pkg__server_tool` qualification. Overridden by `--package`.

## NATS Transport Envs

These are set for you in normal use. Tool servers receive them from
whichever process launched them.

- `HARNX_NATS_URL` — NATS server or cluster URL. `nats://` and `tls://` use the
  NATS TCP protocol; `ws://` and `wss://` use the WebSocket transport, which is
  what traverses an HTTP load balancer. Front-ends ignore this variable for `__local__`
  routing; use `HARNX_NATS_SERVER` to join an external cluster.
- `HARNX_NATS_TOKEN` — token auth for that connection. Front-ends ignore this variable
  for `__local__` routing; use `HARNX_NATS_SERVER` to join an external cluster.
- `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD` — the login for a broker that
  names its users. Set both or neither. Credentials written in
  `HARNX_NATS_URL` (`nats://user:password@host`, or `nats://token@host`) work
  too; these variables and `HARNX_NATS_TOKEN` win over them. See
  [Broker login](nats/setup.md#broker-login).
- `HARNX_NATS_SERVER` — names a cluster from `nats_servers/<name>.yaml` for front-ends (`harnx`, `harnx-serve`). Runs the front-end as a pure client without starting a local `nats-server`, worker, or tool servers. Bare agent names route to that cluster as `<agent>@<name>`. Local (`__local__`) agents are unavailable in this mode. When unset, front-ends self-host a local broker and worker and ignore operator `HARNX_NATS_URL`/`HARNX_NATS_TOKEN` for `__local__` routing.
- `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CERT`, `HARNX_NATS_TLS_KEY`, `HARNX_NATS_TLS_CA` — TLS settings, matching the keys in `nats_servers/<cluster>.yaml`.
- `HARNX_NATS_IGNORE_DISCOVERED_SERVERS` — ignore the peers a clustered broker
  advertises instead of adding them to the connection's server pool. Defaults to
  on for `ws://`/`wss://` URLs and off otherwise.
- `HARNX_NATS_REPLICAS` — JetStream replica count for buckets harnx creates.
- `HARNX_SERVER_SCOPE` — the scope a tool server registers under.

**Do not set `HARNX_SERVER_SCOPE` yourself unless you are deploying servers
independently.** It namespaces every NATS subject and registry key. A worker
only finds servers carrying the exact same value, and a mismatch fails silently
— the worker simply sees no tools. Setting it in a container's global
environment is worse: several harnx binaries treat its presence as "I was
launched by a worker, speak NATS", so a stdio-launched hook would stop
answering its stdio handshake.

## Generic Envs

- **HTTPS_PROXY / ALL_PROXY**: Proxy settings for network requests.
- **NO_COLOR**: Disable colored output.
- **VISUAL / EDITOR**: The editor to use when neither `HARNX_EDITOR` nor the `editor` setting is set. `VISUAL` wins over `EDITOR`. See [how the editor is chosen](configuration/layout.md#choosing-an-editor).
- **XDG_CONFIG_HOME**: The base directory for configuration files on Linux.

### A2A task events

- **HARNX_A2A_EVENT_MAX_BYTES**: Positive byte budget for initial
  `HARNX_A2A_TASK_EVENTS` creation (default 134217728, 128 MiB). Existing streams
  aren't resized by this variable. Preserve Limits/DiscardNew and checkpoint
  predecessors when changing storage policy. See [A2A operations](a2a-operations.md).

### Slack gateway

`harnx-slack-gateway` reads these. Its flags win over them. See
[Settings](slack-gateway.md#settings) for details.

- **HARNX_SLACK_BOT_TOKEN_FILE**, **HARNX_SLACK_APP_TOKEN_FILE**: Files with the bot token and the app-level token.
- **HARNX_SLACK_BOT_TOKEN**, **HARNX_SLACK_APP_TOKEN**: The tokens themselves. Prefer the files, because other processes of the same user can read a process's environment. Setting a token both ways is an error.
- **HARNX_SLACK_DEFAULT_AGENT**: Agent that answers when a message names no other. Required, unless `--default-agent` is given.
- **HARNX_SLACK_CLUSTER**: Cluster whose workers run the agents (default: the local cluster).
- **HARNX_SLACK_WEB_URL**: Address of the Web UI, for links to sessions.
- **HARNX_SLACK_ALLOW_EVERYONE**: `true` starts the gateway without access rules.
- **HARNX_SLACK_MAX_THREADS**: Most threads one process keeps up to date at the same time (default 50).
- **HARNX_SLACK_CONNECTIONS**: Connections to Slack, 1 to 10 (default 2).
