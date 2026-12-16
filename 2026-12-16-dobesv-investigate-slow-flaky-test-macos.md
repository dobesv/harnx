# Speed up review_scale test that times out on macOS CI

## Goal
`harnx-runtime::it bash_script_mode::review_scale::nats_review_result_can_be_read_from_the_plan_alone` timed out (240s x4 tries) on macOS CI run 49690322633 job 153077925143. Make it fast enough to never approach the CI 240s terminate limit on macOS.

## Repository Knowledge
- Not a flake: deterministic slowness. Linux CI same run: 56.5s. Local isolated run: 77.6s. macOS runner ~4-5x slower for other plans tests (plans_complete 1.5-6s vs 0.4-1.4s Linux) -> >240s.
- Test: `crates/harnx-runtime/tests/it/bash_script_mode/review_scale.rs`. ~1500 sequential tool calls; every `Worker::call` rebuilds a tool eval context via `build_tool_eval_context` then runs `eval_tool_calls` against the NATS plans tool server (`harnx-plans-tools` subprocess).
  - `specialist_findings`: 300 x (write+read) = 600 calls; `changed-files` 8 pages.
  - 3 judges x 30 pages write+read = 180; `review-result` 200 pages; gaps 10; reader re-reads ~220.
- CI nextest profile (`.config/nextest.toml`): `slow-timeout` 60s, `terminate-after` 4 => 240s; retries 3. Test is in `broker-e2e` group (matches `test(/nats/)`).
- Test history: added `e052c1287` (#3399), `caef53f11` (#3400), `6573229ed` (#3404).

## Tasks

None.

## Decisions and learnings

### Profile + fix for review_scale; production finding in plans toolset

Fixed in `ce3f47bbb` (test-only). Local: 48.8s -> ~7.5s (3 runs: 7.46/7.53/7.45s).

Profile (instrumented test, 1225 calls): `eval_tool_calls` 27.9s (~22.7ms/call, reads and writes alike), `build_tool_eval_context` 6.5s (~5.3ms/call), fixture 0.1-0.9s. pidstat: `harnx-plans-tools` ~63% CPU, test process ~30%, `nats-server` ~10%.

Production finding (NOT fixed in that commit): `PlansToolset::invoke_with_context` (`crates/harnx-plans-tools/src/toolset.rs` ~L187) opens a new NATS connection (`connect_nats`) and runs `ensure_plans_bucket` (`get_key_value` `STREAM.INFO` + `reconcile_bucket` `STREAM.INFO`, maybe a second `get_key_value`) on every tool call. Caching connection+store in a `OnceCell` (experiment, reverted) cut eval from 27.9s to 10.9s for the same 1225 calls, ~14ms/call in a debug build. Worth a follow-up: cache the client/store per toolset instance and move bucket reconcile off the request path (like `invocation_journal`'s `config_reconciliations`). Not done there: changes connection lifetime / credential-refresh semantics.

Gotcha: `harnx-runtime` tests use `target/debug/harnx-plans-tools` and don't rebuild it when only `plans-tools` changes; run `cargo build -p harnx-plans-tools` first.

### Knowledge maintenance

Updated `docs/development/testing.md`:

- **Broker-backed tests and wall-clock margins**: Added the measured NATS tool-call cost (~20–30 ms/call in debug on Linux via `eval_tool_calls` + a tool-server subprocess, including ~5 ms when `build_tool_eval_context` runs per call, and several times slower on macOS CI) and guidance to reuse one `ToolEvalContext` per worker, keep sequential call counts small or run independent calls concurrently under a bounded semaphore (referencing `crates/harnx-runtime/tests/it/bash_script_mode/review_scale.rs`), and stay well below the CI 240s terminate limit (`slow-timeout` 60s × 4 in `.config/nextest.toml`).
- **Worker e2e tests with tool servers and prompt capture**: Fixed the stale `resolve_workspace_binary` reference to `workspace_binary` (`crates/harnx-runtime/tests/it/common/mod.rs`) and documented that `workspace_binary` only builds `cargo build -p <pkg>` when the binary in `target/debug` is missing, so after editing a spawned tool server (e.g. `harnx-plans-tools`) or a shared library crate, developers must run `cargo build -p <pkg>` (or `cargo build --workspace`) before targeted `nextest` runs to avoid executing a stale binary.

Verified against `crates/harnx-runtime/tests/it/bash_script_mode/review_scale.rs`, `crates/harnx-runtime/tests/it/common/mod.rs`, `crates/harnx-runtime/src/tool.rs`, `.config/nextest.toml`, and `git diff docs/development/testing.md`. No conflicts found; no tests run (docs-only edit).

Out-of-scope follow-up already noted: `PlansToolset::invoke_with_context` (`crates/harnx-plans-tools/src/toolset.rs`) opens a new NATS connection and runs `ensure_plans_bucket` on every call; caching client/store per toolset instance remains a separate production improvement.

### PR #3512 CI result

PR #3512 head `1055d3ad` CI: `review_scale` Linux 30.9s (was 56.5s), macOS 209.6s PASS (was >240 timeout). Test-side fix insufficient margin on macOS. macOS ~7x Linux here vs ~3x for other tests -> per-call cost is macOS-specific: `PlansToolset::invoke_with_context` (`crates/harnx-plans-tools/src/toolset.rs`) calls `connect_nats` + `ensure_plans_bucket` on every invocation (new connection, native cert load, bucket check). Next: cache connection/store in production code.

### Plans/attachment toolsets now reuse one NATS connection; review_scale 7.5s -> 3.8s locally

Cause confirmed: `NatsEndpoint::connect` (`harnx-nats-common/src/connect.rs`) -> `apply_tls_options` builds a rustls fallback config even for plaintext `nats://`, calling `load_platform_root_store` -> `rustls_native_certs::load_native_certs()` on every connect (macOS: keychain). `PlansToolset::invoke_with_context` connected + ran `ensure_plans_bucket` (2x `STREAM.INFO`) per call; `AttachmentToolset` connected per call too.

Fix: new `harnx_nats_common::lazy_connection::LazyNatsConnection` (`Arc<tokio OnceCell<NatsConnection>>`, `get_or_try_init` so failures are retried). `PlansToolset` also caches `(jetstream, kv::Store)` in an `Arc<OnceCell>`. Lifetime/rotation: same as the toolset server's own long-lived registration client (reconnecting, no rotation until restart). Plans bucket is never deleted in code.

Other servers: `k8s-sandbox-tools`, `mcp-bridge`, `mcp-remote`, `toolset-server` connect once at startup. `attachment_create` still calls `create_or_open_attachments_bucket` per create (left as is).

Cheaper complementary fix not done: cache `load_native_certs` once per process (`OnceLock`) in `load_platform_root_store`; would help every connect in every process, at the cost of missing cert-store changes mid-process.

Local: `review_scale` 7.45-7.53s before, 3.70/3.74/3.88s after. Tests: nextest `harnx-plans-tools` + `harnx-attachment-tools` + `harnx-nats-common` 227/227 (incl. 2 new `lazy_connection` tests: reuse via `ptr::eq`, retry after failed connect); runtime `plans_complete|review_scale` 6/6 x3. clippy `--all-targets` clean for 3 crates; fmt clean; xtask quality 0 added; changeset `.changeset/plans-tools-reuse-nats-connection.md` (`harnx: patch`).
