# Auth proxy and credential middleware migration

[Documentation](../README.md) · [Hooks Guide](../hooks-guide.md)

Migrate authentication and credential injection into bash middleware.

## Auth proxy (`harnx-proxy-auth`) and middleware migration

The `harnx-proxy-auth` binary is a TLS-intercepting authentication proxy that solves the problem of injecting authentication headers into HTTPS requests made by tools like `curl`, `git`, `gh`, `acli`, or custom scripts, without having to manually rewrite commands or expose long-lived secrets to the agent environment.

### Migration Overview: Tool Server & Middleware Architecture

Previously, `harnx-proxy-auth` ran as a native hook attached directly to `bash.yaml`. In modern Harnx configurations (including the bundled `pantheon` and `coding` packages), **`harnx-proxy-auth` runs as an ordinary long-lived tool service (`--tool-server`) paired with in-process tool middleware**:

1. **Proxy Tool Service (`--tool-server`)**:
   `harnx-proxy-auth` runs with `--tool-server`, exposing the `proxy_auth` toolset with the no-argument `environment` tool (invoked as `proxy_auth_environment`).
   When called, `proxy_auth_environment` returns:
   ```json
   {
     "env": {
       "HTTP_PROXY": "http://127.0.0.1:<port>",
       "HTTPS_PROXY": "http://127.0.0.1:<port>",
       "SSL_CERT_FILE": "<ca_cert_path>",
       "NODE_EXTRA_CA_CERTS": "<ca_cert_path>",
       "CURL_CA_BUNDLE": "<ca_cert_path>",
       "REQUESTS_CA_BUNDLE": "<ca_cert_path>",
       "GIT_SSL_CAINFO": "<ca_cert_path>",
       "ACLI_CONFIG_DIR": "<temp_file_root>/harnx-fs-acli"
     },
     "filesystem": {
       "ca_cert_path": "<ca_cert_path>",
       "temp_file_root": "<temp_file_root>"
     }
   }
   ```
2. **Dedicated Tool Server Config (`tool_servers/proxy_auth.yaml`)**:
   `packages/{pantheon,coding}/tool_servers/proxy_auth.yaml` owns all proxy flags (GitHub jaq filters, `--fs` provisioning, `--env`, and resident Jira hook).
3. **Bash Tool Server with In-Process Middleware (`tool_servers/bash.yaml`)**:
   `packages/{pantheon,coding}/tool_servers/bash.yaml` has **no hooks**. Instead, it defines in-process middleware matching `^bash_(exec|spawn)$` that executes `middleware/proxy-auth.py` with `tools: [proxy_auth_environment]`.
4. **In-Process Middleware Script (`middleware/proxy-auth.py`)**:
   The script queries `proxy_auth_environment`, merges the returned proxy environment defaults on top of existing arguments (ensuring caller-provided environment keys always win), and invokes `call_next`.
5. **Supervisor & Namespace Co-Location**:
   - The proxy binds to a loopback address (`http://127.0.0.1:<port>`) and generates CA certificates and synthetic config files on the local disk. Therefore, **`harnx-proxy-auth` must share the same network and filesystem namespace as `harnx-bash-tools`**.
   - **Managed Supervisor**: Harnx supervisor automatically co-locates `harnx-proxy-auth` and `harnx-bash-tools` on the bash host.
   - **Unmanaged / Distributed Deployment**: Operators deploy `harnx-proxy-auth --tool-server ...` alongside `harnx-bash-tools` on the bash host in the same network/filesystem namespace, connecting both to a common NATS cluster. The worker executing agent turns and in-process middleware can be remote: middleware calls `proxy_auth_environment` over NATS, merges the environment, and forwards the call to `bash_exec`/`bash_spawn`.
   > **Deployment Warning on Routing Scopes**: Connecting multiple bash hosts or proxy instances to a common NATS URL alone is not sufficient. Because proxies allocate loopback listeners and local filesystem paths (`ca_cert_path`, `temp_file_root`), each bash host and proxy service pair must use distinct routing scopes (`HARNX_SERVER_SCOPE`) and package/config identities to prevent workers from cross-routing requests to a different host.
