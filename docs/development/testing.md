# Writing and debugging tests

[Documentation](../README.md) · [Contributor guide](README.md)

Add integration tests, broker fixtures, and capability probes.

### Integration test layout

Each crate's integration tests build as one binary, `tests/it/main.rs`, with
every test file a module of it. Add a new file under `tests/it/` and declare
it there; shared helpers such as `common` are declared once in `main.rs` and
reached with `use crate::common;`. A new top-level `tests/foo.rs` still works,
but Cargo builds it as a separate binary that links the whole dependency graph
again, and linking 128 of those was most of a Windows CI build.

Test names carry the module, e.g. `tmux_e2e::retry_all_fail_shows_warnings_in_tui`,
so select tests with `test(/^tmux_e2e::/)` rather than `binary(tmux_e2e)`;
every integration binary is now named `it`. insta snapshots for these tests
live in `tests/it/snapshots/` with an `it__` prefix. A test that reruns its own
binary with `--exact <name>` needs that full name, and should check the run
reports `1 passed`: a name that matches nothing runs no test and still exits
0, which left `llama_server_mock`'s parent-death test passing without its
helper for as long as the helper's name lacked the module.

When interpolating host `Path` or `TempDir` values into BashKit scripts in
tests, quote them with `shell_words::quote` (see `bash_script_mode.rs` and
`nats_worker/image_attachments/native/script_mode.rs`): Windows temp paths
contain backslashes that BashKit otherwise parses as escapes, and temp
directories can contain spaces.

If an integration module depends on `#[cfg(unix)]` helpers or Unix-only commands
(such as `kill -s TERM` or `client_credentials::telemetry` in
`crates/harnx-mcp-remote/tests/it/main.rs`), gate its `mod` declaration with
`#[cfg(unix)]` too. `.github/workflows/ci-rust.yaml` builds `cargo nextest archive
--workspace` on Windows, so an ungated module that imports a Unix-only helper
breaks Windows CI compilation even when the tests would not run there. (For
inline `#[cfg(test)]` modules, keep `#[cfg(test)]` and `#[cfg(unix)]` as
separate attributes rather than `#[cfg(all(test, unix))]`; see [Code quality
gate](quality.md).)

Subprocess tests that run on Windows (`.config/ci-platform.filter`) and isolate
the child with `Command::env_clear()` must restore inherited `SystemRoot` under
`#[cfg(windows)]` when the child opens sockets: `env_clear()` passes an
explicit environment block to `CreateProcessW`, and Winsock requires
`%SystemRoot%` to load providers (`WSAEPROVIDERFAILEDINIT`). Keep ambient app,
proxy, and telemetry variables cleared, and preserve `SystemRoot` via
`std::env::var_os("SystemRoot")` or case-insensitive key matching on
`std::env::vars_os()`. Precedents:
`crates/harnx-mcp-remote/tests/it/native_observability_nats.rs` (`SystemRoot`)
and `crates/harnx-serve/tests/it/access_agents.rs` (`FIXTURE_ENV_KEYS`).

Real-filesystem fixtures that run on Windows must use Windows-portable
filenames (never literal `\`, `"`, or other reserved characters on disk; keep
escaped-name tests as pure selector/unit cases or match serialized byte width
with portable UTF-8 names as in
`crates/harnx-fs-tools/tests/it/nats_fs/listing_budget.rs`). On Windows,
`harnx-fs-tools` model `find` searches without the `\\?\` verbatim prefix via
`without_verbatim_prefix`, so `collect_found_paths` fails to `strip_prefix` a
canonical `TempDir` search root and returns plain absolute paths (`C:\...` or
`\\host\share\...`). Tests comparing model `find` output against temp fixture
names must strip `\\?\UNC\` or `\\?\` from the canonical root and check
`Path::strip_prefix(&plain_root)` rather than assuming bare relative rows or
falling back to suffix matching (`listing_budget/mcp.rs`).

### Bridged tool servers in tests

Integration tests that need `bash_exec` register a bash tool server via `harnx-mcp-bridge`:

```yaml
command: harnx-mcp-bridge
args:
  - --name
  - bash
  - --
  - harnx-bash-tools
  - --mcp-stdio
  - --no-sandbox
  - --allow-read
  - <working_dir>
