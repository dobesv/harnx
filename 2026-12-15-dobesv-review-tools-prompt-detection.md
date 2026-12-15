# harnx-review: deliver submitted reviews into harnx sessions over shared NATS

**Summary:** Issue #3488: harnx-review becomes a worker-managed NATS tool server (local no-login loopback mode, random port), per-server tool linger, `reviews_link` registration, submit-to-prompt delivery via `NatsSession::enqueue_text`, `reviews_reply`/`reviews_resolve`, and per-repo App installations.

## Summary

Today, getting harnx-review feedback to an agent needs machine bearer keys with per-repo grants, and it only reaches agents that poll with `wait_for_pr_stable`. The GitHub App backend also handles one installation only. Running locally needs a separate `nats-server` plus GitHub OAuth setup.

This plan implements issue #3488 with a different shape agreed with the user: **harnx-review becomes a NATS tool server**. Locally, harnx's worker spawns it like any other tool server (as with `harnx-plans-tools`). It joins the worker's NATS, serves the review web UI on a random loopback port without GitHub login, and hosts the review tools in-process. In the cloud it runs as one standalone deployment on an assigned port, with GitHub login as today.

Sessions register for a pushed commit through the `reviews_link` tool. When a reviewer submits, harnx-review appends the feedback to each registered session as an ordinary user prompt, using `harnx-runtime`'s existing public enqueue API. Native `reviews_reply` and `reviews_resolve` tools work through the same process. GitHub App installations are looked up per repository.

## Issue
https://github.com/dobesv/harnx/issues/3488

## Context

### Goals and Non-Goals
- **G1 (per-repo App installations):** `--github-installation-id` becomes optional; without it, harnx-review resolves the installation per repository with the App JWT and caches tokens per installation id.
- **G2 (tool server):** harnx-review runs as a worker-managed tool server from `packages/pantheon/tool_servers/reviews.yaml`, needing no separate `nats-server`, `auth.json`, or local GitHub OAuth app.
- **G3 (per-server linger):** Worker-managed tool servers get an optional per-server `linger` setting so `reviews.yaml` can specify `linger: never`.
- **G4 (local mode):** Opt-in, loopback-only, no browser login; binds port 0 and generates URLs from the bound address; connects to NATS via `HARNX_NATS_*`; uses a per-instance cache directory.
- **G5 (`reviews_link`):** Returns the review link for a pushed commit and records `(repo_id, head_sha) -> session` in NATS KV using transport-attested `ToolInvocationContext`.
- **G6 (delivery on submit):** When a submit changes readiness on a pushed-commit review, appends an ordinary user prompt to every registered session via `NatsSession::enqueue_text` with external admission, interrupting any running `wait_for_pr_stable`.
- **G7 (`reviews_reply` and `reviews_resolve`):** Authorized by the calling session's registration under existing submitted-only limits.
- **G8 (compatibility):** Existing HTTP machine API, `MachineGrant`s, `auth.json`/OAuth deployments, bash `wait_for_pr_stable` and `review_*` tools, and standalone flags continue working unchanged.

Non-goals:
- No change to run-deadline or activation semantics.
- No delivery outbox or reconciliation.
- No admission-crate extraction, runtime facade, steering hardening, `LocalBroker` extraction, or frontend special launcher.

### Decisions and Design
Flow diagram: [harnx-review as tool server: registration, submit and delivery](visual-18c7e8e851c0e767b573e3eb6781af39f2664f9a5a5ccf3e0358c6f529c32c20.html).

- **D1 (Per-server linger):** Optional `linger` on `ToolServerConfig` accepting whole seconds or `never`; `ServerReconciler::sweep` honors per-server settings, with `reviews.yaml` using `never`.
- **D2 (NATS & enablement):** Local mode connects from `HARNX_NATS_*` and enables tools/delivery automatically; `--auth-config` deployments opt in via `--harnx-tools` / `HARNX_REVIEW_HARNX_TOOLS`.
- **D3 (Local mode):** `--local-mode` requires loopback `--addr`, rejects `--public-base`/`--auth-config`/App flags, reads a PAT once into memory, resolves the actor via a non-blocking 10 s background `GET /user` probe, and enforces `Host`/`Origin`/CSRF guards.
- **D4 (Port and URL):** Local mode binds first and derives `public_base` from `listener.local_addr()`. Browser responses and delivered prompts rebase stored URLs to the serving instance's `public_base`.
- **D5 (Cache root):** Per-instance cache directories under `<cache>/harnx-review/instances/i-<16hex>` coordinated via `.instances.lock` and per-instance `.owner.lock` scavenging.
- **D6 (Toolset hosting):** Hosts `reviews` (`link`, `reply`, `resolve`) via `harnx_toolset_server` under `HARNX_SERVER_SCOPE`. `reply` returns the new thread `version` for `resolve`.
- **D7 (Registration):** Stores `(repo_id, head_sha, storage_key)` in `harnx_review_registrations` with route derived from `harnx_leases` (`local-` prefix -> `WorkerTargeted`, else `ClusterShared` via `--session-cluster`) plus `generation` and `session_created_at`.
- **D8 (Delivery):** `ReviewStore::submit` reports readiness changes and triggers best-effort fan-out per registered row using `NatsSession::new_with_resolved_replicas` with deterministic `review-v1-<sha256>` admission IDs and 64 KiB fallback.
- **D9 (Reply/resolve authorization):** Verifies matching `storage_key`, `session_created_at`, and `generation`.
- **D10 (Per-repo installations):** `Backend::App { installation_id: Option<u64> }` with verified `repo_id -> installation_id` cache (30 min TTL, no negative caching), per-installation single-flight token slots, 401/404 retry-once eviction.
- **D11 (Dependency):** `harnx-review` depends on `harnx-runtime`, `harnx-toolset`, and `harnx-toolset-server` directly and ships in its own release shard.

