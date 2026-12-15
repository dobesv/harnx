# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, reviews_link registration, submit→prompt delivery via NatsSession::enqueue_text, reviews_reply/resolve, per-repo App installations.

## Plan Overview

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

**Agent choices (Daedalus, with rationale)**

**D1. Per-server linger.**
- Add an optional `linger` field to `ToolServerConfig`: a number of whole seconds, or `never` (don't stop for idleness; stops only on worker shutdown).
- `ServerReconciler::sweep` uses the per-server value. `reviews.yaml` sets `never`.

**D2. NATS in tool-server mode, and the enablement boundary.**
- Local mode (D3) gets NATS from `NatsEndpoint::from_env()` (`HARNX_NATS_*`).
- Native tool hosting, registration and delivery (D6–D9) are always on in local mode, and opt-in via `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS` for `--auth-config` deployments.

**D3. Local mode (D-U3).**
- `--local-mode` / `HARNX_REVIEW_LOCAL_MODE` requires a loopback `--addr`, rejects `--public-base`, `--auth-config` and App credentials, and omits OAuth and machine routes.
- Reads the PAT from `--github-token-file` once into memory, runs a background `GET /user` probe (10 s timeout) without delaying tool registration, and protects requests with exact Host, Origin, and CSRF checks.

**D4. Port and URL.**
- In local mode, bind first and derive `public_base` from `listener.local_addr()`. Rebase outgoing browser and delivery URLs from the serving base.

**D5. Cache root.**
- In local mode without `--cache-root`, claim a per-instance `i-<hex>` directory under `<cache>/harnx-review/instances/` coordinated via `.instances.lock`, and scavenge dead siblings at startup.

**D6–D9. Toolset, registration, delivery, reply/resolve.**
- Host `Toolset` `reviews` (`reviews_link`, `reviews_reply`, `reviews_resolve`) under `HARNX_SERVER_SCOPE`.
- Store registrations in `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<head_sha>.s.<storage_key>`, validated against review generation and session incarnation (`created_at`).
- On readiness-changing submits for pushed commits, render feedback from the committed snapshot and enqueue via `NatsSession::new_with_resolved_replicas` with external + steering admission and a deterministic `review-v1-` admission id.
- Authorize `reviews_reply` and `reviews_resolve` via active registration row.

**D10. Per-repo installations (G1).**
- Make `--github-installation-id` optional; resolve via `/repos/{owner}/{repo}/installation` (name-first) or `/repositories/{id}/installation` (id-only), with per-installation token slots and bounded caching.

**D11. Dependency & release shard.**
- `harnx-review` links `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` directly, and moves into its own `review` release shard in `.github/workflows/release.yaml` to avoid exceeding 16 GB runner memory in the worker shard.

## Tasks

- [x] **T1 (completed):** Optional installation id, per-repo resolution and per-installation token cache (PR 1).
- [x] **T2 (completed):** `linger` setting on worker-managed tool servers (PR 2, PR #3504).
- [x] **T3 (completed):** Tool-server-friendly local mode (PR 3, PR #3505).
- [x] **T4 (completed):** In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring (PR 4).
- [x] **T5 (closed):** Submit-triggered delivery (PR 4, with T4).

## Decisions and learnings

- **T1 (Per-repo GitHub App installations):** Implemented `InstallationCache` with single-flight per-installation `Mutex` token slots, 30-min `repo_id → installation_id` bindings + lowercase name hints, verified-read binding only (no blind caching of unverified lookups), 401/403/404 eviction and single retry, and bounded slot pruning (`APP_TOKEN_SLOTS = 4096`).
- **T2 (Per-server linger, PR #3504):**
  - YAML spells `linger: <whole seconds>` or `linger: never` (unset/`null` uses worker `tool_server_linger`). Sub-second durations fail serialization instead of truncating.
  - `ServerReconciler` switched to `tokio::time::Instant` for paused-time testing (`tool_reconciler` and `tool_reconciler_race`). `SupervisorLauncher` moved to `server_reconciler/supervisor_launcher.rs` to stay under the 300-line module limit.
  - Slow-start / short-linger race: `sweep` skips slots whose start is still in flight.
  - Abandoned-start fix: `claim_reservation` timeout can drop a `Claim::Start` sender, closing the watch channel while still `false`. Under `linger: never` (or with users still joined), `sweep` never reaped the slot. `claim_or_wait` now checks `start_abandoned` (channel closure checked *before* reading the value, because `start_or_forget` sends `true` and drops the sender outside the state lock) and re-arms the slot while preserving joined users.
  - Docs clarify that `linger` edits require a worker restart (YAML is read once at worker startup) and crashed `linger: never` servers are not respawned until worker restart.
- **T3 (Local mode, PR #3505):**
  - Separated browser `ReviewState` and `ReviewAccess` trait (`Auth` vs `LocalAccess`). Added `--local-cache-base` for cross-platform tests.
  - Instance cache scavenger restricts to `i-<16 lowercase hex>`, treats only `WouldBlock` as live, and `Cache::new` rejects explicit `--cache-root` pointing inside managed `harnx-review/instances/` to avoid races with sibling scavenging.
  - `ReviewState::present` and `/api/compare` always rebase URLs via `compare_route` (stripping any hosted prefix).
- **T4 & T5 (Toolset, registration, delivery, release shard):**
  - Linking `harnx-runtime` raised `harnx-review` release LTO peak RSS from 1.91 GB to 5.22 GB (pushing the worker shard to ~16.5 GB on 16 GB runners), so user approved moving `harnx-review` to its own `review` release shard in `.github/workflows/release.yaml`.
  - Added `--list-tools --format json` support so `harnx config check` validates `packages/pantheon/tool_servers/reviews.yaml`.
  - Incarnation binding: `Registration.session_created_at` binds to `SessionMetadata.created_at` at `link` time; deleted/recreated sessions are skipped by delivery (`Prompted::Recreated`) and rejected on `reply`/`resolve`.
  - Delivery reads session metadata read-only (`get_key_value` + `from_store`), maps missing bucket/key to absent session without creating buckets, and surfaces unreadable bucket errors as `review_unavailable`.
  - Test broker `disk_storage` raised from 512 MiB to 1 GiB because review buckets reserve 512 MiB and tool registry/journal buckets need headroom (documented in `docs/deployment/review.md`).
