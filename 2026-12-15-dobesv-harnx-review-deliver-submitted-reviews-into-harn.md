# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, `reviews_link` registration, submit-triggered prompt delivery via `NatsSession::enqueue_text`, `reviews_reply`/`reviews_resolve`, and per-repo GitHub App installations.

## Summary
Today, getting harnx-review feedback to an agent needs machine bearer keys with per-repo grants, and it only reaches agents that poll with `wait_for_pr_stable`. The GitHub App backend also handles one installation only. Running locally also needed a separate `nats-server` plus GitHub OAuth setup.

This plan implements issue #3488 with a shape agreed with the user: **harnx-review becomes a NATS tool server**. Locally, harnx's worker spawns it like any other tool server (as with `harnx-plans-tools`). It joins the worker's NATS, serves the review web UI on a random loopback port without GitHub login, and hosts the review tools in-process. In the cloud it runs as one standalone deployment on an assigned port, with GitHub login as today.

Sessions register for a pushed commit through the `reviews_link` tool. When a reviewer submits, harnx-review appends the feedback to each registered session as an ordinary user prompt, using harnx-runtime's existing public enqueue API. Native `reviews_reply` and `reviews_resolve` tools work through the same process. GitHub App installations are looked up per repository.

## Issue
https://github.com/dobesv/harnx/issues/3488

## Context

### Goals and Non-Goals
Goals:

- **G1 (issue item 5): per-repo App installations.**
  - `--github-installation-id` becomes optional.
  - Without it, harnx-review resolves the installation per repository with the App JWT and caches installation tokens per installation id.
  - With it, behavior is unchanged.
- **G2 (replaces issue item 1): harnx-review runs as a tool server.**
  - It runs as a worker-managed tool server from `packages/pantheon/tool_servers/reviews.yaml`.
  - It needs no separate `nats-server`, no `auth.json` and no GitHub OAuth app locally.
  - It lives until its worker exits, which is when the frontend exits (see G3).
- **G3: per-server linger setting.** Worker-managed tool servers get an optional per-server linger setting, so `reviews.yaml` can say "never stop for idleness".
- **G4: local mode.**
  - Opt-in and loopback-only, with no browser GitHub login.
  - Binds port 0 and generates every URL from the address actually bound.
  - Gets NATS from the `HARNX_NATS_*` env the worker passes.
  - Each instance uses its own cache directory.
- **G5 (issue item 2): `reviews_link`.**
  - The tool returns the review link for a pushed commit and records `(repo_id, head_sha) → session` in NATS KV.
  - Session identity comes only from the transport-attested `ToolInvocationContext`.
- **G6 (issue item 3): delivery on submit.**
  - Trigger: a reviewer's submit changes readiness.
  - harnx-review appends one ordinary user prompt to every session registered for that pushed head, with the submitted comments, quotes and review URL.
  - Delivery uses `NatsSession::enqueue_text` with external admission. There is no new log entry type.
  - A running `wait_for_pr_stable` terminates through the existing `on_user_message: terminate` path.
- **G7 (issue item 4): `reviews_reply` and `reviews_resolve`.**
  - Both are authorized by the calling session's registration.
  - Existing machine limits stay: submitted comments only, no edits, no submits on a reviewer's behalf.
- **G8 (compatibility).** These keep working unchanged:
  - the HTTP machine API, `MachineGrant`s and `auth.json`/OAuth deployments;
  - the bash tools `wait_for_pr_stable` and `review_*`;
  - harnx-review started by hand with today's flags.

Non-goals (user decision D-U1):

- **No change to run-deadline or activation semantics.** A prompt appended while its frontend is closed behaves like a web or TUI prompt whose worker died: it stays in the log, activation is dropped, it runs when the session is reopened, and it expires if older than the run limit.
- **No delivery outbox or reconciliation.**
- **No admission-crate extraction, runtime facade or steering hardening.**
- **No `LocalBroker` crate extraction and no `auth.json` managed-broker mode.**
- **No removal of the bash review tools or the machine API.**
- **No special launcher in the frontends.**

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

