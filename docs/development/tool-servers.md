# Tool server implementation

[Documentation](../README.md) · [Contributor guide](README.md)

Add native or MCP tools, map errors, and preserve result limits.

### MCP bridge result limits

`harnx_toolset_server::result_limits::ResultLimits` applies an
`OutputPolicies` cap to results from `harnx-mcp-bridge`, `harnx-mcp-remote`,
`harnx-openapi-tools`, `harnx-fetch-tools` and `harnx-exa-tools`, set with `--max-result-bytes`
(minimum 1024) and the other output-policy flags. The bridge, remote, fetch and Exa
servers default to 128 KiB of serialized JSON, and the bridge and remote also
read `HARNX_MCP_MAX_RESULT_BYTES`. `harnx-openapi-tools` defaults to its inline
reply ceiling (120 KiB, lower with `--host-payload-limit`) and clamps every cap
to it. A result within its cap passes unchanged. Otherwise
each oversized part becomes a bounded preview (an outline for JSON, NDJSON,
YAML, Markdown and mixed text, head/tail otherwise) and anything that still
doesn't fit becomes one text summary of the whole result as `application/json`.
Truncation never turns a success into an error, and an upstream `isError` is
kept. Originals are stored as session attachments when the call has a trusted
session, storage and `retain`; otherwise the preview says "original not
retained". Native toolsets that bound their own results (`plans`,
`grep_query`, script tools, session metadata) reuse the same notice, preview
and `FitJob` helpers, while `harnx-fs-tools` model `ls`/`find` and unblocked
completed `session_new`/`session_prompt` replies (sharing `response_prefix`
with settled async `session_send`/`session_wait` responses) bound serialized
JSON to 128 KiB via whole-row or prefix fitting
([post-attestation delivery budgets](#post-attestation-delivery-budgets),
[delegation fitting](delegation.md#shared-completed-response-fitting)); other
native results pass unchanged when within server storage/wire limits (broker
`max_payload` and journal KV row budget). See
[MCP bridge result limits](../../crates/harnx-mcp-bridge/README.md#result-limits-and-original-attachments) and
[oversized terminal tool replies](../nats/tool-results.md#oversized-terminal-tool-replies) for per-result caps, attachment paging,
and output-only terminal guard.

Invariants when changing or adopting `ResultLimits` and `FitJob`:

- **Enable `structured-preview`**: `harnx-toolset-server` gates `harnx-structure` behind the optional `structured-preview` Cargo feature. Without it, previews silently fall back to head/tail and `detected_mime` falls back to JSON-or-`text/plain`.
- **Preflight multi-part replacements**: `Normalization::replace_parts` (`crates/harnx-toolset-server/src/result_limits.rs`, `parts.rs`) checks every oversized part with `parts::may_replace` before uploading any attachment, so a fallback to `aggregate()` does not leave deterministic orphan attachments.
- **Top-level audience filtering**: `result_limits` uses `harnx_core::tool_audience::{is_user_only_block, without_user_only_blocks}` (shared with script-tool bounding and `trace_capture::redact`), filtering only top-level `content[]` blocks (`annotations.audience` has `user` without `assistant`, or any `user`-addressed `application/a2ui+json` resource). Oversized user-only parts fail `may_replace` and route to `aggregate()`, which strips top-level user-only blocks before previewing and retaining; small plain `user`-only text blocks beside an oversized visible part stay unchanged because `harnx_engine` still uses its separate `a2ui` checks.
- **Blocking parse boundary**: `FitJob::run` (`presentation.rs`) runs `fit()` via `tokio::task::spawn_blocking` because `harnx-structure` enforces a ~2 s parse budget (`PARSE_BUDGET`), 4 MiB input cap (`MAX_SOURCE_BYTES`), and 10,000-entry index cap (`MAX_ENTRIES`). The budget is wall-clock time, so `IndexCache` never keeps an index that ran out of it: the next read of the same source parses again. Don't run `overflow::preview` directly on an async worker thread.
- **Sanitized storage logs**: `result_limits/storage.rs` (and `harnx_runtime::retained_output::store_text`) omit the error chain when logging attachment write failures because the chain names the session-owned object key.

### MCP bridge request timeout policy

MCP tool listings have no timeout field, so harnx tool servers advertise their
per-tool request-timeout policy in tool `_meta` under
`harnx_toolset::TOOL_TIMEOUT_META_KEY` (`"timeout_secs"`): seconds, `0` = no elapsed
deadline (matching `ToolSpec.timeout_secs`). `harnx-mcp-bridge` copies that value into
`ToolSpec.timeout_secs` for its NATS registration, and
`harnx_toolset_server::run_toolset_main`'s MCP adapter writes it from native specs, so
bridged harnx toolsets inherit the same deadline policy as the native NATS route. Tools
that advertise nothing — including third-party MCP servers — keep the caller's default
request backstop (60 s in `harnx-runtime/src/nats_tool_provider.rs`), so bridging does not
disable deadlines globally. This is why `harnx-bash-tools --mcp-stdio` advertises
`timeout_secs: 0` for `spawn`/`wait`/`exec`: a nested spawn wait (`wait: {}`, 240 s
default) must return its first execution_id-bearing response instead of expiring at the
60 s backstop. Direct stdio clients that ignore unknown `_meta` keys are unaffected.
See `crates/harnx-mcp-bridge/README.md#request-timeout-policy`.

### MCP message patches and hardened jaq

Operator-supplied JSON patches on peer or untrusted data (`--spec-patch`,
`--tool-call-patch` and `--tool-result-patch` in `harnx-openapi-tools`, and `--tools-list-patch`/`--tool-call-patch`/`--tool-result-patch`
on `harnx-mcp-bridge` and `harnx-mcp-remote`) use `harnx-jaq-patch` (which has
no `harnx-*` dependencies), not `harnx_core::jaq`. `harnx_core::jaq` uses
`unwrap_valr` (which calls `std::process::exit` on `halt`), leaves host
builtins and `fromjson` unbounded, and quotes expressions and inputs in error text.

Invariants in `harnx-jaq-patch` and the servers that use it:

- **Depth and `serde_json` recursion**: `serde_json` caps parse recursion at 128
  by default. `val_to_json` (`crates/harnx-jaq-patch/src/run.rs`) enables
  `unbounded_depth` / `disable_recursion_limit()` so depth-128 outputs still
  convert; this is safe only because `bounded_val_to_json` measures `jaq_json::Val`
  depth iteratively via `val_depth` (`val_depth.rs`) first.
- **Iterative `Val` teardown and iterator drop order**: Deep `Val` trees overflow
  the stack on recursive `Drop`, so rejected or extra outputs are freed with
  `drop_flat`. In `single_output` (`run.rs`), drop the jaq output iterator
  *before* calling `drop_flat` on held outputs: `foreach` accumulators and comma
  branches keep aliases inside the iterator, so `Rc::try_unwrap` in `drop_flat`
  cannot free the tree until the iterator releases its references.
- **Bounded `fromjson`**: `jaq-json`'s `parse_many` resumes after a syntax error
  from wherever the lexer stopped (including inside what a depth pre-scan read
  as a string after an invalid escape). `crates/harnx-jaq-patch/src/fromjson.rs`
  stops on the first parse error (`values_until_error`) and emits static error
  text so the pre-scan cannot be bypassed and caught errors cannot echo input.
- **Typed `rmcp` boundary and credential ordering**: Patches serialize and
  deserialize harnx's typed `rmcp` structs at call sites rather than raw
  JSON-RPC frames. Credential protections — `redact_value`
  (`crates/harnx-mcp-remote/src/native/toolset/json_redaction.rs`, used by
  native and shared NATS modes) and proxy
  `safe_tool_error` (`crates/harnx-mcp-remote/src/server.rs`) — must run on
  the original upstream `CallToolResult` **before** `--tool-result-patch`. Native
  and shared NATS modes redact the serialized result, apply the result patch to
  that redacted value, then redact the patched result again
  (`patched_result` in `crates/harnx-mcp-remote/src/native/toolset/transport.rs`;
  shared mode's `SharedToolset::tool_result` in
  `crates/harnx-mcp-remote/src/shared_nats/toolset.rs` also replaces failed
  OAuth results before patching).
- **OpenAPI call patches**: `Dispatcher::prepare` calls `CallPatches::arguments`
  (`crates/harnx-openapi-tools/src/dispatch/call_patches.rs`) after the operation
  lookup, the base URL check, and the size, depth and value-count limits on raw
  arguments. It checks the final output's keys and name, then applies those
  limits again. Header-name canonicalization, schema validation and request
  encoding follow. Encoding enforces the path, query credential, header, `TRACE`
  and body rules, so patched arguments face the same ones; keep any new check on
  arguments after the patch. `prepare` does no I/O, which is why a failed
  patch can promise that nothing was sent, token requests included. Validation
  errors take `&'static str`, so they can't quote patched values.
- **OpenAPI result patches**: `response::finish` in
  `crates/harnx-openapi-tools/src/dispatch/response.rs` redacts the envelope,
  then calls `ResultPatch::apply` (`dispatch/patches.rs`), before the output
  policy sizes or stores anything. Unlike the MCP path, only a body the patch
  changed is redacted again. Redaction isn't idempotent (the replacement marker
  can itself contain a configured secret), so a second pass could corrupt an
  unchanged body, and scrubbing the whole envelope could turn `status` into a
  string. The transport future runs under `NoSubscriber`, which drops `tracing`
  events but not `log` records, so nothing in that scope may pass response data
  to `log`. `Dispatcher` warns about patch failures through `log`, and about no
  other error, because HTTP errors can quote the upstream body. The shared
  crate's size and depth messages include the measured value; `patches.rs`
  rewords them to give only the limit.
- **Sanitized failure logs**: Patch-failure warnings log only the sanitized
  error and configured server name (`MCP server '<name>'`,
  `API server '<name>'`, or `remote MCP proxy` in proxy mode), never the
  requested tool name. In the bridge and remote adapters that name is
  caller-chosen and unchecked (proxy metrics likewise record `"unknown"` for
  rejected calls). `harnx-openapi-tools` looks the operation up before patching,
  so its names are known ones, but it leaves them out too. See
  [Patching MCP Messages](../configuration/tool-servers.md#patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch)
  for user-facing limits and semantics.

## Tool Servers

Native toolset servers are named `harnx-<noun>-tools` (e.g. `harnx-fs-tools`, `harnx-bash-tools`, `harnx-time-tools`, `harnx-plans-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-attachment-tools`). They run `harnx_toolset_server::run_toolset_main(toolset)` and default to NATS mode. For Streamable HTTP MCP mode, pass `--mcp-http`; `--host` defaults to `0.0.0.0` and `--port` selects the listening port. Default HTTP ports are:

| Server | Port |
| --- | ---: |
| plans | 3000 |
| time | 3001 |
| bash | 3002 |
| fs | 3003 |
| grep | 3004 |
| exa | 3005 |
| fetch | 3006 |
| attachments | 3007 |
| github_pr | 3012 |

When launching behind `harnx-mcp-bridge` for stdio MCP compatibility, pass `--mcp-stdio` — without it, the server waits for NATS and the bridge handshake times out.

Toolsets that need the hosting NATS connection at construction time (like `harnx-fs-tools`' attachment resolver) use `run_toolset_main_with_factory` instead: the factory runs after transport selection and receives a clone of the hosting client in NATS mode, `None` in MCP stdio/HTTP modes. Handle `None` with a recoverable error from the affected tool, or, when the tools should also work over MCP, fall back to a `harnx_nats_common::lazy_connection::LazyNatsConnection` the way `harnx-plans-tools` and `harnx-attachment-tools` do: seeded with the hosting client in NATS mode, connecting from `HARNX_NATS_*` on the first call otherwise. Never connect per invocation: each connect loads the platform root certificates, which on macOS reads the keychain. Keep NATS clients out of the `Toolset` trait and invocation context. MCP HTTP servers that need request bodies above rmcp's 4 MiB default set `McpHttpOptions::max_request_body_bytes` via `run_toolset_main_with_factory_and_http_options`; only the fs sandbox transport (`--sandbox-transport`) raises it, and other servers keep the default.

Binaries with `-mcp-` in the name are genuine MCP infrastructure (`harnx-mcp-bridge`, `harnx-mcp-remote`, `harnx-mcp-server`) or test fixtures (`harnx-mock-mcp`), not native toolsets.

### Rolling out ranked search to Kubernetes sandboxes

The sandbox gateway advertises the `fs_grep` schema compiled into the gateway,
and the filesystem server in the pod executes the call. Older filesystem
servers silently ignore `mode: "ranked"` and interpret the query as a regex.
Upgrade the sandbox image and replace or drain older pods, including warm-pool
pods, before deploying a gateway that advertises the new mode.
See [sandbox MCP endpoints](../kubernetes-sandbox-tools.md#sandbox-mcp-endpoints).

### Worker-managed server lifetime

User-facing behavior of `linger` (values, defaults, crash and restart
semantics) is documented in
[Idle Lifetime](../configuration/tool-servers.md#idle-lifetime-linger). This
section covers only the implementation.

`ServerReconciler` (`crates/harnx-runtime/src/nats_worker/server_reconciler.rs`)
reference-counts managed servers by config name. When the last user is released
it records `idle_since`, and `sweep` stops the server once the idle time reaches
its linger. Each `Slot::Running` carries the linger `ToolServerConfig::idle_linger`
resolved when the entry was created;
`ToolServerLinger::Never` resolves to `None`, which `sweep` never expires.
`sweep` also skips a slot whose start is still in flight, so a short linger
can't stop a server before `SupervisorLauncher` has it. Worker shutdown drops
the reconciler and launcher, and the supervised child is `kill_on_drop`. The
reconciler uses `tokio::time::Instant`, so tests can pause and advance the clock
(`crates/harnx-runtime/tests/it/tool_reconciler.rs`).

`start_or_forget` removes the slot on error so the next activation retries
fresh (there is no background retry loop). If the claiming session's future is
dropped before `start_or_forget` returns (e.g., a reservation timeout or aborted
activation), the `started` watch sender drops while its value is still `false`.
`claim_or_wait` recovers via `start_abandoned` by replacing the channel and
returning `Claim::Start` while keeping joined users; without that, a
`linger: never` slot (or any slot with remaining users) would stay stranded
without a process. `start_abandoned` must check channel closure
(`has_changed().is_err()`) **before** reading the value (`!*borrow()`):
`start_or_forget` calls `send_replace(true)` and drops the sender outside the
`state` lock, so reading `false` first and closure second could mistake a
finished start for an abandoned one and launch the server twice.

### Frontend processes cannot enumerate tool-server tools

Tool servers register with the NATS broker, and only workers discover their
declarations: `refresh_nats_tool_declarations`
(`crates/harnx-runtime/src/tool_context.rs`) runs per worker turn
(`agent_loop.rs`) and is a no-op without `HARNX_NATS_URL`. A frontend CLI/TUI
process never populates `Config::nats_tool_declarations`, so
`tool_declarations_for_use_tools` there yields only builtins and synthetic
handoff tools — `bash_exec`, `fs_*`, and friends are invisible (#2628).

Consequences:

- Anything that lists, inspects, or calls a session's real tools must route
  through the worker via an operator tool command
  (`parse_operator_tool_command` in `crates/harnx-runtime/src/operator_tools.rs`;
  `.list tools`, `.info tools`, `.info tool`, `.call tool`). The worker handler
  does fresh broker discovery per command
  (`nats_worker/operator_tools.rs`).
- Offline rendering that can't reach the worker (`Config::expand_use_tools`,
  used by `harnx info agent` / `.info agent`) must keep `use_tools` selectors
  verbatim — filtering them against local declarations silently drops every
  tool-server tool.

### Observability wiring for new long-running server binaries

Long-running binaries that don't go through `harnx_toolset_server::run_toolset_main` (e.g. `harnx-serve`, `harnx-worker`, `harnx-a2a-server`, `harnx-mcp-bridge`) wire runtime observability by hand. `harnx-a2a-server` landed without healthz or HTTP route metrics (issue #2701). Toolset servers get runtime wiring steps 1–3 from `harnx_toolset_server::run_toolset_main`; documentation updates and packaging steps remain manual. For packaging, follow the [native toolset server checklist](#adding-a-new-native-toolset-server), including workspace membership, `.github/workflows/release.yaml` and `docker/harnx.Dockerfile`.

Wire runtime observability:

1. **CLI + init** — flatten `harnx_metrics::MetricsFlags` and `harnx_healthz::HealthzFlags` into the arg struct, then call `harnx_metrics::init` and `harnx_healthz::init` before anything slow (NATS connect, bootstrap). `MetricsFlags` has no env fallback; `HealthzFlags` honors `HARNX_HEALTHZ_ADDR`. Both `init`s are no-ops when the address is unset.
2. **Readiness lifecycle** — the healthz listener starts `503`. Call `readiness.ready()` only after bootstrap completes and the main listener binds; call `readiness.not_ready()` on SIGTERM/Ctrl-C *before* draining runners and in-flight connections, so load balancers stop sending traffic during drain.
3. **HTTP metrics** — for Axum servers, layer `harnx_metrics::http_metrics_middleware` on the outer router (as in `crates/harnx-a2a-server/src/routes.rs`), never inside per-request handlers, so route labels stay bounded templates rather than raw paths.
4. **Docs** — add the binary to the coverage lists in `docs/healthz.md` and `docs/metrics.md`.

#### Keeping payloads out of logs and traces

If a dependency traces payloads that must stay private, exclude its target from
both sinks:

- `LogSettings::exclude_targets` keeps it out of the log. Pass the settings to
  `harnx_core::logging::init_with` before you call the `harnx_toolset_server`
  runner or initialize telemetry. The first logger installed wins, and the runner
  installs a default one, so a later call has no effect.
- `McpHttpOptions::exclude_trace_targets` keeps it out of the OTLP export for a
  server started through the runner. A binary that sets up telemetry itself uses
  `TelemetryOptions::exclude_targets`.

`harnx-fs-tools --sandbox-transport` and `harnx-k8s-sandbox-tools` do this for
`rmcp`. See [Tracing](../tracing.md#tls-and-credential-protection) for why an
`EnvFilter` rule isn't enough.

### Adding a new native toolset server

The checklist below covers every integration point. Miss any and the release fails or the binary ships incomplete.

1. **New crate** — mirror `harnx-grep-tools` structure: `src/{lib,main,toolset,client,format}.rs`, `src/server/{mod,handler,model,params}.rs`. Implement `Toolset` (`name`, `default_mcp_http_port`, `tools`, `invoke`) and `ServerHandler` (rmcp) sharing the same handlers. `main.rs` calls `harnx_toolset_server::run_toolset_main`.

2. **Workspace Cargo.toml** — add to `[workspace] members`.

3. **release.yaml** — two spots: one release shard's `packages` list (choose the shard whose link time it best balances; see the comment above `shard:`), and the docker job's "Verify extracted binaries" `for` loop. The docker job downloads every Linux archive in the release, so it needs no per-binary pattern.

4. **docker/harnx.Dockerfile** — `COPY linux-${TARGETARCH}/<binary> /usr/local/bin/<binary>` line. The Dockerfile header lists the four release.yaml locations that must be kept in sync.

5. **Docs enumerating binaries** — `docs/healthz.md`, `docs/metrics.md`, `docs/environment-variables.md` enumerate tool servers in multiple places; all lists must be updated. [Tool server configuration](../configuration/tool-servers.md) has a sentence listing native toolset examples. Illustrative mentions (time-tools examples in [Kubernetes tool deployment](../deployment/tools.md), etc.) do not need updates.

6. **`.gitattributes`** — if the crate ships golden `.txt` fixtures, add `text eol=lf`.

7. **Changeset** — if the change touches `packages/coding/**` or `packages/pantheon/**`, the changeset front matter must also have unquoted `coding:`/`pantheon:` keys (separate knope packages with their own CHANGELOGs).

8. **MCP HTTP port** — use the next free port in the sequence (e.g., 3006 after exa's 3005).

9. **CI.yaml** — no per-crate edit needed; CI builds every workspace bin and selects tests with `cargo xtask affected`. If another crate's tests launch the new binary, add a `[[test-edge]]` for it to `.config/affected.toml`.

10. **`harnx validate`** — `run_toolset_main` gives the binary `--list-tools [--format json]`, which the config check runs to learn its tool names. A strict front parser must accept `--list-tools` and `--format VALUE`/`--format=VALUE`, as it does `--mcp-stdio`. Add the binary and its default toolset name to `KNOWN_TOOLSET_NAMES` (`crates/harnx-runtime/src/config_check/tool_listing.rs`). Without the entry, a failed listing of the new server leaves every unmatched tool name in the config a warning instead of an `unknown-tool` error. `known_binaries_register_their_default_names` checks only the binaries already in the table.


### Static `ToolKind` declarations

Native toolsets declare their tool categorization (`Read`, `Edit`, `Search`, `Execute`, `Fetch`, etc.) statically at registration time. This kind flows through to `ToolEvent::Started` for UI presentation and is **not an authorization boundary**.

**How it works:**

1. `ToolSpec::with_kind(ToolProgressKind::Read)` stores kind in `meta["harnx:kind"]`
2. `nats_tool_provider.rs:registered_tool()` extracts `spec.kind()` and sets `ToolDeclaration.kind`
3. `ToolEvent::Started` resolves `decl.kind.unwrap_or(ToolKind::Other)` in `harnx-runtime/src/tool.rs:521` and `nats_session.rs:2044`

**When adding a native toolset:**

- Call `spec.with_kind(ToolProgressKind::<variant>)` on every tool spec
- Choose kind by tool semantics:
  - `Read` — read-only data access (fs: `read`, `ls`; plans: `get_plan`, `get_task`, `get_note`, plus `list_*` tools; k8s-sandbox: `status`; subagent: `session_load`, `session_wait`)
  - `Edit` — file/content mutation (fs: `write`, `edit`, `insert`, `re_replace`, `rollback_file`; plans: `add_plan`, `update_plan`, `add_task`, `update_task`, `add_note`, `update_note`)
  - `Delete` — destructive removal (plans: `delete_plan`, `delete_task`, `delete_note`; k8s-sandbox: `release`; subagent: `session_cancel`)
  - `Search` — content or path search (grep, fs: `grep`, `find`; exa: `web_search_exa`)
  - `Execute` — shell/command execution (all bash tools; k8s-sandbox: `connect`; subagent: `session_prompt`, `session_send`)
  - `Fetch` — HTTP fetch (fetch tools; exa: `web_fetch_exa`)
  - `Think` — model reasoning
  - `SwitchMode` — mode changes
  - `Other` — uncategorized (time tools; subagent: `session_new`)
- Add a test asserting expected kinds (see `harnx-fs-tools/src/toolset.rs:all_fs_tools_declare_correct_kind`)

In `harnx-fs-tools`, adding a tool also requires updating `spec()` and
`progress_patch()` (`crates/harnx-fs-tools/src/toolset.rs`),
`FsServer::progress_location_for_args()`
(`crates/harnx-fs-tools/src/server/handlers.rs`), and (if the target path
uses an argument other than `path` or `repo_path`) `location_args()`
(`crates/harnx-fs-tools/src/server/sandbox_transport.rs`). Each falls through
silently to `None` or an empty map. Because `FsServer::observation_for_args()`
calls `progress_location_for_args()`, omitting a tool there drops both progress
locations and `dev.harnx.execution_context` observations.
`all_fs_tools_declare_correct_kind` checks only `builtin_tool_specs()`, so
tools appended in `FsToolset::tools()` need their own test asserting kind,
progress, and observation (see `nats_create_attachment_reports_edit_progress_and_file_repository`
in `crates/harnx-fs-tools/src/server/tests/create_attachment.rs` and
`read_bytes_reports_read_progress_and_the_file_repository` in
`crates/harnx-fs-tools/src/server/tests/read_bytes.rs`).

**Non-goal:** Kind is presentation-only. Access control, rate limiting, or policy gating must not rely on `ToolKind` — a malicious MCP server can return any kind it wants.

### Coalescing repeated calls (`harnx:coalesce`)

A tool that agents call several times in a row on the same target (a polling
`wait`, a status check) can ask clients to fold consecutive calls into one row
that shows the latest call plus a `×N` count. The tool declares which arguments
identify "the same" call in `ToolSpec.meta["harnx:coalesce"]`:

```json
{"key_args": ["session_id", "prompt_id"], "group": "optional-name"}
```

- `key_args` (required): top-level argument names, in order. Two calls fold
  only if every listed argument has an equal JSON value (object key order
  doesn't matter). A call where a listed argument is absent or `null` never
  folds. An empty list folds every consecutive call of the tool. Names starting
  with `__harnx_` are reserved for runtime-injected arguments and rejected.
- `group` (optional): replaces the tool name in the key, so different tools
  that use the same group can share runs. By default the key includes the full
  registered tool name, so `metis_session_wait` and `oracle_session_wait` never
  fold together.

Rust toolsets set it with the builder, next to `with_kind`:

```rust
spec.with_coalesce(CoalesceRule::new(["execution_id"]))
```

A third-party MCP server sets the same object under `_meta["harnx:coalesce"]`
in its `tools/list` response; `harnx-mcp-bridge` copies `_meta` into
`ToolSpec.meta` unchanged.

`nats_tool_provider.rs:registered_tool()` decodes the value into
`ToolDeclaration.coalesce`. A malformed rule (not an object, `key_args` missing
or not an array of strings, blank or reserved names, a blank or non-string
`group`, unknown fields) logs a warning that names neither the value nor an
unknown field, and the tool simply doesn't coalesce;
registration still succeeds. The rule is runtime metadata and is never sent to
the model.

The runtime turns the rule and a call's parsed arguments into an opaque key with
`harnx_core::coalesce::coalesce_key` (a fixed-length digest; clients only
compare keys for equality). `harnx_core::coalesce::fold_runs` implements the
shared grouping rule that decides which consecutive rows form a run: result and
sub-agent rows bind to their call by ID and never split a run, reasoning rows
don't split it, and any other visible row (assistant text, user message,
runtime note, or a call with a different, missing or empty `""` key; keys
compare exact and untrimmed) does.

The key is computed once, when the call's `ToolEvent::Started` is emitted, and
saved on its `ToolResult`/`ToolOutput`; replay and history only read the saved
key. A result written without a live Started in the same process stays
unkeyed, so the run splits there after a reload: journal replies saved by
wind-up (`nats_worker/wind_up.rs:tool_output_from_reply`), deadline recovery
from the invocation journal, and orphan repair that replays a journaled reply
(`agent_loop/tool_recovery.rs`). The journal's `RecordedInvocation` holds no
key, and computing one there from the current declarations could disagree
with what the call's Started carried. Orphan reruns do start the call again,
so they keep the key their new Started carried. Any new `ToolResult` →
`ToolOutput` conversion must use `ToolOutput::from` (`harnx_core::session`) so
`coalesce_key` isn't dropped, with a key-preservation test for every copy or
recovery path.

### SSRF / private-IP protection for URL-fetching tool servers

When a tool fetches attacker-influenced URLs, block connections to private, loopback, link-local, and other special-purpose IP addresses. The pattern in `harnx-fetch-tools/src/net.rs` covers the pitfalls:

1. **Resolver + literal check required** — `reqwest::dns::Resolve` is NOT called for IP-literal URLs (`http://127.0.0.1`, `http://2130706433`, `http://[::ffff:127.0.0.1]`). You need BOTH a guarded resolver (for DNS answers) AND a `check_url` that classifies literal hosts, applied to the initial URL and every redirect hop.

2. **Reject whole mixed answer** — the resolver must collect ALL addresses, then reject if ANY is disallowed (prevents DNS-rebinding split A/AAAA bypass). Return only vetted addresses. Empty answer = explicit error.

3. **Redirects** — `reqwest::redirect::Policy::custom` does NOT inherit the default limit. Wrap `Policy::limited(10)` and re-run `check_url` on each hop; block with `attempt.error(..)` (not `stop()` — stop returns the redirect as success).

4. **Proxy** — protected client must call `.no_proxy()`; reject `proxy` tool arg while protection is on (a proxy resolves the target itself, bypassing the guarded resolver).

5. **IP classification** — normalize IPv4-mapped IPv6 (`to_ipv4_mapped`) before classifying. `std::net::IpAddr::is_global` is unstable; use `ipnet` CIDR ranges instead. Block the full IANA special-purpose set (0/8, 10/8, 127/8, 169.254/16, 172.16/12, 192.168/16, 100.64/10, 192.0.0/24, 192.0.2/24, 198.18/15, 224/4, 240/4, broadcast; IPv6: ::/128, ::1/128, fc00::/7, fe80::/10, ff00::/8, plus documentation/benchmark ranges). `harnx-fetch-tools/src/net.rs` encodes the tables in `ipv4_blocked_ranges()` and `ipv6_blocked_ranges()`.

6. **Testing** — assert no connection is attempted to blocked addresses (bind a listener, assert it never accepts). Redirect tests must drive live HTTP through the production policy, not just call `check_url` on strings.

Reference implementation: `crates/harnx-fetch-tools/src/net.rs` (`GuardedResolver`, `check_url`, `redirect_policy`, IP tables) and `src/client.rs` (`FetchClient`).

### Tool result templates and undefined behavior

Tool display templates are rendered by `make_template_env()` in
`crates/harnx-core/src/tool.rs`, which MUST use `UndefinedBehavior::Chainable`
(not `Lenient`). MiniJinja's `Lenient` mode tolerates printing an undefined
value, but it still raises "undefined value" when accessing an attribute or
index of an undefined intermediate — `default()` filters cannot rescue this.

The canonical result template `{{ result.content[0].text | default('') }}`
walks into `result.content`, which is absent on recoverable-error results
(`{"is_error": true, "error": ...}` — no `content` field). Under `Lenient`,
indexing into undefined raises before `default('')` applies (#1537).

When writing result templates:
- be null-safe for the error-result shape (`result.content` may be absent)
- `| default(...)` only works because Chainable makes missing intermediate
  paths evaluate to undefined; syntax errors and unknown filters still error
- `args.x is not none` is true when `x` is missing, because undefined is not
  `none`, so a guard written that way prints its label with an empty value
  for an argument the model left out. Test what the value must be instead
  (`is number`, `is string`), or check truthiness when `0` and `""` don't
  need showing. The script `bash` call template
  (`crates/harnx-runtime/src/config/bash_declaration.rs`) does this.

### Tool display template sources and validation

Compile-only validation uses `harnx_core::tool::validate_tool_template`
(`crates/harnx-core/src/tool.rs`), which compiles with `make_template_env()`
so undefined variables pass under `UndefinedBehavior::Chainable`. Load-time
handling differs by source:

- **Script tools** (`crates/harnx-core/src/script_tool.rs` `parse_definition`
  → `script_tool_declaration` in
  `crates/harnx-runtime/src/config/script_tools/view.rs`): config is
  operator-owned, so non-string or uncompilable `call_template` /
  `result_template` values hard-fail config loading and `harnx validate`
  (`script tool '<name>': <key>: ...`).
- **OpenAPI tools** (`crates/harnx-openapi-tools/src/normalize/templates.rs` →
  `Catalog::tool_specs`): reads operation-level `x-harnx-call-template` /
  `x-harnx-result-template` from `site.operation` after `--spec-patch`
  (`SchemaCompactor` strips `x-*` only from schemas, not operation objects).
  Non-string or uncompilable keys are dropped independently without dropping
  the operation or a valid sibling key, and recorded in
  `NormalizeDiagnostics::template` → `CatalogDiagnostics`
  (`crates/harnx-openapi-tools/src/cli/diagnostics.rs`). Never `log::warn!` from
  normalization or include MiniJinja error text (which can quote template
  fragments): unpatched diagnostics name only the tool and key, and
  `--spec-patch` collapses `CatalogDiagnostics` to counts because patches may
  contain secrets.
- **MCP `_meta` / NATS tools**
  (`crates/harnx-runtime/src/nats_tool_provider.rs` `registered_tool`):
  `ToolSpec.meta` `"call_template"` / `"result_template"` strings are not
  compiled at load or registration time; non-string values are ignored, and
  compile or render errors warn and fall back to raw at render time
  (`render_call` / `render_result` in `crates/harnx-runtime/src/tool.rs`).

### Native toolset error mapping

Native `Toolset` implementations' `map_result` must map **all** `ErrorData` from handlers (both
`internal_error` and `invalid_params`) to `ToolInvokeError::Recoverable`. Reserve `Fatal` for:

- result-serialization failure in the `Ok` branch (`serde_json::to_value`)
- true transport/lifecycle death (e.g. MCP bridge `TransportClosed`)

**Why:** `Fatal` aborts the agent turn; `Recoverable` surfaces as `{"is_error": true, ...}` so the
session continues and the agent can retry. The canonical pattern is
`crates/harnx-fs-tools/src/toolset.rs:59-66`. When adding a native toolset, do not special-case
`ErrorCode::INTERNAL_ERROR` to `Fatal`.

### Post-attestation delivery budgets

Native tool handlers run before `harnx-toolset-server` dispatch strips
client-supplied provenance and writes attested `ExecutionContextObservation`
metadata under `_meta["dev.harnx.execution_context"]`
(`crates/harnx-toolset-server/src/tool_observation.rs`). If a handler enforces a
strict serialized result cap (such as `on_overflow: "error"`), measuring the
handler's local `CallToolResult` alone can underestimate the delivered JSON
envelope once provenance is attached.

Use `harnx_toolset_server::delivery_budget::defer(&mut result, max_bytes, failure)`
to hand off the final byte check to dispatch (`finalize_execution_context_value`
in `crates/harnx-toolset-server/src/tool_observation.rs`). Dispatch removes the
private `harnx:delivery_budget` marker before measuring the final JSON bytes, and
replaces the result with the prebuilt `isError: true` `failure` (restoring outer
`_meta` when present) if the envelope exceeds `max_bytes`. Direct in-process
callers without `InvocationContext` do not run dispatch finalization, so
handlers only defer when invocation context is present (see
`crates/harnx-bash-tools/src/server/strict_output.rs`). This application check
remains separate from NATS broker `max_payload` and journal limits.

Model filesystem listings use a separate, narrow completion hook in
`listing_presentation.rs`: a one-use in-process callback registered in a scoped
slot, not a wire marker. Filesystem code owns collected row cuts and omission
facts; dispatch supplies the final attested envelope and accepts content-only
replacement. Shared MCP accounts for legacy-peer discriminator stripping before
fitting. Native NATS scopes the slot inside the server-owned handler task,
selects content and final discovery progress before the existing first-winner
journal CAS, and publishes that winner's final progress afterward. Cache/replay
uses committed bytes without invoking the callback or restamping provenance.
Raw journal completion and non-listing tools retain their existing paths.

Valid required metadata plus the smallest truthful listing notice can exceed
131,072 bytes. That exceptional case returns a fixed, bounded delivery-level
failure outside `CallToolResult`: outer MCP `ErrorData`, or recoverable native
`ToolReply.result` error. Do not drop valid observation/provenance, forge an empty
success, or wrap that failure back into an over-budget domain result. Callback
state and row cuts must never enter metadata, the journal or attachments. The
existing broker/row fallback can still retain raw pre-attestation output, with
the same chosen final-progress snapshot.

### Partial results

A tool that has produced something worth keeping before it can fail, such as a
remote job id or the child session a sub-agent call started, records it with
`ToolInvocationContext::record_partial_result(value)`
(`harnx-toolset/src/partial_result.rs`). The value is at most
`PARTIAL_RESULT_MAX_BYTES` (4 KiB) of JSON. The latest value wins until the
call's reply is journaled, after which it is frozen. The NATS tool server keeps
it on the call's invocation journal row (`RecordedInvocation.partial_result`),
so it survives a worker restart. MCP transports hand the tool no store, and
recording is then a no-op.

When the call does not succeed, the runtime adds the value under
`partial_result` (`harnx-core/src/partial_result.rs`) to the output it writes:

- the engine's `{"is_error": true, ...}` for a recoverable error, including the
  transport failures and timeouts `NatsToolProvider` attaches it to;
- wind-up placeholders, and journaled failures that wind-up picks up;
- failed replays.

A successful call returns only its own result. A tool that wants the model to
see the same information on success puts it in that result itself.

Recording and reading are both best-effort. `NatsToolProvider` skips its read
of the row while NATS is disconnected and gives up after 5 s, so an unreadable
row costs the output its partial result, never the call its error.
`record_partial_result` returns a `Result` and the tool decides what a failure
means; the sub-agent call logs it and carries on.

Sub-agent calls record `{"session_id", "sub_agent"}` as soon as the child
session is bound. That is how the parent model learns the child's id when the
call fails, so nothing writes `SubAgentStarted` to the parent's transcript;
readers keep handling the entries old transcripts hold.

### MCP ServerHandler::call_tool error mapping

MCP server implementations (`ServerHandler::call_tool`) must return recoverable failures as
`Ok(CallToolResult::error(vec![ContentBlock::text(msg)]))` (`is_error: Some(true)`). This applies to:

- argument deserialization errors (`parse_arguments`) and input validation failures
- domain execution failures (missing resources, file I/O errors, failed text replacements, rate limits)

Reserve `Err(ErrorData)` exclusively for:

- unknown tool names (`ErrorData::invalid_params("unknown tool: ...")`)
- malformed envelopes rejected before handler execution
- broken transport, lifecycle, or session state

Do not return `method_not_found` (-32601) for unknown tool names in `tools/call`. That code is
reserved for unknown JSON-RPC methods. Unknown tool requests must return `invalid_params` (-32602).

Per SEP-1303 and the MCP specification, client agents use `is_error: true` results to see error text
and self-correct. Returning JSON-RPC error frames for domain or argument errors causes client SDKs to
abort the session.

### Crate layering for NATS tool servers

Tool servers that need NATS object/KV storage must depend on `harnx-blob-store`,
which provides media put/get, plans KV, activity touch, and owner-scoped deletion.
This crate is intentionally isolated from `harnx-runtime` and `harnx-toolset-server`
to keep tool servers lightweight and avoid pulling in the full execution stack.

Verify layering with: `cargo tree -p harnx-blob-store` (must show no
`harnx-runtime` or `harnx-toolset-server`). Add new storage operations to
`harnx-blob-store` rather than duplicating NATS access in tool servers.

Caller session identity reaches native NATS toolsets via
`ToolInvocationContext.invoking_session: Option<SessionRef>`. The `SessionRef`
carries `agent: Option<String>` and `session_id: String` (6-char local id).
`harnx-toolset::SessionRef` and `harnx-core::cid_url::SessionRef` are duplicate
definitions to avoid circular dependencies; convert between them manually.
See `crates/harnx-toolset-server/src/invocation.rs` for construction.

### Shared registration shutdown policy

Tool servers shared by multiple replicas use `RegistrationShutdown::Expire`
(default) so a terminating replica cannot delete a key that survivors still need.
Hook servers unconditionally retain registrations on shutdown—no policy API exists.
The NATS KV bucket TTL (90s, refreshed every 30s) handles cleanup in both cases.

For tool servers, `DeleteIfCurrent` is preserved for backward compatibility but is
unsafe for shared keys: CAS on the revision only prevents deleting a newer replacement's
key; it cannot prove exclusive ownership when replicas share the same instance ID.
A departing replica holding the latest revision will delete the key, leaving survivors
undiscoverable until their next refresh (up to 30s). Only use `DeleteIfCurrent` for
singletons that are guaranteed never to share their registration identity.

User-scoped (`…{identity}.u.{user}`) and ownerless-only (`…{identity}.anon`)
registrations — the per-principal additions credentialed tool servers publish
(`harnx_toolset_server::RegistrationHandle`) — follow a stricter rule than either
policy: no blind puts and no unconditional deletes. Every refresh is a CAS on the
KV revision the writer last read, and every delete additionally checks the stored
`connection_id` (`ConditionalDelete::ConnectionMismatch` leaves a newer connection's
registration alone), so a stale instance can keep a removed principal's registration
alive for at most one refresh interval and can never clobber or recreate a newer
connection's. See `crates/harnx-toolset-server/src/registration_handle.rs` and
`docs/tool-credentials.md`.

### `harnx-mcp-remote` modes and secrecy invariants

`crates/harnx-mcp-remote` runs in one of three modes (`src/main.rs`):

- **Native NATS mode** (`--credentials-key-file`): per-user encrypted credentials and connect pages (`src/native/`); rejects `--oauth-token-url` before logging because native startup logs the raw URL.
- **Stdio proxy** (`--mcp-stdio`): lazy upstream connect (`src/server/connect.rs`), reconnect on the next request after a lost session (`src/server/upstream_session.rs`), no `--name` or NATS. The first connect has no deadline; a request waits at most `RECONNECT_TIMEOUT` (10 s, counted from its arrival) for a reconnect, and one whose time ran out while it was queued doesn't start a handshake.
- **Shared NATS mode** (default when neither flag is set): one process-wide upstream credential registered directly on NATS (`src/shared_nats.rs`).

Stdio and shared modes share logging and telemetry initialization (`init_logging_and_telemetry` / `log_startup` in `src/main.rs`), and shared mode reuses stdio's credential validation and OAuth client construction (`transport::build_shared_upstream`) so credential policy and secrecy rules apply across both.

**Shared-mode invariants:**

- **Startup order and budget** — `shared_nats::run` first compiles
  `MessagePatches::from_flags`; an invalid patch fails before credential
  preflight, NATS or upstream access. It then validates in order:
  `build_shared_upstream` (credential preflight, no network) → `--enable-tool`
  globs → `--name` (`MISSING_NAME_MESSAGE`) → `HARNX_SERVER_SCOPE`
  (`StandaloneMode::McpStdio`, hinting `--mcp-stdio`) →
  `NatsEndpoint::from_env()` → NATS connect → upstream connect, tool listing,
  and registration. Config-rejection tests rely on credential preflight failing
  before scope or NATS is checked; those checks (through `from_env()`) still
  exit non-zero. The NATS connect and the upstream startup are each retried by
  `shared_nats::retry::retry_with_backoff` (1 s doubling to a 60 s cap, no
  attempt limit, no jitter, no flags or env knobs), so an unavailable NATS or
  upstream never exits the process (#3704). The shutdown token is created
  before the first connect and both the attempt and the backoff sleep race it
  in a `biased` select, so SIGTERM/SIGINT exits 0 promptly;
  `retry_with_backoff` also returns without logging when a failed attempt
  finishes after the signal, and `load_catalog` checks `is_cancelled()` once
  more after the catalog arrives, so nothing registers after a signal. Each
  NATS attempt is one `NatsEndpoint::connect`, which has its own 15 s
  `RECOVERY_TIMEOUT` retry window for I/O, DNS and timeout errors, so the
  first NATS warning comes about 15 s in. `SharedUpstream::startup` bounds
  each upstream attempt: individual connects at 8 s (`CONNECT_TIMEOUT`) and
  connect-and-list at 10 s (`STARTUP_BUDGET`). `startup_catalog` calls
  `open()` directly rather than going through `lease()`, and installs the
  session in the `SessionSlot` only after the listing succeeds; a failed
  attempt drops its connection, so a retrying startup never logs as a lost
  serving session. NATS retry warnings go through `nats_retry_warning`, which
  prints only a fixed label and never the error chain (it may carry the URL
  or credentials): the `async_nats::ConnectErrorKind` display (`IO error`,
  `authorization violation`, ...), `recovery deadline exceeded` when the
  15 s window ran out, or `other` for anything else, including local
  `connect_options()` errors such as an unreadable TLS file. Upstream
  warnings reuse the redacted startup diagnostic. Under the worker, the
  retry only helps within `ToolServerSupervisor`'s 15 s
  `TOOL_STARTUP_TIMEOUT`
  (`crates/harnx-runtime/src/nats_worker/tool_supervisor.rs`):
  `SupervisorLauncher::start` (`server_reconciler/supervisor_launcher.rs`)
  fails the launch when the child hasn't registered by then, dropping the
  supervisor kills the child, and the reconciler starts it again only on a
  later activation. Standalone deployments (Kubernetes, systemd) get the
  full unbounded retry.
- **No replay on session loss** — `no_replay_config` sets `reinit_on_expired_session = false` for shared and stdio modes (`src/transport.rs`). A call that hits HTTP 404 or transport closure may already have executed upstream, so `SharedToolset::call` detects session loss before flattening errors, invalidates the generation-tagged `SessionSlot` (`SharedUpstream::invalidate`), and fails with `SESSION_LOST_MESSAGE` without replaying. `RemoteProxyServer::request_error` does the same for every stdio request, except that the client gets the ordinary mapped error instead of `SESSION_LOST_MESSAGE`: it drops the `UpstreamSession` the request ran on, by identity, so a late failure on an old session can't drop its replacement. Both classify failures in `src/session_loss.rs`: a closed or cut-off transport, a 404 to a session-bound POST, and the JSON-RPC error rmcp builds when resuming a response stream hits that 404. Stdio matches that JSON-RPC error exactly (code, message `Session expired (HTTP 404)`, no data), so similar upstream wording keeps the connection. The match is on shape, not origin: an upstream that sends the identical error costs one reconnect.
- **Single-flight in-process reconnect** — `tool_supervisor.rs` (`spawn_child_monitor`) removes crashed children and their registrations without respawning them, so shared mode must stay alive and reconnect on the next call. `SharedUpstream::lease` holds `Mutex<SessionSlot>` across `open()` and propagates a failed attempt's `ConnectError` to all callers queued during that attempt (`finished_attempts` + `last_failure`) rather than serializing repeated 8 s connects.

**Secrecy parity in client-credentials mode (`--oauth-token-url`) and static modes:**

- **Client-credentials failure surfaces** — `SharedToolset` (`src/shared_nats/toolset.rs`) must match `RemoteProxyServer` (`src/server.rs`):
  - Replace failed `CallToolResult`s (`is_error == Some(true)`) with a fresh `safe_tool_error()`, discarding upstream `content`, `structuredContent`, and `_meta` rather than redacting them in place.
  - Map transport and initialize failures through `oauth_proxy_error` / `oauth_connect_detail`, allowlisting only positively identified `SafeHttpError` and static `StreamableHttpError` variants (excluding `ReinitializationFailed`, `UnexpectedServerResponse`, upstream headers, and decoded JSON-RPC errors).
  - Withhold MRTR `input_required` prompts (both convertible challenges and `UnusableInputRequest`) with `WITHHELD_INPUT_REQUEST`, and pass `mrtr_capable = false` in `startup_catalog` so tools are not stamped `harnx:input_required`.
  - Keep stderr filtered to `harnx`, exclude `rmcp`, `reqwest`, `hyper`, and `hyper_util` from OTLP, and emit only static startup logs/spans (`client_credentials_proxy_started`) without configured URLs.
- **Static credential redaction** — `StaticHeaderAuth` (`src/native/upstream_auth.rs`) marks `--bearer-token` and all `--header` values sensitive, fails startup with static `INVALID_BEARER_MESSAGE` if a bearer value is not a valid HTTP header (never dropping it silently), and redacts raw tokens, `Bearer <token>`, UTF-8 header values, and space- or tab-separated `scheme token` forms from upstream errors and serialized results. `redact_value` rewrites every string value but only the object keys of provider-controlled maps (`structuredContent` and `_meta`, at any depth): rewriting a protocol key such as `audience` or `isError` would change what the result means, since a short `--header` value can be a substring of one. A redacted key that collides with another key gets a `#N` suffix, and a candidate that would itself spell a credential is skipped; the entry is dropped after 64 rejected candidates.
- **Forwarded challenges** — In shared mode (outside client credentials) and native mode, `src/challenge.rs` redacts a forwarded MRTR challenge's message, summary and A2UI display strings (`text`, `label`, `placeholder`, `message`, `description`, `userMessage`). A credential in a `url` challenge's link (checked literally and through up to `URL_DECODE_ROUNDS` = 3 rounds of percent-decoding and of form decoding, `+` as space then percent-decoding; a link that would still decode differently after that is withheld), anywhere else in a surface (component ids and kinds, binding paths, option values, property names), or anywhere in data sent back to the upstream (`createSurface.dataModel`, an action event's `context`, even under a `label` or `text` key) withholds the challenge with a recoverable error, since rewriting it would break the link or form or change the submitted answer. `key` and `request_state` are forwarded unchanged because the upstream reads them back on the rerun, so they reach the caller (in shared mode, every NATS caller) and the journal unredacted; upstreams should keep them opaque.
- **Plain stdio connect errors** — `src/server/connect_errors.rs` renders a failed `--mcp-stdio` connect for the client and the log when `--oauth-token-url` isn't set. Handshake errors: reqwest's URL is replaced by the underlying cause, then one longest-match pass redacts echoes of the bearer, `--header` values and the userinfo and query of `--url`. That pass skips usernames and query parts under 4 bytes (`MIN_SECRET_BYTES`), and `SecretRedactor` adds base64 spellings only from 8 bytes. Build errors: a parseable `--url` loses its userinfo, query and fragment but keeps its path; an unparseable one is hidden only if it contains `?` or `@`; a `--header` without a colon is quoted as given. Neither covers rmcp's own log lines, which the default `harnx` filter drops. Errors from requests on an open connection pass through unredacted (`upstream_errors::proxy_error`).
- **Redirects and startup log** — Every upstream client uses `Policy::none()`, in all modes: reqwest strips only standard sensitive headers on a cross-origin redirect, so following one would send `--header` values, and the body of a 307 or 308, to the new host. `src/transport/redirect_tests.rs` covers the plain clients of shared mode and `--mcp-stdio`. Those two modes log only the `--url` origin at startup (`log_origin` in `src/main.rs`); native mode logs the configured URL and client-credentials mode logs none.

See [Writing and debugging tests](testing.md) for `tests/it/` `#[cfg(unix)]` gating and `server/discover` mock requirements.
