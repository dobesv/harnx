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
- **D-U2.** harnx-review is itself the tool server, spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the actual bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** If the 60 s linger is a problem, make it configurable so it can be extended or disabled. It is a problem, because linger counts from turn end, so this is in scope.

**Agent choices**

- **D1. Per-server linger.** Optional `linger` field on `ToolServerConfig` (seconds or `never`). `ServerReconciler::sweep` uses the per-server value; `reviews.yaml` sets `never`.
- **D2. NATS in tool-server mode, and the enablement boundary.** Local mode gets NATS from `HARNX_NATS_*`. Native tool hosting, registration and delivery are opt-in (always on in local mode; `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS` for `--auth-config`).
- **D3. Local mode.** `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`: loopback `--addr` only; rejects `--public-base`, `--auth-config` and App credentials; unmounts OAuth and machine routes. Requires a PAT (`--github-token-file`), read once into memory. Background `GET /user` probe (10 s timeout) resolves the single browser actor; callers see `initializing` until ready, or config error on failure/missing token without blocking startup. `/api/auth/session` returns actor and per-process CSRF token. Exact `Host`, `Origin` and CSRF checks stay.
- **D4. Port and URL.** In local mode, bind first, derive `public_base` from `listener.local_addr()`, and rebuild outgoing review URLs from the current instance's base.
- **D5. Cache root.** In local mode without `--cache-root`, use a per-instance directory under a shared parent in the OS cache dir (or `--local-cache-base`), coordinating creation and stale-dir scavenging under `.instances.lock` + `.owner.lock`.
- **D6. Toolset hosting.** Host `reviews` `Toolset` (`link`, `reply`, `resolve`) via `harnx_toolset_server`, scoped by `HARNX_SERVER_SCOPE`. Reject calls missing attested `invoking_session_id`/`invoking_session`.
- **D7. Registration (`link`).** Open/create pushed-commit review, read `harnx_leases` `sessions/{storage_key}/lock` for `worker_id`, pick `WorkerTargeted` (`local-*`) or `ClusterShared` (`--session-cluster`), upsert `r.<repo_id>.pushed.<head_sha>.s.<storage_key>` in `harnx_review_registrations` (30d TTL, generation-checked).
- **D8. Delivery.** `ReviewStore::submit` returns selection-changed flag, committed snapshot and numeric revision. For pushed-commit reviews with changed selection (including 0-comment approval), iterate matching-generation registrations, look up `SessionMetadataStore::get`, enqueue unfenced user `Message` via `NatsSession::new_with_resolved_replicas(...).with_external_admission().with_admission_id(id).with_steering_admission().enqueue_text(text)`. Per-recipient error isolation; 64 KiB prompt cap with fallback summary.
- **D9. Reply and resolve authorization.** Require matching registration row and generation for `(repo_id, head_sha, storage_key)`, then delegate to `reply_submitted` / `complete_submitted`.
- **D10. Per-repo installations (G1).** `Backend::App { installation_id: Option<u64> }`, `repo_id → installation_id` cache (~30 min TTL, no negative caching), per-installation token slots with early refresh and 401/404 retry, `RepoContext` threaded through credential call sites.
- **D11. Dependency.** `harnx-review` depends on `harnx-runtime`, `harnx-toolset` and `harnx-toolset-server` without a feature gate.

## Tasks

### Phase A: per-repository GitHub App installations (PR 1)
- [x] **T1** (`completed`): Optional installation id, per-repo resolution and per-installation token cache.
  - Branch `dobesv/harnx-review-per-repo-installations` from `origin/main` (delivered; Aristarchus APPROVE; nextest 171/171, clippy clean, docs + changeset added).
  - Summary: `github/installations.rs` (`RepoContext`, `InstallationCache`); `/repos/{owner}/{repo}/installation` for name-first flows, `/repositories/{id}/installation` for id-only misses; bindings only published after verified metadata reads; 403/404/401 cache eviction and single retry; 5-minute refresh threshold.

### Phase B: per-server linger (PR 2)
- [x] **T2** (`completed`): `linger` setting on worker-managed tool servers.
  - Branch `dobesv/tool-server-linger` from `origin/main` (delivered; Aristarchus APPROVE; reconciler tests + docs + changeset `harnx`/`pantheon`/`coding` added).
  - Summary: `ToolServerLinger::{After(Duration), Never}` in `config/tool_servers_split.rs`; `ServerReconciler::sweep` respects per-server linger using `tokio::time::Instant`.

