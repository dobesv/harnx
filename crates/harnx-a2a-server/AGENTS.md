# A2A server guidance

Use the [server reference index](README.md) for task, identity, proxy, and interaction contracts.

- Persisted identity, live memberships, and trusted creation paths:
  [identity and storage](../../docs/development/identity-and-storage.md).
- Durable entries, worker fencing, and reader rollout:
  [sessions](../../docs/development/sessions.md).
- Tool responses and progress projection:
  [tool servers](../../docs/development/tool-servers.md), [progress](../../docs/development/progress.md).
- Server readiness, metrics, and packaging:
  [observability wiring](../../docs/development/tool-servers.md#observability-wiring-for-new-long-running-server-binaries).

Keep task state compatible across replicas and use isolated broker fixtures
from [the testing guide](../../docs/development/testing.md).