```

Use `--no-sandbox` when the test scope is bash behavior, not sandbox isolation. Hosts that block unprivileged user namespaces (some containers) fail `harnx-sandbox-exec` with exit 127 before the command runs. Precedent: `proxy_auth_hook_injects_env_vars_into_bash_exec` in `crates/harnx/tests/it/tmux_e2e.rs`; `write_with_wait_tool` in `crates/harnx/src/test_utils/interrupt.rs` bridges the time server the same way.

Such a test says nothing about what `harnx-sandbox-exec` does to a result, and the shipped bash servers run every command through it. The tool sees the wrapper's exit code, not the command's status: the wrapper reported a command killed by a signal as exit 1 while every `--no-sandbox` test saw the signal. A change to how the bash tools read a command's status needs a check of the wrapper too (`exit_code` in `crates/harnx-sandbox-common/src/bin/sandbox_exec.rs` has unit tests that need no namespaces).

### Test skips must probe capability, not timeout

A test that skips on timeout hides real failures. Guard skips with an explicit capability probe (checking `tmux -V`, verifying a sibling binary exists, or testing user namespace availability). A wait-for-X timeout is a test failure, not a skip condition.

A probe must not skip on its own mistakes either. `harnx-sandbox-run`'s integration tests skipped from the day they were written, because their probe passed flags the binary never accepted. When the probe's own invocation is rejected, such as by a usage error, fail the test; skip only when the capability is missing.

### Paused Tokio time and loopback HTTP

A paused Tokio runtime can jump to a request deadline while the OS is still
delivering a loopback response. In the MCP client-credentials tests, this
showed up as a 30-second token timeout a fraction of a second into the run.
For exact cache-expiry tests, `hold_paused_clock` in
`crates/harnx-mcp-remote/src/client_credentials/tests.rs` keeps time fixed
across socket I/O and lets the test advance it explicitly. For a deliberate
timeout, wait until the request reaches the intended stage before pausing
time, then resume it before the recovery request. When testing Axum router
timeout or concurrency middleware without real sockets, drive the layered
`Router` via `tower::ServiceExt::oneshot`. Paused time
(`#[tokio::test(start_paused = true)]`) suits the timeout test, but Tokio jumps
the clock forward whenever the runtime goes idle, so a saturation test whose
handlers stall would fire its own timeouts. Run that test on real time with a
timeout far longer than the test, passed in through the same layering (in
`crates/harnx-github-pr-tools/src/webhook/http.rs`, `bound(handler, timeout)`).

For a script run that has to time out, don't race a short real deadline against
the script's start-up: a stalled machine can spend the whole deadline before the
script has printed anything. Tokio does not advance a paused clock by itself
while a `spawn_blocking` task is alive on a current-thread runtime, and a script
run is one. So pause the clock, start the run, wait until the script signals that
it got where the test needs it, then advance past the deadline
(`pass_run_deadline` in `crates/harnx-script/src/bashkit_backend/tests.rs` and
`crates/harnx-runtime/src/bash_provider/tests.rs`). Python's own time limit runs
on real time, so give such a run a long `timeout_secs`.

### Broker-backed tests and wall-clock margins

Group membership is by test name, not by what the test does: the `broker-e2e` override in
`.config/nextest.toml` filters names (a broad `test(/nats/)` plus explicit filters such as
`^tests::upload_attachments_`, `^access_prompt_attachments::` and `^attachment_route_tests::`), in both the default and
`ci` profiles. A test that spawns a `nats-server` but matches no filter runs in the
default group and can destabilize the rest of the run — give it a matching name or add
the filter to both profiles. Verify with `cargo nextest show-config test-groups`.

When a test hands `nats-server` a config file, note 2.11 rejects the
block-style `mappings` list shown in its docs (`"src": ["dst"]` fails with
"Expected an entry for the mapping destination"); use a plain string
destination (`mappings: { "src": "dst" }`). Subject mappings are also the
deterministic way to simulate a post-connect write outage: reroute exactly one
subject so no stream listens on it (see
`claim_row_i_kv_write_failure_after_connect_is_503` in
`crates/harnx-serve/src/nats_session_claim_tests.rs`). The same `mappings`
trick simulates lagging followers and leaderless streams; see "NATS/GC tests:
CI coverage and isolation" for those setups.

