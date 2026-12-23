# Hooks Guide

[Documentation](README.md)

Lifecycle hooks run inside the worker when a session starts, a prompt arrives, or a turn ends. Tool-call wrappers belong in middleware; auth proxy and credential migrations have their own reference.

| I want to… | Read |
| --- | --- |
| Configure lifecycle events, write scripts, call helpers, and migrate legacy hooks | [Lifecycle hooks](hooks/lifecycle.md) |
| Migrate authentication and credential injection into bash middleware | [Auth proxy and credential middleware migration](hooks/auth-and-credentials.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="events-and-operations"></a>[Events and operations](hooks/lifecycle.md#events-and-operations)
- <a id="configuration"></a>[Configuration](hooks/lifecycle.md#configuration)
  - <a id="entry-fields"></a>[Entry fields](hooks/lifecycle.md#entry-fields)
  - <a id="example"></a>[Example](hooks/lifecycle.md#example)
- <a id="writing-hook-scripts"></a>[Writing hook scripts](hooks/lifecycle.md#writing-hook-scripts)
- <a id="timeouts-and-cancellation"></a>[Timeouts and cancellation](hooks/lifecycle.md#timeouts-and-cancellation)
- <a id="calling-tools"></a>[Calling tools](hooks/lifecycle.md#calling-tools)
  - <a id="bash-and-python-examples"></a>[Bash and Python examples](hooks/lifecycle.md#bash-and-python-examples)
  - <a id="allowlist-and-exclusions"></a>[Allowlist and exclusions](hooks/lifecycle.md#allowlist-and-exclusions)
  - <a id="recoverable-errors-vs-host-failures"></a>[Recoverable errors vs host failures](hooks/lifecycle.md#recoverable-errors-vs-host-failures)
  - <a id="interactions-not-supported"></a>[Interactions not supported](hooks/lifecycle.md#interactions-not-supported)
  - <a id="tool-middleware-applies"></a>[Tool middleware applies](hooks/lifecycle.md#tool-middleware-applies)
  - <a id="transcript-visibility"></a>[Transcript visibility](hooks/lifecycle.md#transcript-visibility)
  - <a id="operation-name-collisions"></a>[Operation name collisions](hooks/lifecycle.md#operation-name-collisions)
  - <a id="helper-tool-server-startup-on-workers"></a>[Helper tool server startup on workers](hooks/lifecycle.md#helper-tool-server-startup-on-workers)
  - <a id="downgrades-and-rollback"></a>[Downgrades and rollback](hooks/lifecycle.md#downgrades-and-rollback)
- <a id="composition"></a>[Composition](hooks/lifecycle.md#composition)
- <a id="when-a-hook-fails"></a>[When a hook fails](hooks/lifecycle.md#when-a-hook-fails)
- <a id="where-added-context-goes"></a>[Where added context goes](hooks/lifecycle.md#where-added-context-goes)
- <a id="legacy-process-hooks"></a>[Legacy process hooks](hooks/lifecycle.md#legacy-process-hooks)
- <a id="auth-proxy-harnx-proxy-auth-and-middleware-migration"></a>[Auth proxy (`harnx-proxy-auth`) and middleware migration](hooks/auth-and-credentials.md#auth-proxy-harnx-proxy-auth-and-middleware-migration)
  - <a id="migration-overview-tool-server--middleware-architecture"></a>[Migration Overview: Tool Server & Middleware Architecture](hooks/auth-and-credentials.md#migration-overview-tool-server--middleware-architecture)
  - <a id="feature-overview"></a>[Feature Overview](hooks/auth-and-credentials.md#feature-overview)
  - <a id="installation"></a>[Installation](hooks/auth-and-credentials.md#installation)
  - <a id="cli-flags"></a>[CLI Flags](hooks/auth-and-credentials.md#cli-flags)
    - <a id="executable-script-hooks-and-the-vars-block"></a>[Executable (script) hooks and the `vars` block](hooks/auth-and-credentials.md#executable-script-hooks-and-the-vars-block)
  - <a id="shipped-production-configuration"></a>[Shipped Production Configuration](hooks/auth-and-credentials.md#shipped-production-configuration)
    - <a id="1-tool-server-packagespantheontool_serversproxy_authyaml"></a>[1. Tool Server: `packages/pantheon/tool_servers/proxy_auth.yaml`](hooks/auth-and-credentials.md#1-tool-server-packagespantheontool_serversproxy_authyaml)
    - <a id="2-bash-tool-server-packagespantheontool_serversbashyaml"></a>[2. Bash Tool Server: `packages/pantheon/tool_servers/bash.yaml`](hooks/auth-and-credentials.md#2-bash-tool-server-packagespantheontool_serversbashyaml)
    - <a id="3-middleware-script-packagespantheonmiddlewareproxy-authpy"></a>[3. Middleware Script: `packages/pantheon/middleware/proxy-auth.py`](hooks/auth-and-credentials.md#3-middleware-script-packagespantheonmiddlewareproxy-authpy)
  - <a id="sentinel-environment-variable-injection---env"></a>[Sentinel Environment Variable Injection (`--env`)](hooks/auth-and-credentials.md#sentinel-environment-variable-injection---env)
    - <a id="purpose"></a>[Purpose](hooks/auth-and-credentials.md#purpose)
    - <a id="execution-model"></a>[Execution Model](hooks/auth-and-credentials.md#execution-model)
    - <a id="available-sentinel-variables"></a>[Available Sentinel Variables](hooks/auth-and-credentials.md#available-sentinel-variables)
    - <a id="helper-functions"></a>[Helper Functions](hooks/auth-and-credentials.md#helper-functions)
    - <a id="worked-examples"></a>[Worked Examples](hooks/auth-and-credentials.md#worked-examples)
      - <a id="github-token-injection"></a>[GitHub Token Injection](hooks/auth-and-credentials.md#github-token-injection)
  - <a id="atlassian-cli-acli-setup"></a>[Atlassian CLI (`acli`) Setup](hooks/auth-and-credentials.md#atlassian-cli-acli-setup)
    - <a id="step-1--log-in-with-your-real-token-once-on-the-host"></a>[Step 1 — Log in with your real token (once, on the host)](hooks/auth-and-credentials.md#step-1--log-in-with-your-real-token-once-on-the-host)
    - <a id="step-2--configure-the-proxy-tool-service"></a>[Step 2 — Configure the proxy tool service](hooks/auth-and-credentials.md#step-2--configure-the-proxy-tool-service)
  - <a id="injected-environment-variables"></a>[Injected Environment Variables](hooks/auth-and-credentials.md#injected-environment-variables)
  - <a id="security--precedence"></a>[Security & Precedence](hooks/auth-and-credentials.md#security--precedence)
  - <a id="standalone-sandbox-run-usage"></a>[Standalone Sandbox Run Usage](hooks/auth-and-credentials.md#standalone-sandbox-run-usage)
- <a id="credential-tool-services-and-bash-middleware"></a>[Credential tool services and bash middleware](hooks/auth-and-credentials.md#credential-tool-services-and-bash-middleware)
  - <a id="enable-the-documented-configuration"></a>[Enable the documented configuration](hooks/auth-and-credentials.md#enable-the-documented-configuration)
  - <a id="deployment-and-security-limits"></a>[Deployment and security limits](hooks/auth-and-credentials.md#deployment-and-security-limits)
  - <a id="standalone-sandbox-run-usage-1"></a>[Standalone sandbox-run usage](hooks/auth-and-credentials.md#standalone-sandbox-run-usage-1)
