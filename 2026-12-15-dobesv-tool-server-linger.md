# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, reviews_link registration, submit→prompt delivery via NatsSession::enqueue_text, reviews_reply/resolve, per-repo App installations.

## Overview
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
Sources: Metis, Pytheas, Oracle, and Librarian at `090bafb33` on `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.

**Conventions**
- Run tests with `cargo nextest run` / `cargo xtask test`, never `cargo test`.
- Every file needs a license header.
- Add a changeset for user-visible changes, with a `pantheon:` key when `packages/pantheon/**` changes. See `AGENTS.md`, `crates/AGENTS.md` and `crates/harnx-runtime/AGENTS.md`.
- Use `harnx_nats_common::leader_reads` for reads right after KV writes (`docs/development/nats.md`).
- New harnx-review KV buckets follow `crates/harnx-review/src/kv.rs`.

**harnx-review today**
- *Config.* CLI flags and `HARNX_REVIEW_*` env are in `crates/harnx-review/src/config.rs`.
  - `--addr` defaults to `127.0.0.1:8086`. `--public-base` defaults to `http://127.0.0.1:8086/`. `validate_public_base` allows `http` only for loopback hosts.
  - `--cache-root` defaults to `.harnx-review-cache`. `Cache::new` takes an exclusive `<cache_root>/.owner.lock` (`cache.rs`, `cache/privacy.rs`), so two processes can't share one cache root.
  - GitHub backend: either `--github-token-file`, or all three of `--github-app-id`, `--github-installation-id` and `--github-private-key-file`. Startup fails without one (`GithubArgs::into_backend`). Credentials come only from files, never from arguments.
- *Startup order.* `main.rs` builds `Service` and `Auth` from `public_base` before `TcpListener::bind(addr)`. Port 0 binds, but URLs still use the configured base.
- *Where URLs come from.* Every URL comes from `ServiceConfig::public_base`, never from the request `Host`. That includes `Service::snapshot_url` (`service/comparison.rs`), the machine `submitted_response`, the auth callback, the Origin check, cookie path/Secure flag, `<base href>` and `/api/config`.
- *Stored URLs.* `ReviewDoc.url` is persisted at first open (`reviews/store.rs` `open_review`).
- *Auth.*
  - `--auth-config` (`auth/config.rs`, `deny_unknown_fields`) holds NATS settings (`nats_url`, creds file, TLS, `nats_replicas`), the OAuth `provider`/`client_id`/secret, the keyring and `machines`.
  - Without it, `startup.rs` connects no NATS, `reviews` is `None` and access is `DenyAccess`: content routes return 401.
  - Browser access checks the user's OAuth token and the backend credential (`auth/authorization.rs`), plus Origin and `x-csrf-token` on mutations (`auth/security.rs`, `auth/browser.rs`).
  - No no-auth mode exists.
  - harnx-review never reads `HARNX_NATS_*`. NATS settings come only from `auth.json` (`auth/bootstrap.rs`).
- *KV.* Review state is JetStream KV only: `harnx_review_documents`, `_viewed`, `_oauth_flows` and `_browser_sessions` (`reviews/store.rs`, `kv.rs`). Every instance asserts identical bucket policy at startup.
- *Other instance behavior.* SSE uses per-connection ephemeral consumers. The hourly sweep uses revision-checked deletes, so it's safe with many instances. Nothing runs only on a leader.
- *Submit path.* `ReviewStore::submit` (`reviews/mutation.rs`) returns `Result<ReviewVersion>`. Its `mutate` closure returns `Ok(false)` for an identical selection, but the bool is discarded. `ReviewStore::submitted` (`reviews/projection.rs`) gives `SubmittedReview`. Machine handlers in `reviews/api/machine.rs` cap responses at 64 KiB.
- *Packaging.* Standalone binary built in `.github/workflows/release.yaml` (`worker` shard) and included in `docker/harnx.Dockerfile`.

**GitHub credentials & Tool servers & Admission**
- `Backend::App { installation_id }` (`github/credentials.rs`) with single cached token (`github.rs`); `GET /repositories/{id}/installation` works with App JWT (undocumented; `GET /repos/{owner}/{repo}/installation` is documented). Tokens last 1 h; refresh early and evict/retry on 401.
- `ToolServerConfig` (`crates/harnx-runtime/src/config/tool_servers_split.rs`) and `ServerReconciler` (`nats_worker/server_reconciler.rs`) previously used a single worker-wide `tool_server_linger` (default 60 s).
- `NatsSession::enqueue_text` (`nats_session.rs`) supports `.with_external_admission()`, `.with_admission_id(id)`, and `.with_steering_admission()`. Local workers consume `LOCAL_WORK_NOTIFY_V2` (`WorkerTargeted`), never `WORK_NOTIFY___local__` (`ClusterShared`). `SessionWatcher` + `on_user_message: terminate` already cancel waits on foreign user messages.

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

**User decisions**
- **D-U1.** Smallest change. Mirror existing prompt behavior when the worker is dead or absent. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** harnx-review is itself the tool server, spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the real bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** Make tool-server linger configurable so it can be extended or disabled.

**Agent choices (Daedalus)**
- **D1. Per-server linger:** Optional `linger` field on `ToolServerConfig` (`<seconds>` or `never`; unset uses worker-wide `tool_server_linger`). `ServerReconciler::sweep` uses per-server value; `reviews.yaml` sets `never`.
- **D2. NATS & enablement boundary:** Local mode uses `NatsEndpoint::from_env()` (`HARNX_NATS_*`). Native tool hosting/registration/delivery are opt-in (always on in local mode; explicit flag such as `--harnx-tools` for `--auth-config`).
- **D3. Local mode:** Loopback `--addr` only; rejects `--public-base`, `--auth-config`, machine grants, and App credentials. Unmounts OAuth/machine routes. Requires PAT (`--github-token-file`), read once at startup; background `GET /user` probe (10 s timeout) sets browser actor without delaying startup/tool registration. Host/Origin/CSRF checks stay.
- **D4. Port and URL:** In local mode, bind first, derive `public_base` from `listener.local_addr()`, and rebuild outgoing URLs from the current instance's base.
- **D5. Cache root:** Per-instance directory under `<cache>/harnx-review/instances/<random>` coordinated and scavenged at startup via `.instances.lock` + `.owner.lock`.
- **D6. Toolset hosting:** Host `reviews` `Toolset` (`link`, `reply`, `resolve` -> `reviews_link`, `reviews_reply`, `reviews_resolve`) via `harnx_toolset_server::serve_with_shutdown` under `HARNX_SERVER_SCOPE`. Reject calls without `invoking_session_id`/`invoking_session`.
- **D7. Registration (`link`):** Open/create pushed-commit review, read `harnx_leases` `sessions/{storage_key}/lock` for `worker_id` (`local-…` -> `WorkerTargeted`, else `ClusterShared` via `--session-cluster`), upsert into `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<head_sha_lowercase>.s.<storage_key>` with `generation`.
- **D8. Delivery:** On pushed-commit submit where submitter's readiness selection changed, project committed snapshot (or approval if zero comments) and call `NatsSession::new_with_resolved_replicas` + `.with_external_admission().with_admission_id(id).with_steering_admission().enqueue_text(text)` independently per matching-generation registration whose `SessionMetadataStore::get` exists. Fall back to header+URL above 64 KiB.
- **D9. Reply and resolve authorization:** Require matching registration `(repo_id, head_sha, storage_key)` with matching `generation`, then call `reply_submitted` / `complete_submitted`.
- **D10. Per-repo installations:** `Backend::App { installation_id: Option<u64> }`, `repo_id → installation_id` cache (~30 min TTL, evict on repo 404), `installation_id → CachedToken` single-flight map (evict on 401). `RepoContext` threaded through credential callers.
- **D11. Dependency:** `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` with no feature gate.

## Tasks and Statuses

- **[in_progress] T1: Optional installation id, per-repo resolution and per-installation token cache (PR 1)**
  - Branch `dobesv/harnx-review-per-repo-installations` from `origin/main`.
  - Implemented (uncommitted in worktree): `nextest` 171/171 pass, `clippy` clean, docs + changeset added.
- **[closed] T2: per-server linger setting on worker-managed tool servers (PR 2)**
  - Branch `dobesv/tool-server-linger` from `origin/main`.
  - Summary: Approved-review documentation follow-up done; checks passed.
- **[in_progress] T3: harnx-review tool-server-friendly local mode (PR 3)**
  - Branch `dobesv/harnx-review-local-mode` from `origin/main`.
- **[pending] T4: in-process reviews toolset, registration, reply/resolve, pantheon wiring (PR 4)**
  - Branch `dobesv/harnx-review-deliver-submitted-reviews-into-harn` stacked on T2+T3.
- **[pending] T5: submit-triggered delivery (PR 4, with T4)**
  - Same branch as T4.

## Decisions and learnings

- **Approved user/design scope:** Smallest change (D-U1), `harnx-review` itself as worker-managed tool server (D-U2), optional no-login localhost mode (D-U3), configurable per-server linger (D-U4). Superseded earlier alternatives (separate tools/protocol crates, request/reply service, `auth.json` managed-broker mode, `LocalBroker` extraction).
- **Local build environment:** On this host, `cargo build --workspace` needs `PROTOC=/usr/bin/protoc` to avoid vendored `protoc` permission errors. Full `cargo nextest run -p harnx-runtime` requires sibling workspace binaries built first (`cargo build --workspace`).
- **T1 implementation decisions:** Added `crates/harnx-review/src/github/installations.rs` (`RepoContext`, `InstallationCache`, single-flight token slots). Added a 30 min lowercase owner/name hint cache so per-request authorize avoids repeated JWT lookups, while still binding `repo_id` only after token-verified repo metadata reads. Re-resolves 404 only when binding came from cache; git fetch failure drops both token and binding. Unified App token early-refresh threshold to 5 min (`policy::APP_TOKEN_REFRESH_SECONDS`).
- **T2 implementation & review learnings (PR 2):**
  - Added `ToolServerLinger { After(Duration), Never }` and `ToolServerConfig.linger: Option<ToolServerLinger>` in `crates/harnx-runtime/src/config/tool_servers_split.rs` (`linger: <whole seconds>` or `linger: never`; `null`/`~`/unset uses worker-wide `tool_server_linger`, default 60 s; `0` stops on release; negative/fractional/other words rejected).
  - `Slot::Running` in `ServerReconciler` (`crates/harnx-runtime/src/nats_worker/server_reconciler.rs`) resolves `linger` at slot creation (`linger_for`), and switched to `tokio::time::Instant` so reconciler tests use `start_paused` + `advance`.
  - Reconciler has no explicit shutdown method; worker shutdown drops the reconciler/launcher and `ToolServerSupervisor` children are `kill_on_drop`.
  - Implications for T4 (`reviews.yaml`): a crashed `linger: never` server is not respawned until the worker restarts (crash handling removes registrations while the reconciler slot never expires), so `quality-review.md` must keep the bash `review_*` fallback when `reviews_*` tools are missing. `never` starts on first use (one instance per worker) and reads `linger` at slot creation.
  - Documentation and changeset updated after review approval: `docs/configuration/tool-servers.md`, `docs/development/tool-servers.md`, `docs/nats/workers.md`, `packages/coding/README.md`, `packages/pantheon/README.md`, `.changeset/tool-server-linger.md` (`harnx: minor`, `pantheon: patch`, `coding: patch`).