6. **Standalone Sandbox Execution (`harnx-sandbox-run`)**:
   `harnx-sandbox-run` uses `--hook environment <COMMAND> [ARGS...] \;` to query `proxy_auth_environment` over MCP stdio. Legacy JSONL adapters were removed; `harnx-sandbox-run` manages the sidecar process and keeps it alive until the sandboxed command exits.

### Feature Overview

The proxy acts as a local HTTPS MITM (Man-in-the-Middle) proxy:
1. Starts a local proxy server binding to loopback (`127.0.0.1:<port>`).
2. Generates an ephemeral CA certificate trusted only during the run.
3. Provisions synthetic tool configuration files in a private temporary directory (`temp_file_root`).
4. Serves the `proxy_auth_environment` tool so middleware can inject proxy configuration into bash commands.
5. Transparently injects headers (such as `Authorization`) or returns synthetic responses for requests that match configured URL patterns or resident hooks.

### Installation

`harnx-proxy-auth` is built alongside the main `harnx` binary:

```sh
cargo install --path crates/harnx-proxy-auth
```

### CLI Flags

| Flag | Description |
| :--- | :--- |
| `--tool-server` | Optional legacy compatibility flag; tool server mode is default. Runs as a tool service (`proxy_auth` toolset) over NATS (default), exposing `proxy_auth_environment`. |
| `--mcp-stdio` | Use MCP stdio transport for the tool service. |
| `--mcp-http` | Use MCP Streamable HTTP transport for the tool service. |
| `--host <HOST>` | MCP HTTP bind host (default: `0.0.0.0`; requires `--mcp-http`). |
| `--port <PORT>` | MCP HTTP port (default: `3009`; requires `--mcp-http`). |
| `--enable-tool <GLOB>` | Enable only matching tools in tool-server mode. |
| `--name <NAME>` | Server name assigned by supervisor. |
| `--hook <HOOK>` | A jaq filter, script path (`/`, `./`, `../`), inline script (`#!...`), or package script (`$HARNX_PACKAGE_DIR/...`) applied to each request. Receives `{host, path, method, headers}`. Can be repeated. |
| `--hook-timeout-secs <SECS>` | Per-request timeout in seconds for exec `--hook` stages (default: 30). |
| `--env <JQ_FILTER>` | A jaq filter to generate extra environment variables, with access to sentinels, `$temp_file_root`, and `$proxy_port`. |
| `--fs <JQ_FILTER>` | A jaq filter generating relative files under a private temp directory (`$temp_file_root`). |
| `--load-yaml <NAME=PATH>` | Load a YAML file into jaq variable `$NAME` before evaluating hooks. |
| `--load-json <NAME=PATH>` | Load a JSON file into jaq variable `$NAME` before evaluating hooks. |
| `--load-raw <NAME=PATH>` | Load a raw text file into jaq variable `$NAME` before evaluating hooks. |
| `--load-exec <NAME=CMD>` | Execute a command and load stdout into jaq variable `$NAME`. |
| `--log-file <PATH>` | Write a JSON log line for every proxied request. |

#### Executable (script) hooks and the `vars` block

A `--hook` argument that is a path to an executable (or an inline shebang script) runs as a resident process speaking the JSONL protocol: it reads one request object per line from `stdin` (each carrying a correlation `id`) and writes one response line per `id`. In addition to `method`/`host`/`path`/`headers`, each request includes a **`vars`** object with the resolved, non-secret context that jq hooks reference as jaq variables:

```json
{
  "id": "evt-42",
  "vars": {
    "fake_uuid_key": "…", "fake_base64_key": "…", "fake_url_base64_key": "…",
    "fake_hex_key": "…", "fake_email": "…",
    "temp_file_root": "/tmp/harnx-fs-XXXXXX"
  },
  "method": "GET", "host": "api.example.com", "path": "/", "headers": {}
}
```