### Phase C: harnx-review as tool server, registration and delivery
- [ ] **T3** (`in_progress`, PR 3): Tool-server-friendly local mode.
  - Branch `dobesv/harnx-review-local-mode` from `origin/main`.
  - Files: `crates/harnx-review/src/{config,main,lib,http,http/assets,http/comparison,cache,cache/instances,cache/privacy,github,github/credentials,local,local/access,local/routes,local/settings,reviews/api,reviews/api/browser,reviews/events,reviews/model}.rs`, integration tests, `crates/harnx-review/README.md`, `docs/deployment/review.md`, `review-web/`, `.config/nextest.toml`, `.changeset/review-local-mode.md`.
- [ ] **T4** (`blocked`, PR 4 with T5): In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring.
  - Stacked on T2 + T3. Code complete in working tree (`reviews/registrations.rs`, `tools.rs`, `tools/specs.rs`, `tool_servers/reviews.yaml`, `atlas.md`, `sisyphus.md`, `quality-review.md`). Blocked on user decision regarding release-shard link peak RSS (~16.5 GB on 16 GB runners when linking `harnx-runtime`).
- [ ] **T5** (`pending`, PR 4 with T4): Submit-triggered delivery (`delivery.rs`, `ReviewStore::submit` readiness signal, `NatsSession::new_with_resolved_replicas` `pub`).

## Decisions and learnings

- **Repo & NATS conventions:** Async Tokio + `anyhow`, MIT OR Apache-2.0 headers, `Value::sort_all_objects()` before JSON hashing, `cargo nextest run` / `cargo xtask test` (never `cargo test`), changesets for user-visible changes (`pantheon:` key when `packages/pantheon/**` changes). `Config.nats_routing` stays per-binary at bootstrap; leader reads use `harnx_nats_common::leader_reads::retry_transient`.
- **Environment:** On this host, prefix Cargo commands with `PROTOC=/usr/bin/protoc` (vendored protoc fails with permission denied). Full `harnx-runtime` nextest requires `cargo build --workspace` first so sibling binaries exist. In the sandbox, `harnx-review` cannot hit real GitHub directly because `.no_proxy()` bypasses the injecting proxy and `SSL_CERT_FILE` trusts the proxy CA, so live-GitHub manual checks run outside the sandbox.
- **T1 (installations):** Lookup is candidate-only; bindings publish only after verified metadata checks. Automatic mode trusts every installation of the App (documented). Follow-up `melpomene-F1` (403 vs 404 oracle in machine URL) left out of scope.
- **T2 (linger):** `linger: <seconds> | never | null/~`. Crashed `linger: never` servers are not respawned until worker restart because crash handling clears registrations while the reconciler slot never expires; `quality-review.md` must keep the bash `review_*` fallback.
- **T3 (local mode) design & PR 4 hooks:**
  - `LocalRuntime { service, store, access, nats, addr }` exposes `nats`, `store`, and `access.settled()` / `actor()` for T4/T5.
  - `ReviewState` separates browser review routes (`Arc<dyn ReviewAccess>`) from hosted `ReviewApi` machine routes.
  - `Backend::Pat(Option<Secret>)` holds the local PAT in memory once; `GET /user` runs in a 10 s background probe without delaying HTTP startup.
  - `InstanceClaim` creates `i-<16hex>` under `<cache dir>/harnx-review/instances/` (or `--local-cache-base`, used by tests instead of `XDG_CACHE_HOME`) while holding `.instances.lock`, acquires `.owner.lock`, then scavenges siblings whose owner lock is free. Base permission checks accept sticky or private-group dirs and reject non-sticky world-writable dirs.
  - `RequestGuard` enforces exact `Host` on all requests, `Origin` + constant-time `x-csrf-token` on mutations, and rejects browser cross-site API reads. `review-web` retries `initializing` responses with backoff and hides sign-in/out when `auth_required` is false.
  - Follow-ups noted for PR 4: add a header-free `LocalAccess::tool_grant` for tool handlers, add `SubmittedReview::rebased(public_base)`, and handle hosted `/review/` path prefixes when rebasing URLs.
- **T4 (LTO memory finding):** Linking `harnx-runtime` into `harnx-review` raises its fat-LTO release binary from 40.8 MB (1.91 GB peak RSS) to 56.2 MB (5.22 GB peak RSS), pushing the combined `worker` release shard at `-j 4` to ~16.5 GB against 16 GB CI runners. User decision pending on splitting the release shard, deferring `harnx-runtime` in T4, or accepting the cost.
