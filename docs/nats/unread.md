# Session unread state

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Track attention, mark sessions read, and reconcile client caches.

## Session Unread State

Harnx tracks session-level unread state to surface sessions that require user attention. The unread indicator appears when:

- A model final message (`TurnEnd` with non-zero `through_seq`) was appended by a worker.
- A tool confirmation (`HitlApprovalRequested`) is pending.
- A user explicitly marked the session unread.

The unread state follows a monotonic cursor model stored in NATS KV under `harnx_sessions`:

- **Key**: `sessions/{storage_key}/read/default` (`viewer="default"` — session-level, not per-user). `storage_key` is the SHA-256 identity derived from agent plus local session ID, so equal local IDs owned by different agents don't share unread state.
- **Value**: `{ "last_attention_seq": u64, "last_read_seq": u64, "manual_unread": bool }`.
- **Predicate**: `is_unread = (last_attention_seq > last_read_seq) || manual_unread`.
- **Monotonicity**: `last_read_seq` never moves backward; manual unread is a separate bit.

### Worker Attention Bump

Workers automatically bump `last_attention_seq` when appending attention-producing entries:

- `TurnEnd { through_seq, .. }` where `through_seq > 0` — indicates a final message turn.
- `HitlApprovalRequested { .. }` — indicates a pending tool confirmation.

The bump uses the entry number the append returns (the stream sequence in a `SESSION_*` stream, the session's own entry number in a cohort log), the same numbers a read of the log gives, enabling repair from the log if the bump is lost (e.g., CAS failure, crash before KV write). On worker resume and on server-side session load, `reconcile_attention_from_log` derives the maximum attention sequence from the transcript and repairs the KV entry.

### Mark-Read / Mark-Unread

Users clear unread via presence actions (typing, ESC, CTRL-C, CTRL-D, submit) or explicitly via:

- **TUI**: Press `'u'` or `'U'` in the session picker to toggle unread.
- **Web**: Click "Mark unread" / "Mark read" button on session cards, or use the JSON-RPC methods:

```
POST /v1/agents/{agent}/sessions/{session}/rpc
{ "jsonrpc": "2.0", "method": "session/mark_read", "id": 1 }
{ "jsonrpc": "2.0", "method": "session/mark_unread", "id": 1 }
```

- `mark_read`: Advances `last_read_seq` to `last_attention_seq` and clears `manual_unread`.
- `mark_unread`: Sets `manual_unread = true` without touching the cursor.

Both are idempotent; both publish to the read-invalidation subject.

### Read Invalidation Subject

Mutations to read-state publish a notification to:

```
harnx.session.{storage_key}.read.invalidated
```

This subject uses the same agent-scoped storage key as the read cursor and is separate from `harnx.session.{storage_key}.metadata.invalidated` (which carries the `/meta` revision). Clients subscribe to the read-invalidation subject for live updates:

- **SSE**: The `/v1/agents/{agent}/sessions/{session}/events` endpoint emits `event: read-updated` for read-state changes, bypassing the `after_seq` filter. The active session's `RuntimeSessionSubscriber` calls its `onReadUpdated` callback on receipt.
- **TUI**: Subscribes to `harnx.session.{storage_key}.read.invalidated` for the active session in `session_activity.rs` and refreshes the current session's unread indicator and picker sessions on receipt.

### Client Cache Reconciliation

Read-state updates are advisory; clients must handle missed invalidations:

- **Subscribe-before-snapshot**:
  - **TUI**: `picker_sessions` in `lifecycle.rs` subscribes to the wildcard subject `harnx.session.*.read.invalidated` before taking the session list snapshot, then drains invalidations that arrived during load and refreshes their read-state.
  - **Web**: The web client does not use subscribe-before-snapshot; it relies on list-level refetching.
- **Dirty-set tracking**:
  - **TUI**: Sessions invalidated during the snapshot load are tracked in a dirty-set, then refreshed after the snapshot completes.
  - **Web**: Not used. Web converges via list-level refetch rather than a per-session dirty set.
- **Live invalidation refetch**:
  - **Web**: Active session SSE stream receives `read-updated` events, invoking `onReadUpdated` / `refreshSessions` to refetch the session list.
- **Periodic reconcile**:
  - **TUI**: When the session picker modal is open, the main loop emits a `RefreshSessionList` event every 30 seconds. The event handler in `input.rs` refetches the session list.
  - **Web**: Bounded 30-second periodic reconcile: `useSessionDiscovery` runs an interval triggering `refreshSessions`, and `RuntimeSessionSubscriber` calls `onReadUpdated` every 30 seconds.
- **Reconnect re-snapshot**:
  - **TUI**: On NATS reconnect, the session activity monitor re-subscribes to read-invalidation and re-fetches the current session's read state. The picker refetches on the next periodic reconcile or when the user next opens it.
  - **Web**: SSE `onopen` handler calls `onReadUpdated` on reconnect, triggering a session list refetch.
- **Subscribe-before-snapshot (active session)**: In the TUI, `monitor_session_connection` subscribes to read-invalidation before attaching the session event stream. When a `ReadInvalidation` arrives, it forwards `SessionReadInvalidation` to the UI for the current session.
