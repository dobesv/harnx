# Deploying harnx-review

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md) · [harnx-review README](../../crates/harnx-review/README.md) · [Review client](../../packages/pantheon/REVIEW-CLIENT.md)

Deploy the standalone GitHub diff-review service (`harnx-review`), its browser UI (`review-web-assets`), independent NATS JetStream storage, private prefix-preserving ingress, and scoped agent client configuration.

## Architecture and trust boundaries

```text
Browser (OAuth + Origin/CSRF) ──\
                                 +──> [Private Reverse Proxy / mTLS Ingress (/review/)]
Agent   (mTLS + Bearer key)   ──/             |
                                              v
                              +---------------+---------------+
                              |                               |
                              v                               v
                     [harnx-review A]                [harnx-review B]
                     (--cache-root A)                (--cache-root B)
                              |                               |
                              +---------------+---------------+
                                              |
                                              v
                                     [NATS JetStream]
                           (oauth_flows, browser_sessions,
                            review_documents, review_viewed)
```

`harnx-review` is a standalone HTTP service. It does not require `harnx-serve`, `harnx-worker`, Harnx sessions, the runtime outbox, MCP servers, or native tool registration.

- **Fail-closed content routes:** Without `--auth-config` (`HARNX_REVIEW_AUTH_CONFIG`), every repository content route returns `401 authentication_required`. There is no anonymous-content flag.
- **Unauthenticated operational routes:** `GET healthz`, `GET metrics`, `GET api/config`, and static UI shell/asset routes carry no repository data or secrets. Keep the service listener behind your private network and reverse proxy anyway; never expose replica ports directly.
- **Ingress enforces mTLS, not `harnx-review`:** `harnx-review` serves plain HTTP on `--addr` and relies on the surrounding private network and reverse proxy to terminate TLS, enforce client mTLS (or authenticated edge access), strip or overwrite proxy identity headers, and prevent direct connections around the proxy.

## Prerequisites and packaging

Runtime prerequisites:

- `git` on `PATH` (integration fixtures also require `git-http-backend`).
- Direct outbound HTTPS access from `harnx-review` to `github.com` and `api.github.com`.
- NATS Server 2.11+ with JetStream enabled (`nats_replicas` of `1`, `3`, or `5` matching your broker cluster).
- One writable local `--cache-root` directory per replica (locked exclusively at startup; never share a cache directory across replicas). Keep the cache root and its ancestors away from other users yourself; harnx-review doesn't check the mode, owner, or symlinks of existing paths, including defaults and fallbacks. See [cache filesystem permissions](#cache-filesystem-permissions).
- A shared encryption keyring (`keyring_file`), GitHub backend credentials (PAT file or GitHub App), and GitHub OAuth credentials (`provider`, `client_id`, `client_secret_file`).

Packaging and asset resolution:

- **Local checkout (`cargo xtask install`):** Builds `harnx-review` and compiles `review-web/` into `<data_dir>/review-web-assets` (`$HARNX_DATA_DIR/review-web-assets`, `$XDG_DATA_HOME/harnx/review-web-assets`, or the platform data directory). When `<data_dir>/review-web-assets/index.html` exists, `harnx-review` serves it automatically unless `--web-assets` (`HARNX_REVIEW_WEB_ASSETS`) overrides the path.
- **Container image (`docker/harnx.Dockerfile`):** Bundles `/usr/local/bin/harnx-review`, `/usr/local/share/harnx/review-web-assets/`, `git`, and sets `ENV HARNX_REVIEW_WEB_ASSETS=/usr/local/share/harnx/review-web-assets`.
- **GitHub Releases (`.github/workflows/release.yaml`):** Publishes `harnx-review-<version>-<target>.{tar.gz,zip}` archives alongside `harnx-review-web-assets-<version>.{tar.gz,zip}` (containing `index.html`, JS/CSS bundles, and `assets/pierreWorker-*.js`).

## Credentials and authorization boundaries

`harnx-review` separates four credential surfaces so compromising an agent sandbox or edge proxy does not expose GitHub backend tokens, OAuth client secrets, or user sessions:

1. **Shared NATS keyring (`keyring_file`):** Encrypts stored OAuth flows and browser sessions. Generate with restrictive permissions and share the same file across all replicas:

   ```sh
   umask 077
   harnx-credentials-keygen > /run/secrets/harnx-review/keyring.json
   # Or from a checkout:
   cargo run --locked -p harnx-credentials --bin harnx-credentials-keygen > /run/secrets/harnx-review/keyring.json
   ```

   Retain decrypt-only keys in the keyring during key rotation, and back up the file.

2. **GitHub backend credentials (service-side Git and API access):** Configured independently of browser OAuth via either:
   - **PAT file:** `--github-token-file <path>` (`HARNX_REVIEW_GITHUB_TOKEN_FILE`). The file is reread so operators can rotate tokens without restarting replicas.
   - **GitHub App:** `--github-app-id` and `--github-private-key-file`, plus optional `--github-installation-id` (or `HARNX_REVIEW_GITHUB_APP_ID`, `HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE`, `HARNX_REVIEW_GITHUB_INSTALLATION_ID`). Mints an RS256 JWT, caches one installation token per installation, refreshes it 5 minutes before expiry, and evicts and retries once on `401`.
     - Without an installation id, the App may be installed on any number of accounts. Each repository's installation is looked up with the App JWT: `GET /repos/{owner}/{repo}/installation` when the request names the repository, and `GET /repositories/{id}/installation` otherwise (id-only requests, and already-authorized repositories whose binding expired or was dropped). Repository authorization binds the id and name only after that installation's token has read the repository and its id was checked; work on an already-authorized repository binds just the id (found by `/repositories/{id}/installation`) after any successful read with that token. A binding only chooses a token and never grants access by itself. Bindings last 30 minutes and misses are not cached. A repository `404` under a cached binding, or a token mint `404`/`403` for a cached installation (uninstall, reinstall, suspension), drops the binding and re-resolves once. Install the App on every account whose repositories should be reviewable.
     - Automatic mode trusts every installation of the App: anyone who can install it chooses which repositories the backend credential reaches (browser users still need their own access). Keep the App private, or pin `--github-installation-id`.
     - With an installation id, every repository uses that installation and no lookups are made.

   Backend access requires repository metadata and **Contents read** (probed against the requested commit, or a published default branch ref for retained/unpublished targets). Add **Pull requests read** for PR links; PR lookup failures report `pr.unavailable` without blocking comparisons. Backend credentials never grant browser users access to any repository.

