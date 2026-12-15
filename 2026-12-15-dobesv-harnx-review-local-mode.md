# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

> Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, reviews_link registration, submit→prompt delivery via NatsSession::enqueue_text, reviews_reply/resolve, per-repo App installations.

## Summary
Today, getting harnx-review feedback to an agent needs machine bearer keys with per-repo grants, and it only reaches agents that poll with `wait_for_pr_stable`. The GitHub App backend also handles one installation only. And running locally needs a separate `nats-server` plus GitHub OAuth setup.

This plan implements issue #3488 with a different shape agreed with the user: **harnx-review becomes a NATS tool server**. Locally, harnx's worker spawns it like any other tool server (as with `harnx-plans-tools`). It joins the worker's NATS, serves the review web UI on a random loopback port without GitHub login, and hosts the review tools in-process. In the cloud it runs as one standalone deployment on an assigned port, with GitHub login as today.

Sessions register for a pushed commit through the `reviews_link` tool. When a reviewer submits, harnx-review appends the feedback to each registered session as an ordinary user prompt, using harnx-runtime's existing public enqueue API. Native `reviews_reply` and `reviews_resolve` tools work through the same process. GitHub App installations are looked up per repository.

User guidance: avoid scope creep, behave like the existing message logic, and don't overhaul or harden core harnx libraries. Delivery while harnx isn't running is a minor case. Whatever the existing logic does there is acceptable.

## Issue
https://github.com/dobesv/harnx/issues/3488

## Context

### Goals and Non-Goals
Goals (task references use these IDs):

- **G1 (issue item 5): per-repo App installations.**
  - `--github-installation-id` becomes optional.
  - Without it, harnx-review resolves the installation per repository with the App JWT and caches installation tokens per installation id.
  - With it, behavior is unchanged.
- **G2 (replaces issue item 1): harnx-review runs as a tool server.**
  - It runs as a worker-managed tool server from `packages/pantheon/tool_servers/reviews.yaml`.
  - It needs no separate `nats-server`, no `auth.json` and no GitHub OAuth app locally.
  - It lives until its worker exits, which is when the frontend exits (see G3).
- **G3: per-server linger setting.** Worker-managed tool servers get an optional per-server linger setting, so `reviews.yaml` can say "never stop for idleness". This is the user-approved small core change.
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

- **No change to run-deadline or activation semantics.** A prompt appended while its frontend is closed behaves like a web or TUI prompt whose worker died:
  - it stays in the log and the activation is dropped;
  - it runs when the session is reopened (`activate_pending_session` / `follow_external_work`);
  - it expires if it's older than the run limit.
- **No delivery outbox or reconciliation.** A crash between committing a submit and appending loses that delivery.
- **No admission-crate extraction, runtime facade or steering hardening.**
- **No `LocalBroker` crate extraction and no `auth.json` managed-broker mode.** Issue item 1's goal (no separate `nats-server` locally) is met by G2 instead. Recorded as a deliberate deviation approved by the user.
- **No removal of the bash review tools or the machine API.**
- **No special launcher in the frontends.** The user rejected adding harnx-review to `LocalWorkerSupervisor`.

Expected behavior:

- **Mid-turn.** An agent calls `reviews_link` for `dobesv/harnx@<sha>`, then waits in `wait_for_pr_stable`. A reviewer opens the URL and submits. The wait ends with its user-message termination, and the next model step sees "Review submitted for dobesv/harnx @ <sha>" with the URL and comments.
- **Idle, frontend open.** The agent returns the link and ends its turn, and the TUI stays open. Because of G3, harnx-review keeps running. On submit, a new turn starts in that session.
- **Identical resubmit.** Nothing is delivered.
- **Deleted session.** It's skipped with a warning, and no session is created.
- **Unregistered session.** `reviews_reply` from a session that never registered fails with a not-registered error.
- **Frontend closed.** The review page dies with that harnx. A local review link is valid only while the harnx that produced it runs. That's accepted.
- **Two local harnx frontends.** Each runs its own instance on the same broker. A submit through either instance delivers to every registered session, using each session's recorded worker route.

### Repository Knowledge

**Conventions**
- Run tests with `cargo nextest run` / `cargo xtask test`, never `cargo test`.
- Every file needs a license header.
- Add a changeset for user-visible changes, with a `pantheon:` key when `packages/pantheon/**` changes. See `AGENTS.md`, `crates/AGENTS.md` and `crates/harnx-runtime/AGENTS.md`.
- Use `harnx_nats_common::leader_reads` for reads right after KV writes (`docs/development/nats.md`).
- New harnx-review KV buckets follow `crates/harnx-review/src/kv.rs`.

