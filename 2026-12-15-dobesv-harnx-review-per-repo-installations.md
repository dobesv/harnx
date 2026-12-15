# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, reviews_link registration, submit→prompt delivery via NatsSession::enqueue_text, reviews_reply/resolve, per-repo App installations.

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
- **Conventions:** Run tests with `cargo nextest run` / `cargo xtask test`, never `cargo test`. Every file needs a license header. Add a changeset for user-visible changes, with `pantheon:` when `packages/pantheon/**` changes. Use `harnx_nats_common::leader_reads` for reads right after KV writes (`docs/development/nats.md`). New harnx-review KV buckets follow `crates/harnx-review/src/kv.rs`.
- **harnx-review:** Config in `crates/harnx-review/src/config.rs`; URLs built from `ServiceConfig::public_base`; JetStream KV buckets `harnx_review_documents`, `_viewed`, `_oauth_flows`, `_browser_sessions`; SSE per-connection ephemeral consumers; standalone binary packaged in `release.yaml` and `docker/harnx.Dockerfile`.
- **GitHub credentials:** `Backend::App`, `GET /repos/{owner}/{repo}/installation` (documented) and `GET /repositories/{id}/installation` (undocumented). Tokens last 1 h; refresh early and retry once on 401; no negative caching.
- **Tool servers:** `ToolServerConfig`, `spawn_tool_server`, `ServerReconciler` (`tool_server_linger` default 60 s), `harnx_toolset_server::serve_with_shutdown`, `ToolInvocationContext` (`invoking_session_id`, `invoking_session`, `user_id`).
- **Admission:** `NatsSession::enqueue_text` with `.with_external_admission()`, `.with_admission_id(id)`, `.with_steering_admission()`. Local workers use `WorkerTargeted` on `LOCAL_WORK_NOTIFY_V2` (`__local__`), never `ClusterShared` on `__local__`.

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
- **D1. Per-server linger:** Optional `linger` field on `ToolServerConfig` (seconds or `never`). `ServerReconciler::sweep` uses the per-server value; `reviews.yaml` sets `never`.
- **D2. NATS in tool-server mode & enablement:** Local mode uses `NatsEndpoint::from_env()`. Native tools/delivery are always on in local mode, opt-in via `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS` for `--auth-config`.
- **D3. Local mode:** Loopback `--addr` only; rejects `--public-base`, `--auth-config`, machine grants, App credentials; unmounts OAuth and machine routes. In-memory PAT from `--github-token-file` with 10 s background `GET /user` identity probe; Host, Origin, CSRF checks; missing token still starts tool server and reports config error on calls.
- **D4. Port and URL:** Bind first in local mode and derive `public_base` from `listener.local_addr()`. Rebuild outgoing review URLs from the current instance's base.
- **D5. Cache root:** Per-instance cache dir under `<cache>/harnx-review/instances/<random>` coordinated with `.instances.lock` and `.owner.lock` scavenging.
- **D6. Toolset hosting:** `Toolset` named `reviews` hosted in-process via `harnx_toolset_server::serve_with_shutdown` under `HARNX_SERVER_SCOPE` (`reviews_link`, `reviews_reply`, `reviews_resolve`), requiring attested `invoking_session_id` and `invoking_session`.
- **D7. Registration (`link`):** Pushed-commit reviews only; reads `harnx_leases` `sessions/{storage_key}/lock` for `worker_id` (`local-` → `WorkerTargeted`, else `ClusterShared` with `--session-cluster`). Bucket `harnx_review_registrations`, key `r.<repo_id>.pushed.<head_sha_lowercase>.s.<storage_key>`, fenced by review `generation`.
- **D8. Delivery:** On `ReviewStore::submit` readiness change for pushed-commit reviews, project committed snapshot (or approval when 0 comments, or fallback when > 64 KiB), list matching-generation registrations, look up `SessionMetadataStore::get`, enqueue via `NatsSession::new_with_resolved_replicas` with deterministic `review-v1-...` admission id. Independent per recipient; log errors and `activation_error`.
- **D9. Reply and resolve authorization:** Require registration row with matching `(repo_id, head_sha, storage_key)` and `generation`, then call `reply_submitted` / `complete_submitted`. Trust boundary is NATS credentials.
- **D10. Per-repo installations (G1):** `Backend::App { installation_id: Option<u64> }`, 30 min positive `repo_id → installation_id` cache (no negative caching, re-resolve once on 404), single-flight `installation_id → CachedToken` map (early refresh, evict and retry once on 401). `RepoContext` (`ByName`, `ById`, `Repository`) threaded through call sites; `/repos/{owner}/{repo}/installation` for name-first, `/repositories/{id}/installation` behind one helper for id-only.
- **D11. Dependency:** harnx-review depends on `harnx-runtime`, `harnx-toolset`, `harnx-toolset-server` with no feature gate.