3. **Browser OAuth (`--auth-config`):**
   - `provider: "github-app"`: Uses a GitHub App's user authorization (`client_id` + `client_secret_file`) with callback `<public-base>auth/callback`. Every repository request proves the intersection of the user's permissions and the App installation's permissions.
   - `provider: "oauth-app"`: Uses a separate GitHub OAuth App (`client_id` + `client_secret_file`) with callback `<public-base>auth/callback`. Requests `repo` scope and works with PAT-backed private repositories without installing a GitHub App (subject to organization OAuth restrictions). Tokens without refresh/expiration fields expire at the 7-day absolute session cap.

   Every repository request proves canonical immutable repository ID and **Contents read** under both the browser user token and the service credential, even when serving from a warm local cache. Positive grant cache TTL is **0**.

   - **Revocation and expiry caveats:** A revoked GitHub user token returns `401` and revokes the shared server session; denied Contents permission returns `403`. In-flight HTTP requests that already passed authorization may finish during a revocation race. Long-lived SSE streams recheck user and service authorization at least every 30 seconds and before grant expiry, closing the stream on failure. No GitHub webhook is required.
   - **Cookies, Origin, and CSRF:** Cookies are opaque, `HttpOnly`, host-only, `SameSite=Lax`, and scoped to the `--public-base` path. `Secure` follows the configured `--public-base` scheme (`https` is required everywhere except loopback `http://localhost`, `127.0.0.1`, or `[::1]`), never forwarded headers. Every browser `POST`, `PUT`, `PATCH`, and `DELETE` request—including read-only `POST api/compare`, `POST api/file`, and `POST api/snapshot`—requires an `Origin` header matching `--public-base` and an `X-CSRF-Token` from `GET api/auth/session`. Changing `--public-base`, `provider`, or `client_id` isolates existing flow/session keys and requires users to log in again.

4. **Machine bearer grants (`machines` in `--auth-config`):**
   - Generate a random secret of 32 to 256 ASCII `[A-Za-z0-9_-]` bytes without a trailing newline, and hash those exact bytes with lowercase SHA-256:

     ```sh
     umask 077
     printf '%s' "$(openssl rand -hex 32)" > /run/secrets/harnx-review/machine-key
     sha256sum /run/secrets/harnx-review/machine-key
     ```

     (If an existing key file ends with a newline, strip it before hashing, e.g. `tr -d '\r\n' < /run/secrets/harnx-review/machine-key | sha256sum`.)

   - Put only the 64-character lowercase `token_sha256` digest in `auth.json`, never the plaintext key.
   - Grants require non-zero immutable GitHub `repo_ids`, an RFC3339 `expires_at` timestamp, and explicit `scopes` from `reviews:read`, `reviews:reply`, `reviews:resolve`.
   - Machine keys reject requests carrying browser `Cookie` headers, cannot access browser raw-content or diff routes, and cannot edit, submit, or impersonate browser reviewers. Grants are loaded at startup; update every replica's `auth.json` and restart replicas to rotate or revoke machine keys.

## Configuration reference

### Auth configuration JSON (`--auth-config`)

`AuthConfig` is capped at 64 KiB and rejects unknown fields:

```json
{
  "nats_url": "tls://nats.internal:4222",
  "nats_credentials_file": "/run/secrets/harnx-review/nats.creds",
  "nats_tls": true,
  "nats_ignore_discovered_servers": false,
  "nats_tls_ca": "/run/secrets/harnx-review/nats-ca.pem",
  "nats_tls_cert": "/run/secrets/harnx-review/nats-client.pem",
  "nats_tls_key": "/run/secrets/harnx-review/nats-client.key",
  "nats_replicas": 3,
  "keyring_file": "/run/secrets/harnx-review/keyring.json",
  "provider": "github-app",
  "client_id": "Iv1.0123456789abcdef",
  "client_secret_file": "/run/secrets/harnx-review/oauth-client-secret",
  "machines": [
    {
      "principal": "pantheon-review-bot",
      "token_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "repo_ids": [42],
      "scopes": ["reviews:read", "reviews:reply", "reviews:resolve"],
      "expires_at": "2027-01-01T00:00:00Z"
    }
  ]
}
```

| Field | Required | Notes |
| --- | --- | --- |
| `nats_url` | Yes | NATS server URL (`nats://`, `tls://`, `ws://`, or `wss://`). |
| `nats_credentials_file` | No | Path to NATS JWT/nkey `.creds` file. |
| `nats_tls` | No | Force TLS (`tls://` already enables TLS without a custom CA). |
| `nats_ignore_discovered_servers` | No | Ignore broker-advertised cluster peers (useful behind load balancers). |
| `nats_tls_ca` | No | Path to CA certificate PEM for NATS TLS. |
| `nats_tls_cert`, `nats_tls_key` | No | Client cert/key PEM paths for NATS mTLS; provide both together. |
| `nats_replicas` | No | JetStream bucket replicas: `1`, `3`, or `5` (default `1`). |
| `keyring_file` | Yes | Path to shared `harnx-credentials-keygen` JSON keyring. |
| `provider` | Yes | `"github-app"` or `"oauth-app"`. |
| `client_id` | Yes | GitHub App or OAuth App client ID (1–256 bytes). |
| `client_secret_file` | Yes | Path to OAuth client secret file. |
| `machines` | No | Array of `{principal, token_sha256, repo_ids, scopes, expires_at}` (default `[]`). |

### CLI flags and environment variables