**User decisions**
- **D-U1.** Smallest change. Mirror existing dead-worker behavior. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** harnx-review is itself the tool server. Locally it's spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the actual bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** Make tool-server linger configurable so it can be extended or disabled.

**Design choices**
- **D1. Per-server linger.** Optional `linger` field on `ToolServerConfig`: whole seconds or `never` (don't stop for idleness; stop only on worker shutdown). `reviews.yaml` sets `never`.
- **D2. NATS in tool-server mode & enablement boundary.** Local mode uses `NatsEndpoint::from_env()` (`HARNX_NATS_*`). Native tool hosting, registration and delivery are always on in local mode, and opt-in for `--auth-config` deployments via `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS`.
- **D3. Local mode.** `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`: requires loopback `--addr`, rejects `--public-base`, `--auth-config` and App credentials, unmounts OAuth and machine routes. Reads `--github-token-file` once at startup, probes `GET /user` asynchronously (10 s timeout) without delaying HTTP/tool startup, enforces Host/Origin/CSRF/cross-site guards. Missing/invalid token still starts the server and reports configuration errors on calls/routes.
- **D4. Port and URL.** Local mode binds first and derives `public_base` from `listener.local_addr()`. Every browser and delivered prompt URL is rebased to the active instance's `public_base`.
- **D5. Cache root.** Local mode claims an exclusive per-instance directory (`i-<16hex>`) under `.instances.lock` and scavenges exited siblings; explicit `--cache-root` refuses generated instance directories under `harnx-review/instances`.
- **D6. Toolset hosting.** Hosts a `reviews` `Toolset` in-process via `harnx_toolset_server`, using `HARNX_SERVER_SCOPE` (default `shared`). Tools: `reviews_link`, `reviews_reply` (returns new comment `version`), `reviews_resolve`. Rejects calls without attested `invoking_session_id` and `invoking_session`.
- **D7. Registration (`link`).** Opens/creates pushed-commit review, checks `harnx_leases` `sessions/{storage_key}/lock` for `worker_id` (`local-*` -> `WorkerTargeted { session_scope: "__local__", worker_id }`, else `ClusterShared` with `--session-cluster`), binds `session_created_at` to prevent recreated-session inheritance, and stores `r.<repo_id>.pushed.<head_sha>.s.<storage_key>` in `harnx_review_registrations`. Valid only while `generation` matches.
- **D8. Delivery.** On `ReviewStore::submit` when ready selection changed for a pushed-commit target (including empty selection as approval), builds prompt from the committed snapshot (with 64 KiB fallback), lists matching registrations, verifies `SessionMetadataStore` existence and `session_created_at`, and calls `NatsSession::new_with_resolved_replicas(...).with_external_admission().with_admission_id(id).with_steering_admission().enqueue_text(text)`. Per-recipient errors and `activation_error` are logged without failing submit or halting other recipients.
- **D9. Reply and resolve authorization.** Requires matching registration `(repo_id, head_sha, storage_key, generation, session_created_at)` and delegates to `reply_submitted` / `complete_submitted`.
- **D10. Per-repo installations (G1).** `Backend::App { installation_id: Option<u64> }`, `repo_id -> installation_id` cache (~30 min TTL, no negative caching), per-installation token slots, `/repos/{owner}/{repo}/installation` for name-first flows and `/repositories/{id}/installation` for id-only misses.
- **D11. Dependency & release shard.** `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` (no feature gate) and builds in its own `review` release shard in `.github/workflows/release.yaml`.

## Tasks

- [x] **T1 (PR 1 — completed):** Optional installation id, per-repo resolution and per-installation token cache. Branch `dobesv/harnx-review-per-repo-installations`.
- [x] **T2 (PR 2 — completed):** `linger` setting on worker-managed tool servers (`ToolServerConfig.linger`, `ServerReconciler` per-server linger, `tokio::time::Instant`, docs, changeset). Branch `dobesv/tool-server-linger`.
- [x] **T3 (PR 3 — completed):** Tool-server-friendly local mode (`--local-mode`, bound-port `public_base`, background `GET /user` probe, per-instance cache dirs with `.instances.lock`, URL rebasing, request guards, `review-web` backoff/no-login UI). Branch `dobesv/harnx-review-local-mode`.
- [x] **T4 (PR 4 — completed):** In-process `reviews` toolset (`reviews_link`, `reviews_reply`, `reviews_resolve`), `harnx_review_registrations` KV bucket, `--harnx-tools` / `--session-cluster`, `--list-tools` config-check support, `packages/pantheon/tool_servers/reviews.yaml` (`linger: never`), Atlas/Sisyphus/quality-review wiring, separate `review` release shard, deployment docs, and changeset. Branch `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.
- [x] **T5 (PR 4 — closed):** Submit-triggered delivery (`crates/harnx-review/src/delivery.rs`, readiness-change signal in `ReviewStore::submit`, `submitted_projection` on committed snapshot, `NatsSession::new_with_resolved_replicas` made `pub`, session-log read/append ACL docs, integration and unit tests). Same branch as T4.

## Decisions and learnings

- **Own release shard for `harnx-review`:** Linking `harnx-runtime` raised `harnx-review` release binary size from 40.8 MB to 56.2 MB and fat-LTO link peak RSS from 1.91 GB to 5.22 GB, which pushed the shared worker release shard to ~16.5 GB against 16 GB CI runners. User approved moving `harnx-review` into its own `review` shard in `.github/workflows/release.yaml` instead of adding a feature gate or split binary.
- **Linger & abandoned-start recovery (T2):** `ToolServerLinger` supports whole seconds or `never`, rejects sub-second serialization instead of truncating, and skips `Slot::Running` whose start is still in flight. `claim_or_wait` checks `has_changed().is_err()` before `!*borrow()` when re-arming an abandoned start so a concurrent `true` send and drop isn't misread. Config YAML is loaded at worker startup (editing `linger` requires restarting the worker), and crashed `linger: never` servers are not respawned until worker restart (preserving `quality-review.md` fallback to bash `review_*`).
- **Local mode, cache locking & URL rebasing (T3):** `compare_route` rebases browser review and `/api/compare` URLs across local and hosted bases (stripping prior prefixes); `Delivery` always rebases prompt URLs to `public_base` too. Cache dir fallback uses `<temp>/harnx-review-<euid>` on Unix when the user cache dir is unavailable, `lock_parent` retries only `WouldBlock`, and `Cache::new` calls `ensure_not_managed` to reject explicit `--cache-root` paths targeting generated `i-*` instance dirs.
- **Session incarnation binding & read-only metadata (T4/T5):** `Registration.session_created_at` binds to `SessionMetadata.created_at` at `reviews_link` time (`link` refuses `session_not_found` if metadata is absent). Recreated sessions under the same id fail `reply`/`resolve` with `session_not_linked` and are skipped on delivery (`Prompted::Recreated`). `harnx_sessions` is opened read-only via `get_key_value` + `from_store` so a missing bucket reads as no session instead of creating it, while plain-stream squatting (`KV_harnx_sessions`) fails cleanly as `review_unavailable`.
- **NATS operational details & tests:** `async_nats::Client::drain()` queues shutdown asynchronously, so failed-lease tests poll `client.flush()` until error. Review buckets reserve 512 MiB `max_bytes`, so test brokers and real deployments need room for `harnx_tool_registry`, `sessions/<key>/activity`, and session-log read+append ACLs. Hosted `--list-tools --format json` is handled before clap parsing for `harnx config check`, and child-process tests bind `127.0.0.1:0` directly and parse the bound address from stderr instead of reserving/releasing ports.
- **Verification & environment notes:** In the sandbox, `PROTOC=/usr/bin/protoc` is required for workspace builds, real GitHub calls cannot bypass the egress proxy (real-GitHub flows are verified via mock HTTP fixtures in integration tests), and `#[cfg(unix)]` test modules rely on CI for Windows compilation. At `330a1986d`, `cargo fmt --all --check`, `cargo build --workspace`, `cargo clippy --workspace --all-targets -D warnings`, `cargo xtask test` (8114 passed / 8 skipped), `--stress-count=20` on all 225 `harnx-review` tests, `cargo xtask quality` (0 added), and `scripts/check_changesets.py` passed, followed by two docs-only commits (`git diff --check` clean).