Tests that spawn a `nats-server` run in the `broker-e2e` / `heavy-e2e` groups
(`.config/nextest.toml`; local runs use `-local` copies with higher caps). On
a contended GitHub runner that whole block has been measured running 6 to 40
times its idle cost, comparing runs whose diffs did not touch it:
`cancellation::hierarchy::direct_child_cancellation_stops_only_its_worker_subtree`
went 0.53s to 21.2s, and the ubuntu job 184s to 483s. Tests whose duration is a
fixed sleep stayed flat, so the cause is starvation of real work rather than
clock skew. The trigger is not understood.

Size deadlines in these tests against the degraded cost, not the idle one. A
per-call timeout with a few hundred milliseconds of slack, or a turn backstop
set near the idle duration, reports a slow runner as a broken turn; those two
shapes caused 23 of 31 CI failures in one sample of 100 runs. The `ci` profile's
`slow-timeout = { period = "60s", terminate-after = 4 }` is what catches a real
hang, so an in-test backstop only has to beat 240s and say something more useful
than a SIGKILL would.

Two shorter limits hide inside these tests. An async-nats client gives up on a
request after 10 seconds unless `ConnectOptions::request_timeout` says
otherwise, whatever longer `tokio::time::timeout` wraps the call. And
`harnx-structure` indexes a document for at most 2 seconds of wall-clock time,
which a loaded machine can spend on a few hundred kilobytes in a debug build. A
test that checks what such an outline holds calls
`harnx_structure::set_parse_budget_for_tests` first
(`crates/harnx-attachment-tools/tests/it/nats_large_data.rs`).

Driving tool calls through the real NATS tool path (`eval_tool_calls` against a
tool-server subprocess such as `harnx-plans-tools`) costs ~20–30 ms per call
in debug builds on Linux (including ~5 ms if `build_tool_eval_context` runs
per call) and several times more on macOS CI runners. Tests that issue many
tool calls should reuse one `ToolEvalContext` per worker, keep sequential call
counts small or run independent calls concurrently with a bounded semaphore
(see `crates/harnx-runtime/tests/it/bash_script_mode/review_scale.rs`), and stay
well below the CI 240s terminate limit (`60s` `slow-timeout` × 4 in
`.config/nextest.toml`).

When one of these tests fails, check a passing run's timings for the same block
before blaming the test. If the whole block is slow, the margin is the bug.

rmcp's Streamable HTTP session idle timer (`SessionConfig::keep_alive`)
restarts only when the session receives a message, not while it is still
handling a request. Don't shorten it to watch a session expire: a stalled
machine then loses the session in the middle of a request, and the rmcp client
gets "session was re-initialized" or waits forever for the reply. Pinging the
session doesn't help, because the stall delays the pings too. Keep the idle
period longer than any stall and jump Tokio's clock past it, as `jump_clock` in
`crates/harnx-mcp-server/tests/it/transports.rs` does.

`harnx-mcp-remote`'s shared and native connectors use
`ClientLifecycleMode::Auto` (`negotiation_ladder()` in
`crates/harnx-mcp-remote/src/native/upstream_connector.rs`), which probes
`server/discover` before falling back to `initialize`. `rmcp` test servers
answer `discover` by default and negotiate protocol `2026-07-28` without
issuing `mcp-session-id` headers. Mocks that need real session IDs (to test
session expiry or reconnect) or `initialize` failure injection must return an
error from `ServerHandler::discover` so the client falls back to `initialize`
(see `crates/harnx-mcp-remote/tests/it/shared_nats/upstream.rs` and
`crates/harnx-mcp-remote/tests/it/client_credentials/fixture.rs`).

### Asserting log warnings

When testing `log::warn!` output (such as sanitized failure logs), drive the
library type directly (`BridgeToolset`, native `Toolset`, etc.) and install a
process-wide `log::Log` once rather than spawning the CLI binary and grepping
stderr. `main.rs` prints returned errors to stderr, which can satisfy warning
assertions even when the `warn!` call was deleted or logged unfiltered text.

Guard logger installation with `harnx_core::require_nextest()` so `cargo test`
cannot share `Once` state across tests. Assert the expected records explicitly,
and scan *all* captured warnings (not only a filtered subset) for forbidden
sentinels such as tool names or message payloads. Precedents:
`crates/harnx-mcp-bridge/tests/it/warnings.rs`,
`crates/harnx-mcp-remote/tests/it/warnings.rs`, and
`crates/harnx-runtime/tests/it/nats_worker/interaction_owned_guard/fixture.rs`.