**harnx-review baseline**
- *Config.* CLI flags and `HARNX_REVIEW_*` env are in `crates/harnx-review/src/config.rs`.
  - `--addr` defaults to `127.0.0.1:8086`. `--public-base` defaults to `http://127.0.0.1:8086/`. `validate_public_base` allows `http` only for loopback hosts.
  - `--cache-root` defaults to `.harnx-review-cache`. `Cache::new` takes an exclusive `<cache_root>/.owner.lock` (`cache.rs`, `cache/privacy.rs`), so two processes can't share one cache root.
  - GitHub backend: either `--github-token-file`, or all three of `--github-app-id`, `--github-installation-id` and `--github-private-key-file`. Startup fails without one (`GithubArgs::into_backend`). Credentials come only from files, never from arguments.
- *Startup order.* `main.rs` builds `Service` and `Auth` from `public_base` before `TcpListener::bind(addr)`.
- *Where URLs come from.* Every URL comes from `ServiceConfig::public_base`, never from the request `Host`.
- *Stored URLs.* `ReviewDoc.url` is persisted at first open (`reviews/store.rs` `open_review`).
- *Auth.* `--auth-config` holds NATS settings, OAuth, keyring, and `machines`. Without it, `startup.rs` connects no NATS, `reviews` is `None`, and access is `DenyAccess`.
- *KV.* Review state is JetStream KV only: `harnx_review_documents`, `_viewed`, `_oauth_flows` and `_browser_sessions`.
- *Submit path.* `ReviewStore::submit` (`reviews/mutation.rs`) returns `Result<ReviewVersion>`; `ReviewStore::submitted` (`reviews/projection.rs`) gives `SubmittedReview`.
- *Packaging.* Standalone binary built in `.github/workflows/release.yaml` and included in `docker/harnx.Dockerfile`.

**GitHub credentials & Tool servers & Admission**
- `Backend::App`, `InstallationCache`, `RepoContext`.
- `ToolServerConfig` (`crates/harnx-runtime/src/config/tool_servers_split.rs`), `spawn_tool_server` (`nats_worker/tool_supervisor.rs`), `ServerReconciler` (`nats_worker/server_reconciler.rs`).
- `NatsSession::enqueue_text` with `.with_external_admission()`, `.with_admission_id(id)`, `.with_steering_admission()`.
- `SessionActivationRoute::{ClusterShared, WorkerTargeted { session_scope, worker_id }}`.
- `SessionWatcher` and `on_user_message: terminate` already stop waits on a foreign user message.

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html). It shows:
- the worker spawning harnx-review and registration capturing the route;
- the no-op and deleted-session branches;
- the three session states handled entirely by existing harnx logic;
- the cloud deployment note.

**User decisions**
- **D-U1.** Smallest change. Mirror existing prompt behavior when the worker is dead or absent. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** harnx-review is itself the tool server. Locally it's spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the actual bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** Make tool-server linger configurable so it can be extended or disabled.

**Agent choices (with rationale)**

**D1. Per-server linger.**
- Optional `linger` field on `ToolServerConfig`: whole seconds or `never` (never stop for idleness; stops on worker shutdown). `ServerReconciler::sweep` uses the per-server value; `reviews.yaml` sets `never`.

**D2. NATS in tool-server mode, and the enablement boundary.**
- Local mode gets NATS from `HARNX_NATS_*`. Native tool hosting, registration and delivery are always on in local mode, and opt-in (`--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS`) for `--auth-config` deployments.

**D3. Local mode (D-U3).**
- `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`: requires loopback `--addr`, rejects `--public-base`, `--auth-config`, machine grants, and App credentials. Unmounts OAuth and machine routes.
- Reads PAT once from `HARNX_REVIEW_GITHUB_TOKEN_FILE` at startup; probes `GET /user` in background (10 s timeout) without blocking HTTP/tool readiness. Pending state returns 503 `initializing`; failures return configuration error naming `HARNX_REVIEW_GITHUB_TOKEN_FILE`.
- `/api/auth/session` returns the actor and per-process CSRF token. Mutations require exact `Host`, `Origin`, and `x-csrf-token`; cross-site browser API reads are rejected.

**D4. Port and URL.**
- In local mode, bind first, then derive `public_base` from `listener.local_addr()`.
- Outgoing browser review and `/api/compare` URLs are rebased to the serving instance's `public_base`, stripping prior compare route prefixes.

**D5. Cache root.**
- Without explicit `--cache-root` in local mode, claims `i-<16hex>` under `<cache>/harnx-review/instances/` (or `--local-cache-base`, or `<temp>/harnx-review-<uid>` fallback on Unix) under `.instances.lock`, acquires `.owner.lock`, and scavenges exited siblings whose `.owner.lock` is free.

**D6. Toolset hosting.**
- Hosts `reviews` `Toolset` (`link`, `reply`, `resolve`) under `HARNX_SERVER_SCOPE` (default `shared`). Rejects calls without attested `invoking_session_id` and `invoking_session`.