## Prerequisites
- No blockers. Phase A is independent. T2 (linger) is independent. T3 needs nothing else; T4 needs T2 and T3; T5 needs T4.
- Users of local mode need a GitHub PAT file (`HARNX_REVIEW_GITHUB_TOKEN_FILE`).

## Tasks

### Phase A: per-repository GitHub App installations (PR 1)
- [x] **T1: Optional installation id, per-repo resolution and per-installation token cache** (`completed`)
  - Summary: Polish per-installation token slot pruning comments and rename closure binding; verified requested checks.
  - Scope: Phase A / D10 on branch `dobesv/harnx-review-per-repo-installations`.

### Phase B: per-server linger (PR 2)
- [x] **T2: `linger` setting on worker-managed tool servers** (`completed`)
  - Summary: Approved-review documentation follow-up done; checks passed.
  - Scope: Phase B / D1 on branch `dobesv/tool-server-linger`.

### Phase C: harnx-review as tool server, registration and delivery
- [x] **T3: Tool-server-friendly local mode** (`completed`)
  - Summary: Aristarchus APPROVE; delivered as `60d9e8e52` on `dobesv/harnx-review-local-mode`. Windows cfg paths first compiled by CI.
  - Scope: Phase C T3 / D2–D5.
- [x] **T4: In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring** (`completed`)
  - Summary: Argus PASS; committed `2aef9b9af` and pushed to `dobesv/harnx-review-deliver-submitted-reviews-into-harn` (on T2 `24ba241f6` + merge of T3 `60d9e8e52`).
  - Scope: T4 / D6, D7, D9, D11.
- [ ] **T5: Submit-triggered delivery** (`active`)
  - Scope: T5 / D8 on the same branch as T4.

## Success Criteria
- **G1 (T1):** mock tests serve repos from two installations, and single-installation configs are unchanged.
- **G3 (T2):** a reconciler test with controlled time shows that a `linger: never` server survives well past the default linger after its last turn, and still stops on worker shutdown.
- **Manual end-to-end procedure (G2, G4–G7; T3–T5):** run with installed `harnx`, `harnx-worker`, and `harnx-review`, Pantheon `reviews.yaml`, `HARNX_REVIEW_GITHUB_TOKEN_FILE`, no `nats-server`, and no `auth.json` against a scratch branch: verify `reviews_link`, no-login review UI, `wait_for_pr_stable` new-message termination on submit, post-linger new-turn delivery on resubmit, `reviews_reply` + `reviews_resolve`, multi-frontend delivery, and clean process exit on TUI exit.
- **G8:** existing machine API and auth tests pass unchanged, bash review tools are untouched, and `cargo xtask test` is green.

## Decisions and learnings