### Telling a flake from a regression

A failure that repeats on every attempt is not a flake. The `ci` profile retries
three times, so one broken test prints `TRY 1 FAIL` through `TRY 4 FAIL` and
reads in the log exactly like a timing flake. Three things separate them: did
every attempt fail, did the other two platform jobs pass (CI runs ubuntu, macos
and windows), and does the same test pass on `main`. Four failed attempts on one
platform while the others are green is a platform regression, and the retries
only make it slower to find. `gh run list --branch <branch> --workflow CI` also
shows whether an earlier head on the same branch was green, which brackets the
change that broke it.

When comparing against `main` to distinguish flake from regression, use
`origin/main`, not an intermediate branch commit. A branch that accumulated
multiple changes may have passed earlier commits while failing on later ones,
so a parent on the branch is not a stable baseline.

### A2A fault-injection suite

The A2A multi-replica, recovery and supervision tests compile only with
`harnx-a2a-server`'s `fault-injection` feature. No CI job and no
`cargo xtask affected` selection enables it, so CI never builds or runs them.
After changing A2A ownership, recovery, steering or HITL resumption, run the
suite by hand, against nats-server 2.15.3:

```sh
cargo nextest run -p harnx-a2a-server --features fault-injection -E 'test(/multi_replica|supervision/)'
```

A change elsewhere can also stop the suite from compiling, and nothing reports it.
The same goes for `harnx-runtime`'s own tests behind its `fault-injection`
feature, such as `nats_middleware_handoff`: after changing a type they build,
run `cargo clippy -p harnx-runtime --all-targets --features fault-injection`.

### HTTP Test Clients and Proxy Environments

Integration tests for harnx-serve that make loopback HTTP requests **must disable ambient proxy configuration** to avoid malformed `Accept` headers. HTTP proxies may aggregate repeated `Accept` fields (e.g. `Accept: text/html` followed by `Accept: text/event-stream`) into a single comma-separated value, which breaks content negotiation.

In the test fixture client, use `.no_proxy()`:

```rust
let client = Client::builder()
    .no_proxy()
    .timeout(Duration::from_secs(60))
    .build()?;
```

Tests inherit `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` env vars from the test runner's environment. Sandboxing that strips these variables exposes the real header-handling behavior. The `Accept` multi-field parsing fix (`HeaderMap::get_all`) ensures repeated fields behave identically to comma-joined values.

### Ephemeral ports in child-process tests

Never reserve a port by binding `TcpListener::bind("127.0.0.1:0")`, dropping the
listener, and passing that port to a child process: another parallel test can
claim the port in the gap. Let the child bind its own port (harnx-review local
mode always does; OAuth-mode tests pass `--addr 127.0.0.1:0` with
`--auth-config`), and parse the bound address from its stderr listening line when
the test needs to connect (`listening_base` and `hosted_listening_base` in
`crates/harnx-review/tests/it/local_mode/process.rs`).
For a tool server's `--mcp-http` mode, `harnx_test_bins::McpHttpServer` does
this: it passes `--port 0` and returns the URL the server logged.

When a test must point a child at a port where nothing listens yet and bring a
server up on it later (such as `harnx_test_bins::spawn_nats_server_on_port`),
hold a bound, non-listening socket (`tokio::net::TcpSocket::bind` without
`listen`) and drop it only just before spawning the server. No other process or
ephemeral outbound socket can take the port during the wait (`hold_refusing_port`
in `crates/harnx-mcp-remote/tests/it/shared_nats/startup_retry.rs`). Only do this
when the client under test has its own short connect timeout: Linux refuses
connects to such a socket at once, as with no server running, but macOS drops
them, so they hang (about 8 seconds in CI) before they fail. On Windows,
connects to a bound, non-listening socket took about 2 seconds to fail in CI.

When a test needs connects to fail promptly:

- If any address will do, connect to `127.0.0.1:0`. Nothing can listen on port 0:
  Linux refuses the connect, and macOS and Windows reject the address
  (`UNREACHABLE` in `crates/harnx-mcp-remote/src/server/reconnect_tests.rs`).
