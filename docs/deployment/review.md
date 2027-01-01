# Deploying harnx-review

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md) · [harnx-review README](../../crates/harnx-review/README.md)

`harnx-review` is a harnx tool server. It registers the `reviews` toolset on the shared harnx NATS account, where agents call it like any other tool server, and it serves the review web UI (GitHub diff review and plan review) over HTTP. It keeps its review, OAuth and browser session state in JetStream buckets on that same NATS account and reads plans and attachments from the buckets harnx already keeps there. There is no separate NATS server or account for reviews.

Pick a mode by whether you pass `--auth-config`:

- **Without `--auth-config` (local mode):** one user on one machine. Pantheon starts it as a per-worker tool server; it binds a random loopback port and prints its URL on stderr, and agents get review links from the `reviews_link` and `reviews_link_plan` tools. See [Local mode](#local-mode-single-user-tool-server).
- **With `--auth-config` (OAuth mode):** a shared deployment. Browsers sign in with GitHub, replicas share state through NATS, and workers on the same tool scope reach the one hosted `reviews` toolset. The rest of this guide covers this mode, from the [NATS connection](#nats-connection-harnx_nats_) and [permissions](#nats-permissions) to a [Kubernetes example](#kubernetes-deployment).

## Architecture and trust boundaries

```text
Browser (OAuth + Origin/CSRF)
        |
        v
[Private Reverse Proxy / mTLS Ingress]
   /review/ on the review host -> review listener (--addr)
   /files/ on the attachment host -> attachment listener (--attachment-addr)
        |
        +---------------+---------------+
        |                               |
        v                               v
[harnx-review A]                [harnx-review B]
(--cache-root A)                (--cache-root B)
        |                               |
        +---------------+---------------+
                        |
                        v
                 [NATS JetStream]  <────  Agents (`reviews` toolset over
       (oauth_flows, browser_sessions,     harnx tool subjects, NATS ACLs)
        review_documents, review_viewed,
        registrations, tool registry)
```

`harnx-review` serves browsers over HTTP and agents over NATS: it registers the `reviews` toolset in the harnx tool registry (see [Agent tools](#agent-tools-reviews-toolset)), and agents never call its HTTP routes. It does not require `harnx-serve`, `harnx-worker`, the runtime outbox or MCP servers; submit delivery prompts sessions through the same NATS records a harnx frontend uses.

- **Mode follows `--auth-config`:** A hosted deployment always passes `--auth-config` (`HARNX_REVIEW_AUTH_CONFIG`), which selects OAuth mode: every repository content route needs a signed-in browser session and returns `401 authentication_required` otherwise. There is no anonymous-content flag. Without `--auth-config` the binary runs single-user [local mode](#local-mode-single-user-tool-server) on a random loopback port instead, and `--addr` is rejected.
- **Unauthenticated operational routes:** `GET healthz`, `GET metrics`, `GET api/config`, and static UI shell/asset routes carry no repository data or secrets. Keep the service listener behind your private network and reverse proxy anyway; never expose replica ports directly.
- **Ingress enforces mTLS, not `harnx-review`:** `harnx-review` serves plain HTTP on `--addr` and relies on the surrounding private network and reverse proxy to terminate TLS, enforce client mTLS (or authenticated edge access), strip or overwrite proxy identity headers, and prevent direct connections around the proxy.

## Prerequisites and packaging

Runtime prerequisites:

- `git` on `PATH` (integration fixtures also require `git-http-backend`).
- Direct outbound HTTPS access from `harnx-review` to `github.com` and `api.github.com`.
- The harnx NATS account your workers use: NATS Server 2.11+ with JetStream enabled (`HARNX_NATS_REPLICAS` matching your broker cluster), and a NATS user for harnx-review with the [permissions](#nats-permissions) below.
- One writable cache root per node, on a local filesystem (`--cache-root`, default `<user cache dir>/harnx-review`). Replicas and local-mode processes on a node may share one root; give each node its own, and don't put it on NFS or another network filesystem, because the per-repository locks use `flock`. In Kubernetes, set `--cache-root` to an `emptyDir` or other volume mounted inside the pod. Keep the cache root and its ancestors away from other users yourself; harnx-review doesn't check the mode, owner, or symlinks of existing paths, except the Unix temp-directory fallback (`<temp dir>/harnx-review-<uid>`), which must be a real directory owned by the service user and not group- or world-writable. See [cache filesystem permissions](#cache-filesystem-permissions).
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
   - **Cookies, Origin, and CSRF:** Cookies are opaque, `HttpOnly`, host-only, `SameSite=Lax`, and scoped to the `--public-base` path. `Secure` follows the configured `--public-base` scheme (`https` is required everywhere except loopback `http://localhost`, any `127.0.0.0/8` address, or `[::1]`), never forwarded headers. Every browser `POST`, `PUT`, `PATCH`, and `DELETE` request—including read-only `POST api/compare`, `POST api/file`, and `POST api/snapshot`—requires an `Origin` header matching `--public-base` and an `X-CSRF-Token` from `GET api/auth/session`. Changing `--public-base`, `provider`, or `client_id` isolates existing flow/session keys and requires users to log in again.

Agents don't authenticate over HTTP. They read and answer submitted feedback through the `reviews` harnx toolset over NATS (see [Agent tools](#agent-tools-reviews-toolset)).

## Configuration reference

### Auth configuration JSON (`--auth-config`)

`AuthConfig` is capped at 64 KiB and rejects unknown fields:

```json
{
  "keyring_file": "/run/secrets/harnx-review/keyring.json",
  "provider": "github-app",
  "client_id": "Iv1.0123456789abcdef",
  "client_secret_file": "/run/secrets/harnx-review/oauth-client-secret"
}
```

| Field | Required | Notes |
| --- | --- | --- |
| `keyring_file` | Yes | Path to shared `harnx-credentials-keygen` JSON keyring. |
| `provider` | Yes | `"github-app"` or `"oauth-app"`. |
| `client_id` | Yes | GitHub App or OAuth App client ID (1–256 bytes). |
| `client_secret_file` | Yes | Path to OAuth client secret file. |

The auth configuration holds no NATS settings. A config that still contains one of the
removed keys (`nats_url`, `nats_credentials_file`, `nats_tls`, `nats_tls_ca`, `nats_tls_cert`,
`nats_tls_key`, `nats_replicas`, `nats_ignore_discovered_servers`) fails startup with "NATS
settings moved to HARNX_NATS_* environment variables; remove nats_* from the auth config".
The `machines` key (bearer grants for the removed machine HTTP API) fails with "the machine
API was removed; remove machines from the auth config". Any other unknown key fails with the
generic unknown-field error.

### NATS connection (`HARNX_NATS_*`)

Both modes connect to the shared harnx NATS account the same way every other harnx NATS
client does, from these environment variables. Point harnx-review at the same broker,
account, CA/TLS settings and tool scope as the workers whose agents should use it, but give
it its own NATS principal (see [Identifying the harnx-review user](#identifying-the-harnx-review-user)):

| Variable | Required | Notes |
| --- | --- | --- |
| `HARNX_NATS_URL` | Yes | NATS server URL (`nats://`, `tls://`, `ws://`, or `wss://`). |
| `HARNX_NATS_TOKEN` | No | Broker auth token. NATS token auth has one principal per broker, so it can't select the restricted harnx-review user; use it only where every client shares one identity. |
| `HARNX_NATS_USER`, `HARNX_NATS_PASSWORD` | No | User name and password of the harnx-review user; provide both together. |
| `HARNX_NATS_TLS` | No | `true` forces TLS (`tls://` and `wss://` already imply it). |
| `HARNX_NATS_TLS_CA` | No | Path to CA certificate PEM for NATS TLS. |
| `HARNX_NATS_TLS_CERT`, `HARNX_NATS_TLS_KEY` | No | Client cert/key PEM paths for NATS mTLS; provide both together. With `verify_and_map` on the broker, the certificate selects the harnx-review user. |
| `HARNX_NATS_IGNORE_DISCOVERED_SERVERS` | No | Ignore broker-advertised cluster peers (defaults to on for WebSocket URLs, off for TCP). |
| `HARNX_NATS_REPLICAS` | No | JetStream bucket replicas (default `1`); match your broker cluster. |
| `HARNX_SERVER_SCOPE` | No | Tool scope the `reviews` toolset registers under (default `shared`). Workers only see tool servers in their own scope, so set the same value as theirs. |

`--session-cluster` (`HARNX_REVIEW_SESSION_CLUSTER`) names the harnx cluster whose workers
run your agents' sessions. When a session held by a cluster worker links a review, submit
delivery wakes that cluster (`cluster.<name>.sessions.notify`) so a worker picks the
feedback up. Set it to your workers' cluster name; without it, linking from a
cluster-worker session fails with `session_cluster_unset`. Sessions run by a local `harnx`
process are woken directly and don't need it.

One deployment serves one session cluster: every non-local link wakes the single
`--session-cluster` it was started with, whatever cluster the calling session belongs to.
If several clusters share one NATS account, run a harnx-review deployment per cluster, each
under its own `HARNX_SERVER_SCOPE` that only that cluster's workers use. Those deployments
aren't isolated from each other: the `harnx_review_*` bucket names are fixed, so every
deployment on the account shares the same review, OAuth, browser session and registration
buckets. They need the same `HARNX_NATS_REPLICAS` and `--review-retention-seconds` (different
bucket settings fail startup), and each needs its own scope's
`harnx.v1.<scope>.tools.<identity>.>` subscribe entry and control subject in its
[permissions](#nats-permissions).

Workers find the hosted toolset through their `HARNX_NATS_*` connection, while harnx-review
links reviews to sessions in the session plane (the buckets the cluster's
`nats_servers/<cluster>.yaml` points at). Both must be the same NATS account. A worker whose
tool discovery and session plane are in different accounts can call the toolset, but
`reviews_link` and `reviews_link_plan` can't find its session, and submitted reviews never
reach it.

Use TLS for any NATS connection that leaves the host: set `HARNX_NATS_TLS=true` (or a
`tls://` URL) and `HARNX_NATS_TLS_CA` when the broker's certificate comes from a private CA.
A token sent over plaintext NATS can be read by anyone on the path. Plaintext is only
reasonable for a broker on loopback, as in the smoke recipes below.

If the connection fails, startup exits with a fixed message that doesn't include the URL,
token or underlying error. A `HARNX_NATS_*` variable that isn't valid Unicode fails startup
with an error naming the variable, without its value.

Every replica needs the same `HARNX_NATS_*` settings in its own environment; the process
reads only what you set, so a variable you leave out is unset, not inherited from the old
auth config.

#### Identifying the harnx-review user

The [permissions](#nats-permissions) below are attached to a named NATS user, so the broker
has to know which user a connection belongs to. harnx-review authenticates with a
token (`HARNX_NATS_TOKEN`), a user and password (`HARNX_NATS_USER` and
`HARNX_NATS_PASSWORD`) or a TLS client certificate (`HARNX_NATS_TLS_CERT` and
`HARNX_NATS_TLS_KEY`). It doesn't read NATS `.creds` files. A user and password
selects the harnx-review user as a certificate does, with no certificates to issue.

- **Restricted user (recommended for shared deployments):** issue harnx-review its own client
  certificate and map it to a user on the broker with
  [`verify_and_map`](https://docs.nats.io/running-a-nats-service/configuration/securing_nats/auth_intro/tls_mutual_auth).
  `HARNX_REVIEW_PERMISSIONS` is the map from [NATS permissions](#nats-permissions), pasted
  above the `authorization` block (nats-server variables must be defined before they're
  used). This example keeps every user in the account harnx already uses; see below before
  you put them in a named account instead:

  ```text
  # HARNX_REVIEW_PERMISSIONS = { publish: { ... } subscribe: { ... } }, from NATS permissions

  tls {
    cert_file: "/etc/nats/server.pem"
    key_file:  "/etc/nats/server-key.pem"
    ca_file:   "/etc/nats/ca.pem"
    verify_and_map: true
  }
  authorization {
    users = [
      { user: "CN=harnx-review,O=example", permissions: $HARNX_REVIEW_PERMISSIONS }
      # Add one entry for every other client of this listener (workers, harnx-serve, other
      # tool servers, the nats CLI), each with the grants it already has. An entry without
      # `permissions` is unrestricted, so don't add bare placeholders.
    ]
  }
  ```

  ```sh
  export HARNX_NATS_URL=tls://nats.example.internal:4222
  export HARNX_NATS_TLS_CA=/run/secrets/nats/ca.pem
  export HARNX_NATS_TLS_CERT=/run/secrets/harnx-review/nats-client.pem
  export HARNX_NATS_TLS_KEY=/run/secrets/harnx-review/nats-client-key.pem
  unset HARNX_NATS_TOKEN
  ```

  The certificate must chain to the broker's `ca_file`, and the user name must match the
  certificate's subject (or a SAN, as described in the NATS docs). harnx-review's user must be
  in the same account as the workers' and frontends' users, since JetStream state (plans,
  attachments, sessions, leases, the tool registry and review state) belongs to one account.

  Decide which change you're making:

  - **Auth only, same account.** A broker that authenticates with a single
    `authorization { token: ... }` puts every client in the global account (`$G`). Listing
    the certificate users in a top-level `authorization { users = [...] }`, as above, keeps
    them in `$G`, so every existing bucket and stream stays visible. If the broker already
    uses named `accounts`, add the users to the account harnx uses today instead.
  - **Account move.** Putting the users in a new `accounts { HARNX { users = [...] } }` entry
    moves them out of `$G`. The new account starts with empty JetStream: plans, attachments,
    session records and logs, worker leases, the tool registry and review state stay
    stranded in `$G`, where the moved clients can't see them. Sessions and plans appear lost,
    users sign in again and review links stop working. Only do this deliberately, and copy
    the streams you need into the new account first (for example with
    `nats stream backup` and `nats stream restore`) or accept starting empty.

  `verify_and_map` applies to the whole client listener, not to one user. Once it's on, every
  client of that listener must present a certificate that maps to a user: workers,
  `harnx-serve` and other frontends, every independently deployed tool server, and the `nats`
  CLI you administer the broker with. The shared token stops working, since nats-server
  doesn't accept a token alongside a `users` list. Moving from token auth to this is therefore
  a change to both sides at once: the broker config above, and every client's environment
  (`HARNX_NATS_TLS_CERT`/`HARNX_NATS_TLS_KEY` in, `HARNX_NATS_TOKEN` out, or `tls_cert`/`tls_key`
  in `nats_servers/<cluster>.yaml`). Issue every certificate first, then switch the broker and
  the clients together in a planned window; clients still on the token can't connect once
  the broker reloads.
- **Single principal:** a broker that authenticates every client with one token
  (`HARNX_NATS_TOKEN`) can't tell harnx-review apart from workers, so the ACL below can't be
  applied to it alone. That's fine for a trusted single-team broker or the loopback smoke
  recipes, and it's what the token examples in this guide show; just don't expect the
  permission list to contain a compromised replica there.

### CLI flags and environment variables

| Flag | Environment variable | Default | Purpose |
| --- | --- | --- | --- |
| `--auth-config` | `HARNX_REVIEW_AUTH_CONFIG` | None | Path to auth JSON. Selects the mode: with it the service runs in OAuth (hosted) mode, without it in single-user [local mode](#local-mode-single-user-tool-server). |
| `--store` | `HARNX_REVIEW_STORE` | `nats` | Where reviews are kept: `nats` or `files`. `files` needs no NATS server, works only in local mode and serves the `reviews` tools only with `--mcp-stdio`. See [File store](../../crates/harnx-review/README.md#file-store). |
| `--store-dir` | `HARNX_REVIEW_STORE_DIR` | `<local user data dir>/harnx-review/store` | Directory for `--store files`; rejected with `--store nats`. Local filesystem only. |
| `--mcp-stdio` | None | Off | Serves the `reviews` tools over MCP on stdin and stdout, for one agent session. Requires `--store files`. See [Use from an MCP client](../../crates/harnx-review/README.md#use-from-an-mcp-client-no-harnx). |
| `--plan-dir` | None | None | Another directory, besides the working directory, that plan files may be read from. Repeatable. One that doesn't exist at startup is skipped with a warning; one that isn't a directory is an error. Requires `--store files`. See [Plans in local files](../../crates/harnx-review/README.md#plans-in-local-files). |
| `--addr` | `HARNX_REVIEW_ADDR` | `127.0.0.1:8086` | TCP bind address for the HTTP listener in OAuth mode. Requires `--auth-config`; without it the command fails at argument parsing. Local mode always binds a random loopback port. |
| `--attachment-base` | `HARNX_REVIEW_ATTACHMENT_BASE` | None | Public base URL for plan attachments, on a host other than `--public-base`'s (HTTPS unless loopback; may have a path prefix). Without it plans list attachments but don't serve them. OAuth mode only; local mode rejects it. |
| `--attachment-addr` | `HARNX_REVIEW_ATTACHMENT_ADDR` | `127.0.0.1:8087` | TCP bind address of the attachment listener. Requires `--attachment-base`. Give each replica on one host its own port. |
| `--public-base` | `HARNX_REVIEW_PUBLIC_BASE` | The bound address (`http://<addr>/`) for a loopback `--addr` | Canonical external base URL (HTTPS or loopback HTTP), including subpath prefix. Required when `--addr` isn't loopback. OAuth mode only. |
| `--cache-root` | `HARNX_REVIEW_CACHE_ROOT` | `<user cache dir>/harnx-review` | Git bare cache root, the same in both modes. Falls back to `<temp dir>/harnx-review-<uid>/harnx-review` on Unix when the OS reports no user cache dir. Local filesystem only. |
| `--web-assets` | `HARNX_REVIEW_WEB_ASSETS` | `<data_dir>/review-web-assets` | Built `review-web` assets directory (used when `index.html` exists). |
| `--github-token-file` | `HARNX_REVIEW_GITHUB_TOKEN_FILE` | Local mode: `<user config dir>/harnx-review/github-token`. OAuth mode: none | GitHub PAT file (mutually exclusive with App flags). |
| `--github-app-id` | `HARNX_REVIEW_GITHUB_APP_ID` | None | GitHub App ID (requires key file). |
| `--github-installation-id` | `HARNX_REVIEW_GITHUB_INSTALLATION_ID` | None | Optional GitHub App installation ID. Omit to resolve the installation per repository. |
| `--github-private-key-file` | `HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE` | None | Path to GitHub App PEM private key. |
| `--review-retention-seconds` | `HARNX_REVIEW_RETENTION_SECONDS` | `2592000` (30d) | Inactive review/viewed retention (max 365d). Must match across replicas. |
| `--review-stream-limit` | `HARNX_REVIEW_STREAM_LIMIT` | `128` | Max concurrent SSE streams per replica (`1..=1024`). |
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

Point both replicas at the harnx NATS account your workers use (a 3-node JetStream cluster here, matching `HARNX_NATS_REPLICAS=3`; see [NATS setup](../nats/setup.md)), start two `harnx-review` replicas with identical `--public-base`, `--attachment-base`, `--auth-config`, `--review-retention-seconds`, and shared `keyring_file`, and give each replica a cache root on its own local volume:

Each replica needs its NATS settings in its environment. This example uses a token-protected 3-node cluster with a private CA, which is a single-principal broker: the [permissions](#nats-permissions) can't be applied to harnx-review alone there. To run it as its own restricted user, replace `HARNX_NATS_TOKEN` with a client certificate as in [Identifying the harnx-review user](#identifying-the-harnx-review-user).

```sh
export HARNX_NATS_URL=nats://nats.internal:4222
export HARNX_NATS_TLS=true
export HARNX_NATS_TLS_CA=/run/secrets/harnx-review/nats-ca.pem
export HARNX_NATS_TOKEN="$(cat /run/secrets/harnx-review/nats-token)"
export HARNX_NATS_REPLICAS=3
```

```sh
# Replica A
harnx-review \
  --addr 127.0.0.1:8086 \
  --public-base https://reviews.internal/review/ \
  --attachment-addr 127.0.0.1:8186 \
  --attachment-base https://review-attachments.internal/files/ \
  --session-cluster east \
  --cache-root /var/lib/harnx-review/cache-a \
  --web-assets /usr/local/share/harnx/review-web-assets \
  --github-app-id 123 \
  --github-private-key-file /run/secrets/harnx-review/app-key.pem \
  --auth-config /run/secrets/harnx-review/auth.json

# Replica B (same NATS, keyring, public and attachment bases, and retention; its own ports,
# and its cache root on its own volume here)
harnx-review \
  --addr 127.0.0.1:8087 \
  --public-base https://reviews.internal/review/ \
  --attachment-addr 127.0.0.1:8187 \
  --attachment-base https://review-attachments.internal/files/ \
  --session-cluster east \
  --cache-root /var/lib/harnx-review/cache-b \
  --web-assets /usr/local/share/harnx/review-web-assets \
  --github-app-id 123 \
  --github-private-key-file /run/secrets/harnx-review/app-key.pem \
  --auth-config /run/secrets/harnx-review/auth.json
```

Place both replicas behind a private reverse proxy that terminates TLS, enforces client mTLS (or an authenticated edge proxy), preserves the `/review/` prefix, forwards `Host` and `X-Forwarded-Proto`, and disables SSE buffering:

```nginx
# In the http block: an access log format without the query string, which carries plan
# review tokens.
log_format harnx_review_noquery '$remote_addr [$time_local] "$request_method $uri" '
                                '$status $body_bytes_sent $request_time';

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

    # Plan review links carry their token in the query string, and sign-in carries return_to
    # and the OAuth code there too; log the path only. The format also leaves out the Referer.
    # nginx's error log quotes the full request line (query string included) whatever the
    # access log does, so restrict and redact the error log as well.
    access_log /var/log/nginx/harnx-review.access.log harnx_review_noquery;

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

upstream harnx_review_attachments {
    server 127.0.0.1:8186;
    server 127.0.0.1:8187;
}

# Plan attachments on their own host, matching --attachment-base
server {
    listen 443 ssl;
    server_name review-attachments.internal;

    ssl_certificate /etc/nginx/tls/attachments.crt;
    ssl_certificate_key /etc/nginx/tls/attachments.key;
    ssl_client_certificate /etc/nginx/tls/client-ca.crt;
    ssl_verify_client on;

    # Every attachment URL's path holds a credential for the plan's attachments, so don't
    # log requests here, not even $uri. nginx's error log still quotes the request line and
    # Referer of failed upstream requests, so restrict who can read it.
    access_log off;

    location /files/ {
        proxy_pass http://harnx_review_attachments;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header Connection "";

        # Take the whole response (up to 8 MiB) from the replica, then feed slow clients from
        # nginx. The replica's request limits end when it hands the body over, so without
        # buffering a slow reader holds that memory and delays the replica's shutdown.
        proxy_buffering on;
        proxy_buffers 16 1m;
        proxy_busy_buffers_size 2m;
        proxy_connect_timeout 5s;
        proxy_read_timeout 60s;
        send_timeout 60s;
    }
}
```

The attachment URL's credential is what authorizes a read, so the attachment host needs no
sign-in, but keep it behind the same edge authentication as the review host when you can:
then a leaked URL is still useless outside your network. Health-check each replica's attachment listener at
`http://127.0.0.1:8186/files/healthz` (the attachment base path plus `healthz`); the review
listener's `/review/healthz` doesn't cover it.

Agents reach review state through the `reviews` toolset over NATS, not through this proxy, so they never need browser cookies or OAuth redirects. Keep `127.0.0.1:8086`, `127.0.0.1:8087`, `127.0.0.1:8186` and `127.0.0.1:8187` unreachable except through the proxy.

nginx writes the request line, upstream URI and Referer to its error log for failed or slow
upstream requests, independent of `access_log`. On both hosts that line can hold a plan review
token, a sign-in `return_to` or an attachment credential. Every copy that still holds those
values unredacted needs readers restricted to the people who may hold the secrets themselves
and a short retention: the error log file, container stdout and stderr, pod logs, node and
kubelet log files, and collector buffers. Redact query strings and `/files/` paths before
logs reach any broader sink; redaction there doesn't make the unredacted copies upstream of it
safe.

After the proxy is up, check it from a browser on the private network: open a plan review link
from `reviews_link_plan` and make sure an attachment on the page loads through the attachment
host. Then confirm the attachment host serves nothing else: on it, both
`/review/api/auth/session` and `/api/auth/session` must return 404.

Check the logs in staging before production, with synthetic canary values you can search
for. None of these URLs need to name a real plan or credential:

1. Request each route with a canary, each with a
   `Referer: https://review.example.com/review/?token=CANARYREF` header:
   - review link: `https://review.example.com/review/plans/CANARYPLAN?token=CANARYTOKEN`
   - sign-in: `https://review.example.com/review/auth/login?return_to=/review/plans/CANARYRETURN`
     (a path under the public base, so `return_to` passes validation and the request
     reaches the sign-in redirect)
   - callback: `https://review.example.com/review/auth/callback?code=CANARYCODE&state=CANARYSTATE`
   - attachment, canary in the credential segment:
     `https://review-attachments.example.net/files/plans/CANARYPLAN/CANARYCRED/media/a/s/0`
2. Force an upstream error for each route on each upstream, the review listener and the
   attachment listener, so nginx writes the error log: point that upstream at a closed port,
   or block the replica port with a firewall rule, and repeat the requests for it. Confirm
   the error happened: the client gets nginx's 502 or 504, and nginx's error log has an
   `upstream` line for that request. Stopping every replica isn't enough with ingress-nginx,
   which answers 503 itself without proxying when a Service has no endpoints.
3. Search each sink from the list above separately for `CANARY`, and confirm each one
   received the forced-error lines (a sink that got nothing proves nothing). No canary
   should appear anywhere you haven't accepted it, with the restricted readers and retention
   described above.

## NATS permissions

harnx-review needs its own NATS user on the shared account, not the workers' or the frontends'
credentials; [Identifying the harnx-review user](#identifying-the-harnx-review-user) shows how
the broker tells that user apart. This is the publish and subscribe set it needs for scope
`shared`, as a `nats-server` permissions map assigned to a variable; the user entry in that
section refers to it as `$HARNX_REVIEW_PERMISSIONS`. The test config
`crates/harnx-review/tests/it/data/nats-permissions.conf` holds the same map inside a complete,
working `authorization` block. `____reviews` is its tool server identity
when `HARNX_SERVER_PACKAGE` and `HARNX_SERVER_CONFIG` are unset, as in a hosted deployment; when
Pantheon starts it the identity is `pantheon__reviews__reviews`. The identity is the part after
`<scope>.` in the server's `harnx_tool_registry` key (`<scope>.<identity>`), and the same token
follows `harnx.v1.<scope>.tools.` in its request subject.

The list covers sessions held by cluster workers. The `session_scope.__local__...` entry wakes
sessions held by a local `harnx` process; leave it out if only cluster workers use the
deployment.

```text
HARNX_REVIEW_PERMISSIONS = {
  publish: {
    allow: [
      "$JS.API.INFO",
      "$JS.API.STREAM.CREATE.*",

      # Best effort: config updates to its own buckets during upgrades.
      "$JS.API.STREAM.UPDATE.KV_harnx_review_documents",
      "$JS.API.STREAM.UPDATE.KV_harnx_review_viewed",
      "$JS.API.STREAM.UPDATE.KV_harnx_review_registrations",
      "$JS.API.STREAM.UPDATE.KV_harnx_review_oauth_flows",
      "$JS.API.STREAM.UPDATE.KV_harnx_review_browser_sessions",
      "$JS.API.STREAM.UPDATE.KV_harnx_tool_registry",
      "$JS.API.STREAM.UPDATE.KV_harnx_tool_invocations",

      "$JS.API.STREAM.INFO.*",
      "$JS.API.STREAM.MSG.GET.*",
      "$JS.API.DIRECT.GET.>",
      "$JS.API.CONSUMER.*.*",

      # Best effort: filtered consumers, acks and flow control.
      "$JS.API.CONSUMER.*.*.>",
      "$JS.ACK.>",
      "$JS.FC.>",

      "$KV.harnx_review_documents.>",

      # Best effort: commit reviews' viewed-file state.
      "$KV.harnx_review_viewed.>",

      "$KV.harnx_review_registrations.>",
      "$KV.harnx_review_oauth_flows.>",
      "$KV.harnx_review_browser_sessions.>",
      "$KV.harnx_tool_registry.>",
      "$KV.harnx_tool_invocations.>",
      "$KV.harnx_sessions.>",
      "slog.>",
      "cluster.*.sessions.notify",

      # Best effort: local sessions, legacy log subjects, cache invalidation.
      "session_scope.__local__.workers.*.sessions.notify",
      "sessions.*.log",
      "harnx.session.*.metadata.invalidated",
      "harnx.session.*.read.invalidated",

      "_INBOX.>",

      # Best effort: tool progress.
      "harnx.v1.shared.tools.control"
    ]
  }
  subscribe: {
    allow: [
      "_INBOX.>",
      "harnx.v1.shared.tools.____reviews.>",

      # Best effort: cancels.
      "harnx.v1.shared.tools.control"
    ]
  }
}
```

What each group is for, and what it lets the user do beyond that. Several wildcards can't be
narrowed to named streams because session log streams are named at runtime, so read this as
the authority you hand the user, not only what harnx-review uses:

- **Its own buckets.** harnx-review creates and writes `harnx_review_documents`,
  `harnx_review_viewed`, `harnx_review_registrations`, `harnx_review_oauth_flows`,
  `harnx_review_browser_sessions`, `harnx_tool_registry` and `harnx_tool_invocations` (the tool
  call journal). Leave room for them in the account's JetStream storage (see
  [Quotas](#quotas-ttls-caches-and-sse-limits)). `harnx_tool_registry` and
  `harnx_tool_invocations` are shared with every tool server in the account, so the user can
  rewrite or delete other servers' registrations and call records, not only its own.
- **Stream creation (`$JS.API.STREAM.CREATE.*`).** Submit delivery makes sure `harnx_sessions`
  and the day's session log stream exist before appending. The wildcard lets the user create
  any stream in the account, which uses account storage. Creating a stream that already exists
  with the same config changes nothing, but nothing stops a new stream under another name.
- **Stream info, message gets, direct gets and consumers.** These read KV entries, watches, key
  listings, the `harnx_plans` bucket, the `harnx_attachments` object store, worker leases
  (`harnx_leases`), session records and session logs. They aren't limited to those streams:
  the user can read every stream in the account, including every session's transcript, and
  `$JS.API.CONSUMER.*.*.>` also matches consumer deletion (`CONSUMER.DELETE.<stream>.<name>`) on
  any stream. harnx-review only reads plans and attachments, and the list grants no direct
  writes to `$KV.harnx_plans` or `$O.harnx_attachments`. That isn't an integrity boundary:
  `$JS.API.STREAM.CREATE.*` is account-wide server-side authority. The user could, for
  example, create a stream that sources `KV_harnx_plans` or `OBJ_harnx_attachments` (copying
  their content), or a stream whose RePublish setting publishes into `$KV.harnx_plans.>` or
  `$O.harnx_attachments.>`, where the server writes on its behalf.
- **Submit delivery.** Delivery prompts a session the way a harnx frontend does: it writes the
  admission and activity records in `harnx_sessions`, appends to the session log (`slog.>`),
  and wakes the worker (`cluster.<name>.sessions.notify`, or the local worker's subject). These
  grants cover every session in the account: the user can write any session's records, append
  to any session's log and wake any cluster's workers.
- **Inboxes (`_INBOX.>`).** Tool replies and JetStream API replies use the client's inbox.
  async-nats picks inbox names under `_INBOX.`, so the grant is account-wide: the user can
  publish to, and subscribe to, any client's reply inbox that uses the default prefix.
- **Tool requests.** Subscribe only on this server's own subject. Don't grant
  `harnx.v1.<scope>.tools.>`: that would let harnx-review answer requests meant for other tool
  servers in the scope.

Entries in a group under a best-effort comment (up to the next blank line) aren't on the
path the permission test drives, but are needed: bucket config updates during upgrades,
filtered consumers, acks and flow control (large reads stall without `$JS.FC.>`), commit
reviews' viewed state, waking local sessions, legacy session log subjects and cache
invalidation notices, and tool progress and cancels. The other entries are each required by
`local_mode::permissions::harnx_review_works_with_the_documented_nats_permissions`, which runs
OAuth-mode harnx-review as a user restricted to
[`crates/harnx-review/tests/it/data/nats-permissions.conf`](../../crates/harnx-review/tests/it/data/nats-permissions.conf)
and drives tool registration, worker discovery, `reviews_link_plan`, an attachment read and
Submit delivery. `local_mode::permissions::documented_permissions_match_the_test_config` fails
when this list and that file disagree.

Publishing a tool request is what makes a link, reply or resolve happen, so only trusted
harnx workers should be able to publish on the reviews tool subjects: the service takes the
calling session named in the request on trust. Only harnx-review should be able to write
`harnx_review_registrations`: a row there decides which session gets each submitted review.

The trust boundary is the NATS credentials: anything holding harnx-review's can read and
prompt any session in the account, so give it the same trust as a frontend. In OAuth mode the
tools act with the service's own GitHub reach. Browser authorization doesn't apply to calls
arriving over NATS, so any session that can call the tools can link, reply to and resolve
reviews on every repository the service can read.

## Workers that use the hosted toolset

Workers find tool servers through the `harnx_tool_registry` bucket, within one scope. To give
their agents the hosted `reviews` tools:

- Start the workers without `--manage-servers`, with the same `HARNX_SERVER_SCOPE` as
  harnx-review (`shared` unless you set it), and `HARNX_NATS_*` pointing at the same broker
  and account, with the same TLS settings. Workers keep their own NATS user; they don't share
  harnx-review's. A worker without `--manage-servers` refuses to start without
  `HARNX_SERVER_SCOPE`. Its tool discovery connection reads only `HARNX_NATS_*`, not
  `--cluster`'s `nats_servers/<cluster>.yaml`; see
  [Independently deployed tool servers](../nats/workers.md#independently-deployed-tool-servers).
- Put the workers' tool discovery connection and their session plane
  (`nats_servers/<cluster>.yaml`) in the same NATS account as harnx-review. Otherwise the
  worker finds the toolset, but harnx-review can't see the sessions it links.
- Set harnx-review's `--session-cluster` to the workers' `--cluster` name, so submitted
  reviews wake them. One deployment wakes one cluster; see
  [NATS connection](#nats-connection-harnx_nats_).

A worker started with `--manage-servers` (as `harnx` and `harnx-serve` start theirs) addresses
servers under its own private scope, so it never sees the hosted toolset. It launches
Pantheon's per-worker `reviews` server in local mode instead. Disabling that entry with a
package patch (`~/.config/harnx/packages/pantheon.patch.yaml`, see
[Local patch files](../packages.md#local-patch-files)) only stops the local instance; it
doesn't connect the worker to the hosted one:

```yaml
tool_servers:
  - 'if .name == "reviews" then .enabled = false end'
```

## Kubernetes deployment

This example runs two OAuth-mode replicas, each pod with the review listener on 8086 and the
attachment listener on 8087, behind ingress-nginx. The image (`docker/harnx.Dockerfile`)
already contains the UI assets and sets `HARNX_REVIEW_WEB_ASSETS`, so no `--web-assets` flag is
needed. Secrets hold the NATS CA and harnx-review's own NATS client certificate (mapped to its
restricted user, see [Identifying the harnx-review user](#identifying-the-harnx-review-user)),
the auth config, keyring and OAuth client secret, and the GitHub App key. Use a release that
includes this guide's shared-NATS `harnx-review` (the first release after 0.37.2):

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-review
  labels:
    app: harnx-review
spec:
  replicas: 2
  selector:
    matchLabels:
      app: harnx-review
  template:
    metadata:
      labels:
        app: harnx-review
    spec:
      containers:
        - name: harnx-review
          image: ghcr.io/dobesv/harnx:<version>
          command:
            - harnx-review
            - --auth-config
            - /run/secrets/harnx-review/auth.json
            - --addr
            - 0.0.0.0:8086
            - --public-base
            - https://reviews.example.com/review/
            - --attachment-addr
            - 0.0.0.0:8087
            - --attachment-base
            - https://review-attachments.example.net/files/
            - --session-cluster
            - prod
            - --cache-root
            - /var/cache/harnx-review
            - --github-app-id
            - "123"
            - --github-private-key-file
            - /run/secrets/harnx-review/app-key.pem
          env:
            - name: HARNX_SERVER_SCOPE
              value: shared
            - name: HARNX_NATS_URL
              value: nats://nats.harnx.svc.cluster.local:4222
            - name: HARNX_NATS_TLS
              value: "true"
            - name: HARNX_NATS_TLS_CA
              value: /run/secrets/harnx-nats/ca.crt
            - name: HARNX_NATS_TLS_CERT
              value: /run/secrets/harnx-nats/tls.crt
            - name: HARNX_NATS_TLS_KEY
              value: /run/secrets/harnx-nats/tls.key
            - name: HARNX_NATS_REPLICAS
              value: "3"
          ports:
            - containerPort: 8086
              name: review
            - containerPort: 8087
              name: attachments
          readinessProbe:
            httpGet:
              path: /review/healthz
              port: review
          # The probe path is the --public-base path plus `healthz`. The review listener
          # always exists, so a disabled attachment listener doesn't restart the pod. healthz
          # does count toward the review listener's 32-request cap and answers 503 while it's
          # full. With these settings the probe tolerates five failures in a row and restarts
          # the pod on the sixth, about 50 seconds after the first.
          livenessProbe:
            httpGet:
              path: /review/healthz
              port: review
            periodSeconds: 10
            timeoutSeconds: 5
            failureThreshold: 6
          volumeMounts:
            - name: review-secrets
              mountPath: /run/secrets/harnx-review
              readOnly: true
            - name: nats-ca
              mountPath: /run/secrets/harnx-nats
              readOnly: true
            - name: cache
              mountPath: /var/cache/harnx-review
      volumes:
        # auth.json, keyring.json, oauth-client-secret and app-key.pem. auth.json's
        # keyring_file and client_secret_file point into this mount.
        - name: review-secrets
          secret:
            secretName: harnx-review
            defaultMode: 0400
        # ca.crt, plus tls.crt and tls.key: harnx-review's NATS client certificate. `items`
        # mounts only these keys, so a `token` key left over from token auth isn't mounted;
        # drop it if the Secret is fresh and holds nothing else.
        - name: nats-ca
          secret:
            secretName: harnx-review-nats
            defaultMode: 0400
            items:
              - key: ca.crt
                path: ca.crt
              - key: tls.crt
                path: tls.crt
              - key: tls.key
                path: tls.key
        - name: cache
          emptyDir:
            sizeLimit: 12Gi
---
apiVersion: v1
kind: Service
metadata:
  name: harnx-review
spec:
  selector:
    app: harnx-review
  ports:
    - name: review
      port: 8086
      targetPort: review
    - name: attachments
      port: 8087
      targetPort: attachments
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: harnx-review
  annotations:
    nginx.ingress.kubernetes.io/proxy-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-read-timeout: "3600"
spec:
  ingressClassName: nginx-internal
  tls:
    - hosts: [reviews.example.com]
      secretName: reviews-example-com-tls
  rules:
    - host: reviews.example.com
      http:
        paths:
          - path: /review/
            pathType: Prefix
            backend:
              service:
                name: harnx-review
                port:
                  name: review
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: harnx-review-attachments
  annotations:
    nginx.ingress.kubernetes.io/proxy-buffering: "on"
    nginx.ingress.kubernetes.io/enable-access-log: "false"
spec:
  ingressClassName: nginx-internal
  tls:
    - hosts: [review-attachments.example.net]
      secretName: review-attachments-example-net-tls
  rules:
    - host: review-attachments.example.net
      http:
        paths:
          - path: /files/
            pathType: Prefix
            backend:
              service:
                name: harnx-review
                port:
                  name: attachments
---
# The access log format is set on the controller, not per Ingress: ingress-nginx disables
# snippet annotations by default. Merge this key into the existing ConfigMap of the internal
# controller that serves these hosts (or its Helm `controller.config` values) rather than
# applying this manifest on its own, which can drop keys the ConfigMap already has (and Helm
# may overwrite it on the next upgrade). The format applies to every Ingress on
# that controller, so use a dedicated internal controller or accept it for the others.
apiVersion: v1
kind: ConfigMap
metadata:
  name: ingress-nginx-internal-controller
  namespace: ingress-nginx
data:
  log-format-upstream: >-
    $remote_addr [$time_local] "$request_method $uri" $status $body_bytes_sent
    $request_time $upstream_addr $upstream_status
```

Points the manifests depend on:

- **Private ingress only.** Use an internal ingress class or load balancer, and add your edge
  authentication (client mTLS or an authenticating proxy). Keep the pod ports unreachable
  except through it, for example with a NetworkPolicy that admits only the ingress
  controller's pods to 8086 and 8087.
- **Prefixes and paths pass through unchanged.** Don't add `rewrite-target` or anything that
  strips `/review/` or `/files/`, and don't let the attachment ingress decode or normalize
  paths: attachment URLs carry percent-encoded plan URLs, and a rewritten path no longer
  matches its credential.
- **Each host reaches one port.** The review host routes only to the `review` port and the
  attachment host only to `attachments`. The attachment host never runs GitHub sign-in; the
  URL's credential authorizes the read.
- **Separate attachment domain.** `--attachment-base` must name a host other than
  `--public-base`'s. Use a separate registrable domain (`example.net` here, next to
  `example.com`): a sibling subdomain of the review host can set cookies on the shared parent
  domain, which could shadow the review cookie. Leave `--attachment-base` and
  `--attachment-addr` out to disable attachments; the pod then starts with a warning and plans
  list attachments without serving them.
- **Logs.** The review host's access logs see plan review tokens, sign-in `return_to` and
  OAuth codes in query strings, and the attachment host's see attachment credentials in paths.
  The controller's `log-format-upstream` logs `$uri` instead of `$request` and leaves out
  `$http_referer`, and the attachment Ingress turns access logs off. The default ingress-nginx
  format logs both `$request` and `$http_referer`, so check the ConfigMap is applied before
  sending traffic. The controller's error log still quotes request lines and Referers of failed
  upstream requests on both hosts: restrict readers and keep retention short for every
  unredacted copy (pod and node logs included), redact before broader sinks, and run the
  staging check from
  [Two-replica deployment](#two-replica-deployment-behind-private-ingress) against the
  ingress. Anyone holding an attachment URL can fetch every attachment of that plan without
  signing in until the review generation expires.
- **Shutdown.** On `SIGTERM` one stop signal starts two drains at once: the listeners stop
  accepting and wait for in-flight HTTP requests, and the tool server stops taking calls and
  waits for in-flight ones. The tool drain gives up after 10 seconds whatever the grace period
  is, and a `reviews_link` call can spend up to 40 seconds pinning a GitHub ref, so a slow
  link call during a redeploy can fail and the agent has to retry it.
  `terminationGracePeriodSeconds` (30 seconds by default) only bounds when Kubernetes kills
  the pod; raising it gives slow HTTP requests more time but doesn't extend the tool drain.
  Prompts to linked sessions that are still being sent are dropped, see
  [Submit delivery](#submit-delivery). That is logged only for reviews in the
  [new format](#submit-delivery-in-the-new-review-format).
- **Secret ownership.** `defaultMode: 0400` makes the mounted files readable only by their
  owner, root unless you set `fsGroup`. The image runs harnx-review as root; if you run it as
  another user, set `securityContext.fsGroup` and `defaultMode: 0440`, or the process can't read
  its keys.
- **Cache.** `--cache-root` points at an `emptyDir` inside the pod; size it above
  `--max-cache-bytes` (10 GiB by default). A rescheduled pod clones repositories again.
- **Same settings on every replica.** All replicas share `auth.json`, the keyring,
  `--public-base`, `--attachment-base`, `--review-retention-seconds` and `HARNX_NATS_REPLICAS`.

## Upgrading

### Moving from a separate review NATS

Earlier releases ran harnx-review on its own NATS server or account. Nothing is copied from
the old broker. harnx-review opens the `harnx_review_*` buckets it finds on the shared account
and creates the missing ones, so on an account that never ran it, review, OAuth and session
link state start empty: users sign in again, existing review links stop working, and agents
relink with `reviews_link` or `reviews_link_plan`. If the shared account already has those
buckets (from a trial run, say), their entries are used as they are. Buckets written by
releases before the pushed/local source split may contain legacy committed-review rows
(`r.<id>.<commit-digest>`), which the service doesn't read or migrate; reviewers must reopen
the comparison and resubmit. Stop old replicas before enabling agent traffic; see [Upgrade
from mixed-source committed keys](../../crates/harnx-review/docs/state-api.md#upgrade-from-mixed-source-committed-keys).
Before you switch, give harnx-review its own user on the shared account with the
[permissions](#nats-permissions) above, and move any workers that should use it to the
[same scope](#workers-that-use-the-hosted-toolset).

The switch deletes nothing. Review documents, OAuth flows and browser sessions stay on the old
account until their TTLs expire or you delete the buckets, and the new account keeps its own
copies the same way. Delete the old account's `harnx_review_*` buckets once you won't roll
back, if that data shouldn't linger. Deleting them isn't erasure: submitted feedback was also
delivered into session transcripts, which stay in the session log streams.

To roll back, redeploy the previous image with its previous configuration: the old
`auth.json` with its NATS keys and a fresh, private `--cache-root` (see
[Rolling back to an older binary](#rolling-back-to-an-older-binary)). The old deployment picks
up whatever state survived on the old account: sessions and reviews that haven't expired come
back, and anything created on the shared account in the meantime isn't there. Review URLs
issued by the new deployment may not work on the old one; agents reissue them with
`reviews_link_plan`. An old local-mode binary on the same broker doesn't check plan review
tokens, so don't run one against the shared account.

### Release notes for operators

- **Non-Unicode `HARNX_NATS_*` values fail startup.** A `HARNX_NATS_*` variable whose value
  isn't valid Unicode used to be treated as unset. It now stops startup with an error that
  names the variable.
- **Colons in base paths are refused.** `--public-base` and `--attachment-base` whose path
  contains `:` (for example `https://host/:x/`) now fail startup with a configuration error;
  they used to crash while building routes.
- **Agents over NATS only.** Upgrading from a release that served agents over HTTP (machine
  bearer keys) or ran separate hosted and local tool servers: upgrade Pantheon and
  harnx-review together. Pantheon's `packages/pantheon/tool_servers/reviews.yaml` no longer
  passes the old local-mode flags, and the new binary rejects them (`--addr` needs
  `--auth-config`). Unset `HARNX_REVIEW_ADDR` wherever a tool server launches harnx-review in
  local mode. The `machines` key in `auth.json` now fails startup; drop it and the bearer keys
  it hashed.
- **NATS settings left `auth.json`.** A new binary rejects an `auth.json` that still has the
  removed `nats_*` keys, and an old binary rejects one without them, so replicas on different
  versions can't share one file. Give each version its own copy while you roll, and remove the
  `nats_*` keys once every replica runs the new binary.
- **One shared cache root.** The default cache root moved to `<user cache dir>/harnx-review/`.
  The first start after the upgrade clones each repository again, and old per-process
  `harnx-review/instances/` trees can be deleted once the old processes are gone.

### Rolling back to an older binary

Do not point an older `harnx-review` binary at a cache root that a newer version wrote or touched:

- **Incompatible binding format:** Newer `harnx-review-binding.json` files include `inventory_generation` and `publishing` fields. Older binaries parse bindings with `deny_unknown_fields` and reject those directories.
- **Unchecked startup sweep vs. supervised writers:** Older binaries' startup sweep removes `.clone-*` directories unconditionally without honoring `.locks/` write or maintenance leases retained by orphaned Unix `harnx-review` writer supervisors.

To roll back safely (in hosted deployments or local mode):

1. Stop all new-version `harnx-review` processes and **drain all writers**—wait for every `git` child and, on Unix, every supervisor child to finish or exit cleanly before downgrading. Windows uses kill-on-drop and a Windows Job Object, not a Unix supervisor with inherited locks.
2. Start the older binary with a **separate, fresh, private cache root** (a new `--cache-root`, inside a directory only the service user can access on multi-user hosts). Don't reuse the newer version's root or edit `harnx-review-binding.json` files.
3. Expect cold clones on the fresh root. Old pinned commits whose objects are no longer reachable from GitHub refs (after force-pushes or Git garbage collection) may be unrecoverable (`410 snapshot_unavailable`) on the cold root, though saved NATS annotations remain readable.

## Source modes and unpublished local checkouts

- **`github-only` (default):** Reads pushed GitHub refs only and rejects local source requests and `WORKTREE`, even if `--local-repo` mappings remain on the CLI. Requests never accept arbitrary disk paths or Git remote URLs.
- **`configured-local`:** Enabled with `--source-mode configured-local`, `--local-root <dir>`, and `--local-repo owner/repo@<repo_id>=<path>`. This deliberately exposes unpublished local checkout contents—including staged additions, unstaged edits, and non-ignored untracked files under `head=WORKTREE`—to **every GitHub user authorized to read that repository**. Enable it only when both the checkout files and the repository's authorized reviewers are operator-trusted.

`WORKTREE` comparisons compute a content fingerprint (`mapping`, `head_sha`, and file-content/path/mode hash), stay isolated from committed `HEAD` reviews, and never appear in agent `reviews_feedback` reads. Run a single configured-local replica or keep identical trusted mounts and mappings across replicas.

## Review state, pinned reads, and 410 retention

- **Shared saves vs. submitted readiness:** Browser routes (`api/reviews/{repo_id}/{head_sha}`) return all saved comments and drafts across repo-authorized users. An author must explicitly call `Submit` (`POST .../submit`) with an exact list of `{id, content_version}` pairs—or `[]` for explicit approval without comments—before their feedback becomes ready. Editing, deleting, or adding a comment clears only that author's readiness; replies and completion toggles never create or clear readiness.
- **Non-consuming pinned-SHA agent reads:** `reviews_feedback {repo_id, head_sha, generation}` returns only currently ready selections (plus replies and completion) and never returns drafts. Reads are repeatable and non-consuming; there is no delivery journal, batch cursor, or consumption flag.
- **Pinned objects and `410 snapshot_unavailable`:** Code routes reconstruct exact pinned commit, merge-base, and blob objects and never substitute moving branch or default-branch bytes. If force-pushes, Git garbage collection, and cache eviction make pinned objects unavailable, code/file reads and new comment creation return `410 snapshot_unavailable`, while saved annotations and line quotes remain readable by immutable `repo_id` via `GET api/reviews/...` and `reviews_feedback`. The browser UI retains unsaved editor text across `401`, `409`, `410`, and SSE disconnects.

## Cache filesystem permissions

The cache root holds clones of the repositories under review, which may be private.
harnx-review doesn't validate or change the permissions, ownership, or symlinks of any
existing directory or symlink along the cache path—including explicit paths and default
paths (`<user cache dir>/harnx-review/` in both modes). The one exception is the shared
temporary-directory fallback used when the OS reports no user cache dir
(`<temp dir>/harnx-review-<uid>/harnx-review/` on Unix, `<temp dir>/harnx-review/`
elsewhere): its name is predictable in a shared directory, so on Unix the service creates
`<temp dir>/harnx-review-<uid>` mode `0700` and refuses to start unless it is a real
directory (not a symlink) owned by the effective user and not group- or world-writable.
Otherwise it starts as-is under `umask 0002`, with group-writable ancestors, a pre-created
group-writable root, a symlinked root, or a symlinked ancestor such as `~/.cache`
or `/tmp`. Missing directories created by the service start out mode `0700` on Unix;
keeping the chosen, default, or fallback cache root and all of its ancestors private (and
fixing any pre-existing path or later change) is the operator's responsibility. `umask 077`
only affects entries created after it is set.

- **Multi-user hosts:** don't rely on the default root or on a
  shared temporary-directory fallback under `/tmp` or `$TMPDIR`. The fallback check refuses a
  `<temp dir>/harnx-review-<uid>` another user created or symlinked, but it can't stop a
  temp directory without the sticky bit from being renamed away underneath the service. Put `--cache-root` under a directory only the service user can access, for example `install -d -m 0700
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
- **Still enforced:** the root must be a directory, and the `.locks/` and `.failures/`
  directories inside it must be real directories rather than symlinks. These guard against
  path confusion, not against other users. There's no startup owner lock: any number of
  processes may open one root, and the per-repository cooperative locks (below) keep them
  from clobbering each other.
  Configured-local checkouts are operator-trusted sources and are never chmodded or moved
  by cache management.

## Quotas, TTLs, caches, and SSE limits

| Resource | Limit / TTL | Notes |
| --- | --- | --- |
| `harnx_review_oauth_flows` | 10 m TTL, 32 KiB/record, 64 MiB bucket | History 1, limit markers; absolute expiry enforced on read. |
| `harnx_review_browser_sessions` | 7 d TTL, 32 KiB/record, 64 MiB bucket | Absolute lifetime (not extended by refresh); 60 s refresh lease, 15 s OAuth timeout. |
| `harnx_review_documents` | 30 d default TTL (`--review-retention-seconds`), 512 KiB/record, 128 MiB bucket | History 1, limit markers; 300 comments, 100 replies/comment (an agent's reply counts only the replies agents can see, so a comment can hold up to 200), 300 ready reviewers, 16 KiB body/quote. |
| `harnx_review_viewed` | Matches `--review-retention-seconds`, 128 KiB/record, 128 MiB bucket | History 1, limit markers; 2,000 file entries per user per generation. |
| Submitted feedback | 32 KiB serialized pages | `reviews_feedback` returns feedback inline up to 32 KiB and pages anything larger. Complete feedback uses generation/revision pins; stale reads return `feedback_changed`. |
| Per-replica Git cache | 128 repos, 2 GiB/repo, 10 GiB total, 14 d idle TTL | 200 ms disk monitor (short transient overshoot possible; use filesystem/container disk quotas for hard caps); hourly sweep. |
| SSE streams (`.../events`) | `--review-stream-limit` (default 128/replica) | Exact-key header-only NATS watches (`docs` + user `viewed`), 1-slot queue, 15 s reconcile, `<=30 s` / expiry auth recheck, no `Last-Event-ID` replay. |

All replicas must share the same `HARNX_NATS_REPLICAS` and `--review-retention-seconds`; incompatible JetStream bucket settings fail startup fast. Reads and SSE heartbeats do not extend review retention. Corrupt or unbound numeric cache directories count toward Git cache quotas and require stopping that replica and removing the directory manually.

## Local mode (single-user tool server)

Local mode is for running harnx-review on a developer machine, typically as a harnx
tool server, rather than as a hosted deployment. It's what you get without
`--auth-config`: it needs only a NATS connection and a PAT, with no OAuth app or keyring.

With `--store files`, local mode needs no NATS server and keeps reviews in a local directory.
The NATS connection settings and [NATS permissions](#nats-permissions) in this guide don't apply
to it. See [File store](../../crates/harnx-review/README.md#file-store). Add `--mcp-stdio` to
serve the `reviews` tools to an MCP client such as Claude Code or Codex; the agent then runs
`harnx-review wait` to get submitted feedback. See
[Use from an MCP client](../../crates/harnx-review/README.md#use-from-an-mcp-client-no-harnx).
For Claude Code and Codex, the [harnx-review plugin](../../plugins/harnx-review/README.md)
configures this. The rest of this section assumes the default `--store nats`.

```sh
HARNX_NATS_URL=nats://nats.internal:4222 \
HARNX_NATS_TLS=true \
HARNX_NATS_TOKEN=... \
HARNX_REVIEW_GITHUB_TOKEN_FILE=$HOME/.config/harnx-review/github-token \
harnx-review
```

- **Identity.** Every browser request acts as the PAT's owner, resolved once in the
  background at startup (10 second bound). Repository access is checked with that PAT.
  Until the probe finishes, session and review routes answer `503 initializing`; a
  rejected or stalled probe answers `503 github_identity_failed`.
- **Token rotation.** The token file is read once. Replacing the token needs a restart
  (hosted mode rereads PAT files instead). If the file is missing at startup the service
  still listens and answers `503 github_token_unavailable`.
- **NATS.** Connection settings come from the same [`HARNX_NATS_*`](#nats-connection-harnx_nats_)
  variables as OAuth mode; a worker that launches it passes its own. Reviews use the same
  buckets as hosted replicas, so annotations are shared with them and with other local
  instances.
- **Single user only.** Anything that can reach the port acts as the PAT's owner: other
  local processes, other users on a shared host, containers sharing the network
  namespace, and anyone reaching it through SSH or IDE port forwarding. Run it only on a
  machine (or sandbox) you don't share, and don't forward the port.
- **Listener.** Local mode always binds `127.0.0.1` on a random port and prints the URL
  on stderr; `--addr` is rejected. The public base is derived from the bound port. Review
  and comment URLs in browser review responses and `/api/compare` are rewritten to it, dropping any path prefix of the deployment that saved them. (Hosted
  replicas rewrite those responses to their own public base the same way.) All requests must use the
  exact `Host`; writes also need the matching `Origin` and the session's CSRF token, and
  API reads that a browser marks as cross-site (`Sec-Fetch-Site`) are refused, so other
  web pages can't open reviews through the port.
- **Cache.** Same root as hosted mode: `--cache-root`, else `<user cache dir>/harnx-review/`
  (falling back to `<temp dir>/harnx-review-<uid>/harnx-review/` on Unix, or
  `<temp dir>/harnx-review/` elsewhere, when the OS reports no user cache dir). A repository
  is cloned once; later processes and restarts reuse it, and warm fetches update it in place
  while other processes read. Local processes and hosted replicas on the same node can share
  one root. On Unix the fallback `<temp dir>/harnx-review-<uid>` must be a real directory
  owned by you and not group- or world-writable, or startup fails and asks for
  `--cache-root`. Nothing checks the mode, owner, or symlinks of any other existing root or
  ancestor, so a group-writable `~/.cache` (umask 002) or a symlinked path works; missing directories along the path are
  created `0700` on Unix. Keeping the default, fallback, or chosen path and all of its
  ancestors private is the operator's responsibility—on a multi-user host, put
  `--cache-root` under a directory only you can access rather than
  relying on defaults or a shared temp directory; see
  [cache filesystem permissions](#cache-filesystem-permissions). The processes coordinate with
  `flock` locks, which assumes a local filesystem: with a home directory on
  NFS, point `--cache-root` at a host-local directory.
- **Upgrading from per-process caches.** Earlier versions gave each process its own
  directory under `harnx-review/instances/`. The new version ignores that tree and never
  deletes it. Stop the old processes, then run `rm -rf ~/.cache/harnx-review/instances`
  (adjust the path if you set `--cache-root`). Don't point `--cache-root` into it. For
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
- **Rejected options.** `--addr` fails at argument parsing; `--public-base`,
  `--attachment-base` and GitHub App flags fail at startup, and `--attachment-addr` fails at
  argument parsing because it needs `--attachment-base`. Local mode serves attachments from a
  second random loopback port instead. OAuth routes aren't served.

## Agent tools (`reviews` toolset)

harnx-review registers a `reviews` toolset in the harnx tool registry, so agents call
`reviews_link`, `reviews_link_plan`, `reviews_reply`, `reviews_resolve` and
`reviews_feedback` like any other tool
server's tools. Both modes always register it, except local mode with `--store files`. There, add
`--mcp-stdio` to serve the tools
[to an MCP client](../../crates/harnx-review/README.md#use-from-an-mcp-client-no-harnx) instead;
without it they aren't served. Tools are registered under `HARNX_SERVER_SCOPE` (default `shared`).

- `reviews_link {repo, head, base?}` opens the pushed-head review and returns its `url`,
  the `repo` (with its numeric `id`), the resolved `head_sha` and the review `generation`,
  and records which harnx session asked. The calling session must hold a worker lease
  (`harnx_leases`); sessions on local workers are routed back to that worker, others to
  the `--session-cluster` cluster. `head` and `base` are branch names or full commit ids;
  tags aren't resolved. The link is pinned from the GitHub API alone (commit lookups and
  one compare for the merge base), without cloning or diffing, so it answers quickly on
  large repositories. If GitHub doesn't answer within 40 seconds the call fails with
  `github_timeout` and nothing is recorded.
- `reviews_link_plan {plan_url}` opens a plan review (see [Plan review](#plan-review)) and
  returns `{plan_url, url, generation}`; `url` carries the review's capability token.
- `reviews_reply {repo_id, head_sha, generation, comment_id, version, body}` replies to a
  submitted comment as `harnx.<agent>.<session>` and returns the thread's new `version`.
- `reviews_resolve {repo_id, head_sha, generation, comment_id, version, completed?}` marks
  the comment resolved, or reopens it with `completed: false`. Both refuse heads the
  session didn't link and stale generations. For a plan review, pass `plan_url` in place
  of `repo_id` and `head_sha`; a call naming both or neither is rejected.
- `reviews_feedback {repo_id?, head_sha?, plan_url?, generation, revision?, comment_id?, byte_offset?}`
  reads complete submitted feedback for exactly one target (repo_id with head_sha, or plan_url).
  Small results contain comments and reviewers; larger results return bounded JSON text pages.
  Continue with the same target/generation/revision/comment_id and returned next_byte_offset;
  concatenate text and parse JSON after the last page. Nonzero offsets require both pins.
  No history is retained and `revision` is the review document's raw KV revision, so any KV
  write (including another reviewer's private draft edits) invalidates the cursor with
  `feedback_changed`: discard collected pages and restart without revision or byte_offset, and
  re-link if the review expired. Native reads keep reply/resolve's link, incarnation and
  repository checks.
  Plan reviews use the same tools in both modes; see [Plan review](#plan-review).

In local mode the tools act as the PAT's owner and answer `initializing`,
`github_token_unavailable` or `github_identity_failed` like the HTTP routes. In hosted
mode they use the service's GitHub credentials.

Session links live in the `harnx_review_registrations` KV bucket (one revision per key,
entries expire after `--review-retention-seconds`). Each link records the session's creation
time, so a session deleted and created again under the same id doesn't inherit the old
session's links.

The NATS user's grants, and why each is needed, are in [NATS permissions](#nats-permissions).

To start a per-worker instance in local mode, add Pantheon's `tool_servers/reviews.yaml` (or
an equivalent entry) to the tool servers of a worker started with `--manage-servers`. To use
one hosted deployment instead, see [Workers that use the hosted toolset](#workers-that-use-the-hosted-toolset).
Pantheon's entry sets `linger: never`: a worker only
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
64 KiB is replaced by a retrieval notice with exact `reviews_feedback` arguments, including
immutable target, generation, committed review revision and byte_offset=0. Plan feedback keeps
bounded previews plus the same retrieval information (see [Plan review](#plan-review)).
No agent needs the browser to retrieve feedback; URLs remain for human reviewers.

The prompt goes in the way any harnx client sends one: it's appended to the session's log,
then the session's worker is woken, on its own subject for local workers or on
`cluster.<session-cluster>.sessions.notify` for cluster workers. Nothing special happens
when that worker is gone, for example because the frontend that ran it has closed: the
prompt stays in the log and runs when a worker next picks the session up. Resubmitting the
same selection prompts nobody, and each committed revision is appended at most once per
session. Links from an earlier generation of the review, and sessions that no longer exist,
are skipped, as are links made by an earlier session with the same id. A session that's
already gone when delivery looks it up isn't created again; one deleted between that lookup
and the append can be. Delivery doesn't affect
the Submit response: failures are logged to stderr and not retried.

#### Submit delivery in the new review format

Reviews in the [new format](../../crates/harnx-review/docs/state-api.md#submissions) are switched
off, so nothing here happens yet. In that format, each submission sends its own prompt, which
has only what that submission sent:

- its number, reviewer, verdict and message, and which of the reviewer's verdicts now stands;
- each thread it sent: the comment, all submitted replies, whether it's completed, and what's
  new or edited. A thread is marked if a reviewer has something in it that isn't submitted;
- how many threads from other submissions are still open, and the `reviews_feedback` arguments
  that read everything.

None of these prompts replaces another. An instance sends a session the submissions to a review in
the order it saved them. Prompts for submissions saved at the same moment or by different instances,
and repeated ones, can arrive out of order, so `reviews_feedback` is authoritative. Commit and plan
prompts over 64 KiB are both shortened: first the threads, then the messages. Threads that still
don't fit are counted.

No later prompt repeats a submission, so a send that fails is tried again in the background. Each
session gets up to five tries, with pauses of 2, 15, 60 and 120 seconds. That's a bit over 3 minutes
if every try fails at once, and up to about 13 minutes if every try hangs until its limit of 2
minutes. Listing the linked sessions comes first and has five tries of its own with the same pauses,
so it gives up after 3 to 6 minutes. An instance tells at most 4 sessions at a time, over all
reviews, and waiting for that comes on top of these times. A session that can't be reached uses one
of the 4 only while a try runs. Its own later prompts for that review wait until the earlier one
arrived or was given up. These retry times start when each submission gets its turn; a listing that
keeps failing also holds up later submissions to that review. A session gets each submission at most
once, however often it's sent. Sessions that no longer exist or were created again aren't tried
again.

Two cases can still leave a session without the prompt:

- Every try failed. The line `harnx-review delivery failed: submission <number> to ...` on stderr
  has the reason. If the line says that the session has the submission in its log, only waking its
  worker failed: the prompt isn't lost, and runs when a worker next picks the session up. A session
  whose turn was started over A2A takes no such prompt until the turn ends, so it's missed if that
  takes longer than the tries. In rare cases a session refuses every try: when an earlier one was cut
  off after it had started a turn for the prompt, and that turn ran for another prompt.
- The instance stopped first. Tries are kept in memory, and shutdown doesn't wait for them or hand
  them to another instance. An orderly stop logs the same line with `stopped before it was
  confirmed`; a killed process logs nothing.

The session can still read the submission with `reviews_feedback`, and later prompts count its open
threads. Sending the same submit request again, for example after `503 review_unavailable`, tries the
linked sessions that don't have that submission yet; the others get nothing. Resubmitting won't
help a session that refuses this submission on every try. Approving again when the approval already
stands prompts nobody.

<a id="plan-review-local-mode-only"></a>

## Plan review

`harnx-review` can also review a harnx plan, in both modes. An agent calls
`reviews_link_plan {plan_url}` with the plan's index URL (`cid:plan:<agent>/<session>/<slug>`,
not a task or note URL) and gives the user the `url` it returns, which looks like
`<public base>/plans/<encoded plan URL>?token=<token>`. Share the link only with the reviewers
you mean: in OAuth mode any GitHub user who signs in and holds it can read and comment. The
page lists the plan index, its tasks and notes, and the `cid:media:` attachments linked from
them. A reviewer can comment on a line range or a whole item of the stored Markdown (front
matter included, so line 1 of a task is `---`) and on a whole attachment, then Submit. Submit prompts every session that linked the
plan for the current generation, delivered the same way as a commit review: the prompt names
the `plan_url` and `generation`, and lists each comment with its item URL, revision, lines,
quote, `comment_id` and `version`. Plan feedback over 64 KiB isn't replaced by a URL note;
the room is shared between the comments instead: long quotes and bodies are cut short with a `[cut short: N more bytes in the review]`
marker, each comment gets at least 1 KiB, and comments that still don't fit (about 60 or
more in one submit) are left out and counted as `... and N more`. The prompt then tells the
agent to retrieve complete feedback with `reviews_feedback` before acting, using the
plan_url, generation, revision and byte_offset=0 arguments in the prompt. It returns only
submitted feedback, with bounded pages for large results, under the same linked-session
checks as `reviews_reply`. If the plan URL is so long that repeating it would fill the
prompt, the prompt gives it once. If even that is too much, it has only the end of the URL, and
the agent adds the `plan_url` it linked to the arguments. A comment records
the item revision it was made on; if the
item changed after that, the page and the prompt flag it, and the stored quote isn't
re-anchored. If the plan store can't be read when the feedback goes out, the prompt says the
current revision is unknown instead of implying the item is unchanged. Agents answer with `reviews_reply` and `reviews_resolve` using `plan_url`.

Limits and requirements:

- **Access.** Each review generation has one random token, minted when the plan is first
  linked; linking again returns the same link until the generation expires, then a new token
  starts and old links stop working. A request without the right token gets the same 404 as an
  unlinked plan. The token adds to the mode's normal checks, it doesn't replace them: in OAuth
  mode the reviewer must also sign in with GitHub (a signed-out reviewer following the link is
  sent through sign-in and back to the same tokenized URL), and comments are attributed to that
  GitHub user. Repository access plays no part, since a plan has no repository. Plan content
  comes straight from NATS, so reading a plan doesn't touch GitHub.
- **Local mode identity.** Local mode starts without a token file, but it resolves the
  reviewer's GitHub identity from the token file (`HARNX_REVIEW_GITHUB_TOKEN_FILE`
  or its default) for `reviews_link_plan`, `reviews_feedback`, `reviews_reply`,
  `reviews_resolve`, `/api/auth/session`, `GET /api/plans/{plan}/feedback` and every plan
  write route (comment, reply, resolve, submit). Without a readable, valid token those
  answer 503 `github_token_unavailable` or `github_identity_failed`.
- **Tokens in logs.** The token is in the page URL's query string, and the attachment
  credential derived from it is in every attachment URL's path. Ingress, proxy and CDN access
  logs may record both; treat those logs as holding live review links until the generation
  expires, or keep them out: drop the query string from `<public base>plans/...` requests and
  log only the path up to `plans/` for requests under the attachment base (URLs look like
  `<attachment base>plans/<plan>/<credential>/media/<agent>/<session>/<sha256>`). API calls
  carry the token in the `X-Review-Token` header, so don't log request headers either.
  harnx-review itself never logs either. Agent transcripts are sensitive too: the
  `reviews_link_plan` result holds the live link, so it's left out of opt-in trace capture,
  but an agent that repeats the link in chat puts it in the session log.
- **NATS access.** The NATS user needs read access to the `harnx_plans` KV bucket and the
  `harnx_attachments` object store, as listed in [NATS permissions](#nats-permissions).
  harnx-review opens these buckets and never creates them. A missing
  `harnx_plans` makes plan routes and `reviews_link_plan` answer `plan_store_unavailable`;
  diff reviews keep working. `harnx_attachments` is opened only when a plan links at least
  one `cid:media:` attachment. If it's missing, or a lookup fails or takes over 5 seconds,
  the plan still loads: those attachments are listed as unavailable (no type or size) and
  their URL answers 503 `attachment_unavailable`, so the page can retry. An object that's
  simply gone is listed as missing and its URL answers 404. Any session whose tool server can
  read a plan on the shared NATS account can link it.
- **Plan identity is the URL.** A review belongs to the plan index URL, not to a particular
  copy of the plan. If a plan is deleted and a new one is stored at the same URL, the existing
  review, its generation, comments and session links carry over to the new plan; comments
  whose item revision no longer matches are flagged as changed. Linking again keeps the same
  generation; a new one starts only after the review document expires. Resolve or delete
  stale comments if the old feedback no longer applies.
- **Untrusted plan text.** The submit prompt wraps each quote taken from the plan in a
  `<quoted-plan-content>` block and tells the agent to treat it as data, since plan text is
  agent-authored and may contain instructions. Plan pages are served with
  `img-src 'self' data: blob:` plus the attachment origin, so Markdown in a plan can't make the
  browser fetch remote images.
- **Attachments.** Only `cid:media:` attachments linked from the plan's index, tasks or notes
  are served, and never by the review listener: a second listener on its own origin serves
  them, so agent-written HTML can't reach the review cookie, CSRF token or API. Local mode binds
  the review IP on a random second port. OAuth mode serves attachments only when
  `--attachment-base` (`HARNX_REVIEW_ATTACHMENT_BASE`) is set; it binds `--attachment-addr`
  (`HARNX_REVIEW_ATTACHMENT_ADDR`, default `127.0.0.1:8087`), which your ingress must route the
  attachment host to. Health-check it at the attachment base path plus `healthz`, and buffer
  its responses at the proxy (see the [nginx example](#two-replica-deployment-behind-private-ingress)).
  Without `--attachment-base` the server starts with a warning and plans
  list attachments without serving them. The attachment base must use a host other than the
  public base's (another port isn't enough). Prefer a separate registrable domain
  (`review-attachments.example` rather than `files.review.example`): a sibling subdomain can set
  cookies for the shared parent domain, which could shadow the review cookie. JPEG, PNG, GIF and
  WebP show inline as `<img>` previews that open full size in a new tab; `text/html` opens in a new tab with its scripts running
  in a sandboxed, opaque origin (no cookies, no storage, no access to the review site). SVG and
  all other types show metadata only, and attachments over 8 MiB are listed but not served.
  Attachment URLs hold a per-generation credential rather than the token: anyone with one can
  fetch every attachment the plan references, without signing in, until the generation expires.
  They grant nothing else. That trust boundary includes the HTML itself: an opened HTML
  attachment's scripts can read their own URL and send it out, handing the plan's other
  attachments (but not the review, its comments or other plans) to wherever they send it. Only
  open HTML attachments you'd be fine sharing with the people the HTML's author picked.
- **Revoking a link.** There's no revoke command. To cut off a plan link and its attachment
  URLs before they expire, delete the review: purge its document from the
  `harnx_review_documents` bucket. Its comments go with it, and the next `reviews_link_plan`
  starts a new generation with a new token.
- **No live updates.** Plan reviews have no viewed state and no event stream. Use the page's
  Refresh control to see a revised plan or agent replies.
- **Mixed versions.** Plan review records use an optional `repository` and a `plan` comment
  anchor. An older `harnx-review` binary can't deserialize them, so it fails on plan reviews
  written by a newer one. Upgrade every binary sharing a NATS account together.
- **Upgrading from untokened plan reviews.** Plan reviews opened by a release before plan
  tokens have no token, so after the upgrade their old links and every `/api/plans/...` call
  for them return 404. The plan view and its attachment URLs also return 404 until
  `reviews_link_plan` is re-run for each plan still under review: it adds a token to the existing
  document, keeping its generation, comments and session links, and returns the new tokenized
  link. Share that link with the reviewers in place of the old one.

The route and JSON contract is in
[`crates/harnx-review/docs/state-api.md`](../../crates/harnx-review/docs/state-api.md#plan-reviews).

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

# The replicas read their NATS settings only from HARNX_NATS_*; clear anything inherited.
unset HARNX_NATS_TOKEN HARNX_NATS_TLS HARNX_NATS_TLS_CERT HARNX_NATS_TLS_KEY HARNX_NATS_TLS_CA \
  HARNX_NATS_IGNORE_DISCOVERED_SERVERS
export HARNX_NATS_URL=nats://127.0.0.1:14222
export HARNX_NATS_REPLICAS=1

umask 077
./target/debug/harnx-credentials-keygen >"$tmp/keyring.json"
printf 'fixture-oauth-secret\n' >"$tmp/oauth-secret"
printf 'fixture-github-token\n' >"$tmp/github-token"

cat >"$tmp/auth.json" <<EOF
{
  "keyring_file": "$tmp/keyring.json",
  "provider": "oauth-app",
  "client_id": "test-client-id",
  "client_secret_file": "$tmp/oauth-secret"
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
curl -sS -i http://127.0.0.1:18087/review/api/reviews/42/0123456789abcdef0123456789abcdef01234567 # Expect 401
curl -sS -i http://127.0.0.1:18086/review/auth/login         # Expect 303 to github.com + Path=/review/
curl --fail -sS http://127.0.0.1:18086/review/owner/repo/compare/main...feature/name | grep -q '<base href="http://127.0.0.1:18086/review/">'
```

What this isolated recipe verifies and what it leaves out:

- **Verified by the recipe:** Two `harnx-review` replicas connecting to shared NATS JetStream buckets with consistent `--public-base`, `--review-retention-seconds`, and `keyring_file`; fail-closed `401` responses on anonymous session and review routes; OAuth redirect generation with `Path=/review/`; and prefixed static shell rendering with `<base href="http://127.0.0.1:18086/review/">`.
- **Not verified by the recipe:** Live GitHub OAuth token exchange, live GitHub API/Git transport, private reverse-proxy TLS/mTLS termination, browser interactions, or live production rollout. For mocked end-to-end OAuth, Git smart-HTTP, and two-replica Playwright coverage, see `crates/harnx-review/tests/it/nats_auth/process.rs::oauth_process_connects_with_harnx_nats_token_and_never_serves_anonymous_repo_data` and `crates/harnx-review/tests/packaged_smoke_fixture.rs`.
