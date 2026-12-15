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
Sources: reconnaissance at `090bafb33` on `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.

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
- *Submit path.*
  - `ReviewStore::submit` (`reviews/mutation.rs`) returns `Result<ReviewVersion>`. Its `mutate` closure returns `Ok(false)` for an identical selection, but the bool is discarded.
  - The browser handler is `reviews/api/browser.rs` `submit`.
  - `ReviewStore::submitted` (`reviews/projection.rs`) gives `SubmittedReview { repo, head_sha, review_exists, ready, reviewers, comments, url, generation }`.
  - The machine handlers in `reviews/api/machine.rs` call `open_review`, `reply_submitted` and `complete_submitted`, and responses are capped at 64 KiB.
- *Packaging.* It's a standalone binary. The release archive is built in the `worker` shard of `.github/workflows/release.yaml`, and it's included in `docker/harnx.Dockerfile`. It depends only on `harnx-credentials` and `harnx-nats-common`.

**GitHub credentials**
- `Backend::App { installation_id }` (`github/credentials.rs`).
- A single cached token in `Github.installation` (`github.rs`).
- Repo-agnostic `credential`, `with_credential` and `invalidate_credential`. Callers: `Github::request`, `comparison_merge_base`, `verified_commit` (`github/provenance.rs`) and `Cache::fetch` (`cache/fetch.rs`).
- Id-only paths: `authorize_id_with_token` (`github/browser.rs`) and GraphQL `published_heads`.
- `config.rs` ties `github_app_id` to the installation id with `requires_all`.
- `GET /repositories/{id}/installation` (App JWT) works but is undocumented; `GET /repos/{owner}/{repo}/installation` is the documented form. An App JWT can't call `/repositories/{id}` or GraphQL. Tokens last 1 h; refresh 1–5 min early, evict and retry once on 401, and don't cache negative lookups.

**Tool servers (harnx-runtime / harnx-toolset-server)**
- *Config.* `ToolServerConfig` (`crates/harnx-runtime/src/config/tool_servers_split.rs`) has `command`, `args`, `env`, `enabled`, `description`, `hooks` and `middleware`.
- *Spawning.* `spawn_tool_server` (`nats_worker/tool_supervisor.rs`) finds the binary, passes `HARNX_SERVER_SCOPE` and `HARNX_NATS_*`, sends child output to the worker log sink, and has a 15 s registration startup timeout.
- *Lifetime.* `ServerReconciler` (`nats_worker/server_reconciler.rs`) tracks executing turns, tool reservations, and operator commands; `sweep()` stops idle servers after `tool_server_linger` (default 60 s). Crashed children aren't respawned.
- *Discovery & hosting.* Local workers use a per-worker `ServerScope`; `harnx_toolset_server::serve_with_shutdown` hosts a `Toolset` in-process; `ToolInvocationContext` carries attested `invoking_session_id`, `invoking_session`, and `user_id`.
- *Workers per frontend.* Each frontend has one `LocalWorkerSupervisor` with one `worker_id = "local-<uuid>"` (`LocalWorkerRoute::new`).

**Admission (harnx-runtime)**
- `NatsSession::enqueue_text` appends `SessionLogEntry::Message { role: User, fence_token: None, id }` and publishes an activation on `activation_route` (`WorkerTargeted` via `LOCAL_WORK_NOTIFY_V2` for local workers, `ClusterShared` for cluster workers; never `ClusterShared` on `__local__`).
- `harnx_leases` key `sessions/{storage_key}/lock` holds `LeaseRecord { execution_id, worker_id, generation, acquired_at, holder }` during turns.
- `SessionWatcher` and `on_user_message: terminate` already cancel waits on foreign user messages.

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

**User decisions**
- **D-U1.** Smallest change. Mirror existing prompt behavior when the worker is dead or absent. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** harnx-review is itself the tool server, spawned via `tool_servers` config, random loopback port locally, assigned port in cloud; URLs from actual bound address.
- **D-U3.** Optional localhost mode without GitHub login.
- **D-U4.** Make tool-server linger configurable so `reviews.yaml` can disable idle shutdown.

**Agent choices**
- **D1. Per-server linger.** Optional `linger` on `ToolServerConfig` (whole seconds or `never`); `ServerReconciler::sweep` uses it; `reviews.yaml` sets `never`.
- **D2. NATS & enablement boundary.** Local mode reads `HARNX_NATS_*`; native tools/delivery are always on in local mode and opt-in (`--harnx-tools`) for `--auth-config` deployments.
- **D3. Local mode.** `--local-mode` requires loopback `--addr`, rejects `--auth-config`, `--public-base`, and App creds, unmounts OAuth/machine routes, uses an in-memory PAT with a 10 s background `GET /user` probe (returning `initializing` until ready or config error if missing/failed), and enforces Host/Origin/CSRF checks.
- **D4. Port and URL.** Local mode binds first and derives `public_base` from `listener.local_addr()`, rebasing outgoing review URLs.
- **D5. Cache root.** Local mode uses per-instance dirs under `<cache>/harnx-review/instances/` coordinated by `.instances.lock` and `.owner.lock`.
- **D6. Toolset hosting.** In-process `reviews` toolset (`link`, `reply`, `resolve`) under `HARNX_SERVER_SCOPE` requiring attested `invoking_session_id` and `invoking_session`.
- **D7. Registration (`link`).** Opens pushed-commit review, reads worker lease for route (`Local` vs `Cluster`), upserts `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<sha>.s.<storage_key>` bound to `generation`.
- **D8. Delivery.** `ReviewStore::submit` returns readiness-changed signal, committed snapshot, and revision; fan-out builds prompt from snapshot, calls `NatsSession::new_with_resolved_replicas` with deterministic admission id and steering admission, handles recipients independently, skips missing metadata, falls back past 64 KiB.
- **D9. Reply and resolve authorization.** Validates registration matching `(repo_id, head_sha, storage_key)` and `generation` before calling existing submitted handlers.
- **D10. Per-repo installations.** `Backend::App { installation_id: Option<u64> }` with `repo_id → installation_id` cache and per-installation single-flight token slots; 401/404 retry rules; PAT/explicit installation id unchanged.
- **D11. Dependency.** `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` with no feature gate.

## Tasks

- **[completed] T1: Optional installation id, per-repo resolution and per-installation token cache (PR 1)**
  - Branch `dobesv/harnx-review-per-repo-installations`. Implemented optional installation id, per-repo installation resolution, per-installation token slots, docs, and changeset; PR #3503 review feedback and wording polish applied.
- **[completed] T2: `linger` setting on worker-managed tool servers (PR 2)**
  - Branch `dobesv/tool-server-linger`. Implemented `ToolServerLinger` (`After(Duration)` / `Never`), `ServerReconciler` per-server idle handling, paused-time tests, docs, and changeset; PR #3504 review fixes applied (keep in-flight starts, reject sub-second serialization).
- **[completed] T3: harnx-review tool-server-friendly local mode (PR 3)**
  - Branch `dobesv/harnx-review-local-mode`. Implemented local loopback mode, in-memory PAT with background `GET /user` probe, per-instance cache scavenging, URL rebasing, Host/Origin/CSRF guards, docs, and changeset; delivered as `60d9e8e52`.
- **[completed] T4: In-process `reviews` toolset, registration, reply/resolve, pantheon wiring (PR 4)**
  - Branch `dobesv/harnx-review-deliver-submitted-reviews-into-harn`. Implemented `reviews` toolset, `harnx_review_registrations` bucket, `--list-tools` config-check support, `packages/pantheon/tool_servers/reviews.yaml`, agent wiring, own `review` release shard in `.github/workflows/release.yaml`, docs, and changeset.
- **[active] T5: Submit-triggered delivery (PR 4, with T4)**
  - Same branch as T4. Pending implementation of `delivery.rs` and submit-triggered fan-out.

## Decisions and learnings

- **Environment & build:** On this build host, `cargo` requires `PROTOC=/usr/bin/protoc`. Full `harnx-runtime` nextest requires workspace binaries built first. In the sandbox, `harnx-review`'s `.no_proxy()` client cannot reach real GitHub through the egress proxy CA, so live GitHub checks must run outside the sandbox; integration tests cover flows with fake GitHub servers.
- **T1 (Per-repo App installations):** `InstallationBindings` only binds `(repo_id, name) → installation_id` after verified repository reads or confirmed operations, never on raw lookup alone. Token mint 403/404 on cached bindings forgets and re-resolves once; `TokenSlots` prunes idle/expiring slots at `APP_TOKEN_SLOTS` (4096); `forget` uses CAS-like matching on installation id.
- **T2 (Per-server linger):** `ToolServerLinger` accepts whole seconds (`0` stops on release) or `never` (unset / `null` / `~` uses worker `tool_server_linger`), and rejects sub-second serialization. `ServerReconciler::sweep` skips `Slot::Running` while a start is still in flight so short linger values cannot stop an uncompleted start, and resolves `idle_linger` in `ToolServerConfig::idle_linger`. Crashed `linger: never` servers are not respawned until worker restart because crash handling removes registrations while the reconciler slot stays alive; `reviews.yaml` relies on bash `review_*` fallback when tools are missing.
- **T3 (Local mode):** `LocalRuntime` exposes `service`, `store`, `access`, and `nats`; `ReviewAccess` abstracts browser access for `Auth` and `LocalAccess`. Local mode adds `--local-cache-base` for tests and rebases `ReviewVersion` URLs per instance. Review feedback noted adding header-free `LocalAccess::tool_grant` and `SubmittedReview::rebased` (stripping hosted prefixes) in PR 4.
- **T4 (Toolset & release shard):** Linking `harnx-runtime` raised `harnx-review` fat-LTO release size from 40.8 MB (1.91 GB peak RSS) to 56.2 MB (5.22 GB peak RSS), which would push the `worker` release shard to ~16.5 GB on 16 GB runners. Per user approval, `.github/workflows/release.yaml` moves `harnx-review` to its own `review` release shard. Added `--list-tools --format json` support before clap parsing so `harnx config check` validates `reviews.yaml`.