- If it must be the address a server just used, accept one connection on the
  listener before the server takes it over, and keep both ends open. After the
  server closes the listener, new connects are refused, and the open connection
  keeps the port from being handed to anyone who binds port 0. This technique
  is tested on Unix only (`listener_with_held_port` in
  `crates/harnx-mcp-remote/tests/it/stdio_reconnect.rs`); Windows behavior is
  untested.

### NATS/GC tests: CI coverage and isolation

CI runs integration tests against an isolated `nats-server` per test via
`spawn_nats_server` in `crates/harnx-runtime/tests/it/common/mod.rs`. The CI
workflow installs `nats-server` on all platforms (`.github/workflows/ci-rust.yaml`);
older helpers skip when `spawn_nats_server` returns `Ok(None)`, while tests that
assert broker persistence (such as `nats_attachments` and the
`agent_compaction_*` tests in `tests/it/nats_tool_provider/tool_round/compaction.rs`)
fail without `nats-server`. Real coverage requires the installed binary. Tests expect `nats-server` 2.15.3, the version that
workflow installs and `.tool-versions` pins for asdf; keep the two in step. An
older server fails the per-subject sequence checks the session log tests rely
on. If the `nats-server` on your `PATH` is
an asdf shim, set `NATS_SERVER_BIN="$(asdf which nats-server)"` for the run:
the shim exits 126 when it runs with a `HOME` that has no `.tool-versions`,
and the broker tests that start it that way fail without saying why.

