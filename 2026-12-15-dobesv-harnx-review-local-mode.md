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
- **D-U4.** If the 60 s linger is a problem, make it configurable so it can be extended or disabled. It is a problem, because linger counts from turn end, so this is in scope.

**Agent choices**

**D1. Per-server linger.**
- Add an optional `linger` field to `ToolServerConfig`: a number of seconds or `never`.
- `ServerReconciler::sweep` uses the per-server value. `reviews.yaml` sets `never`.

**D2. NATS in tool-server mode, and the enablement boundary.**
- Local mode (D3) gets NATS from `harnx_nats_common::connect::NatsEndpoint::from_env()` (`HARNX_NATS_*`) and builds `ReviewStore` on it.
- Native tool hosting, registration and delivery (D6–D9) are opt-in (`--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS` for `--auth-config`; always on in local mode).

**D3. Local mode (D-U3).**
- New flag `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`.
- Refuses non-loopback `--addr`, `--public-base`, `--auth-config`, machine grants, and App credentials. OAuth (`auth/*`) and machine (`api/machine/*`) routes are unmounted.
- Reads the PAT (`--github-token-file`) once into memory; probes `GET /user` in a background task (10 s timeout) without delaying HTTP or tool registration. Until settled, actor-dependent calls return `initializing`.
- Missing token file or failed `GET /user` still lets the server start and returns a clear configuration error naming `HARNX_REVIEW_GITHUB_TOKEN_FILE`.
- `/api/auth/session` returns that actor and a per-process CSRF token; Origin, CSRF, and exact loopback `Host` checks apply.

**D4. Port and URL.**
- In local mode, bind first and derive `public_base` from `listener.local_addr()`.
- Outgoing browser review URLs and `/api/compare` URLs are rebased to the active instance's `public_base`.

**D5. Cache root.**
- Without `--cache-root`, local mode creates an `i-<16hex>` directory under `<cache>/harnx-review/instances/` under an exclusive `.instances.lock`, acquires `.owner.lock` via `Cache::new`, and scavenges exited siblings whose `.owner.lock` is free before releasing `.instances.lock`.

**D6. Toolset hosting.**
- Hosts a `Toolset` named `reviews` in-process via `harnx_toolset_server`, scoped by `HARNX_SERVER_SCOPE` (default `shared`), exposing `reviews_link`, `reviews_reply`, and `reviews_resolve`. Rejects calls without attested `invoking_session_id` and `invoking_session`.

**D7. Registration (`link`).**
- Opens/creates a pushed-commit review, reads `harnx_leases` `sessions/{storage_key}/lock` for `worker_id` (`local-*` → `WorkerTargeted`, otherwise `ClusterShared` with `--session-cluster`), and stores the registration row in `harnx_review_registrations` keyed by `(repo_id, head_sha, storage_key)` with `generation`.

**D8. Delivery.**
- When `ReviewStore::submit` changes readiness on a pushed-commit review, delivers a user prompt built from the committed snapshot to matching-generation registrations using `NatsSession::new_with_resolved_replicas` with `.with_external_admission().with_admission_id(id).with_steering_admission().enqueue_text(text)`.
- Missing session metadata is skipped without creating a session. Errors and `activation_error` are logged without failing the submit or stopping delivery to other recipients. Prompts over 64 KiB fall back to header and URL.

**D9. Reply and resolve authorization.**
- Requires a registration row matching `(repo_id, head_sha, storage_key)` and `generation`, then delegates to `reply_submitted` / `complete_submitted`. Trust boundary is NATS credentials.

**D10. Per-repo installations (G1).**
- `Backend::App { installation_id: Option<u64> }` resolves installations via `/repos/{owner}/{repo}/installation` or `/repositories/{id}/installation` and caches tokens per installation id.

**D11. Dependency.**
- `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server`, and builds in its own release shard in `.github/workflows/release.yaml`.

## Tasks

