# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: `harnx-review` becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, `reviews_link` registration, submit-triggered prompt delivery via `NatsSession::enqueue_text`, `reviews_reply`/`reviews_resolve`, and per-repo GitHub App installations.

## Summary
Today, getting `harnx-review` feedback to an agent needs machine bearer keys with per-repo grants, and it only reaches agents that poll with `wait_for_pr_stable`. The GitHub App backend also handles one installation only. And running locally needs a separate `nats-server` plus GitHub OAuth setup.

This plan implements issue #3488 with a different shape agreed with the user: **`harnx-review` becomes a NATS tool server**. Locally, `harnx`'s worker spawns it like any other tool server (as with `harnx-plans-tools`). It joins the worker's NATS, serves the review web UI on a random loopback port without GitHub login, and hosts the review tools in-process. In the cloud it runs as one standalone deployment on an assigned port, with GitHub login as today.

Sessions register for a pushed commit through the `reviews_link` tool. When a reviewer submits, `harnx-review` appends the feedback to each registered session as an ordinary user prompt, using `harnx-runtime`'s existing public enqueue API. Native `reviews_reply` and `reviews_resolve` tools work through the same process. GitHub App installations are looked up per repository.

User guidance: avoid scope creep, behave like the existing message logic, and don't overhaul or harden core `harnx` libraries. Delivery while `harnx` isn't running is a minor case; whatever the existing logic does there is acceptable.

## Issue
https://github.com/dobesv/harnx/issues/3488

## Context

### Goals and Non-Goals
Goals (task references use these IDs):

- **G1 (issue item 5): per-repo App installations.**
  - `--github-installation-id` becomes optional.
  - Without it, `harnx-review` resolves the installation per repository with the App JWT and caches installation tokens per installation id.
  - With it, behavior is unchanged.
- **G2 (replaces issue item 1): `harnx-review` runs as a tool server.**
  - Runs as a worker-managed tool server from `packages/pantheon/tool_servers/reviews.yaml`.
  - Needs no separate `nats-server`, no `auth.json`, and no GitHub OAuth app locally.
  - Lives until its worker exits, which is when the frontend exits (see G3).
- **G3: per-server linger setting.** Worker-managed tool servers get an optional per-server linger setting, so `reviews.yaml` can say "never stop for idleness".
- **G4: local mode.**
  - Opt-in and loopback-only, with no browser GitHub login.
  - Binds port 0 and generates every URL from the address actually bound.
  - Gets NATS from the `HARNX_NATS_*` env the worker passes.
  - Each instance uses its own cache directory.
- **G5 (issue item 2): `reviews_link`.**
  - Returns the review link for a pushed commit and records `(repo_id, head_sha) -> session` in NATS KV.
  - Session identity comes only from the transport-attested `ToolInvocationContext`.
- **G6 (issue item 3): delivery on submit.**
  - Trigger: a reviewer's submit changes readiness.
  - `harnx-review` appends one ordinary user prompt to every session registered for that pushed head, with the submitted comments, quotes and review URL.
  - Delivery uses `NatsSession::enqueue_text` with external admission. There is no new log entry type.
  - A running `wait_for_pr_stable` terminates through the existing `on_user_message: terminate` path.
- **G7 (issue item 4): `reviews_reply` and `reviews_resolve`.**
  - Both are authorized by the calling session's registration.
  - Existing machine limits stay: submitted comments only, no edits, no submits on a reviewer's behalf.
- **G8 (compatibility).** Existing HTTP machine API, `MachineGrant`s, `auth.json`/OAuth deployments, bash `wait_for_pr_stable` and `review_*` tools, and standalone `harnx-review` CLI invocations keep working unchanged.

Non-goals (user decision D-U1):

- **No change to run-deadline or activation semantics.** A prompt appended while its frontend is closed stays in the log with the activation dropped, runs when the session reopens, and expires if older than the run limit.
- **No delivery outbox or reconciliation.**
- **No admission-crate extraction, runtime facade, or steering hardening.**
- **No `LocalBroker` crate extraction and no `auth.json` managed-broker mode.** Issue item 1's goal is met by G2 instead.
- **No removal of the bash review tools or the machine API.**
- **No special launcher in the frontends.**

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

**User decisions**
- **D-U1.** Smallest change. Mirror existing prompt behavior when the worker is dead or absent. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** `harnx-review` is itself the tool server. Locally it's spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the actual bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** Make tool-server linger configurable so it can be extended or disabled.
- **D-U5 (release shard).** Move `harnx-review` into its own release shard in `.github/workflows/release.yaml` so linking `harnx-runtime` does not overload the `worker` shard on 16 GB runners.