**D7. Registration (`link`).**
- Opens pushed-commit review, reads `harnx_leases` `sessions/{storage_key}/lock`, chooses `WorkerTargeted` for `local-*` workers or `ClusterShared` (requires `--session-cluster`), and upserts in `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<head_sha>.s.<storage_key>` with generation tracking.

**D8. Delivery.**
- `ReviewStore::submit` / `mutate_changed` returns whether readiness changed and the committed snapshot.
- On readiness change for pushed-commit reviews, fans out one external/steering `NatsSession::enqueue_text` per matching-generation registration using deterministic `review-v1-<sha256>` admission id, skipping missing session metadata and falling back to header+URL above 64 KiB.

**D9. Reply and resolve authorization.**
- Requires matching registration row and generation, then calls `reply_submitted` / `complete_submitted` attributed to the session's `SessionRef`.

**D10. Per-repo installations (G1).**
- `Backend::App { installation_id: Option<u64> }` with `repo_id → installation_id` cache (30 min TTL, no negative caching) and per-installation single-flight token cache (refresh 5 min early, evict/retry on 401/404).

**D11. Dependency & release shard.**
- `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` (no feature gate) and gets its own `review` release shard in `.github/workflows/release.yaml`.

## Tasks

- [x] **T1** (`completed`): Optional installation id, per-repo resolution and per-installation token cache (PR 1). Polished token slot pruning comments and verification.
- [x] **T2** (`completed`): `linger` setting on worker-managed tool servers (PR 2). Implemented `ToolServerLinger`, `ServerReconciler` tests, and docs follow-up.
- [x] **T3** (`completed`): Tool-server-friendly local mode (PR 3, `dobesv/harnx-review-local-mode`). Implemented local mode, instance cache locking/scavenging, URL rebasing, security guards, `review-web` retry/UI support, and hardened parent lock + process tests.
- [x] **T4** (`completed`): In-process `reviews` toolset, registration, reply/resolve, pantheon wiring, and dedicated `review` release shard (PR 4).
- [x] **T5** (`closed`): Submit-triggered delivery (PR 4, stacked on PR 2 + PR 3).

## Decisions and learnings

- **T1 (per-repo installations):** `InstallationCache` uses `RepoContext::{ByName, ById, Repository}` with verified-read binding (`bind` after metadata check or `confirm_credential`) and single-flight `TokenSlots` pruned at `APP_TOKEN_SLOTS` (4096). `forget` only removes matching installation entries so concurrent refreshes are not clobbered.
- **T2 (per-server linger):** `ToolServerLinger` supports whole seconds (`0` stops immediately on release) or `never` (`Serialize` rejects sub-second durations). `ServerReconciler::sweep` skips slots with an in-flight start; crashed `linger: never` servers are not respawned until worker restart, so `quality-review.md` preserves the `review_*` bash fallback.
- **T3 (local mode & PR #3505 review fixes):**
  - `ReviewState::present` and `/api/compare` always rebase URLs (both local and hosted) via `compare_route` prefix stripping; `ReviewState.local_urls` was removed. Machine API stays unrebased until PR 4's `SubmittedReview::rebased`.
  - `cache/instances.rs` only scavenges `i-<16hex>` dirs when `owner_lock_free` succeeds (`Ok` or missing lock); `lock_parent` retries only `TryLockError::WouldBlock` via `parent_lock_acquired` and reports other errors immediately with the lock path.
  - `CacheLocation::default_instances` falls back to `<temp>/harnx-review-<euid>` on Unix; custom cache bases must remain private (not group-writable).
  - `RequestGuard` derives `Host`/`Origin` from `Url::origin().ascii_serialization()`, rejects cross-site browser API reads (`Sec-Fetch-Site`), and `review-web` retries `503 initializing` cleanly across unmount.
  - Sandbox note: `harnx-review` uses `.no_proxy()` on its reqwest client, so direct real-GitHub manual checks cannot run through a local proxy CA bundle and rely on mocked GitHub HTTP tests in the sandbox.
  - Post-PR #3505 follow-up fixes: hardened `lock_parent` contention retry vs immediate error reporting, kept the first instance's listener bound during the URL-rebasing test so port reuse cannot race, made the missing-token test retry only `503 initializing`, and let the hosted test child bind `--addr 127.0.0.1:0` and parse its stderr listen line.
- **T4 & T5 (PR 4 stack):** Linking `harnx-runtime` pushed the combined worker release shard past ~16.5 GB RSS on 16 GB runners, so `harnx-review` moved to its own `review` release shard. `--list-tools --format json` is handled before clap parsing so `harnx config check` validates `reviews.yaml`. Delivery always rebases prompt URLs to `public_base`, uses `NatsSession::new_with_resolved_replicas` (the only core visibility change), and builds payloads from the committed snapshot.