| Flag | Environment variable | Default | Purpose |
| --- | --- | --- | --- |
| `--local-mode` | `HARNX_REVIEW_LOCAL_MODE` | `false` | Single-user loopback mode; see [Local mode](#local-mode-single-user-tool-server). |
| `--auth-config` | `HARNX_REVIEW_AUTH_CONFIG` | None | Path to auth JSON; required for repository content and shared state. |
| `--addr` | `HARNX_REVIEW_ADDR` | `127.0.0.1:8086` | TCP bind address for HTTP listener. |
| `--public-base` | `HARNX_REVIEW_PUBLIC_BASE` | `http://127.0.0.1:8086/` | Canonical external base URL (HTTPS or loopback HTTP), including subpath prefix. |
| `--cache-root` | `HARNX_REVIEW_CACHE_ROOT` | `.harnx-review-cache` | Per-replica OS-locked Git bare cache root. |
| `--local-cache-base` | `HARNX_REVIEW_LOCAL_CACHE_BASE` | user cache dir | Local mode only: base of the shared `harnx-review/` cache root (conflicts with `--cache-root`). |
| `--web-assets` | `HARNX_REVIEW_WEB_ASSETS` | `<data_dir>/review-web-assets` | Built `review-web` assets directory (used when `index.html` exists). |
| `--github-token-file` | `HARNX_REVIEW_GITHUB_TOKEN_FILE` | None | GitHub PAT file (mutually exclusive with App flags). |
| `--github-app-id` | `HARNX_REVIEW_GITHUB_APP_ID` | None | GitHub App ID (requires key file). |
| `--github-installation-id` | `HARNX_REVIEW_GITHUB_INSTALLATION_ID` | None | Optional GitHub App installation ID. Omit to resolve the installation per repository. |
| `--github-private-key-file` | `HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE` | None | Path to GitHub App PEM private key. |
| `--review-retention-seconds` | `HARNX_REVIEW_RETENTION_SECONDS` | `2592000` (30d) | Inactive review/viewed retention (max 365d). Must match across replicas. |
| `--review-stream-limit` | `HARNX_REVIEW_STREAM_LIMIT` | `128` | Max concurrent SSE streams per replica (`1..=1024`). |
| `--harnx-tools` | `HARNX_REVIEW_HARNX_TOOLS` | `false` | Hosted mode: also serve the `reviews` harnx toolset over NATS; see [Agent tools](#agent-tools-reviews-toolset). Requires `--auth-config`. Local mode always serves it. |
| `--session-cluster` | `HARNX_REVIEW_SESSION_CLUSTER` | None | NATS cluster recorded for sessions leased by non-local workers, so a submitted review can be routed back to them. |
| `--source-mode` | — | `github-only` | `github-only` or `configured-local`. |
| `--local-repo` | — | `[]` | Repeatable `owner/repo@<repo_id>=<path>` local checkout binding. |
| `--local-root` | — | None | Root directory required for relative `--local-repo` paths. |
| `--git-processes` | — | `4` | Max concurrent Git subprocesses per replica. |
| `--git-timeout-seconds` | — | `120` | Git command/queue timeout. |
| `--max-file-bytes` | — | `1048576` (1 MiB) | Max rendered text bytes per file side. |
| `--max-files` | — | `2000` | Max changed files per comparison. |
| `--max-repositories` | — | `128` | Max cached repositories per replica. |
| `--max-repo-bytes` | — | `2147483648` (2 GiB) | Max per-repository cache size. |
| `--max-cache-bytes` | — | `10737418240` (10 GiB) | Total Git cache budget per replica. |
| `--cache-idle-seconds` | — | `1209600` (14d) | Idle repository cache eviction TTL. |

## Two-replica deployment behind private ingress

Run an independent JetStream-enabled NATS server (or a 3-node cluster matching `nats_replicas: 3`; see [NATS setup](../nats/setup.md)), start two `harnx-review` replicas with identical `--public-base`, `--auth-config`, `--review-retention-seconds`, and shared `keyring_file`, and give each replica its own `--cache-root`:

```sh
# Replica A
harnx-review \
  --addr 127.0.0.1:8086 \
  --public-base https://reviews.internal/review/ \
  --cache-root /var/lib/harnx-review/cache-a \
  --web-assets /usr/local/share/harnx/review-web-assets \
  --github-app-id 123 \
  --github-private-key-file /run/secrets/harnx-review/app-key.pem \
  --auth-config /run/secrets/harnx-review/auth.json

# Replica B (separate --cache-root; same NATS, keyring, public-base, and retention)
harnx-review \
  --addr 127.0.0.1:8087 \
  --public-base https://reviews.internal/review/ \
  --cache-root /var/lib/harnx-review/cache-b \
  --web-assets /usr/local/share/harnx/review-web-assets \
  --github-app-id 123 \
  --github-private-key-file /run/secrets/harnx-review/app-key.pem \
  --auth-config /run/secrets/harnx-review/auth.json
```

Place both replicas behind a private reverse proxy that terminates TLS, enforces client mTLS (or an authenticated edge proxy with a separate private mTLS route for unattended machine clients), preserves the `/review/` prefix, forwards `Host` and `X-Forwarded-Proto`, and disables SSE buffering:

```nginx
upstream harnx_review_replicas {
    server 127.0.0.1:8086;
    server 127.0.0.1:8087;
}

server {
    listen 443 ssl;
    server_name reviews.internal;

    ssl_certificate /etc/nginx/tls/server.crt;
    ssl_certificate_key /etc/nginx/tls/server.key;
    ssl_client_certificate /etc/nginx/tls/client-ca.crt;
    ssl_verify_client on;

    # Preserve the /review/ subpath matching --public-base https://reviews.internal/review/
    location /review/ {
        proxy_pass http://harnx_review_replicas;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Connection "";

        # Required for live SSE invalidations on .../events
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 3600s;
    }
}
```

If an edge OAuth proxy is used in front of browsers, do not send agents through browser OAuth redirects or share browser cookies. Expose an equivalent private mTLS route to `/review/api/machine/` and keep `127.0.0.1:8086` and `127.0.0.1:8087` unreachable except through the proxy.

## Source modes and unpublished local checkouts

- **`github-only` (default):** Reads pushed GitHub refs only and rejects local source requests and `WORKTREE`, even if `--local-repo` mappings remain on the CLI. Requests never accept arbitrary disk paths or Git remote URLs.
- **`configured-local`:** Enabled with `--source-mode configured-local`, `--local-root <dir>`, and `--local-repo owner/repo@<repo_id>=<path>`. This deliberately exposes unpublished local checkout contents—including staged additions, unstaged edits, and non-ignored untracked files under `head=WORKTREE`—to **every GitHub user authorized to read that repository**. Enable it only when both the checkout files and the repository's authorized reviewers are operator-trusted.

`WORKTREE` comparisons compute a content fingerprint (`mapping`, `head_sha`, and file-content/path/mode hash), stay isolated from committed `HEAD` reviews, and never appear in machine polling. Run a single configured-local replica or keep identical trusted mounts and mappings across replicas.

## Review state, pinned reads, and 410 retention

- **Shared saves vs. submitted readiness:** Browser routes (`api/reviews/{repo_id}/{head_sha}`) return all saved comments and drafts across repo-authorized users. An author must explicitly call `Submit` (`POST .../submit`) with an exact list of `{id, content_version}` pairs—or `[]` for explicit approval without comments—before their feedback becomes ready. Editing, deleting, or adding a comment clears only that author's readiness; replies and completion toggles never create or clear readiness.
- **Non-consuming pinned-SHA machine reads:** Machine polls (`GET api/machine/reviews/{repo_id}/{head_sha}`) return only currently ready selections (plus replies and completion) and never return drafts. Reads are repeatable and non-consuming; there is no delivery journal, batch cursor, or consumption flag.
- **Pinned objects and `410 snapshot_unavailable`:** Code routes reconstruct exact pinned commit, merge-base, and blob objects and never substitute moving branch or default-branch bytes. If force-pushes, Git garbage collection, and cache eviction make pinned objects unavailable, code/file reads and new comment creation return `410 snapshot_unavailable`, while saved annotations and line quotes remain readable by immutable `repo_id` via `GET api/reviews/...` and `GET api/machine/reviews/...`. The browser UI retains unsaved editor text across `401`, `409`, `410`, and SSE disconnects.

## Cache filesystem permissions

The cache root holds clones of the repositories under review, which may be private.
harnx-review doesn't validate or change the permissions, ownership, or symlinks of any
existing directory or symlink along the cache path—including explicit paths, default paths
(hosted `.harnx-review-cache` in the working directory; local `<user cache dir>/harnx-review/`),
and the local shared temporary-directory fallback (`<temp dir>/harnx-review-<uid>/harnx-review/`
on Unix, or `<temp dir>/harnx-review/` elsewhere, when the OS reports no user cache dir).
It starts as-is under `umask 0002`, with group-writable ancestors, a pre-created
group-writable root or base, a symlinked root, or a symlinked ancestor such as `~/.cache`
or `/tmp`. Missing directories created by the service start out mode `0700` on Unix;
keeping the chosen, default, or fallback cache root and all of its ancestors private (and
fixing any pre-existing path or later change) is the operator's responsibility. `umask 077`
only affects entries created after it is set.

- **Multi-user hosts:** don't rely on the default relative `.harnx-review-cache` or on a
  shared temporary-directory fallback under `/tmp` or `$TMPDIR`. If `<temp dir>/harnx-review-<uid>`
  or its `harnx-review/` subdirectory already exists or was symlinked by another user before
  first start (or sits in a temp directory without the sticky bit), harnx-review uses it
  without checking ownership or mode. Put `--cache-root` (or `--local-cache-base` in local
  mode) under a directory only the service user can access, for example `install -d -m 0700
  <dir>` as the service user, and keep the root inside it. Don't rely on the umask or on
  the root's own mode: a `0700` directory doesn't protect itself from someone who can
  rename it away by writing its parent.
- **Paths and symlinks:** the cache path, and whatever its symlinks resolve to, must not be
  replaceable by untrusted users while the service runs. Don't let another principal
  rename cache paths, change their permissions or ACLs, or mount a different filesystem
  there. Use a dedicated service UID and a per-replica volume.
- **Containers:** single-user hosts and containers rely on the container's or host's own
  isolation; the cache isn't more sensitive than the credentials stored beside it.
- **Windows and other non-Unix systems:** the service creates no ACLs. Provision an
  owner-only, inheritable ACL on the cache root and its parent yourself, and don't run on
  filesystems that can't provide it.
- **Still enforced:** the cache lock (`.owner.lock`) must be a regular file and isn't
  followed through a symlink, the root must be a directory, the `.locks/` and `.failures/`
  directories inside it must be real directories rather than symlinks, and each hosted
  replica takes the lock exclusively (local-mode processes share it). These guard against path confusion, not against other users.
  Configured-local checkouts are operator-trusted sources and are never chmodded or moved
  by cache management.

## Quotas, TTLs, caches, and SSE limits

| Resource | Limit / TTL | Notes |
| --- | --- | --- |
| `harnx_review_oauth_flows` | 10 m TTL, 32 KiB/record, 64 MiB bucket | History 1, limit markers; absolute expiry enforced on read. |
| `harnx_review_browser_sessions` | 7 d TTL, 32 KiB/record, 64 MiB bucket | Absolute lifetime (not extended by refresh); 60 s refresh lease, 15 s OAuth timeout. |
| `harnx_review_documents` | 30 d default TTL (`--review-retention-seconds`), 512 KiB/record, 128 MiB bucket | History 1, limit markers; 300 comments, 100 replies/comment, 300 ready reviewers, 16 KiB body/quote. |
| `harnx_review_viewed` | Matches `--review-retention-seconds`, 128 KiB/record, 128 MiB bucket | History 1, limit markers; 2,000 file entries per user per generation. |
| Machine JSON response | 64 KiB max | Exceeding returns `413 review_output_too_large` with URL; never truncated or turned into `ready: false`. |
| Per-replica Git cache | 128 repos, 2 GiB/repo, 10 GiB total, 14 d idle TTL | 200 ms disk monitor (short transient overshoot possible; use filesystem/container disk quotas for hard caps); hourly sweep. |
| SSE streams (`.../events`) | `--review-stream-limit` (default 128/replica) | Exact-key header-only NATS watches (`docs` + user `viewed`), 1-slot queue, 15 s reconcile, `<=30 s` / expiry auth recheck, no `Last-Event-ID` replay. |

All replicas must share the same `nats_replicas` and `--review-retention-seconds`; incompatible JetStream bucket settings fail startup fast. Reads and SSE heartbeats do not extend review retention. Corrupt or unbound numeric cache directories count toward Git cache quotas and require stopping that replica and removing the directory manually.

### Rolling back to an older binary

Do not point an older `harnx-review` binary at a cache root that a newer version wrote or touched:

- **Incompatible binding format:** Newer `harnx-review-binding.json` files include `inventory_generation` and `publishing` fields. Older binaries parse bindings with `deny_unknown_fields` and reject those directories.
- **Unchecked startup sweep vs. supervised writers:** Older binaries' startup sweep removes `.clone-*` directories unconditionally without honoring `.locks/` write or maintenance leases retained by orphaned Unix `harnx-review` writer supervisors.

To roll back safely (in hosted deployments or local mode):

1. Stop all new-version `harnx-review` processes and **drain all writers**—wait for every `git` child and, on Unix, every supervisor child to finish or exit cleanly before downgrading. Windows uses kill-on-drop and a Windows Job Object, not a Unix supervisor with inherited locks.
2. Start the older binary with a **separate, fresh, private cache root** (a new `--cache-root`, or a new `--local-cache-base` in local mode, inside a directory only the service user can access on multi-user hosts). Don't reuse the newer version's root or edit `harnx-review-binding.json` files.
3. Expect cold clones on the fresh root. Old pinned commits whose objects are no longer reachable from GitHub refs (after force-pushes or Git garbage collection) may be unrecoverable (`410 snapshot_unavailable`) on the cold root, though saved NATS annotations remain readable.

## Agent client and cloud workflow

Agents do not use browser cookies, edge OAuth redirects, or `harnx-proxy-auth`. Configure the machine client with client mTLS plus a scoped machine bearer mounted read-only inside the agent environment (see [Pushed-commit review client](../../packages/pantheon/REVIEW-CLIENT.md) for the complete protocol and flags):

```text
/opt/harnx-review-client/wait-for-pr-stable.sh
/opt/harnx-review-client/wait-review-channel.sh
/opt/harnx-review-client/harnx-review-client.py
/run/secrets/harnx-review/{token,client.pem,client.key,ca.pem}
```

- **Permissions and isolation:** Keep private key and bearer `token` files at mode `0400` or `0600`, readable only by the client UID. Mount only the machine bearer and mTLS client materials—never mount the service's GitHub PAT/App key, OAuth client secret, or NATS keyring into agent containers. These `/opt/harnx-review-client/` and `/run/secrets/harnx-review/` paths are deployment prerequisites that operators must install or mount; existing base sandbox images do not include them automatically.
- **Environment variables:** Export `HARNX_REVIEW_BASE_URL` (e.g. `https://reviews.internal/review/`), `HARNX_REVIEW_TOKEN_FILE=/run/secrets/harnx-review/token` (or tool-scoped injected `HARNX_REVIEW_TOKEN`), `HARNX_REVIEW_CLIENT_CERT`, `HARNX_REVIEW_CLIENT_KEY`, `HARNX_REVIEW_CA_CERT`, and optional `HARNX_REVIEW_REQUEST_TIMEOUT_SECONDS` (default `15`, range `>0..=180`, connect budget `<=10 s`). Shipped YAML templates inherit these names through top-level `env_passthrough` only for those tools, in both sandbox modes; `sandbox.env` alone is sandbox-only. Keep explicit sandbox read grants for scripts/secrets. Do not add reusable tokens to a generic server's global `--env` flags or `.env.bash`: those affect every ordinary shell call. The cloud built-in executable route instead needs per-call file-path/configuration bindings or a dedicated client-only environment; see the client guide for its separate GitHub authentication prerequisite and same-UID/filesystem isolation limits.
- **Built-in cloud `bash_exec` waiter recipe:**

  ```sh
  /opt/harnx-review-client/wait-for-pr-stable.sh \
    --max-wait-seconds 300 \
    --repo owner/repo \
    --branch feature/name \
    --expected-sha "$pushed_sha" \
    --review-base-url "$HARNX_REVIEW_BASE_URL"
  ```

  Set outer `timeout_secs` above `300` with `on_overflow: head_tail` and enough output budget to capture the full JSON result.
- **Deadlines, retries, output caps, and cancellation limits:**
  - Channel transport failures use **three consecutive attempts** (spaced by the normal 60-second poll interval) before returning exit `1` with `review_channel_unavailable` and the last known GitHub state.
  - Exceeding `--max-wait-seconds` terminates any held HTTP or `gh` process groups and emits `PR_PENDING reason=max_wait_exceeded state=pending` with exit `2`.
  - Helper wire and rendered JSON outputs are independently capped at 64 KiB (`review_output_too_large` + permalink, exit `1`).
  - Built-in cloud `bash_exec` ignores incoming user messages and renders plain text without JSONL progress; cancel via invocation cancellation or `bash_spawn` + `bash_terminate`. (Pantheon's YAML `wait_for_pr_stable` tool retains `on_user_message: terminate` and JSONL progress.)

## Local mode (single-user tool server)

`--local-mode` is for running harnx-review on a developer machine, typically as a harnx
tool server, rather than as a hosted deployment. It needs only a NATS connection and a
PAT; there's no OAuth app, `--auth-config` or keyring.

```sh
HARNX_NATS_URL=nats://nats.internal:4222 \
HARNX_NATS_TOKEN=... \
HARNX_REVIEW_GITHUB_TOKEN_FILE=$HOME/.config/harnx/github-token \
harnx-review --local-mode --addr 127.0.0.1:0
```

- **Identity.** Every browser request acts as the PAT's owner, resolved once in the
  background at startup (10 second bound). Repository access is checked with that PAT.
  Until the probe finishes, session and review routes answer `503 initializing`; a
  rejected or stalled probe answers `503 github_identity_failed`.
- **Token rotation.** The token file is read once. Replacing the token needs a restart
  (hosted mode rereads PAT files instead). If the file is missing at startup the service
  still listens and answers `503 github_token_unavailable`.
- **NATS.** Connection settings come from `HARNX_NATS_URL`, `HARNX_NATS_TOKEN` and
  `HARNX_NATS_TLS*`. Reviews use the same buckets as hosted replicas, so annotations are
  shared with them and with other local instances.
- **Single user only.** Anything that can reach the port acts as the PAT's owner: other
  local processes, other users on a shared host, containers sharing the network
  namespace, and anyone reaching it through SSH or IDE port forwarding. Run it only on a
  machine (or sandbox) you don't share, and don't forward the port.
- **Listener.** `--addr` must be loopback. The public base is derived from the bound
  port. Review and comment URLs in browser review responses and `/api/compare` are
  rewritten to it, dropping any path prefix of the deployment that saved them. (Hosted
  replicas rewrite those responses to their own public base the same way; the machine
  API returns stored URLs unchanged.) All requests must use the
  exact `Host`; writes also need the matching `Origin` and the session's CSRF token, and
  API reads that a browser marks as cross-site (`Sec-Fetch-Site`) are refused, so other
  web pages can't open reviews through the port.
- **Cache.** By default every local process shares one root, `<user cache dir>/harnx-review/`
  (falling back to `<temp dir>/harnx-review-<uid>/harnx-review/` on Unix, or
  `<temp dir>/harnx-review/` elsewhere, when the OS reports no user cache dir). A repository
  is cloned once; later processes and restarts reuse it, and warm fetches update it in place
  while other processes read. `--local-cache-base`
  (`HARNX_REVIEW_LOCAL_CACHE_BASE`) replaces the user cache dir, and local processes given the
  same `--cache-root` share that root the same way. A hosted replica and local processes
  can't use the same root. Nothing checks the mode, owner, or symlinks of any existing root,
  base, fallback (`<temp dir>/harnx-review-<uid>`), or ancestor, so a group-writable
  `~/.cache` (umask 002) or a symlinked path works; missing directories along the path are
  created `0700` on Unix. Keeping the default, fallback, or chosen path and all of its
  ancestors private is the operator's responsibility—on a multi-user host, put
  `--local-cache-base` or `--cache-root` under a directory only you can access rather than
  relying on defaults or a shared temp directory; see
  [cache filesystem permissions](#cache-filesystem-permissions). The processes coordinate with
  `flock` locks, which assumes one user and a local filesystem: with a home directory on
  NFS, point `--local-cache-base` at a host-local directory.
- **Upgrading from per-process caches.** Earlier versions gave each process its own
  directory under `harnx-review/instances/`. The new version ignores that tree and never
  deletes it. Stop the old processes, then run `rm -rf ~/.cache/harnx-review/instances`
  (adjust the path for `--local-cache-base`). Don't point `--cache-root` into it. For
  downgrading, see [Rolling back to an older binary](#rolling-back-to-an-older-binary).
- **Writer locks and crashes.** Cold clones and growing warm fetches (both branch refreshes
  and missing-commit fetches) hold both the repository's write lock and the root-wide
  maintenance lock across quota admission and the `git` fetch. A cold clone or growing warm
  fetch on one repository therefore delays other cold clones and growing fetches on the same
  cache root, while ready reads that need no writer (including serving already-cached commits
  during a warm fetch or when a freshness refresh is busy) continue without blocking. On Unix,
  Git commands that write the cache run under a supervisor (the `harnx-review` binary
  re-executed; no external tool needed) that inherits those lock descriptors and holds them
  until `git`'s process group is killed and reaped. A process killed mid-clone or mid-fetch
  can keep that repository's write lock and the root-wide maintenance lock held for up to the
  fetch timeout (30 minutes) plus a 2-second grace on Linux (on other Unix systems the bound
  is best effort), delaying other cold clones and growing fetches on that root while ready
  reads keep running. Windows uses kill-on-drop and a Windows Job Object to terminate Git
  children instead of a Unix supervisor with inherited locks.
- **Rejected options.** `--auth-config`, `--public-base` and GitHub App flags fail at
  startup. OAuth and machine API routes aren't served.

## Agent tools (`reviews` toolset)

harnx-review can register a `reviews` toolset in the harnx tool registry, so agents call
`reviews_link`, `reviews_link_plan`, `reviews_reply` and `reviews_resolve` like any other tool
server's tools. Local mode always serves it; hosted replicas serve it only with `--harnx-tools`. Tools are
registered under `HARNX_SERVER_SCOPE` (default `shared`).

- `reviews_link {repo, head, base?}` opens the pushed-head review and returns its `url`,
  the `repo` (with its numeric `id`), the resolved `head_sha` and the review `generation`,
  and records which harnx session asked. The calling session must hold a worker lease
  (`harnx_leases`); sessions on local workers are routed back to that worker, others to
  the `--session-cluster` cluster. `head` and `base` are branch names or full commit ids;
  tags aren't resolved. The link is pinned from the GitHub API alone (commit lookups and
  one compare for the merge base), without cloning or diffing, so it answers quickly on
  large repositories. If GitHub doesn't answer within 40 seconds the call fails with
  `github_timeout` and nothing is recorded.
- `reviews_link_plan {plan_url}` opens a plan review (local mode only, see
  [Plan review](#plan-review-local-mode-only)) and returns `{plan_url, url, generation}`.
- `reviews_reply {repo_id, head_sha, generation, comment_id, version, body}` replies to a
  submitted comment as `harnx.<agent>.<session>` and returns the thread's new `version`.
- `reviews_resolve {repo_id, head_sha, generation, comment_id, version, completed?}` marks
  the comment resolved, or reopens it with `completed: false`. Both refuse heads the
  session didn't link and stale generations. For a plan review, pass `plan_url` in place
  of `repo_id` and `head_sha`; a call naming both or neither is rejected.

In local mode the tools act as the PAT's owner and answer `initializing`,
`github_token_unavailable` or `github_identity_failed` like the HTTP routes. In hosted
mode they use the service's GitHub credentials.

Session links live in the `harnx_review_registrations` KV bucket (one revision per key,
entries expire after `--review-retention-seconds`). Each link records the session's creation
time, so a session deleted and created again under the same id doesn't inherit the old
session's links.

Beyond the review buckets, the NATS user needs:

- the JetStream API to create, read and write the `harnx_review_registrations`,
  `harnx_tool_registry` and `harnx_tool_invocations` (tool call journal) KV buckets, and
  room in the account's JetStream storage for them;
- read access to `harnx_leases`, and to the `harnx_sessions` session metadata bucket
  (`reviews_link`, `reviews_link_plan`, `reviews_reply` and `reviews_resolve` check the
  calling session's record; the tools never create that bucket);
- subscribe on `harnx.v1.<scope>.tools.<identity>.>` (tool requests, in queue group
  `<identity>`; `<identity>` is the token after `<scope>.` in the server's
  `harnx_tool_registry` key) and on
  `harnx.v1.<scope>.tools.control` (cancels), and publish on callers' reply inboxes and
  the control subject (progress). Don't grant `harnx.v1.<scope>.tools.>`: that would let
  harnx-review answer requests meant for other tool servers in the scope;
- for submit delivery, what a harnx frontend needs to prompt a session: read session
  metadata, write the admission records under `sessions/<storage key>/` in
  `harnx_sessions` (including `sessions/<storage key>/activity`, which delivery creates
  before appending when it is missing), read and append to session logs, and publish session
  activations (including the JetStream API for the notify streams).

Publishing a tool request is what makes a link, reply or resolve happen, so only trusted
harnx workers should be able to publish on the reviews tool subjects: the service takes
the calling session named in the request on trust. Only the review service
should be able to write `harnx_review_registrations`: a row there decides which session
gets each submitted review.

The trust boundary is the NATS credentials: anything holding them can prompt any session,
so give harnx-review the same trust as a frontend. In hosted mode the tools act with the
review service's own GitHub reach. The browser authorization and the auth config's repo
access rules don't apply to calls arriving over NATS, so any session that can call the
tools can link, reply to and resolve reviews on every repository the service can read.

To start it from a harnx worker, add Pantheon's `tool_servers/reviews.yaml` (or an
equivalent entry) to the worker's tool servers. It sets `linger: never`: a worker only
counts running turns as users, and the default linger would stop the server between
turns, taking open review pages with it. If the binary is missing, the worker logs the
server as unavailable and turns carry on without the tools.

### Submit delivery

When a reviewer's Submit changes their ready selection on a pushed review, harnx-review
prompts every session linked to that review. The prompt starts with
`Review submitted for <owner>/<repo> @ <sha>` and the review URL (on the submitting
instance's public base, as in browser responses), then lists every submitted comment at
that revision (author, file and lines, quote, body, `comment_id` and `version`) with the
`repo_id`, `head_sha` and `generation` the reply and resolve tools take. An empty
selection arrives as `Review submitted with no comments (approved)`. Commit feedback over
64 KiB is replaced by a note to open the URL; plan feedback is cut down instead (see
[Plan review](#plan-review-local-mode-only)).

The prompt goes in the way any harnx client sends one: it's appended to the session's log,
then the session's worker is woken, on its own subject for local workers or on
`cluster.<session-cluster>.sessions.notify` for cluster workers. Nothing special happens
when that worker is gone, for example because the frontend that ran it has closed: the
prompt stays in the log and runs when a worker next picks the session up. Resubmitting the
same selection prompts nobody, and each committed revision is appended at most once per
session. Links from an earlier generation of the review, and sessions that no longer exist,
are skipped, as are links made by an earlier session with the same id. A session that's
already gone when delivery looks it up isn't created again; one deleted between that lookup
and the append can be. Delivery is best effort and doesn't affect
the Submit response: failures are logged to stderr and not retried.

## Plan review (local mode only)

A local-mode `harnx-review` can also review a harnx plan. An agent calls
`reviews_link_plan {plan_url}` with the plan's index URL (`cid:plan:<agent>/<session>/<slug>`,
not a task or note URL) and gives the user the `url` it returns, which looks like
`http://127.0.0.1:<port>/plans/<encoded plan URL>`. The page lists the plan index, its tasks
and notes, and the `cid:media:` attachments linked from them. A reviewer can comment on a line
range or a whole item of the stored Markdown (front matter included, so line 1 of a task is
`---`) and on a whole attachment, then Submit. Submit prompts every session that linked the
plan for the current generation, delivered the same way as a commit review: the prompt names
the `plan_url` and `generation`, and lists each comment with its item URL, revision, lines,
quote, `comment_id` and `version`. The agent has no tool to read a plan review, so plan
feedback over 64 KiB isn't replaced by a URL note. The room is shared between the comments
instead: long quotes and bodies are cut short with a `[cut short: N more bytes in the review]`
marker, each comment gets at least 1 KiB, and comments that still don't fit (about 60 or
more in one submit) are left out and counted as `... and N more`. The prompt then tells the
agent to open the URL and read a cut comment there before acting on it. A comment records
the item revision it was made on; if the
item changed after that, the page and the prompt flag it, and the stored quote isn't
re-anchored. If the plan store can't be read when the feedback goes out, the prompt says the
current revision is unknown instead of implying the item is unchanged. Agents answer with `reviews_reply` and `reviews_resolve` using `plan_url`.

Limits and requirements:

- **Local mode only.** Hosted mode answers `reviews_link_plan` with an error and serves no
  plan routes. Plan content comes straight from NATS, so reading a plan doesn't touch GitHub.
  Local mode starts without a token file, but it resolves the reviewer's GitHub identity from
  `HARNX_REVIEW_GITHUB_TOKEN_FILE` for `reviews_link_plan`, `reviews_reply`,
  `reviews_resolve`, `/api/auth/session` and every plan write route (comment, reply,
  resolve, submit). Without a readable, valid token those answer 503
  `github_token_unavailable` or `github_identity_failed`.
- **NATS access.** The NATS user needs read access to the `harnx_plans` KV bucket, plus the
  review buckets above, and read access to the `harnx_attachments` object store when plans
  link attachments. harnx-review opens these buckets and never creates them. A missing
  `harnx_plans` makes plan routes and `reviews_link_plan` answer `plan_store_unavailable`;
  diff reviews keep working. `harnx_attachments` is opened only when a plan links at least
  one `cid:media:` attachment. If it's missing, or a lookup fails or takes over 5 seconds,
  the plan still loads: those attachments are listed as unavailable (no type or size) and
  their preview answers 503 `attachment_unavailable`, so the page can retry. An object
  that's simply gone is listed as missing and its preview answers 404
  `attachment_missing`. In local mode any session whose tool server can read a plan on
  the shared NATS account can link it; that matches the single-user, per-worker deployment.
- **Plan identity is the URL.** A review belongs to the plan index URL, not to a particular
  copy of the plan. If a plan is deleted and a new one is stored at the same URL, the existing
  review, its generation, comments and session links carry over to the new plan; comments
  whose item revision no longer matches are flagged as changed. Linking again keeps the same
  generation; a new one starts only after the review document expires. Resolve or delete
  stale comments if the old feedback no longer applies.
- **Untrusted plan text.** The submit prompt wraps each quote taken from the plan in a
  `<quoted-plan-content>` block and tells the agent to treat it as data, since plan text is
  agent-authored and may contain instructions. Plan pages are served with
  `img-src 'self' data: blob:`, so Markdown in a plan can't make the browser fetch remote
  images.
- **Attachments.** Only `cid:media:` attachments linked from the plan's index, tasks or notes
  are served. HTML shows in an `<iframe sandbox>` without `allow-scripts` or
  `allow-same-origin`, and the response carries a sandbox CSP (no scripts, no network) that
  also applies when the URL is opened directly. JPEG, PNG, GIF and WebP show inline; SVG and
  all other types show metadata only. Attachments over 8 MiB are listed, but their bytes
  aren't served. The attachment preview is the one route allowed to be framed, by the
  review page itself; every other response keeps `X-Frame-Options: DENY`.
- **No live updates.** Plan reviews have no viewed state and no event stream. Use the page's
  Refresh control to see a revised plan or agent replies.
- **Mixed versions.** Plan review records use an optional `repository` and a `plan` comment
  anchor. An older `harnx-review` binary can't deserialize them, so it fails on plan reviews
  written by a newer one. Local mode runs one process per worker, so this only matters when
  binaries of different versions share a NATS account; upgrade them together.

The route and JSON contract is in
[`crates/harnx-review/docs/state-api.md`](../../crates/harnx-review/docs/state-api.md#plan-reviews-local-mode-only).

## Safe isolated local startup verification

Use a temporary directory, a pinned JetStream-enabled `nats-server`, and fixture secrets to verify two replicas sharing NATS storage without live GitHub credentials or mutating your user install:

```sh
set -euo pipefail
export PATH="$(asdf where nats-server)/bin:$PATH"
tmp="$(mktemp -d)"
nats_pid=""
rep_a=""
rep_b=""
cleanup() {
  for pid in ${rep_a:+"$rep_a"} ${rep_b:+"$rep_b"} ${nats_pid:+"$nats_pid"}; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  rm -rf "$tmp"
}
trap cleanup EXIT

mkdir -p "$tmp/nats"
# Each service creates its own cache root (0700). harnx-review doesn't check an existing one.
nats-server -js -sd "$tmp/nats" -a 127.0.0.1 -p 14222 >"$tmp/nats.log" 2>&1 &
nats_pid=$!

umask 077
./target/debug/harnx-credentials-keygen >"$tmp/keyring.json"
printf 'fixture-oauth-secret\n' >"$tmp/oauth-secret"
printf 'fixture-github-token\n' >"$tmp/github-token"
machine_hash="$(printf 'fixture-machine-key-at-least-32-bytes' | sha256sum | awk '{print $1}')"

cat >"$tmp/auth.json" <<EOF
{
  "nats_url": "nats://127.0.0.1:14222",
  "nats_replicas": 1,
  "keyring_file": "$tmp/keyring.json",
  "provider": "oauth-app",
  "client_id": "test-client-id",
  "client_secret_file": "$tmp/oauth-secret",
  "machines": [
    {
      "principal": "fixture-bot",
      "token_sha256": "$machine_hash",
      "repo_ids": [42],
      "scopes": ["reviews:read"],
      "expires_at": "2027-01-01T00:00:00Z"
    }
  ]
}
EOF

./target/debug/harnx-review \
  --addr 127.0.0.1:18086 \
  --public-base http://127.0.0.1:18086/review/ \
  --cache-root "$tmp/cache-a" \
  --web-assets review-web/dist \
  --github-token-file "$tmp/github-token" \
  --auth-config "$tmp/auth.json" >"$tmp/replica-a.log" 2>&1 &
rep_a=$!

./target/debug/harnx-review \
  --addr 127.0.0.1:18087 \
  --public-base http://127.0.0.1:18086/review/ \
  --cache-root "$tmp/cache-b" \
  --web-assets review-web/dist \
  --github-token-file "$tmp/github-token" \
  --auth-config "$tmp/auth.json" >"$tmp/replica-b.log" 2>&1 &
rep_b=$!

for port in 18086 18087; do
  ready=0
  for _ in $(seq 1 50); do
    if curl --fail -sS "http://127.0.0.1:${port}/review/healthz" >/dev/null; then
      ready=1
      break
    fi
    sleep 0.2
  done
  test "$ready" -eq 1
done

curl --fail -sS http://127.0.0.1:18086/review/api/config
curl -sS -i http://127.0.0.1:18086/review/api/auth/session   # Expect 401 authentication_required
curl -sS -i http://127.0.0.1:18087/review/api/machine/reviews/42/0123456789abcdef0123456789abcdef01234567 # Expect 401
curl -sS -i http://127.0.0.1:18086/review/auth/login         # Expect 303 to github.com + Path=/review/
curl --fail -sS http://127.0.0.1:18086/review/owner/repo/compare/main...feature/name | grep -q '<base href="http://127.0.0.1:18086/review/">'
```

What this isolated recipe verifies and what it leaves out:

- **Verified by the recipe:** Two `harnx-review` replicas connecting to shared NATS JetStream buckets with consistent `--public-base`, `--review-retention-seconds`, and `keyring_file`; fail-closed `401` responses on anonymous session and machine routes; OAuth redirect generation with `Path=/review/`; and prefixed static shell rendering with `<base href="http://127.0.0.1:18086/review/">`.
- **Not verified by the recipe:** Live GitHub OAuth token exchange, live GitHub API/Git transport, private reverse-proxy TLS/mTLS termination, browser interactions, or live production rollout. For mocked end-to-end OAuth, Git smart-HTTP, and two-replica Playwright coverage, see `crates/harnx-review/tests/it/nats_auth/process.rs::configured_standalone_process_starts_with_nats_and_never_serves_anonymous_repo_data` and `crates/harnx-review/tests/packaged_smoke_fixture.rs`.
- **Sandboxed client mount checks:** In capability-restricted test sandboxes, Pantheon namespace/secret-permission, scoped waiter authentication, and exact cloud-mount cases (`packages/pantheon/scripts/test_review_tool_routes.py`, class `Routes`: `test_actual_yaml_sandbox_env_and_secret_read_permissions`, `test_sandbox_waiter_scoped_github_and_machine_auth`, and `test_builtin_exec_exact_cloud_mount_paths`) skip and remain pending capable-host verification. Launcher environment/argv inspection without namespace enforcement is separate evidence, not proof of confinement.
