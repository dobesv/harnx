# harnx-a2a-server

[Documentation](../../docs/README.md)

The A2A server exposes Harnx agents through JSON-RPC and SSE. Use setup for startup and monitoring; the remaining topics describe task, identity, and interaction contracts.

| I want to… | Read |
| --- | --- |
| Start the server, select exported agents, and configure logs or metrics | [A2A setup, endpoints, and observability](docs/setup.md) |
| Manage task and context lifecycles and interpret protocol results | [A2A tasks, data parts, and protocol errors](docs/tasks.md) |
| Configure identity sources, owner checks, and access rules | [A2A caller identity and access control](docs/identity.md) |
| Configure a trusted reverse proxy or Atlassian Forge manifest | [A2A reverse proxy deployment](docs/reverse-proxy.md) |
| Enable built-in bearer verification and configure its parameters | [A2A bearer token verification](docs/bearer-verification.md) |
| Answer tool approvals and submit A2UI form responses | [A2A approvals and form interactions](docs/interactions.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="overview"></a>[Overview](docs/setup.md#overview)
- <a id="cli-flags-and-options"></a>[CLI Flags and Options](docs/setup.md#cli-flags-and-options)
  - <a id="export-specifications-and-startup-validation"></a>[Export Specifications and Startup Validation](docs/setup.md#export-specifications-and-startup-validation)
- <a id="readiness-and-metrics-ports"></a>[Readiness and metrics ports](docs/setup.md#readiness-and-metrics-ports)
- <a id="request-logging"></a>[Request logging](docs/setup.md#request-logging)
- <a id="endpoints-and-name-resolution"></a>[Endpoints and Name Resolution](docs/setup.md#endpoints-and-name-resolution)
  - <a id="name-forms"></a>[Name Forms](docs/setup.md#name-forms)
- <a id="context-and-task-semantics"></a>[Context and Task Semantics](docs/tasks.md#context-and-task-semantics)
- <a id="task-index-and-upgrades"></a>[Task index and upgrades](docs/tasks.md#task-index-and-upgrades)
- <a id="data-parts-and-rendering"></a>[Data Parts and Rendering](docs/tasks.md#data-parts-and-rendering)
- <a id="protocol-version-policy-and-03-compatibility"></a>[Protocol Version Policy and 0.3 Compatibility](docs/tasks.md#protocol-version-policy-and-03-compatibility)
- <a id="error-codes"></a>[Error Codes](docs/tasks.md#error-codes)
- <a id="access-control-accessyaml"></a>[Access Control (`access.yaml`)](docs/identity.md#access-control-accessyaml)
  - <a id="enabling-rules"></a>[Enabling Rules](docs/identity.md#enabling-rules)
  - <a id="caller-identity-sources"></a>[Caller Identity Sources](docs/identity.md#caller-identity-sources)
    - <a id="forge-dn-format"></a>[Forge DN Format](docs/identity.md#forge-dn-format)
    - <a id="shared-owner-caveat-for-org-only-identities"></a>[Shared-Owner Caveat for Org-Only Identities](docs/identity.md#shared-owner-caveat-for-org-only-identities)
    - <a id="fallthrough-and-fail-closed-precedence"></a>[Fallthrough and Fail-Closed Precedence](docs/identity.md#fallthrough-and-fail-closed-precedence)
    - <a id="access-control-and-alias-examples-for-forge-dns"></a>[Access Control and Alias Examples for Forge DNs](docs/identity.md#access-control-and-alias-examples-for-forge-dns)
    - <a id="finding-cloud-id-and-account-id"></a>[Finding Cloud ID and Account ID](docs/identity.md#finding-cloud-id-and-account-id)
  - <a id="behavior-under-rules"></a>[Behavior Under Rules](docs/identity.md#behavior-under-rules)
- <a id="deploying-behind-a-reverse-proxy"></a>[Deploying Behind a Reverse Proxy](docs/reverse-proxy.md#deploying-behind-a-reverse-proxy)
  - <a id="reverse-proxy-responsibilities"></a>[Reverse Proxy Responsibilities](docs/reverse-proxy.md#reverse-proxy-responsibilities)
  - <a id="trust-model"></a>[Trust Model](docs/reverse-proxy.md#trust-model)
  - <a id="nginx-configuration-example"></a>[Nginx Configuration Example](docs/reverse-proxy.md#nginx-configuration-example)
- <a id="built-in-bearer-token-verification"></a>[Built-in Bearer Token Verification](docs/bearer-verification.md#built-in-bearer-token-verification)
  - <a id="verification-cli-flags"></a>[Verification CLI Flags](docs/bearer-verification.md#verification-cli-flags)
  - <a id="verification-example"></a>[Verification Example](docs/bearer-verification.md#verification-example)
  - <a id="verification-behavior-and-parameters"></a>[Verification Behavior and Parameters](docs/bearer-verification.md#verification-behavior-and-parameters)
- <a id="atlassian-forge-manifest-example"></a>[Atlassian Forge Manifest Example](docs/reverse-proxy.md#atlassian-forge-manifest-example)
- <a id="interactive-tool-approval"></a>[Interactive tool approval](docs/interactions.md#interactive-tool-approval)
- <a id="a2ui-form-interactions"></a>[A2UI form interactions](docs/interactions.md#a2ui-form-interactions)
- <a id="limitations"></a>[Limitations](docs/setup.md#limitations)
