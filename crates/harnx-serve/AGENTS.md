# HTTP frontend guidance

Use the [server reference index](README.md) for endpoint and deployment contracts.

- Caller identity, session claims, ownership, and deletion:
  [identity and storage](../../docs/development/identity-and-storage.md).
- Durable state, advisory wake-ups, and state derivation:
  [sessions](../../docs/development/sessions.md), [HTTP contracts](../../docs/development/web.md).
- History, think tags, and compaction snapshots:
  [rendering](../../docs/development/rendering.md).
- Tool and sub-agent progress projection:
  [progress](../../docs/development/progress.md).

Loopback HTTP tests must disable ambient proxies; see [testing](../../docs/development/testing.md#http-test-clients-and-proxy-environments).