A test about replica counts above 1 needs a cluster, because a single 2.15
server refuses them (JetStream error 10074) and answers some requests
differently from a replicated stream (see "Expected-sequence refusals depend on
the replica count" in [NATS](nats.md)). `harnx_test_bins::spawn_nats_cluster`
starts three routed servers that can already place a stream on every one, and
retries with new route ports when another process takes one. It costs about
three brokers' startup, so keep such tests few and inside the broker groups.

In-module `#[cfg(test)]` tests that gate on `HARNX_NATS_TEST_URL` (unset in CI)
**do not run in CI** — they skip when that env var is missing. The test
sandbox drops it, so they skip locally too: running them takes
`HARNX_TEST_SANDBOX=off` as well as the URL. Those tests also
share one physical server and the global `SESSION_METADATA_BUCKET` when run
locally, so they contaminate each other's state. New NATS/GC tests that must run
in CI belong in `crates/harnx-runtime/tests/it/`, use `spawn_nats_server` for
per-test isolation, and assert on specific session IDs rather than global
bucket stats. Precedent: `tests/it/worker_remote_session_cleanup.rs`.

A TUI test that spawns the local broker or worker isolates them with
`TestEnvironment` (`crates/harnx-tui/src/test_utils/environment.rs`) under
`ENV_LOCK`. Under nextest on Linux and macOS the test sandbox already gives
each test its own harnx data directory, and with it its own broker, but
Windows and `HARNX_TEST_SANDBOX=off` runs have no sandbox. There a test
without `TestEnvironment` shares the user's broker directory with every other
test process in the run, including the persisted broker port, and a port
still held by a broker another process just stopped fails every spawn attempt.

A test can start a broker without meaning to. Test configs keep `Default`
routing and get no broker handoff, so any `__local__` lookup starts or joins
the local broker in the test's harnx data directory. Under the sandbox that is
a private one, and the test pays for starting it. In an unsandboxed run it is
your real one: the test joins your broker, or starts it and waits for
nats-server to recover its whole JetStream store (3s for a 4 GB store), then
stops it on exit for the next test process to start again. That is why under `cfg(test)` `Tui::init` skips its unread lookup,
`Tui::resolve_initial_modal` is skipped, `spawn_resume_load` requires
`resume_load_override`, and tool rounds skip discovery without `HARNX_NATS_URL`.
`SessionHistoryProvider::load_window` (`crates/harnx-runtime/src/session_history/provider.rs`)
has no `cfg(test)` skip and calls `Config::nats_jetstream` directly, so
in-memory agent-loop tests without a broker fixture should use an unregistered
dummy tool (as `agent_compact_tool_tests.rs` does with `test_ordinary_tool`)
rather than `harnx_agent_session_history_read`. To check a test, run it with
`HARNX_TEST_SANDBOX=off` and `HARNX_DATA_DIR` set to an empty directory, and
see whether `nats/v1` appears there.

A single broker can stand in for a replica that lags the stream leader, which no
real cluster produces on demand. A `mappings` block in the server config diverts
`$JS.API.DIRECT.GET.<stream>` (and `.>`) to an empty stream, which answers a
genuine 404 the way a lagging follower does, and `$JS.API.CONSUMER.CREATE.<stream>`
(and `.>`) to a subject nothing serves. `STREAM.MSG.GET` and `STREAM.INFO`, which
only the leader answers while the stream has one, still reach the real stream.
`crates/harnx-toolset-server/tests/it/stale_replica.rs` does this for the
invocation journal, with a probe that fails the test if the diversion stops
applying. `crates/harnx-runtime/tests/it/nats_session_metadata_stale_replica.rs`
does the same for the session metadata bucket, starting its broker with
`common::spawn_configured_nats_server`. A leaderless stream, where every
replica answers `STREAM.INFO`, is simulated the same way: `journal_listing.rs`
maps that request to a responder that answers as such a replica does.

To test the session log loads' per-entry fallback, the cohort and legacy
batched read tests map `CONSUMER.CREATE` for the log's stream to a responder
that refuses each create with a JetStream error, as a broker at its consumer
limit does (`refusing_consumers_on` and `refuse_consumers` in
`nats_session_log/cohort_test_support.rs`). An unserved subject would not do:
the reader can't tell a create that got no answer from one the broker made, so
it deletes and retries in the background, which adds requests to a test that
counts them. Only a refusal proves no consumer exists.

To test that a load falls back promptly when the broker never answers, the
same tests map `CONSUMER.CREATE`, or `CONSUMER.MSG.NEXT` for a pull, to a
subscriber that takes each request and never replies (`unanswered_on` and
`leave_unanswered`). A subject with no subscriber would not do: the broker
answers a request to it at once with `503` no responders. Any subscription to
the subject counts as a responder, including a tap on `>`.

To assert what JetStream work an operation costs, subscribe to the API subject on
the test broker: requests to `$JS.API.STREAM.CREATE.<stream>` (opening a KV
bucket) and `$JS.API.STREAM.INFO.<stream>` (a key listing, with its
`subjects_filter` in the payload) reach an ordinary subscriber in the same
account. Make a round trip on the subscriber's connection, such as
`query_account`, after subscribing and again before counting: `flush` only
writes the client's buffer, so without it the subscription may not be
registered when the operation starts, and a request may still be on its way.
A test that subscribed and flushed missed its one listing about once in twenty
stress runs. `journal_layout.rs` checks each journal lookup lists only its own
round this way, and `nats_tool_provider/tool_round.rs` that a provider opens
the journal once.

### Worker e2e tests with tool servers and prompt capture

When a worker e2e test runs `WorkerDaemonConfig::managing("local", ...)` against
a test broker configured in `nats_servers/local.yaml` (such as `TestEnv` in
`crates/harnx-runtime/tests/it/nats_agent_variables_e2e.rs`),
`nats_servers/local.yaml` only routes sessions and leases:

- **Pass the NATS handoff env to managed tool servers.** `build_server_reconciler`
  (`resolve_local_nats_server_config`) and `refresh_nats_tool_declarations`
  (`has_broker_address`) do not read `nats_servers/*.yaml`. Without
  `HARNX_NATS_URL` and `HARNX_NATS_TOKEN`, the worker launches managed tool
  servers against its own auto-managed broker (in `HARNX_DATA_DIR`) and skips
  broker tool discovery while the test session listens on `spawn_nats_server`.
  Set both `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` together (any non-empty token
  such as `"unused"` works on an unauthenticated test broker; `HARNX_NATS_URL`
  alone fails `resolve_local_nats_server_config`). When a test launches another
  workspace binary such as `harnx-review`, ensure it is built via
  `workspace_binary` (`crates/harnx-runtime/tests/it/common/mod.rs`) and point
  its cache root (`HARNX_REVIEW_CACHE_ROOT`) into the test temp dir; without it
  the process uses the shared `<user cache dir>/harnx-review`.
- **Rebuild spawned tool-server and sibling binaries explicitly.** `nextest`
  builds only the crates it tests, and `workspace_binary` looks in
  `target/debug` next to the test executable and runs `cargo build -p <pkg>`
  only when the binary is missing. After editing a tool server (such as
  `harnx-plans-tools`) or a shared library crate, run
  `cargo build --workspace --bins --examples` before running targeted `nextest`
  tests, or they will execute the stale binary in `target/debug`. `--examples`
  keeps the features the same as in a test build (see
  [verification](verification.md#verifying-changes)).
- **Populate `input.resolved_tools` in `AgentCallFn` prompt-capture stubs.** In
  production, `prepare_completion_data` (`crates/harnx-runtime/src/config/input.rs`)
  populates `input.resolved_tools` with
  `Some(config.read().select_tools(input.agent()).unwrap_or_default())` before
  calling `build_messages` (`Some(vec![])` marks an empty completion catalog,
  whereas `None` triggers fallback reselection at tool dispatch; see
  [Model tool admission](runtime.md#model-tool-admission-and-round-snapshots)). A
  test `AgentCallFn` (`agent_loop.rs`) replaces `call_with_retry_and_fallback` and
  skips `prepare_completion_data`, so calling `build_messages(input, config)`
  directly (like `prompt_capturing_call_fn`) leaves `input.resolved_tools` as
  `None` and renders tool-conditional prompts with `tools = []`. Set
  `input.resolved_tools` from `config.read().select_tools(input.agent())` (wrapped
  with `Some(...unwrap_or_default())` if the stub also drives tool rounds) before
  calling `build_messages` when testing rendered prompts with resolved tools
  (`prompt_and_tools_capturing_call_fn` in
  `crates/harnx-runtime/tests/it/nats_agent_variables_e2e.rs`).

### Tests that touch a session's log

A new session keeps its log in a shared stream, at the location its metadata
record names (see [Sessions](sessions.md)). A test that opens, deletes or
counts requests on `SESSION_<hash>` directly is testing the legacy layout
whether it means to or not.

- Find the log through the record: `session_log_location(&metadata)` gives the
  location, and its `stream`, `entries_filter()`, `entry_subject(n)` and
  `entry_number(subject)` name what to read, purge or match. harnx-serve tests
  use `recorded_log_location` in `test_support/log_layout.rs`; the runtime
  replay `Fixture::with_layout` in `tests/it/nats_observer_replay/fixture.rs`
  maps interception to the stream holding the log; its cohort test checks that
  reads reach the proxy.
- Pin the legacy layout only when the test is about it (single-message
  deletion, a stream that vanishes under an unchanged record, the exact legacy
  request sequence): `with_log_layout(SessionLogLayout::Legacy)` on the
  initializer, or the fixture's `legacy()` constructor. Leave shared fixture
  defaults on the default layout, and when a pin takes a behaviour's only test
  off it, add a cohort twin that asserts the property instead of the wire
  shape.
- Cohort entry reads use exact `last_by_subj` or a `next_by_subj` prefix
  walk, not a physical `seq` lookup; an append reads the tail before it
  publishes. A fault or counter keyed on `seq` or on `STREAM.INFO` misses these
  reads. A proxy that counts entry reads should not count the tail probe
  (`last_by_subj` with the prefix wildcard).
- For an append-fence race, `TailGate::start` can consume injections on attach
  or planning reads before the append. In `nats_session/cohort_layout_support.rs`,
  `TailGate::watching` with `Watch::AppendTail` uses the preceding walk to target
  the append's tail read; choose `skip` for any intervening plans and assert
  the expected `fired()` count and zero `misfired()`. In `cohort_admission.rs`,
  an early plan probe is indistinguishable from the append's probe after a walk.
- Independent cases in one test that reuse a server should use distinct session
  IDs: the process-wide location cache is keyed by server ID and storage key,
  not by fixture or iteration. A new server ID has a cold cache. See
  `nats_session/observed/tests/cohort_cancel.rs` and `nats_session_log/location.rs`.
- Inject a read failure with an error code no reader retries (the serve fault
  proxy uses 10999). Cohort reads retry 10008 inside a 15-second recovery
  window, so a 503 with that code looks like a hang.
- Deleting a cohort session through `delete_remote_session` closes its
  location, purges its entries and removes its record. A shared stream refuses
  single-message deletion (`deny_delete`), so "one entry disappears" has no
  cohort form.
- "Nothing was created" must hold for both prefixes. An assertion that names
  only `SESSION_` passes on a cohort session whatever happened: compare the
  broker's stream names before and after.
- To restore a record a test removed, write back the bytes it read.
  `SessionMetadata::new` mints a new log location, so a rebuilt record points
  at an empty log.

### Exact serialized-envelope tests and provenance clocks

Tests that assert exact serialized `CallToolResult` byte boundaries through
native dispatch (such as
`crates/harnx-bash-tools/tests/it/nats_delivery_budget.rs`) face two
non-obvious pitfalls:

- **Platform clock width in `DateTime<Utc>`**: `chrono` serializes
  `ExecutionContextObservation::observed_at` and
  `ToolObservationProvenance::worker_received_at` using RFC 3339 with trailing
  zero 3-digit fractional groups omitted (`...Z`, `.123Z`, `.123456Z`,
  `.123456789Z`). Linux `CLOCK_REALTIME` emits up to 9 fractional digits (30
  bytes), while macOS/Darwin produces microsecond-aligned timestamps (at most 6
  fractional digits, 27 bytes). Sizing an exact cap from a synthetic 9-digit
  timestamp or waiting for a 30-byte live wall-clock reading passes on Linux and
  fails on macOS. Enable `harnx-toolset-server`'s opt-in `test-support` feature
  in `[dev-dependencies]` only and call
  `harnx_toolset_server::test_support::set_provenance_time(SystemTime)` before
  starting the server (guarded by `require_nextest()` and `OnceLock`); keep
  real dispatch, provenance attestation, validation, and budget enforcement
  enabled.
- **NATS journal replay on reused `call_id`s**: Retrying with an already
  completed `call_id` replays the journaled completion instead of executing
  again ([Oversized terminal tool replies](../nats/tool-results.md#oversized-terminal-tool-replies)).
  Use distinct, equal-width `call_id`s (such as `"size"`, `"fits"`, `"over"`)
  for sizing, exact-fit, and cap-minus-one requests so neither boundary triggers
  a replay or shifts envelope byte length.

### Shared-cache and `preparing` tests in `harnx-review`

Tests in `crates/harnx-review/tests/it/` exercise cross-process OS locks and
detached preparation jobs:

- **Retry `preparing` when `prepare_wait` is short, and assert order instead of latency**:
  `fixture_config` (`crates/harnx-review/tests/it/fixtures.rs`) sets
  `prepare_wait` to 120 s (and `failure_backoff` to 0) so unrelated tests finish
  cold clones in one call. Tests that shorten `prepare_wait` (such as 300 ms in
  `crates/harnx-review/tests/it/preparing.rs`) must use a retry helper like
  `compare_until_ready` for setup or completion rather than unwrapping a cold
  request directly: on a contended host, even a local fixture clone can exceed
  a short `prepare_wait` and return `503 preparing`. To prove non-blocking
  concurrency, hold git behind an explicit barrier with a long `prepare_wait`
  and check completion order (as `preparing_slow_refresh_does_not_hold_up_later_requests`
  does) instead of asserting a wall-clock latency cap.
- **Don't assume git reached the server within a short `fetch_timeout`**: the git
  supervisor is its own process and counts the deadline in real time, so a paused
  Tokio clock can't control it. The deadline also covers git's start-up and
  login, which can outlast a couple of seconds on a loaded host. When a test
  needs the deadline to pass while the fixture holds git, use
  `compare_until_git_is_held` in `crates/harnx-review/tests/it/shared_cache.rs`,
  which tries again with twice the time. Give requests that must succeed the
  default timeout.
- **Spawn separate worker processes for cross-process lock and supervisor tests**:
  `open_lock_file` opens a fresh descriptor per lock acquisition, so two Tokio
  tasks in one process already exclude each other on `flock`, **but** testing
  inherited lock descriptors across the git supervisor, `SIGKILL` recovery, and
  multi-process shared-cache races requires separate processes (`Worker` in
  `crates/harnx-review/tests/it/shared_cache.rs` re-executing the test binary
  with `--exact` on `shared_cache::worker_entry`). Keep `#[cfg(unix)]` module
  gates in `crates/harnx-review/tests/it/main.rs` on Unix-only race modules
  (`shared_cache`, `shared_cache_races`) so Windows builds stay green.
- **Switch `FixtureState.id` before each repository in multi-repo tests**:
  The mock GitHub server in `crates/harnx-review/tests/it/fixtures.rs` serves
  one repository ID at a time from `FixtureState.id`. Set `f.state.id` before
  each repository's authorization or `ListHeads` inventory call rather than
  running interleaved multi-repository clones against one fixture without
  updating it.
