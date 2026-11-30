# Tool server configuration

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Configure native tools, OpenAPI tools, MCP bridges, and tool listings.

## Tool Servers (`tool_servers/`)

Tool servers provide external tools to Harnx. Native toolset servers (such as `harnx-attachment-tools`, `harnx-fs-tools`, `harnx-bash-tools`, `harnx-plans-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-openapi-tools`, and `harnx-claude-hook-tools`) run directly without a bridge wrapper, while external stdio MCP servers run via `harnx-mcp-bridge`. Each server is defined in a file under `tool_servers/` (such as `tool_servers/fs.yaml` or `tool_servers/exa.yaml`).

The **filename** (without `.yaml`) is used as the server name.

### Per-User Credentials (`harnx-mcp-remote` native mode)

Remote MCP servers can run so that every user connects their **own** account
(OAuth or a pasted token) and sees only their own upstream tools. Run
`harnx-mcp-remote` with `--credentials-key-file` (no bridge), and manage
connections with `harnx credentials list|connect|disconnect` or the TUI
`.credentials` command. See [Tool Server Credentials](../tool-credentials.md)
for setup; ready-made server configs are in
[`example_config/tool_servers/jira-oauth.yaml`](../../example_config/tool_servers/jira-oauth.yaml),
[`github-token.yaml`](../../example_config/tool_servers/github-token.yaml) and
[`pendo-token.yaml`](../../example_config/tool_servers/pendo-token.yaml).

### Native Tool Server Example

```yaml
command: harnx-fs-tools    # Executable command
args:                      # Filesystem access is opt-in
  - --allow-repo-work
  - --allow-dev-tools
  - --allow-read
  - /srv/reference-data
env:                       # Environment variables
  API_KEY: "..."
description: "Filesystem access tools"
```

Filesystem and bash tool servers deny filesystem access when no allow inputs are configured. Use `--allow-read`, `--allow-write`, `--allow-exec`, or `--allow-rwx` for explicit paths, or opt into `--allow-common-default`, `--allow-dev-tools`, `--allow-repo-work`, or `--allow-all`. Filesystem tools enforce read and write access separately. See [Allowlist migration](../migration-allowlist.md) for removed settings.

### OpenAPI / Swagger Tool Servers (`harnx-openapi-tools`)

`harnx-openapi-tools` turns a Swagger 2.0 or OpenAPI 3.0.x–3.2.x document (JSON or YAML) into a native NATS tool server under `tool_servers/`. Here is a service-account Jira Cloud example (no inline secrets):

```yaml
command: harnx-openapi-tools
enabled: true
description: "Jira Cloud REST v3 service-account tools"
args:
  - --name
  - jira
  - --spec
  - /etc/harnx/specs/jira-swagger-v3.json
  - --base-url
  - https://api.atlassian.com/ex/jira/<cloud-id>
  - --allow-header
  - X-Atlassian-Token
  - --oauth-token-url
  - https://auth.atlassian.com/oauth/token
  - --oauth-client-id
  - <client-id>
  - --oauth-client-secret-file
  - /etc/harnx/jira-client-secret
  - --oauth-scope
  - read:jira-work
  - --include-operation
  - "id:getIssue"
  - --include-operation
  - "route:POST /rest/api/3/issue/*/attachments"
```

Key options when wiring `harnx-openapi-tools`:

- **Specification and prefix**: Pass `--spec <FILE>` (local offline load) or `--spec-url <URL>` (startup-only bounded fetch, never forwarded API auth or `--tls-cert`/`--tls-key`). `--base-url` sets the API origin and fixed path prefix (such as `/ex/jira/<cloud-id>`), which is preserved when appending operation paths.
- **Credentials**: Use `--oauth-token-url`, `--oauth-client-id`, `--oauth-client-secret-file` (file-only), and repeatable `--oauth-scope`, or pass static credentials via `--bearer-token` / `HARNX_OPENAPI_BEARER_TOKEN` (`env:`) or repeatable `--header "Name: Value"` (such as `Authorization: Basic ...` or an API-key header). See [Tool Server Credentials](../tool-credentials.md#openapi-tool-servers-harnx-openapi-tools).
- **Caller identity headers (opt-in)**: Pass `--user-id-header <NAME>` and/or `--session-id-header <NAME>` to forward opaque labels from Harnx's trusted NATS invocation context on API operation requests: the session's stamped `user_id` (the session owner/operator from HTTP ingress, parent-session inheritance, or a `config.yaml`/cluster default—not necessarily the prompt sender) and the session's local correlation ID (never the storage key or agent name; 6 characters when server-generated, though client-chosen IDs can be longer and local IDs are not unique across agents or session reuse). There are no defaults; missing, empty, or non-header-safe values (non-ASCII, control/CR/LF, or leading/trailing whitespace) are omitted without error (non-header-safe values log a warning naming the header only), and MCP-hosted calls (`--mcp-stdio`, `--mcp-http`) carry no identity so neither header is sent.
  - *Trust prerequisite*: NATS publish ACLs only limit who may send tool calls (trusted dispatchers); anyone able to publish to the server's tool-call subjects can supply values forwarded alongside machine credentials. Whenever HTTP input supplies a forwarded identity (for example, `harnx-serve` or `harnx-a2a-server` requests, whether direct or proxied), require verified identity sources with no route around that check—such as authenticated caller checks that strip or replace client-supplied headers rather than trusting unverified request inputs (see [Session User Identity](identity.md#session-user-identity)).
  - *Scope and boundaries*: Configured names are removed from model-facing tool schemas, model-supplied values fail before any API request, startup rejects invalid names and collisions (`--header`, `--allow-header`, blocked transport/encoder headers, client-owned `Accept`/`Accept-Encoding`, or spec credential header slots), `TRACE` is blocked while either flag is set, and identity headers are added only to API operation requests (not startup spec fetches or OAuth token acquisition/renewal). Operator opt-in is server-wide configuration rather than end-user consent and sends user-correlated data to `--base-url`; recipients and intermediaries may retain logged IDs, and disabling forwarding does not remove copies already sent (use `https://`, enable only needed headers; redirects are not followed). The IDs supplement machine credentials rather than replacing them, the local session ID is a correlation label rather than proof of identity, and values are not redacted so echoed IDs can reappear in success or error tool results and NATS invocation journals even when a `script_tools` wrapper filters output. Example `args:` addition:

  ```yaml
  args:
    # ... --spec, --base-url, and auth flags ...
    - --user-id-header
    - X-Harnx-User
    - --session-id-header
    - X-Harnx-Session
  ```
- **Patches and selectors**: Use repeatable `--spec-patch <JAQ>` for ordered pre-normalization fixes and `--include-operation <SEL>` (`id:<glob>` or `route:<METHOD> <path-glob>`, positive union) to narrow the catalog while keeping stable raw names. You can also omit raw tools from agent `use_tools` and wrap only selected operations in [script tools](../script-tools.md).
- **Private destinations and payload limits**: Pass `--allow-destination <HOST[:PORT]>` for private or loopback APIs, IdPs, or spec hosts (`--insecure` allows plain HTTP outside loopback without disabling TLS certificate checks), and `--host-payload-limit <BYTES>` if your NATS broker or journal cap is smaller than 1 MiB.

See the [harnx-openapi-tools README](../../crates/harnx-openapi-tools/README.md) for the supported spec subset, media encoding, four-field result envelope, recoverable errors, and finite limits. A complete, secret-free example package — the service-account Jira server above plus BashKit and Monty Python wrappers over selected operations — ships at [`example_config/jira-openapi/`](../../example_config/jira-openapi); see its [README](../../example_config/jira-openapi/README.md) for install steps and the wrapper pattern.

### External MCP Server Example (`harnx-mcp-bridge`)

To configure an external stdio MCP server, define a server in `tool_servers/` that launches `harnx-mcp-bridge`. The bundled Exa server runs natively as `harnx-exa-tools`; this example shows how to bridge an external stdio alternative:

```yaml
command: harnx-mcp-bridge
description: "Web search via Exa API"
args:
  - --name
  - exa
  - --
  - npx
  - "-y"
  - exa-mcp-server
env:
  HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY
```

> **Passing secrets to MCP servers.** Two things commonly trip people up:
>
> - **`env:` values are literal — they are *not* shell-expanded.** `$VAR`/`${VAR}` in an `env:` value is passed through verbatim rather than substituted. Writing `API_KEY: "$API_KEY"` sends the literal string `$API_KEY` to the server.
> - **A sandbox wrapper strips the child environment.** If you've wrapped `npx`/`node` with a [harnx sandbox](../sandbox-run.md), the server starts with a scrubbed environment, so neither an `env:` value nor an inherited host variable reaches it by default. Forward the specific variable with `HARNX_BASH_ENV_PASSTHROUGH` instead — the sandbox reads it and passes the host value through:
>
>   ```yaml
>   # Server needs EXA_API_KEY, and npx is sandbox-wrapped:
>   env:
>     HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY   # forwards the host's EXA_API_KEY
>   ```
>
>   Set the actual secret (`EXA_API_KEY=…`) in `~/.local/share/harnx/.env`.

> **Tools that ask for input.** A bridged MCP server that speaks the MCP
> 2026-07-28 protocol revision (MRTR) can suspend a tool call asking the user
> for input; the answer resumes the call automatically. Nothing to configure:
> servers that do not offer it keep working over the legacy handshake. See
> [Tool-produced interactions](../middleware/interactions.md#tool-produced-interactions-input_required).

### Running Multiple Instances (`--name`)

Native tool servers register under their built-in toolset name by default. Pass
`--name <NAME>` to run another instance of the same server in one scope without
sharing its NATS subject and queue group. The override also controls the
agent-visible prefix, MCP implementation name, and telemetry service name.

```yaml
command: harnx-bash-tools
args:
  - --name
  - review
  - --allow-repo-work
```

This instance exposes tools such as `review_exec` instead of `bash_exec`. Names
must start with an ASCII letter or digit; remaining characters may also be
hyphens or underscores. The Kubernetes sandbox gateway uses `--bash-name`,
`--fs-name`, and `--sandbox-name` because it registers three toolsets.

### Restricting Published Tools (`--enable-tool`)

Tool servers publish all available tools by default. Pass `--enable-tool <glob>` in `args:` to restrict which tools a server publishes and makes callable. Tools that do not match are not registered and cannot be invoked. Repeat the flag to specify multiple patterns.

Patterns match against raw tool names before agent prefixes (for example, `read` or `exec`, not `fs_read` or `bash_exec`). Invalid glob patterns or empty values cause the server to fail at startup. Native toolset servers and `harnx-mcp-bridge` both support this argument.

```yaml
command: harnx-bash-tools
args:
  - --allow-repo-work
  - --enable-tool
  - deploy_*
  - --enable-tool
  - status
```

### Listing a Server's Tools (`--list-tools`)

Every native tool server and `harnx-mcp-bridge` accept `--list-tools`, which
prints the tools the server would publish and exits without connecting to
NATS. Pass the same `args:` as in the server's YAML file, since `--name`,
`--enable-tool` and the server's own options change what it lists:

```sh
harnx-time-tools --list-tools --name clock --enable-tool 'convert*'
harnx-mcp-bridge --list-tools --name context7 -- npx -y @upstash/context7-mcp
```

`--format json` prints one JSON document instead of text: the server's
agent-visible name in `server`, and in `tools` each tool's spec as the server
registers it (`name`, `description`, `input_schema`, the read-only and
idempotent hints, `timeout_secs`, and `meta`, which carries the output schema
and kind when the tool declares them). Agents call a tool as
`<server>_<name>`. `harnx validate` reads this output to check
tool names (see [Validating Configuration](validation.md#validating-configuration)).

`harnx-mcp-bridge` starts the wrapped command to ask it, so that command's
runtime (`npx`, `uvx`) must be installed. Without `--name`, the bridge reports
the placeholder name `mcp-diagnostic`. `harnx-k8s-sandbox-tools` has no
`--list-tools`, since it needs a cluster to build its tool set.