`temp_file_root` is populated only when `--fs` is passed (proxy-auth's per-instance temp dir). Real secrets are **not** placed in `vars` — an executable hook already inherits proxy-auth's process environment, so it reads real tokens directly from its own `os.environ` (or equivalent). Keeping secrets out of the request payload avoids duplicating them into a surface that could be logged. Use `vars.temp_file_root` when a hook needs to write files into the same directory that a sibling `--env`/`--fs` exposes to the sandbox.

Examples:

```sh
# Single host — exact match only
harnx-proxy-auth --hook 'if .host == "github.com" then .headers.authorization = "Bearer \(env.GITHUB_TOKEN)" end'

# GitHub hosts allowlist — use explicit equality, not endswith() which would match naughtygithub.com
harnx-proxy-auth --hook 'if (.host == "github.com" or .host == "api.github.com" or .host == "uploads.github.com" or .host == "objects.githubusercontent.com")
  then .headers.authorization = "Bearer \(env.GITHUB_TOKEN // env.GH_TOKEN)"
  end'

# Block requests to a specific host (returns 403 to the client)
harnx-proxy-auth --hook 'if .host == "blocked.example.com" then .block = "host not allowed" end'

# Block and inject auth in one filter
harnx-proxy-auth --hook '
  if .host == "blocked.example.com" then .block = true
  elif .host == "api.github.com" then .headers.authorization = "Bearer \(env.GITHUB_TOKEN)"
  else . end'
```

### Shipped Production Configuration

In `packages/pantheon` and `packages/coding`:

#### 1. Tool Server: `packages/pantheon/tool_servers/proxy_auth.yaml`
```yaml
command: harnx-proxy-auth
description: Long-lived GitHub/Atlassian auth proxy, used by bash middleware
args:
  - --tool-server
  - --hook
  - 'if .host == "github.com" and (env.GITHUB_TOKEN // env.GH_TOKEN) != null then .headers.authorization = "Basic \(["x-access-token", (env.GITHUB_TOKEN // env.GH_TOKEN)] | join(":") | @base64)" end'
  - --hook
  - 'if (.host == "api.github.com" or .host == "uploads.github.com" or .host == "objects.githubusercontent.com") and (env.GITHUB_TOKEN // env.GH_TOKEN) != null then .headers.authorization = "Bearer \(env.GITHUB_TOKEN // env.GH_TOKEN)" end'
  - --fs
  - '{"harnx-fs-acli/acli/.keep": ""}'
  - --env
  - '{"ACLI_CONFIG_DIR": "\($temp_file_root)/harnx-fs-acli"}'
  - --hook
  - $HARNX_PACKAGE_DIR/hooks/jira-auth-hook.py
```

#### 2. Bash Tool Server: `packages/pantheon/tool_servers/bash.yaml`
```yaml
command: harnx-bash-tools
description: Shell execution — lets agents run commands and scripts

middleware:
  - name: proxy-auth
    match: '^bash_(exec|spawn)$'
    script: middleware/proxy-auth.py
    tools: [proxy_auth_environment]
    timeout: 25h
    on_error: deny

args:
  - --allow-common-default
```

#### 3. Middleware Script: `packages/pantheon/middleware/proxy-auth.py`
```python
# Files are provisioned by the long-lived proxy on the bash host, not in this VFS.
additions = tools.proxy_auth_environment()
if additions.get("is_error") or additions.get("isError"):
    raise RuntimeError("proxy auth environment lookup failed")


def env_entries(env):
    # bash_exec takes env as a list of {name, value}; older callers send a map.
    if isinstance(env, dict):
        return [{"name": name, "value": value} for name, value in env.items()]
    if isinstance(env, list):
        return env
    return []


provider_env = additions.get("env")
if not isinstance(provider_env, dict):
    raise RuntimeError("malformed proxy auth environment result")

args = tool_input()["arguments"]
caller_env = env_entries(args.get("env"))
caller_names = [entry.get("name") for entry in caller_env if isinstance(entry, dict)]
# Existing caller entries win, including explicit proxy/CA overrides.
env = [
    entry
    for entry in env_entries(provider_env)
    if entry["name"] not in caller_names
]
env.extend(caller_env)
args["env"] = env
respond(call_next(args))
```

### Sentinel Environment Variable Injection (`--env`)

The `--env '<jaq-script>'` flag allows you to generate fake "sentinel" credentials at startup and inject them into bash tool calls. Hook scripts can then match on those sentinel values and replace them with real credentials — keeping real tokens out of tool call arguments entirely.

#### Purpose

When an agent uses a tool like `curl` or `git`, any credentials passed as arguments (e.g., `-H "Authorization: Bearer $TOKEN"`) are visible in the process list and logs. By using sentinels, you can provide the tool with a unique, session-specific "fake" token. The `harnx-proxy-auth` hook recognizes this fake token as it passes through the proxy and swaps it for the real one just before the request leaves the machine.

#### Execution Model

1. **Startup**: The `--env` script receives `{}` as input and must output a JSON object where keys are environment variable names and values are their sentinel values. **All values must be strings** — non-string values (numbers, booleans, objects) are rejected at startup.
2. **Order**: Multiple `--env` flags run in order; later keys overwrite earlier ones.
3. **Validation**: Any compilation, runtime, or type error in an `--env` script will abort startup.
4. **Precedence**: Injection follows this order (highest priority wins):
    - `tool_input.env` (caller-provided keys always win)
    - **Sentinel environment variables** (from `--env` flags)
    - Proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, etc.)