- **Architecture & release shard:** Rather than keeping a separate tools/bridge crate or adding a feature gate, `harnx-review` links `harnx-runtime` directly. Because linking `harnx-runtime` pushes the `worker` release shard peak RSS from ~13 GB to ~16.5 GB against 16 GB runners (and `harnx-review` release RSS from 1.91 GB to 5.22 GB, binary 40.8 MB to 56.2 MB), the user approved moving `harnx-review` into its own `review` shard in `.github/workflows/release.yaml` (implemented in T4).
- **T1 (per-repo App installations):**
  - Added `crates/harnx-review/src/github/installations.rs` (`RepoContext`, `Credential`, `InstallationCache`, `InstallationBindings`) with `Github::installation_for_repository_id` isolating `GET /repositories/{id}/installation`.
  - Added a 30-minute case-insensitive name-hint cache so per-request name-first `authorize` does not repeat JWT lookups, while `repo_id → installation_id` bindings are published only after a verified repository read (`authorize_with_token`, `authorize_id_with_token`, or `confirm_credential`).
  - Stale cached bindings or deleted installations (404/403 on mint or repo read, excluding rate-limit 403/429) call `InstallationBindings::forget(repo, installation)` only if the map still points to the failed installation, then re-resolve once; fresh lookup failures return 502 without retry. Cache insertion updates existing keys in place and evicts expired entries plus the oldest 1/16 (`APP_INSTALLATION_CACHE_EVICT_FRACTION`) when full.
  - `TokenSlots::slot` prunes unheld slots (`Arc::strong_count == 1`) without a reusable token once the map reaches `APP_TOKEN_SLOTS` (4096), proceeding with insertion if nothing is prunable. Refresh threshold is 5 minutes (`APP_TOKEN_REFRESH_SECONDS`) for both looked-up and explicit installation IDs.
  - PR #3503 review follow-ups: declined negative caching (service lookup runs only after user-token repo access, so per-user/global rate limiting would be the real control) and declined re-resolving on non-rate-limit 403 repo errors (permission denial, not stale binding); left pre-existing `melpomene-F1` (403/404 status difference on `POST api/machine/url`) as out-of-scope follow-up.
- **T2 (per-server linger):**
  - Added `ToolServerLinger { After(Duration), Never }` (`linger: <whole seconds>` or `linger: never`, `null`/`~` = unset) to `ToolServerConfig` and resolved per-slot in `ServerReconciler` using `tokio::time::Instant`.
  - Documented that crashed `linger: never` servers are not respawned until worker restart because crash handling removes registrations while the reconciler slot never expires; `reviews.yaml` retains bash `review_*` fallback.
- **T3 (local mode):**
  - Implemented `LocalSettings`, `LocalRuntime`, `LocalAccess`, `RequestGuard` (exact `Host`, `Origin`, constant-time `x-csrf-token`, `Sec-Fetch-Site`), `InstanceClaim` (`.instances.lock` + `.owner.lock` scavenging), `--local-cache-base`, and `ReviewAccess` trait.
  - Added `ReviewVersion::rebased` so local instances rewrite stored URLs to their bound port; noted `SubmittedReview::rebased` and stripping hosted `/review/` prefixes as follow-ups for PR 4.
  - Sandbox environment note: direct GitHub calls fail in sandboxed environments where `reqwest` uses `.no_proxy()` and `SSL_CERT_FILE` points at a proxy CA; live GitHub checks run in a normal environment.
- **T4 (tools & registration):**
  - Implemented `harnx_review_registrations` KV store (`reviews/registrations.rs`) and `reviews` toolset (`tools/{caller,dispatch,listing,specs}.rs`) with `--list-tools --format json` support for `harnx config check`, `--harnx-tools` opt-in for hosted `--auth-config`, and `packages/pantheon/tool_servers/reviews.yaml`.
  - Confirmed live worker spawn, tool discovery, and session-context routing with a mock OpenAI model up to the GitHub PAT check.
- **Local build & test learnings:** Prefix `cargo` commands with `PROTOC=/usr/bin/protoc` when vendored `protoc` is non-executable; build workspace binaries before running full `harnx-runtime` nextest suites; use `umask 077` for isolated test cache parent directories.
