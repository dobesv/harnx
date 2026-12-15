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
Sources: Metis, Pytheas, Oracle and Librarian reconnaissance at `090bafb33` on `dobesv/harnx-review-deliver-submitted-reviews-into-harn`.

**Conventions**
- Run tests with `cargo nextest run` / `cargo xtask test`, never `cargo test`.
- Every file needs a license header.
- Add a changeset for user-visible changes, with a `pantheon:` key when `packages/pantheon/**` changes. See `AGENTS.md`, `crates/AGENTS.md` and `crates/harnx-runtime/AGENTS.md`.
- Use `harnx_nats_common::leader_reads` for reads right after KV writes (`docs/development/nats.md`).
- New harnx-review KV buckets follow `crates/harnx-review/src/kv.rs`.

**harnx-review before this plan**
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
- Librarian:
  - `GET /repositories/{id}/installation` (App JWT) works but is undocumented; go-github, octokit.net and octocrab use it. `GET /repos/{owner}/{repo}/installation` is the documented form.
  - An App JWT can't call `/repositories/{id}` or GraphQL.
  - Tokens last 1 h. Refresh 1–5 min early, and evict and retry once on 401.
  - Don't cache negative lookups.

**Tool servers (harnx-runtime / harnx-toolset-server)**
- *Config.* `ToolServerConfig` (`crates/harnx-runtime/src/config/tool_servers_split.rs`) has `command`, `args`, `env`, `enabled`, `description`, `hooks` and `middleware`.
- *Spawning.* `spawn_tool_server` (`nats_worker/tool_supervisor.rs`):
  - finds the binary next to the worker executable, then on `PATH`;
  - sets `HARNX_SERVER_SCOPE` (the worker's own scope), `HARNX_NATS_URL/TOKEN/REPLICAS` and TLS env, overriding yaml `env`;
  - sends child stdout and stderr to the worker log sink;
  - has a 15 s registration startup timeout.
- *Lifetime.* `ServerReconciler` (`nats_worker/server_reconciler.rs`):
  - Users are executing turns (claimed in `prepare_claimed_activation` → `start_session_tool_servers` in `daemon_runtime.rs`, released in `end_session_tool_servers` → `session_ended` at turn end), plus tool reservations and operator commands.
  - When no users remain, `idle_since` is set, and `sweep()` (ticked about every 1 s) stops the server after `tool_server_linger`. That's a single worker-wide `Duration`, default 60 s, in `daemon_config.rs`.
  - Consequence: today, the review server would stop 60 s after the turn that used it ends, even with the session still open.
  - A crashed child isn't respawned, and a failed start retries only on a later activation.
- *Discovery.* Local workers (`--manage-servers`, forced for `WorkerDaemonConfig::local`) use a per-worker `ServerScope` and discover tools only under it. A worker-managed child is therefore discovered with no core change.
- *Hosting in-process.* `harnx_toolset_server::serve_with_client` / `serve_with_client_and_identity` / `serve_with_shutdown` host a `Toolset` inside an existing process, given a `NatsConnection { client, replicas }`. The worker hosts `SubagentToolset` this way (`nats_worker/daemon_background.rs`).
- *Invocation context.* `ToolInvocationContext` (`harnx-toolset/src/lib.rs`) carries `invoking_session_id` (64-hex storage key), `invoking_session: SessionRef { agent, session_id }` and `user_id`. It has no cluster or worker id.
- *Agent wiring.* Agents select tools with `use_tools: <server>_<tool>`. `packages/pantheon/agents/atlas.md` and `sisyphus.md` use the bash review tools, with guidance in `agents/shared/quality-review.md`.
- *Workers per frontend.* Each frontend has one `LocalWorkerSupervisor` with one stable `worker_id = "local-<uuid>"` (`LocalWorkerRoute::new`, `local_orchestrator.rs`). That one worker serves all the frontend's sessions.

**Admission (harnx-runtime)**
- *The API.* The only public enqueue API is `NatsSession::enqueue_text` (`nats_session.rs`, re-exported). It takes `.with_external_admission()`, `.with_admission_id(id)` and `.with_steering_admission()`.
- *What it writes.* It appends `SessionLogEntry::Message { role: User, fence_token: None, id }`, then publishes an activation on `NatsSessionConfig.activation_route`.
- *Construction.* `NatsSessionConfig { cluster, initializer, session_id (raw id), activation_route }`. `NatsSession::new` hard-codes replicas 1, and `new_with_resolved_replicas` is `pub(crate)`. `SessionMetadataStore::get(storage_key)` gives `session_id`, `agent` and `variables`.
- *Routes.* `SessionActivationRoute::{ClusterShared, WorkerTargeted { session_scope, worker_id }}` (`nats_worker/activation.rs`). Targeted publishes go to the `LOCAL_WORK_NOTIFY_V2` Interest stream. A dead worker id means the publish returns Ok and the message is dropped. `ClusterShared` on `__local__` must never be used.
- *Leases.* While a turn runs, `harnx_leases` key `sessions/{storage_key}/lock` holds `LeaseRecord { execution_id, worker_id, generation, acquired_at, holder }` (`nats_lease.rs`). It's purged at turn end.
- *Mid-turn delivery.* `SessionWatcher` and `on_user_message: terminate` (`harnx-bash-tools/src/tool_template.rs` → `ToolSpec::with_stop_on_new_message`) already stop waits on a foreign user message.

**Related.** Merged: #3449 (initial harnx-review), #3482. Open: #3304 (epic), #3459, #3462, #3037 (broker reacquisition, untouched now).

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

**User decisions**
- **D-U1.** Smallest change. Mirror existing prompt behavior when the worker is dead or absent. Accept existing deadline and expiry behavior. Don't harden core libraries.
- **D-U2.** harnx-review is itself the tool server. Locally it's spawned by the worker through ordinary `tool_servers` config, with no frontend special case, and listens on a random port. In the cloud it gets an assigned port. URLs come from the actual bound host and port.
- **D-U3.** A localhost mode without GitHub login is an option.
- **D-U4.** Make tool-server linger configurable so it can be extended or disabled.

**Agent choices**
- **D1. Per-server linger.** Optional `linger` field on `ToolServerConfig` (`<seconds>` or `never`), used by `ServerReconciler::sweep`. `reviews.yaml` sets `never`.
- **D2. NATS in tool-server mode, and enablement boundary.** Local mode gets NATS from `HARNX_NATS_*`. Native tool hosting, registration and delivery are opt-in: always on in local mode, and enabled with a flag (e.g. `--harnx-tools`) for `--auth-config` deployments.
- **D3. Local mode.** `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`. Refuses non-loopback `--addr`, `--public-base`, `--auth-config`, machine grants and App credentials. Unmounts OAuth and machine routes. Reads PAT once into memory; runs an independent background `GET /user` probe (10s timeout) so startup never delays the worker's 15s wait; returns `initializing` until settled, or config error on missing/failed token. Checks Host, Origin and CSRF.
- **D4. Port and URL.** In local mode, bind first, derive `public_base` from `listener.local_addr()`, and rebuild outgoing review URLs from the bound base.
- **D5. Cache root.** In local mode without `--cache-root`, create and scavenge per-instance cache dirs under an exclusive parent `.instances.lock`.
- **D6. Toolset hosting.** In-process `Toolset` named `reviews` (`reviews_link`, `reviews_reply`, `reviews_resolve`) under `HARNX_SERVER_SCOPE`. Rejects calls without `invoking_session_id` and `invoking_session`.
- **D7. Registration (`link`).** Opens/creates pushed-commit review, reads `harnx_leases` `sessions/{storage_key}/lock` for `worker_id` (`WorkerTargeted` for `local-…`, else `ClusterShared` with `--session-cluster`), upserts into `harnx_review_registrations` keyed by `r.<repo_id>.pushed.<head_sha>.s.<storage_key>` with `generation`.
- **D8. Delivery.** On `ReviewStore::submit` readiness change for a pushed-commit review, builds prompt from the committed snapshot and enqueues via `NatsSession::new_with_resolved_replicas(...).with_external_admission().with_admission_id(id).with_steering_admission().enqueue_text(text)` per matching-generation registration whose metadata still exists. Fallback to header+URL above 64 KiB.
- **D9. Reply and resolve authorization.** Requires registration matching `(repo_id, head_sha, storage_key)` and current `generation`.
- **D10. Per-repo installations (G1).** `Backend::App { installation_id: Option<u64> }`. `repo_id → installation_id` cache (~30 min TTL, no negative cache, re-resolve once on repo-scoped 404). `installation_id → CachedToken` map (single-flight refresh, evict & retry once on 401). `RepoContext` (`ByName`, `ById`, `Repository`) threaded through call sites. Name-first flows use `/repos/{owner}/{repo}/installation` and bind after reading repo metadata; id-only flows use `/repositories/{id}/installation` behind one helper.
- **D11. Dependency.** `harnx-review` depends on `harnx-runtime`, `harnx-toolset` and `harnx-toolset-server` (no feature gate).

## Tasks
- [x] **T1 (PR 1, delivered by this PR):** Optional installation id, per-repo resolution and per-installation token cache (`crates/harnx-review`, docs, changeset).
- [x] **T2 (PR 2):** `linger` setting on worker-managed tool servers (`crates/harnx-runtime`, docs, changeset). Completed on `dobesv/tool-server-linger`.
- [ ] **T3 (PR 3):** Tool-server-friendly local mode (`in_progress` on `dobesv/harnx-review-local-mode`).
- [ ] **T4 (PR 4, with T5):** In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring (`pending`).
- [ ] **T5 (PR 4, with T4):** Submit-triggered delivery (`pending`).

## Decisions and learnings

### T1: Per-repository GitHub App installations
- **Module & context:** Added `crates/harnx-review/src/github/installations.rs` with `RepoContext<'a> { ByName(&RepoName), ById(u64), Repository(&Repository) }`, `Credential`, and `InstallationCache` (per-installation `tokio::sync::Mutex` slots for single-flight token minting; `repo_id → installation_id` bindings and lowercase `owner/name` hints with 30 min TTL). Undocumented `GET /repositories/{id}/installation` is isolated in `Github::installation_for_repository_id`.
- **Verified-read binding:** `resolve_installation` does not store bindings by itself; lookups are candidates only. `InstallationBindings::bind(id, name, inst)` publishes bindings only after verified repo reads (`authorize_with_token` metadata read and `authorize_id_with_token` `identity.id == id` check), and `Github::confirm_credential` binds id-only after successful `RepoContext::Repository` reads or git fetches from a fresh lookup.
- **Name hints & 401/403/404 handling:** Name hints pick a candidate installation token on repeat name-first requests without re-calling the JWT endpoint, and id binding still waits for verified metadata. Cached binding 404s re-resolve once (`resolved_credential`); fresh-lookup 404s are final. Token mint 403/404 on a cached installation forgets the binding and re-resolves once (rate-limit 403/429 are mapped earlier in `send` and not treated as deletion); fresh mint failures return 502 with no retry. Git fetch failures discard both token and binding (`discard_credential`).
- **Cache eviction & refresh:** `insert` updates existing keys in place; when full, drops expired entries first, then oldest `1/16` (`policy::APP_INSTALLATION_CACHE_EVICT_FRACTION`) instead of clearing everything. Refresh threshold is 5 min (`policy::APP_TOKEN_REFRESH_SECONDS`) for both dynamic and explicit installation ids. Automatic mode trusts every installation of the App, so deployments must keep the App private or pin `--github-installation-id`.
- **Follow-up left out of scope:** `melpomene-F1` (pre-existing 403 vs 404 status difference on `POST api/machine/url`) is noted as a separate follow-up.

### T2: Per-server linger
- **YAML & design:** Added `ToolServerLinger { After(Duration), Never }` and `ToolServerConfig.linger: Option<ToolServerLinger>`. Accepts non-negative whole seconds (`0` stops on release), `never`, or `null`/`~`/unset (worker default `tool_server_linger`). `ServerReconciler` uses `tokio::time::Instant` for deterministic `start_paused` + `advance` tests.
- **Crash behavior & docs:** Documented that crashed `linger: never` servers are not respawned until worker restart because crash handling removes registrations while the reconciler slot never expires, and `linger` is read at slot creation (per worker, starting on first turn). Pantheon and coding agent docs and changeset include `pantheon: patch` / `coding: patch`.

### T3: Local mode (in progress)
- **Structure & hooks:** `--local-mode` / `HARNX_REVIEW_LOCAL_MODE` branches in `main.rs::run` to `local::LocalRuntime::start`, leaving hosted mode unchanged. `ReviewState` splits browser review routes with `ReviewAccess` implemented by both `Auth` and `LocalAccess`. `ReviewState::respond` rebases stored URLs to the bound address when `local_urls` is set.
- **Credentials & cache:** `Backend::Pat(Option<Secret>)` keeps the PAT in memory with a single 10s background `GET /user` probe (`initializing` → `github_identity_failed` / `github_token_unavailable`). Without `--cache-root`, `InstanceClaim` manages per-instance dirs under `.instances.lock` and scavenges unlocked siblings. `RequestGuard` enforces exact `Host`, `Origin` and `x-csrf-token`.

### Build & test environment learnings
- Prefix workspace Cargo commands with `PROTOC=/usr/bin/protoc` so `a2a-pb` uses the system `protoc` instead of failing with `Permission denied` on the vendored binary.
- Full `cargo nextest run -p harnx-runtime` requires sibling binaries built first (`cargo build --workspace`).
- `rustqual` flags foreign trait impls in separate files, struct literals with 3+ `.clone()` calls, and `LCOM4 > 1`.
