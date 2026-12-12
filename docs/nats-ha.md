# High-Availability Deployment (NATS Mode)

[Documentation](README.md)

NATS JetStream stores session state and connects frontends, workers, and tool servers. Start with setup for deployment, or go directly to the relevant protocol or troubleshooting topic.

| I want to… | Read |
| --- | --- |
| Stand up NATS, configure connections and TLS, and monitor the cluster | [NATS setup and observability](nats/setup.md) |
| Understand session keys, JetStream resources, and session properties | [Session identity and JetStream storage](nats/storage.md) |
| Inspect the session and private routing context visible to tools | [Tool-observed session and routing context](nats/tool-context.md) |
| Deploy workers and tool servers, connect frontends, and discover agents | [Workers, remote agents, and discovery](nats/workers.md) |
| Request cancellation and understand fenced appends and tool cleanup | [Interruption and cancellation](nats/interruption.md) |
| Understand activation acknowledgement, redelivery, and delivery limits | [Activation dispositions and delivery](nats/activation.md) |
| Investigate leases, stale holders, timing, and attach ordering | [Execution latency and restart ordering](nats/latency.md) |
| Reflect busy state and reconcile pending or interrupted tool calls | [Multi-client sessions](nats/clients.md) |
| Track attention, mark sessions read, and reconcile client caches | [Session unread state](nats/unread.md) |
| Choose safe recovery helpers and diagnose patient local startup | [Broker recovery and local startup](nats/recovery.md) |
| Understand failover safety and diagnose sub-agent completion stalls | [Failover, fencing, and idempotency](nats/failover.md) |
| Understand bounded terminal replies and attachment offloading | [Oversized terminal tool replies](nats/tool-results.md) |
| Compact sessions, remove stored data, and configure retention | [Compaction, retention, and cleanup](nats/retention.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="architecture-overview"></a>[Architecture Overview](nats/setup.md#architecture-overview)
- <a id="prerequisites"></a>[Prerequisites](nats/setup.md#prerequisites)
- <a id="standing-up-nats"></a>[Standing up NATS](nats/setup.md#standing-up-nats)
  - <a id="session-identity"></a>[Session identity](nats/storage.md#session-identity)
  - <a id="jetstream-resources"></a>[JetStream Resources](nats/storage.md#jetstream-resources)
  - <a id="upgrading-to-shared-session-streams"></a>[Upgrading to shared session streams](nats/storage.md#upgrading-to-shared-session-streams)
  - <a id="tool-observed-session-context"></a>[Tool-observed session context](nats/tool-context.md#tool-observed-session-context)
    - <a id="what-a-tool-server-observes"></a>[What a tool server observes](nats/tool-context.md#what-a-tool-server-observes)
    - <a id="how-the-observation-reaches-the-session-record"></a>[How the observation reaches the session record](nats/tool-context.md#how-the-observation-reaches-the-session-record)
    - <a id="retention-privacy-and-mixed-versions"></a>[Retention, privacy, and mixed versions](nats/tool-context.md#retention-privacy-and-mixed-versions)
  - <a id="private-tool-routing-context"></a>[Private tool routing context](nats/tool-context.md#private-tool-routing-context)
  - <a id="session-properties"></a>[Session properties](nats/storage.md#session-properties)
- <a id="configuration"></a>[Configuration](nats/setup.md#configuration)
  - <a id="example-development-plaintext"></a>[Example: Development (Plaintext)](nats/setup.md#example-development-plaintext)
  - <a id="example-production-token--tls"></a>[Example: Production (Token + TLS)](nats/setup.md#example-production-token--tls)
  - <a id="session-user-identity"></a>[Session User Identity](nats/setup.md#session-user-identity)
- <a id="running-workers"></a>[Running Workers](nats/workers.md#running-workers)
  - <a id="shared-local-state-frontend-owned-execution"></a>[Shared local state, frontend-owned execution](nats/workers.md#shared-local-state-frontend-owned-execution)
  - <a id="independently-deployed-tool-servers"></a>[Independently Deployed Tool Servers](nats/workers.md#independently-deployed-tool-servers)
  - <a id="per-user-credentials-for-remote-tool-servers"></a>[Per-User Credentials for Remote Tool Servers](nats/workers.md#per-user-credentials-for-remote-tool-servers)
- <a id="using-remote-agents"></a>[Using Remote Agents](nats/workers.md#using-remote-agents)
  - <a id="running-a-front-end-as-a-cluster-client"></a>[Running a front-end as a cluster client](nats/workers.md#running-a-front-end-as-a-cluster-client)
- <a id="agent-catalog-static-discovery"></a>[Agent Catalog (Static Discovery)](nats/workers.md#agent-catalog-static-discovery)
  - <a id="discovery-behavior"></a>[Discovery Behavior](nats/workers.md#discovery-behavior)
- <a id="interruption"></a>[Interruption](nats/interruption.md#interruption)
  - <a id="the-model"></a>[The model](nats/interruption.md#the-model)
  - <a id="fenced-appends"></a>[Fenced appends](nats/interruption.md#fenced-appends)
  - <a id="requesting-an-interrupt"></a>[Requesting an interrupt](nats/interruption.md#requesting-an-interrupt)
  - <a id="failover-vs-user-cancellation"></a>[Failover vs user cancellation](nats/interruption.md#failover-vs-user-cancellation)
  - <a id="activation-dispositions"></a>[Activation dispositions](nats/activation.md#activation-dispositions)
    - <a id="busy-waiting"></a>[Busy waiting](nats/activation.md#busy-waiting)
    - <a id="delivery-limits"></a>[Delivery limits](nats/activation.md#delivery-limits)
  - <a id="latency-contract"></a>[Latency contract](nats/latency.md#latency-contract)
  - <a id="restart-ordering-and-attach"></a>[Restart ordering and attach](nats/latency.md#restart-ordering-and-attach)
  - <a id="what-the-worker-does"></a>[What the worker does](nats/interruption.md#what-the-worker-does)
  - <a id="cancelling-tools-and-sub-agents"></a>[Cancelling tools and sub-agents](nats/interruption.md#cancelling-tools-and-sub-agents)
  - <a id="live-events"></a>[Live events](nats/interruption.md#live-events)
  - <a id="upgrading-from-the-execution-control-gate"></a>[Upgrading from the execution-control gate](nats/interruption.md#upgrading-from-the-execution-control-gate)
- <a id="multi-client-support"></a>[Multi-Client Support](nats/clients.md#multi-client-support)
  - <a id="busy-state-reflection-for-remote-workers"></a>[Busy-State Reflection for Remote Workers](nats/clients.md#busy-state-reflection-for-remote-workers)
    - <a id="recover-an-unanswered-prompt-after-a-delivery-limit"></a>[Recover an unanswered prompt after a delivery limit](nats/clients.md#recover-an-unanswered-prompt-after-a-delivery-limit)
  - <a id="trailing-tool-calls-pending-vs-interrupted"></a>[Trailing Tool Calls: Pending vs. Interrupted](nats/clients.md#trailing-tool-calls-pending-vs-interrupted)
- <a id="failover--safety"></a>[Failover & Safety](nats/failover.md#failover--safety)
- <a id="session-unread-state"></a>[Session Unread State](nats/unread.md#session-unread-state)
  - <a id="worker-attention-bump"></a>[Worker Attention Bump](nats/unread.md#worker-attention-bump)
  - <a id="mark-read--mark-unread"></a>[Mark-Read / Mark-Unread](nats/unread.md#mark-read--mark-unread)
  - <a id="read-invalidation-subject"></a>[Read Invalidation Subject](nats/unread.md#read-invalidation-subject)
  - <a id="client-cache-reconciliation"></a>[Client Cache Reconciliation](nats/unread.md#client-cache-reconciliation)
  - <a id="recovery-contract-and-shared-implementation"></a>[Recovery contract and shared implementation](nats/recovery.md#recovery-contract-and-shared-implementation)
  - <a id="local-broker-startup-waits-visible-status-and-cancellation"></a>[Local broker startup waits, visible status, and cancellation](nats/recovery.md#local-broker-startup-waits-visible-status-and-cancellation)
  - <a id="scoped-startuprecovery-timeout-audit"></a>[Scoped startup/recovery timeout audit](nats/recovery.md#scoped-startuprecovery-timeout-audit)
  - <a id="leases--fencing"></a>[Leases & Fencing](nats/failover.md#leases--fencing)
  - <a id="diagnosing-sub-agent-completion-stalls"></a>[Diagnosing sub-agent completion stalls](nats/failover.md#diagnosing-sub-agent-completion-stalls)
  - <a id="resume--idempotency"></a>[Resume & Idempotency](nats/failover.md#resume--idempotency)
  - <a id="oversized-terminal-tool-replies"></a>[Oversized terminal tool replies](nats/tool-results.md#oversized-terminal-tool-replies)
- <a id="manual-compaction"></a>[Manual Compaction](nats/retention.md#manual-compaction)
  - <a id="default-view-after-compaction"></a>[Default View After Compaction](nats/retention.md#default-view-after-compaction)
  - <a id="model-context-after-compaction"></a>[Model Context After Compaction](nats/retention.md#model-context-after-compaction)
  - <a id="triggering-manual-compaction"></a>[Triggering Manual Compaction](nats/retention.md#triggering-manual-compaction)
- <a id="cleanup"></a>[Cleanup](nats/retention.md#cleanup)
  - <a id="automatic-session-garbage-collection"></a>[Automatic Session Garbage Collection](nats/retention.md#automatic-session-garbage-collection)
  - <a id="stream-retention-decision-max_age"></a>[Stream Retention Decision (`max_age`)](nats/retention.md#stream-retention-decision-max_age)
- <a id="observability"></a>[Observability](nats/setup.md#observability)
  - <a id="logs"></a>[Logs](nats/setup.md#logs)
  - <a id="metrics"></a>[Metrics](nats/setup.md#metrics)
  - <a id="tracing"></a>[Tracing](nats/setup.md#tracing)
- <a id="tls-support-note"></a>[TLS Support Note](nats/setup.md#tls-support-note)
