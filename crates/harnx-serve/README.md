# harnx-serve

[Documentation](../../docs/README.md)

The HTTP frontend serves the Web UI, coordinates agent sessions through NATS, and exposes AG-UI, JSON-RPC, embeddings, and reranking APIs. Workers execute agent turns.

| I want to… | Read |
| --- | --- |
| Install the server, configure its cluster, and serve Web UI assets | [HTTP server setup and quickstart](docs/setup.md) |
| Create and list sessions or upload and retrieve attachments | [Session and attachment endpoints](docs/sessions.md) |
| Use SSE subscriptions, request negotiation, and session RPCs | [AG-UI streams and JSON-RPC control](docs/control-plane.md) |
| Page archived history and consume reasoning or compaction snapshots | [History, compaction, and reasoning snapshots](docs/history.md) |
| Implement client lifecycle, disconnect handling, and event projection | [Client lifecycle and event mapping](docs/clients.md) |
| Answer tool confirmations, child interactions, and non-modal surfaces | [Confirmations, interactions, and surfaces](docs/interactions.md) |
| Resolve trusted request identity and enforce session access rules | [HTTP identity and access control](docs/identity.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="overview"></a>[Overview](docs/setup.md#overview)
- <a id="ag-ui-runs"></a>[AG-UI Runs](docs/setup.md#ag-ui-runs)
- <a id="remote-agents"></a>[Remote Agents](docs/setup.md#remote-agents)
- <a id="installation"></a>[Installation](docs/setup.md#installation)
- <a id="cli-options"></a>[CLI Options](docs/setup.md#cli-options)
- <a id="web-ui-assets"></a>[Web UI assets](docs/setup.md#web-ui-assets)
- <a id="ag-ui-agent-user-interaction-protocol"></a>[AG-UI (Agent User Interaction Protocol)](docs/sessions.md#ag-ui-agent-user-interaction-protocol)
  - <a id="endpoints"></a>[Endpoints](docs/sessions.md#endpoints)
  - <a id="cid-resolution"></a>[CID Resolution](docs/sessions.md#cid-resolution)
  - <a id="attachment-retrieval"></a>[Attachment Retrieval](docs/sessions.md#attachment-retrieval)
  - <a id="attachment-upload"></a>[Attachment Upload](docs/sessions.md#attachment-upload)
  - <a id="session-creation"></a>[Session Creation](docs/sessions.md#session-creation)
  - <a id="session-listing-and-pagination"></a>[Session Listing and Pagination](docs/sessions.md#session-listing-and-pagination)
    - <a id="query-parameters"></a>[Query Parameters](docs/sessions.md#query-parameters)
    - <a id="keyset-ordering"></a>[Keyset ordering](docs/sessions.md#keyset-ordering)
    - <a id="note-on-get-v1agentsagent-agent_json"></a>[Note on `GET /v1/agents/:agent` (`agent_json`)](docs/sessions.md#note-on-get-v1agentsagent-agent_json)
  - <a id="canonical-session-metadata"></a>[Canonical session metadata](docs/sessions.md#canonical-session-metadata)
- <a id="ag-ui-support-phase-2"></a>[AG-UI Support (Phase 2)](docs/control-plane.md#ag-ui-support-phase-2)
  - <a id="single-url-negotiation"></a>[Single-URL Negotiation](docs/control-plane.md#single-url-negotiation)
  - <a id="two-plane-architecture"></a>[Two-Plane Architecture](docs/control-plane.md#two-plane-architecture)
    - <a id="1-sse-subscription-plane"></a>[1. SSE Subscription Plane](docs/control-plane.md#1-sse-subscription-plane)
    - <a id="2-json-rpc-20-control-plane"></a>[2. JSON-RPC 2.0 Control Plane](docs/control-plane.md#2-json-rpc-20-control-plane)
  - <a id="history-paging"></a>[History paging](docs/history.md#history-paging)
  - <a id="snapshot-reasoning"></a>[Snapshot reasoning](docs/history.md#snapshot-reasoning)
  - <a id="client-implementation-flow"></a>[Client Implementation Flow](docs/clients.md#client-implementation-flow)
  - <a id="disconnect-semantics-d5"></a>[Disconnect Semantics (D5)](docs/clients.md#disconnect-semantics-d5)
  - <a id="divergence-from-ag-ui-standards"></a>[Divergence from AG-UI Standards](docs/clients.md#divergence-from-ag-ui-standards)
  - <a id="client-lifecycle-verifier-constraints"></a>[Client Lifecycle Verifier Constraints](docs/clients.md#client-lifecycle-verifier-constraints)
  - <a id="phase-b-scope"></a>[Phase B Scope](docs/clients.md#phase-b-scope)
  - <a id="compacted-history-snapshots"></a>[Compacted history snapshots](docs/history.md#compacted-history-snapshots)
  - <a id="agentevent--ag-ui-mapping"></a>[AgentEvent → AG-UI mapping](docs/clients.md#agentevent--ag-ui-mapping)
- <a id="operational-notes"></a>[Operational Notes](docs/interactions.md#operational-notes)
  - <a id="tool-confirmation-and-interaction-interrupts"></a>[Tool Confirmation and Interaction Interrupts](docs/interactions.md#tool-confirmation-and-interaction-interrupts)
    - <a id="wire-format"></a>[Wire format](docs/interactions.md#wire-format)
    - <a id="cancel-during-a-decision"></a>[Cancel during a decision](docs/interactions.md#cancel-during-a-decision)
    - <a id="framing-for-reconnect"></a>[Framing for reconnect](docs/interactions.md#framing-for-reconnect)
  - <a id="middleware-confirm-interactions"></a>[Middleware confirm interactions](docs/interactions.md#middleware-confirm-interactions)
  - <a id="answer-a-direct-child-from-the-parent-page"></a>[Answer a direct child from the parent page](docs/interactions.md#answer-a-direct-child-from-the-parent-page)
  - <a id="non-modal-a2ui-surfaces-and-actions"></a>[Non-modal A2UI surfaces and actions](docs/interactions.md#non-modal-a2ui-surfaces-and-actions)
    - <a id="a2ui_surface-custom-event"></a>[`a2ui_surface` custom event](docs/interactions.md#a2ui_surface-custom-event)
    - <a id="submit-a-surface-action-sessionsurface_action"></a>[Submit a surface action (`session/surface_action`)](docs/interactions.md#submit-a-surface-action-sessionsurface_action)
- <a id="request-identity"></a>[Request Identity](docs/identity.md#request-identity)
  - <a id="configuration"></a>[Configuration](docs/identity.md#configuration)
  - <a id="common-proxy-configurations"></a>[Common Proxy Configurations](docs/identity.md#common-proxy-configurations)
    - <a id="oauth2-proxy"></a>[oauth2-proxy](docs/identity.md#oauth2-proxy)
    - <a id="aws-application-load-balancer-alb-oidc"></a>[AWS Application Load Balancer (ALB) OIDC](docs/identity.md#aws-application-load-balancer-alb-oidc)
    - <a id="aws-application-load-balancer-alb-mtls"></a>[AWS Application Load Balancer (ALB) mTLS](docs/identity.md#aws-application-load-balancer-alb-mtls)
  - <a id="security-warning"></a>[Security Warning](docs/identity.md#security-warning)
  - <a id="precedence-and-immutability"></a>[Precedence and Immutability](docs/identity.md#precedence-and-immutability)
  - <a id="group-and-role-memberships"></a>[Group and Role Memberships](docs/identity.md#group-and-role-memberships)
  - <a id="user-aliases-usersyaml"></a>[User Aliases (`users.yaml`)](docs/identity.md#user-aliases-usersyaml)
- <a id="access-control-accessyaml"></a>[Access Control (`access.yaml`)](docs/identity.md#access-control-accessyaml)
  - <a id="enabling-rules"></a>[Enabling Rules](docs/identity.md#enabling-rules)
  - <a id="behavior-under-rules"></a>[Behavior Under Rules](docs/identity.md#behavior-under-rules)
- <a id="quickstart"></a>[Quickstart](docs/setup.md#quickstart)
  - <a id="roadmap"></a>[Roadmap](docs/setup.md#roadmap)