#### Available Sentinel Variables

The following jaq variables are available to each `--env` script to help generate unique keys:

| Variable | Description | Example |
| :--- | :--- | :--- |
| `$fake_uuid_key` | UUID string with dashes | `550e8400-e29b-41d4-a716-446655440000` |
| `$fake_base64_key` | Standard Base64 of the UUID bytes | `VQ6EANKbQdSnbEVmVESAAA==` |
| `$fake_url_base64_key` | URL-safe no-pad Base64 of the UUID bytes | `VQ6EANKbQdSnbEVmVESAAA` |
| `$fake_hex_key` | Lowercase hex (32 characters) | `550e8400e29b41d4a716446655440000` |
| `$fake_email` | UUID with first `-` replaced by `@` | `550e8400@e29b-41d4-a716-446655440000` |

#### Helper Functions

Two helper functions are provided for formatting authentication headers:

- **`bearer(token)`**: Returns `"Bearer <token>"`.
- **`basic(user; pass)`**: Returns `"Basic <base64(user:pass)>"`.

#### Worked Examples

##### GitHub Token Injection

The `--env` script overrides `GITHUB_TOKEN` in the bash tool's environment with a session-unique sentinel value. The tool sends that sentinel in the `Authorization` header. The `--hook` script sees the sentinel value in the outbound request and swaps in the real `GITHUB_TOKEN` (still in the proxy's own environment) before the request leaves the machine.

```yaml
# Inside tool_servers/proxy_auth.yaml:
args:
  - --tool-server
  - --env
  - 'if (env.GITHUB_TOKEN // env.GH_TOKEN) then .GITHUB_TOKEN = "ghs_\($fake_base64_key)" else . end'
  - --hook
  - 'if (.host == "api.github.com") and (.headers.authorization == "Bearer ghs_\($fake_base64_key)")
      then .headers.authorization = bearer(env.GITHUB_TOKEN // env.GH_TOKEN)
      else . end'
```

### Atlassian CLI (`acli`) Setup

`acli` (the Atlassian CLI for Jira, Confluence, etc.) stores API tokens in the OS keyring, which is inaccessible inside the sandboxed environment. `harnx-proxy-auth` solves this by automatically sourcing the token from your host OS keyring at startup. Once you have logged in with an API token on the host, no further manual environment variables or `.env` entries are required.

> **API-token auth only — OAuth is not supported.** This flow replays your stored credential as an HTTP Basic auth password, so `acli` must be authenticated with an **API token** (Step 1 below). It does **not** work if you logged in with OAuth (`acli jira auth login --web`): OAuth stores a short-lived, rotating bearer token as a compressed binary blob the proxy can neither read (it is not valid UTF-8, so it degrades to `null` and no synthetic config is injected) nor replay as Basic auth — sandboxed `acli` then fails with `unauthorized: use 'acli jira auth login' to authenticate`. If `acli jira auth status` reports `Authentication Type: oauth`, run `acli jira auth logout` and repeat Step 1 with an API token.

#### Step 1 — Log in with your real token (once, on the host)

Run `acli jira auth login` **outside of a harnx session** (on the host) with your real Atlassian API token. This is the only time the real token is used — after this, the proxy takes over inside harnx:

```sh
echo "<your-real-api-token>" | acli jira auth login \
  --site <your-site>.atlassian.net \
  --email <your-email@example.com> \
  --token
```

This writes profile metadata (site, email, cloud ID) to `~/.config/acli/jira_config.yaml` and stores the token in the OS keyring. Inside the sandbox, `acli` will attempt requests using the sentinel token from its synthetic config. The proxy intercepts these requests and replaces the sentinel with the real token sourced from your host keyring.

The same command applies to other `acli` products: replace `jira` with `confluence`, `assets`, etc.

> **Synthetic Config:** `acli` inside the sandbox uses a synthetic `jira_config.yaml` generated by the proxy in a private temporary directory. It does **not** require access to your host `~/.config/acli/` directory, which can remain isolated from the sandbox.

> **`acli jira auth status` reports "Unauthorized" inside the sandbox — this is expected.** That command performs a **local** check: it decrypts and validates the token stored in the config, and never makes a network request. Inside the sandbox the stored token is the *sentinel* (the real token deliberately never enters the sandbox), so the local validation fails. Actual Jira operations — `acli jira workitem view`, `project list`, etc. — still work, because those make network calls that the proxy authenticates on the wire by swapping the sentinel for the real token. Judge success by whether data commands work, not by `auth status`.

#### Step 2 — Configure the proxy tool service

The bundled `jira-auth-hook.py` does all the work: it reads your host `acli` profile, sources the real token from the OS keyring, writes a synthetic `jira_config.yaml` — holding only a sentinel token, written as a YAML `!!binary` scalar so `acli` accepts it — into the proxy's per-run temp dir, and replaces the sentinel with the real token on outbound `api.atlassian.com` / site requests. The `--fs`/`--env` lines allocate that temp dir and point `ACLI_CONFIG_DIR` at it.

The hook ships with the `harnx` **pantheon** and **coding** packages at `$HARNX_PACKAGE_DIR/hooks/jira-auth-hook.py`.

```yaml
# tool_servers/proxy_auth.yaml
command: harnx-proxy-auth
description: Long-lived Atlassian auth proxy tool service
args:
  - --tool-server
  - --fs
  - '{"harnx-fs-acli/acli/.keep": ""}'
  - --env
  - '{"ACLI_CONFIG_DIR": "\($temp_file_root)/harnx-fs-acli"}'
  - --hook
  - $HARNX_PACKAGE_DIR/hooks/jira-auth-hook.py
```

The hook sources the token from the platform keyring automatically (`secret-tool` on Linux, `security find-generic-password` on macOS); set `HARNX_JIRA_TOKEN_CMD` to use a different secret store.

> **Security note:** The hook injects the token only for the site in your active `acli` profile (plus `api.atlassian.com`), preventing credentials from being accidentally forwarded to other Atlassian tenants.

### Injected Environment Variables

When `proxy_auth_environment` is queried, it provides the following environment variables:

| Variable | Purpose |
| :--- | :--- |
| `HTTP_PROXY` / `HTTPS_PROXY` | Directs HTTP/HTTPS traffic to the local proxy (`http://127.0.0.1:<port>`). |
| `SSL_CERT_FILE` | Points to the ephemeral CA certificate so tools trust the proxy. |
| `REQUESTS_CA_BUNDLE` | Used by Python `requests` library. |
| `CURL_CA_BUNDLE` | Used by `curl`. |
| `NODE_EXTRA_CA_CERTS` | Used by Node.js. |
| `GIT_SSL_CAINFO` | Used by `git`. |
| `ACLI_CONFIG_DIR` | (When configured) Points Atlassian CLI to the synthetic config directory. |

### Security & Precedence

*   **User Precedence**: Middleware keeps every caller `env` entry and adds only the proxy additions whose names the caller didn't set. If the agent or caller already defined any of these environment variables in the tool call, the caller values win. The middleware accepts `env` as a list of `{name, value}` entries or a legacy `{name: value}` map, and always forwards the list form.
*   **Ephemeral CA**: The proxy CA certificate is generated on startup and deleted upon exit. It is only trusted by processes spawned on the bash host during the session.
*   **Scoped Injection**: Request mutation scope is defined by your jaq filter or resident hook. Requests that do not match return `.`, leaving traffic unchanged.