**Design choices (D1–D11)**
- **D1. Per-server linger:** Optional `linger` field on `ToolServerConfig` (`<whole seconds>` or `never`; unset falls back to worker `tool_server_linger`). `ServerReconciler::sweep` honors the per-server setting; `reviews.yaml` sets `never`.
- **D2. NATS & enablement boundary:** Local mode reads `NatsEndpoint::from_env()` (`HARNX_NATS_*`). Native tool hosting, registration, and delivery are opt-in (always on in local mode; enabled by `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS` for `--auth-config` deployments).
- **D3. Local mode:** `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`. Requires loopback `--addr`, rejects `--public-base`, `--auth-config`, and App credentials, and omits OAuth and machine routes. Reads `--github-token-file` once into memory, probes `GET /user` asynchronously (10 s timeout) without delaying HTTP/tool readiness, returns `initializing` until settled, serves actor + per-process CSRF token at `/api/auth/session`, and enforces Host/Origin/CSRF/Sec-Fetch-Site guards.
- **D4. Port and URL:** Local mode binds first and derives `public_base` from `listener.local_addr()`. Stored URLs are rebased to the active base in browser and `/api/compare` responses (including hosted deployments, stripping any prior prefix).
- **D5. Cache root:** Without `--cache-root`, local mode creates per-instance directories (`i-<16hex>`) under `<cache>/harnx-review/instances/` (with a private temp fallback `<temp>/harnx-review-<uid>` on Unix) and scavenges dead siblings under `.instances.lock`.
- **D6. Toolset hosting:** Hosts `reviews` toolset (`reviews_link`, `reviews_reply`, `reviews_resolve`) via `harnx_toolset_server`, scoped by `HARNX_SERVER_SCOPE` (`shared` default). Requires attested `invoking_session_id` and `invoking_session`.
- **D7. Registration (`link`):** Opens/creates pushed-commit review, reads worker route from `harnx_leases` (`local-` prefix -> `WorkerTargeted`, else `ClusterShared` with `--session-cluster`), and writes `Registration` to KV `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<sha>.s.<storage_key>` gated by review generation.
- **D8. Delivery:** When `ReviewStore::submit` changes readiness on a pushed-commit review, spawns delivery using the committed snapshot: lists matching-generation registrations, looks up `SessionMetadataStore::get`, calls `NatsSession::new_with_resolved_replicas` with external+steering admission and deterministic SHA-256 `review-v1-*` admission id. Missing metadata is skipped; errors and `activation_error` are logged per recipient without failing the HTTP submit or stopping fan-out. Prompts > 64 KiB fall back to header + URL.
- **D9. Reply/resolve authorization:** Requires a registration row matching `(repo_id, head_sha, storage_key)` and current `generation`, then delegates to `reply_submitted` / `complete_submitted`.
- **D10. Per-repo installations:** `Backend::App { installation_id: Option<u64> }`, `repo_id -> installation_id` cache (30 min TTL, no negative caching), per-installation single-flight `CachedToken` slots with 5 min early refresh, 401/404 retry-once eviction.
- **D11. Dependency:** `harnx-review` depends directly on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` (no feature gate), built in its own release shard.

## Tasks

- [x] **T1 (PR 1, #3503) — Optional installation id, per-repo resolution, per-installation token cache** (`completed`, branch `dobesv/harnx-review-per-repo-installations`):
  Implemented `github/installations.rs` (`RepoContext`, `InstallationCache`, `TokenSlots`, `InstallationBindings`), verified-read binding, 404/401 eviction and retry-once, slot pruning, and tests (`181/181` in `harnx-review`).
- [x] **T2 (PR 2, #3504) — `linger` setting on worker-managed tool servers** (`completed`, branch `dobesv/tool-server-linger`):
  Added `ToolServerLinger` (`After(Duration)` / `Never`) on `ToolServerConfig`, `ToolServerConfig::idle_linger`, `ServerReconciler::sweep` support (skipping in-flight starts), docs, changeset, and unit tests.
- [x] **T3 (PR 3, #3505) — Tool-server-friendly local mode** (`completed`, branch `dobesv/harnx-review-local-mode`):
  Implemented `--local-mode`, loopback binding before `public_base`, background `GET /user` probe, `LocalAccess` + `RequestGuard` (Host/Origin/CSRF/Sec-Fetch-Site), per-instance cache dirs and `.instances.lock` scavenging, URL rebasing across local and hosted browser/`/api/compare` routes, `review-web` retry/no-login UI, docs, changeset, and tests (`195/195` in `harnx-review`, `86/86` in `review-web`).
- [x] **T4 (PR 4) — In-process `reviews` toolset, registration, reply/resolve, pantheon wiring** (`completed`, branch `dobesv/harnx-review-deliver-submitted-reviews-into-harn`):
  Implemented `tools/` (`caller.rs`, `dispatch.rs`, `listing.rs`, `specs.rs`), `reviews/registrations.rs`, `--harnx-tools`, `--session-cluster`, `--list-tools`, `packages/pantheon/tool_servers/reviews.yaml`, `atlas.md`/`sisyphus.md`/`quality-review.md` updates, separate `review` release shard in `.github/workflows/release.yaml`, docs, changeset, and tests (`197/197` in `harnx-review`, `12302` in `xtask test`).
- [ ] **T5 (PR 4, with T4) — Submit-triggered delivery** (`in_progress`, branch `dobesv/harnx-review-deliver-submitted-reviews-into-harn`):
  Implemented `delivery.rs`, `mutate_changed` readiness-change trigger, in-memory `submitted_projection`, `NatsSession::new_with_resolved_replicas` `pub` exposure, and integration/unit tests (`204/204` in `harnx-review`, `8088` in `xtask test`). Pending PR4 rebase onto updated PR2/PR3 heads and final review.

## Decisions and learnings

- **T1 (Per-repo App installations):**
  - Bindings are only published after a verified repository metadata read (`authorize_with_token`, `authorize_id_with_token`, or `confirm_credential`) rather than speculatively on lookup.
  - `TokenSlots` prunes unheld slots whose token is missing or inside the 5-minute refresh window once the map reaches `APP_TOKEN_SLOTS` (4096); `InstallationBindings::forget` checks that the stored installation still matches before removing, preventing races.
  - A per-repo negative cache does not bound JWT lookups because signed-in users can request arbitrary public repos; a global/per-user rate limiter is a better follow-up.
- **T2 (Per-server linger):**
  - `ServerReconciler` switched from `std::time::Instant` to `tokio::time::Instant` for deterministic `start_paused` tests; `sweep` skips `Slot::Running` while `start_in_flight` is true so `linger: 0` cannot stop a server mid-startup.
  - Crashed `linger: never` servers are not respawned until worker restart because the crash path removes tool registrations while the slot does not expire; `quality-review.md` retains the `review_*` bash fallback when `reviews_*` tools are unavailable.
- **T3 (Local mode & PR #3505 review fixes):**
  - `LocalRuntime::start` returns `(Arc<LocalRuntime>, TcpListener)` and extracts `ReviewState` (`Arc<dyn ReviewAccess>`) so browser routes share one path while OAuth and machine routes stay unmounted in local mode.
  - `CacheLocation::default_instances` falls back to `<temp>/harnx-review-<euid>` on Unix; `is_instance_name` restricts scavenging strictly to `i-<16 lowercase hex>` directories, and `owner_lock_free` distinguishes `WouldBlock` (live) from other I/O errors (warn and skip).
  - `RequestGuard` normalizes `Host`/`Origin` via `Url::origin().ascii_serialization()` (handling default ports and IPv6 literals like `[::1]:80`).
  - `rebase_url` rewrites `compare_route` paths (`<owner>/<repo>/compare/<range>`) on both local and hosted browser/`/api/compare` responses, stripping prior path prefixes such as `/review/`; `SubmittedReview::rebased` for machine/delivery payloads lands in PR 4.
  - Sandbox note: `harnx-review`'s `reqwest` client uses `.no_proxy()`, so real GitHub TLS checks require running outside proxy-intercepted sandboxes; fake/mock GitHub servers cover local and CI testing.
- **T4 & T5 (Toolset, release shard, submit delivery):**
  - Linking `harnx-runtime` raised `harnx-review` fat-LTO release peak RSS from 1.91 GB to 5.22 GB (and the `worker` shard to ~16.5 GB on 16 GB runners), resolved by splitting `harnx-review` into its own `review` release shard.
  - `harnx config check` executes tool servers with `--list-tools --format json`; `harnx-review` intercepts those flags before `Cli::parse()`.
  - Submit delivery builds the prompt once from the committed `ReviewDoc` snapshot in `tokio::spawn` and skips non-`Commit` targets; deterministic `review-v1-<sha256>` admission IDs deduplicate repeated deliveries of the same committed revision.