## Tasks

- **T1 [completed]:** Optional installation id, per-repo resolution and per-installation token cache (merged as #3503).
- **T2 [completed]:** `linger` setting on worker-managed tool servers (merged as #3504).
- **T3 [completed]:** Tool-server-friendly local mode (merged as #3505).
- **T4 [completed]:** In-process `reviews` toolset, registration, reply and resolve, plus pantheon wiring (merged as #3508).
- **T5 [closed]:** Submit-triggered delivery (merged as #3508).
- **T6 [closed]:** Select review workflow in prompts by tool detection. Split `shared/quality-review.md` review-tool guidance into `shared/review-feedback-reviews.md` and `shared/review-feedback-bash.md`; `atlas.md` and `sisyphus.md` choose via MiniJinja `tools | selectattr('name', 'equalto', 'reviews_link')` so configured `reviews_*` tools describe only that workflow without silent bash fallback. Added `("harnx-review", "reviews")` to `KNOWN_TOOLSET_NAMES` and `harnx-review` to `.config/affected.toml`.

## Decisions and learnings

- **T1 (Per-repo App installations):** `InstallationBindings` publishes bindings only after verified repository reads or confirmed repo/git operations. Token slots prune idle expired entries at the `APP_TOKEN_SLOTS` threshold. Token mint 404/403 on a cached installation evicts and re-resolves once.
- **T2 (Per-server linger):** `ToolServerLinger` supports whole seconds (including `0`) or `never`; sub-second serialization errors instead of truncating. `ServerReconciler` switched to `tokio::time::Instant` for deterministic tests, skips sweeping slots whose start is still in flight, and retries abandoned starts (`has_changed().is_err() && !*borrow()`) rather than leaving `never` slots wedged. Config is read once at worker startup; changing `linger` requires restarting the worker.
- **T3 (Local mode & URL rebasing):** `LocalAccess::actor()` exposes the background `GET /user` probe state (`initializing` 503 while pending, `github_token_unavailable` / `github_identity_failed` on error). `ReviewState::present` and `/api/compare` rebase stored URLs via `compare_route` (stripping hosted path prefixes) across both local and hosted modes. `Cache::new` rejects explicit `--cache-root` paths matching generated `harnx-review/instances/i-<16hex>` directories via `ensure_not_managed` to avoid scavenge races.
- **T4 & T5 (Toolset, delivery, release shard):** Linking `harnx-runtime` pushed `harnx-review` link RSS to ~5.2 GB, exceeding the shared 16 GB worker release runner, so `harnx-review` moved to its own `review` shard in `.github/workflows/release.yaml`. Added `--list-tools --format json` pre-clap handling for `harnx config check`. `Registrations` binds `session_created_at` so deleted/recreated sessions do not inherit links. `SessionMetadataStore` is opened read-only via `get_key_value`, `NatsSession::new_with_resolved_replicas` was made `pub`, and `Registrations::list` uses `leader_reads::subjects` + `entry`.
- **T6 (Prompt workflow selection & worker e2e):** `atlas.md` and `sisyphus.md` branch on `tools | selectattr('name', 'equalto', 'reviews_link')` in the agent body because file-backed variables are substituted in a single pass without MiniJinja re-evaluation. Worker e2e (`nats_agent_variables_e2e::worker_renders_reviews_workflow_when_review_server_is_configured`) verified that `reviews_link`, `reviews_reply`, and `reviews_resolve` appear in `select_tools` at render time when `HARNX_NATS_URL` + `HARNX_NATS_TOKEN` are provided and test stubs populate `input.resolved_tools` before `build_messages`.