- [x] **T1** (`completed`): Optional installation id, per-repo resolution and per-installation token cache (PR 1) — `dobesv/harnx-review-per-repo-installations`.
- [x] **T2** (`completed`): `linger` setting on worker-managed tool servers (PR 2) — `dobesv/tool-server-linger`.
- [x] **T3** (`completed`): Tool-server-friendly local mode (PR 3) — `dobesv/harnx-review-local-mode`.
- [x] **T4** (`completed`): In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring (PR 4) — `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.
- [x] **T5** (`closed`): Submit-triggered delivery (PR 4, with T4) — `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.

## Decisions and learnings

- **T1 (Per-repo App installations):** `github/installations.rs` implements `RepoContext` (`ByName`, `ById`, `Repository`), `InstallationCache` (single-flight token minting per installation id, 30-min `repo_id → installation_id` cache and name-hint cache, 5-min early refresh, pruning at `APP_TOKEN_SLOTS` = 4096), and `forget(repo, installation)` compare-and-delete on 404/mint failures. Lookup results are only bound after verified metadata reads (`authorize_with_token`, `authorize_id_with_token`, `confirm_credential`).
- **T2 (Per-server linger):** `ToolServerLinger` (`<whole seconds>` or `never`; `null`/`~` treated as unset) added to `ToolServerConfig` in `config/tool_servers_split.rs`; `ServerReconciler` uses `tokio::time::Instant` and skips idle stops when `linger` is `never` or a start is in flight. Abandoned starts (`started` false and sender dropped) reset the channel on the next `claim_or_wait` instead of staying stuck. Config is loaded at worker startup, so editing `linger` requires restarting the worker; crashed `never` servers are not automatically respawned.
- **T3 (Local mode & PR #3505 follow-ups):**
  - `LocalRuntime` / `LocalAccess` / `RequestGuard` implement `--local-mode` (`HARNX_REVIEW_LOCAL_MODE`), `--local-cache-base`, `Backend::Pat(Option<Secret>)`, background `GET /user` probe (10 s timeout, `initializing` -> `github_token_unavailable` / `github_identity_failed`), loopback `Host` + exact `Origin` + `x-csrf-token` checks, and cross-site read rejection.
  - `ReviewState::present` and `/api/compare` always rebase review/anchor URLs to the active `public_base` (stripping prior `/review/` prefixes via `compare_route`); hosted machine API stays unrebased until T5.
  - Unix cache default falls back to `<temp>/harnx-review-<euid>`. Parent lock retry only retries `TryLockError::WouldBlock`; sibling lock probing keeps dirs on unexpected I/O errors with a manual-cleanup warning.
  - Explicit `--cache-root` now calls `cache::instances::ensure_not_managed` (after `prepare_root`, before `lock_root`) to reject any path resolving to `.../harnx-review/instances/i-<16hex>` unless claimed via `InstanceClaim`, closing the probe-and-remove race against an exited instance directory (CodeRabbit 4927023110).
  - Sandbox note: direct GitHub calls fail TLS/auth without the proxy, so real-GitHub manual checks require an unproxied host.
- **T4 & T5 (In-process toolset, delivery, and release shard):**
  - Linking `harnx-runtime` raised `harnx-review` fat-LTO release link RSS from 1.91 GB to 5.22 GB (pushing the shared worker shard to ~16.5 GB on 16 GB runners), so `harnx-review` was moved to its own `review` shard in `.github/workflows/release.yaml` (workflow-only change approved by the user).
  - Added `--list-tools --format json` pre-parse support so `harnx config check` validates `packages/pantheon/tool_servers/reviews.yaml`.
  - `Registration.session_created_at` binds registrations to session incarnations so recreated sessions do not inherit old links.
  - `delivery.rs` spawns submit delivery from `ReviewStore::submit` when readiness changes on a pushed-commit target, uses read-only `SessionMetadataStore` lookups, and publishes via `NatsSession::new_with_resolved_replicas` (made `pub` in `harnx-runtime`) with deterministic `review-v1-<sha256>` admission IDs.
  - Test broker disk storage was raised to 1 GiB so the 512 MiB review buckets leave room for `harnx_tool_registry` and session logs.
