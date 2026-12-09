# Configuration Guide

[Documentation](README.md)

Harnx keeps global settings in `config.yaml` and providers, agents, and tool servers in separate files. Use the topic matching the file or setting you need.

| I want to… | Read |
| --- | --- |
| Find configuration files and configure NATS connections or agent defaults | [Configuration layout and agent settings](configuration/layout.md) |
| Configure providers, per-model patches, and reasoning defaults | [Provider client configuration](configuration/clients.md) |
| Configure native tools, OpenAPI tools, MCP bridges, and tool listings | [Tool server configuration](configuration/tool-servers.md) |
| Validate local or cloud configuration and interpret findings | [Validating configuration](configuration/validation.md) |
| Configure appearance, terminal status, loop detection, and titles | [Behavior, appearance, and session titles](configuration/behavior.md) |
| Configure execution budgets, worker claim timeouts, and garbage collection | [Execution limits and session retention](configuration/execution-and-retention.md) |
| Resolve caller identity and configure user aliases, groups, and roles | [Session identity and user aliases](configuration/identity.md) |
| Authorize agents, sessions, attachments, and plans | [Access control](configuration/access-control.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="configuration-directory"></a>[Configuration Directory](configuration/layout.md#configuration-directory)
- <a id="folder-structure"></a>[Folder Structure](configuration/layout.md#folder-structure)
- <a id="main-configuration-configyaml"></a>[Main Configuration (`config.yaml`)](configuration/layout.md#main-configuration-configyaml)
  - <a id="llm"></a>[LLM](configuration/layout.md#llm)
  - <a id="behavior"></a>[Behavior](configuration/layout.md#behavior)
  - <a id="tool-use"></a>[Tool Use](configuration/layout.md#tool-use)
- <a id="clients-clients"></a>[Clients (`clients/`)](configuration/clients.md#clients-clients)
  - <a id="general-client-options"></a>[General Client Options](configuration/clients.md#general-client-options)
  - <a id="per-model-patches"></a>[Per-Model Patches](configuration/clients.md#per-model-patches)
  - <a id="reasoning-summaries-and-defaults"></a>[Reasoning Summaries and Defaults](configuration/clients.md#reasoning-summaries-and-defaults)
    - <a id="overriding-reasoning-summaries-on-a-client"></a>[Overriding Reasoning Summaries on a Client](configuration/clients.md#overriding-reasoning-summaries-on-a-client)
- <a id="tool-servers-tool_servers"></a>[Tool Servers (`tool_servers/`)](configuration/tool-servers.md#tool-servers-tool_servers)
  - <a id="per-user-credentials-harnx-mcp-remote-native-mode"></a>[Per-User Credentials (`harnx-mcp-remote` native mode)](configuration/tool-servers.md#per-user-credentials-harnx-mcp-remote-native-mode)
  - <a id="native-tool-server-example"></a>[Native Tool Server Example](configuration/tool-servers.md#native-tool-server-example)
  - <a id="openapi--swagger-tool-servers-harnx-openapi-tools"></a>[OpenAPI / Swagger Tool Servers (`harnx-openapi-tools`)](configuration/tool-servers.md#openapi--swagger-tool-servers-harnx-openapi-tools)
  - <a id="external-mcp-server-example-harnx-mcp-bridge"></a>[External MCP Server Example (`harnx-mcp-bridge`)](configuration/tool-servers.md#external-mcp-server-example-harnx-mcp-bridge)
  - <a id="running-multiple-instances---name"></a>[Running Multiple Instances (`--name`)](configuration/tool-servers.md#running-multiple-instances---name)
  - <a id="restricting-published-tools---enable-tool"></a>[Restricting Published Tools (`--enable-tool`)](configuration/tool-servers.md#restricting-published-tools---enable-tool)
  - <a id="patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch"></a>[Patching MCP Messages (`--tools-list-patch`, `--tool-call-patch`, `--tool-result-patch`)](configuration/tool-servers.md#patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch)
    - <a id="message-contracts"></a>[Message Contracts](configuration/tool-servers.md#message-contracts)
    - <a id="jaq-null-path-assignment-caveat"></a>[`jaq` Null-Path Assignment Caveat](configuration/tool-servers.md#jaq-null-path-assignment-caveat)
    - <a id="failure-behavior-limits-and-trust-boundary"></a>[Failure Behavior, Limits, and Trust Boundary](configuration/tool-servers.md#failure-behavior-limits-and-trust-boundary)
    - <a id="pendo-example"></a>[Pendo Example](configuration/tool-servers.md#pendo-example)
  - <a id="listing-a-servers-tools---list-tools"></a>[Listing a Server's Tools (`--list-tools`)](configuration/tool-servers.md#listing-a-servers-tools---list-tools)
- <a id="nats-servers-nats_servers"></a>[NATS Servers (`nats_servers/`)](configuration/layout.md#nats-servers-nats_servers)
- <a id="agents-agents"></a>[Agents (`agents/`)](configuration/layout.md#agents-agents)
  - <a id="customizing-agents-by-caller-patches-and-__user__"></a>[Customizing Agents by Caller (`patches` and `__user__`)](configuration/layout.md#customizing-agents-by-caller-patches-and-__user__)
    - <a id="patches-evaluation-semantics"></a>[`patches` Evaluation Semantics](configuration/layout.md#patches-evaluation-semantics)
    - <a id="example"></a>[Example](configuration/layout.md#example)
    - <a id="caveats-and-boundaries"></a>[Caveats and Boundaries](configuration/layout.md#caveats-and-boundaries)
- <a id="example-configuration"></a>[Example Configuration](configuration/layout.md#example-configuration)
- <a id="validating-configuration"></a>[Validating Configuration](configuration/validation.md#validating-configuration)
  - <a id="output"></a>[Output](configuration/validation.md#output)
  - <a id="tool-names"></a>[Tool names](configuration/validation.md#tool-names)
  - <a id="allowing-findings"></a>[Allowing findings](configuration/validation.md#allowing-findings)
  - <a id="checking-a-cloud-deployment-in-ci"></a>[Checking a cloud deployment in CI](configuration/validation.md#checking-a-cloud-deployment-in-ci)
- <a id="other-settings"></a>[Other Settings](configuration/behavior.md#other-settings)
  - <a id="rag"></a>[RAG](configuration/behavior.md#rag)
  - <a id="appearance"></a>[Appearance](configuration/behavior.md#appearance)
  - <a id="terminal-status"></a>[Terminal Status](configuration/behavior.md#terminal-status)
  - <a id="loop-detection"></a>[Loop Detection](configuration/behavior.md#loop-detection)
    - <a id="repeated-output"></a>[Repeated output](configuration/behavior.md#repeated-output)
  - <a id="run-execution-limits-run_limits"></a>[Run Execution Limits (`run_limits`)](configuration/execution-and-retention.md#run-execution-limits-run_limits)
    - <a id="global-and-per-agent-configuration"></a>[Global and Per-Agent Configuration](configuration/execution-and-retention.md#global-and-per-agent-configuration)
    - <a id="precedence-and-inheritance"></a>[Precedence and Inheritance](configuration/execution-and-retention.md#precedence-and-inheritance)
    - <a id="frozen-admissions"></a>[Frozen Admissions](configuration/execution-and-retention.md#frozen-admissions)
  - <a id="session-titles"></a>[Session Titles](configuration/behavior.md#session-titles)
  - <a id="nats-worker-claim-timeout"></a>[NATS Worker Claim Timeout](configuration/execution-and-retention.md#nats-worker-claim-timeout)
  - <a id="session-retention-and-garbage-collection"></a>[Session Retention and Garbage Collection](configuration/execution-and-retention.md#session-retention-and-garbage-collection)
  - <a id="session-user-identity"></a>[Session User Identity](configuration/identity.md#session-user-identity)
    - <a id="precedence"></a>[Precedence](configuration/identity.md#precedence)
    - <a id="caller-principals-snapshot-user_principals"></a>[Caller Principals Snapshot (`user_principals`)](configuration/identity.md#caller-principals-snapshot-user_principals)
- <a id="access-control-accessyaml"></a>[Access Control (`access.yaml`)](configuration/access-control.md#access-control-accessyaml)
  - <a id="file-location-and-options"></a>[File Location and Options](configuration/access-control.md#file-location-and-options)
  - <a id="rule-format"></a>[Rule Format](configuration/access-control.md#rule-format)
    - <a id="group-and-role-memberships"></a>[Group and Role Memberships](configuration/access-control.md#group-and-role-memberships)
    - <a id="reusable-groups-with-yaml-anchors"></a>[Reusable Groups with YAML Anchors](configuration/access-control.md#reusable-groups-with-yaml-anchors)
  - <a id="glob-matching-semantics"></a>[Glob Matching Semantics](configuration/access-control.md#glob-matching-semantics)
  - <a id="agent-references"></a>[Agent References](configuration/access-control.md#agent-references)
  - <a id="scopes-and-permissions"></a>[Scopes and Permissions](configuration/access-control.md#scopes-and-permissions)
  - <a id="http-and-json-rpc-status-responses"></a>[HTTP and JSON-RPC Status Responses](configuration/access-control.md#http-and-json-rpc-status-responses)
  - <a id="cid-attachments-and-plans-v1cid"></a>[CID Attachments and Plans (`/v1/cid/*`)](configuration/access-control.md#cid-attachments-and-plans-v1cid)
  - <a id="routes-left-open"></a>[Routes Left Open](configuration/access-control.md#routes-left-open)
  - <a id="not-yet-supported"></a>[Not Yet Supported](configuration/access-control.md#not-yet-supported)
- <a id="user-aliases-usersyaml"></a>[User Aliases (`users.yaml`)](configuration/identity.md#user-aliases-usersyaml)
  - <a id="location-and-lifecycle"></a>[Location and Lifecycle](configuration/identity.md#location-and-lifecycle)
  - <a id="security-and-authorization"></a>[Security and Authorization](configuration/identity.md#security-and-authorization)
  - <a id="schema-and-format"></a>[Schema and Format](configuration/identity.md#schema-and-format)
    - <a id="example-usersyaml"></a>[Example `users.yaml`](configuration/identity.md#example-usersyaml)
  - <a id="resolution-semantics"></a>[Resolution Semantics](configuration/identity.md#resolution-semantics)
  - <a id="integration-with-servers-and-access-control"></a>[Integration with Servers and Access Control](configuration/identity.md#integration-with-servers-and-access-control)
    - <a id="caller-expansion-only-stored-ownership-preserved"></a>[Caller expansion only, stored ownership preserved](configuration/identity.md#caller-expansion-only-stored-ownership-preserved)
    - <a id="behavior-without-access-rules"></a>[Behavior without access rules](configuration/identity.md#behavior-without-access-rules)
    - <a id="configured-groups-and-roles"></a>[Configured groups and roles](configuration/identity.md#configured-groups-and-roles)