### Standalone Sandbox Run Usage

For standalone commands, `harnx-sandbox-run` queries the native `environment {}` tool over MCP stdio and keeps the service alive until the command exits:

```bash
harnx-sandbox-run \
  --hook environment harnx-proxy-auth \
    --fs '{"harnx-fs-acli/acli/.keep": ""}' \
    --env '{"ACLI_CONFIG_DIR": "\($temp_file_root)/harnx-fs-acli"}' \
    --hook "$SHIM_DIR/jira-auth-hook.py" \
  \; \
  -- acli jira workitem list
```

## Credential tool services and bash middleware

`harnx-aws-creds --tool-server` and `harnx-k8s-creds --tool-server` are ordinary long-lived NATS/MCP tool servers, not PreToolUse hooks. Their environment tools supply capabilities and file paths before `bash_exec` and `bash_spawn`; actual credentials are resolved on demand by existing authenticated loopback HTTP handlers.

| Service | Tool (input `{}` only) | Additions |
|---------|-----------------------|-----------|
| AWS | `aws_creds_environment` | `env`: `AWS_CONTAINER_CREDENTIALS_FULL_URI`, `AWS_CONTAINER_AUTHORIZATION_TOKEN`, `AWS_REGION`; `filesystem: {}` |
| Kubernetes | `k8s_creds_environment` | `env: {KUBECONFIG}`; `filesystem: {kubeconfig_path}` |

AWS provisions no files. Kubernetes retains a synthetic `NamedTempFile` in the OS temp directory for the service lifetime and removes it on graceful shutdown. Its curl exec plugin calls the local token endpoint using a capability, not a source token or host plugin command.

### Enable the documented configuration

These services are opt-in; neither is enabled in shipped packages. Copy the desired provider YAML and middleware script from [`example_config/credential-tools`](../../example_config/credential-tools/README.md) into your active package's `tool_servers/` and `middleware/` directories. Keep your existing `bash.yaml`. Configure at least one host `--context` before enabling Kubernetes; AWS works independently.

Each provider YAML declares middleware matching `^bash_(exec|spawn)$`, allowlists its environment helper and sets `on_error: deny`. The Python stage calls the helper, merges provider additions **over matching caller env keys**, then invokes `next`. Unrelated caller env survives. This preserves the old credential hooks' unconditional overwrite behavior; proxy-auth instead gives caller keys precedence. Missing/null `env` means no entries, and a legacy `{name: value}` map is converted to the `{name, value}` list form that the bash tools take; any other `env` value and helper errors deny before next.

Runtime integration tests load these exact YAML/scripts in managed and independently deployed configurations. Exec/spawn children check env precedence, read the generated kubeconfig and exercise AWS/Kubernetes provider refresh.

### Deployment and security limits

Both credential services need the same loopback network namespace as bash. Kubernetes also needs its generated kubeconfig readable at the same absolute path and `curl` on the child's `PATH`. The supplied local managed services share a host; remote bash/container deployments must arrange shared namespaces/mounts. The worker executing middleware may be remote. Unmanaged services need matching NATS scope/package/config identities; see [AWS setup](../aws-creds.md) and [Kubernetes setup](../k8s-creds.md) for exact variables.

The tool API returns no raw provider credentials, but authorized AWS clients and Kubernetes curl exec plugins receive actual credentials over HTTP. Host providers control permissions and expiry; static credentials can remain long-lived. Protect endpoint capabilities, synthetic kubeconfig and command output/logs accordingly.

Both binaries support `--mcp-stdio`, `--mcp-http`, `--host`, `--port`, `--name` and `--enable-tool` in tool-server mode. Default MCP HTTP ports are `3010` (AWS) and `3011` (Kubernetes); these listeners are separate from the loopback credential endpoints.

### Standalone sandbox-run usage

Use native MCP stdio environment tools for standalone commands. Credential additions override matching caller keys; proxy additions remain caller-overridable:

```bash
harnx-sandbox-run \
  --hook environment harnx-aws-creds --profile my-profile \; \
  -- aws s3 ls

harnx-sandbox-run \
  --hook environment harnx-k8s-creds --context my-cluster \; \
  -- kubectl get pods
```
