# A2A tasks, data parts, and protocol errors

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Manage task and context lifecycles and interpret protocol results.

## Context and Task Semantics

- **Server-allocated contexts**: `contextId` is identical to the durable harnx session ID. Contexts are strictly allocated by the server. Incoming requests containing an unknown or unauthorized `contextId` are rejected with `TaskNotFoundError` (`-32001`). Clients cannot invent context IDs. With access rules enabled, `admin` can operate another user's context on the same export; creating a context still requires `prompt`.
- **Task ID format**: Task IDs are opaque strings formatted as `{contextId}.{uuid}`. Because harnx session IDs are base64url strings without dots, the dot cleanly delimits the context ID from the task UUID.
- **One active task per context**: A context can execute only one task at a time. A new prompt for a context whose task is still running is steered into that task's turn and answered on the same task (issue #2774). Only a context whose steered work has not settled yet — including a parked `INPUT_REQUIRED` reply wait or a legacy context without a steerable invocation — rejects a fresh prompt with the retryable busy code `-32000` ("context already has an active task; retry later").
- **Message deduplication**: Requests are deduped by `messageId`.
  - Retrying an identical `messageId` and content returns the existing task record—even if the task has already reached a terminal state.
  - Sending an existing `messageId` with different content returns `InvalidParams` (`-32602`).
  - First-turn messages (without `contextId`) use a create-only NATS reservation scoped by `(cluster, export, user_id, messageId)`. Stable context/task/runtime IDs are retained before session creation or prompt append. Follow-up identities live in the CAS context authority before their session KV projection. Local gates and caches don't decide admission.
  - Initialization retries follow the same reservation. A bounded request can return an initialization error while its candidate lease is still held; retry with the same `messageId`, not a replacement. Owner-loss recovery closes a missing prompt instead of executing it. Reservations have no independent live-identity TTL.
- **Disconnections do not cancel**: Dropping an HTTP connection or closing an SSE stream does not cancel the turn. Execution continues on the worker. Clients can reconnect and resume streaming with `SubscribeToTask`.
- **Live output and persistence**: All replicas read committed snapshots and serve independent durable task streams. Coalesced artifact updates flush at 100 ms; each emitted update commits its full snapshot, cursor and one-event outbox before conditional JetStream publication. Streams start with a fresh snapshot, then contiguous updates. Lag, broker errors and retention gaps interrupt the reader; reconnect doesn't need a public cursor. Foreground/background recovery preserves durable completion or closes/stops the exact invocation without replay. Worker lease renewal doesn't block A2A recovery. No failover SLO is promised.
- **Durable task storage and session retention**: Task records, persisted Jira payloads, and deduplication entries live in NATS KV under the session's storage key prefix (`sessions/{storage_key}/a2a/...`). Those session-prefix records live as long as the backing session does. Global first-message reservations (`a2a/first-messages/{scope-hash}`) and recovery registrations (`a2a.registry.{storage-hash}`) have no independent TTL; coordinated session GC removes them, the task event subject and the scoped lease only after durable task settlement. Unresolved work blocks deletion. Remote session GC runs only when the worker setting `cleanup_remote_sessions_days` (environment variable `HARNX_CLEANUP_REMOTE_SESSIONS_DAYS`) is positive; by default, it is unset (`None`), meaning automatic GC is disabled and sessions persist indefinitely. Set `cleanup_remote_sessions_days: <days>` (or `HARNX_CLEANUP_REMOTE_SESSIONS_DAYS=<days>`) in worker configuration to enable hourly cleanup sweeps. Operators can also delete a session explicitly with `harnx delete session <session-id> --agent <agent> --cluster <cluster>`.

## Task index and upgrades

Task metadata lives at `sessions/{storage_key}/a2a/index`. New contexts get an
empty index when bound. First access to a legacy session without that key scans
the shared bucket once and builds the index from legacy task records. An
existing empty index does not trigger a scan.

Only one server version may serve a bucket at a time. Stop the old server
before starting the new one; don't overlap versions during rolling updates.
See [replica operations](../../../docs/a2a-operations.md) for provisioning, calibrated payload limits, retention, permissions and drain rollout.
After running a pre-index build during a downgrade, delete each affected
session's `sessions/{storage_key}/a2a/index` key before re-upgrading. Keep the
task records; first access will rebuild the index.

The index is one KV value and retains all terminal tasks. Its size is capped
by the bucket's maximum value size and the broker's maximum payload. With a
1 MiB limit, expect a few thousand tasks per session (IDs and timestamps
change the exact count). A create that would exceed the limit fails; server
logs report `task index exceeds maximum size limit`. Clients receive the
pre-admission error `-32603 "request failed"`. Start a new context instead.
Missing task records leave creation intents in the index. Intents still
missing after five minutes are removed on listing or reconciliation.

Coordinated admission writes active identity in the context authority before index
repair. Index lag or a failed repair cannot hide an active task from admission.
Legacy create-only task writes keep their index-first ordering. Recovery uses the
original runtime ticket: durable completion wins over owner-loss failure; a missing
prompt is closed, never replayed. Terminal archives and the terminal event outbox
must be durable before the context accepts another task.

## Data Parts and Rendering

Harnx executes turns using prompt text and runtime attachments. Inbound A2A parts are rendered into the prompt in original order, joined by blank lines:

- **Text parts**: Inlined verbatim.
- **Data parts**: Pretty-printed JSON (2-space indentation) wrapped in a labeled fence:
  ```text
  --- A2A data part (mediaType: application/json) ---
  ```json
  {
    "userAccountId": "557058:...",
    "issue": {
      "key": "PROJ-123"
    }
  }
  ```
  --- End A2A data part ---
  ```
  If `filename` is provided on the part, it is included in the header banner.
- **Inline raw file parts**:
  - `image/*`: Converted to data URLs and passed to the agent as multimodal media inputs.
  - `text/*` and `application/json`: UTF-8 decoded and wrapped in the data banner format.
  - Other media types return `ContentTypeNotSupportedError` (`-32005`).
- **File URLs**: Rendered as descriptive reference tags: `[A2A file: {filename} ({mediaType}) {url}]`. The server does not fetch URLs; the agent decides whether to fetch them with its own tools.
- **Size limit (`--max-data-part-bytes`)**: Defaults to 64 KiB (`65536` bytes). The budget covers rendered data blocks and inline text/JSON file blocks (including banners and code fences). Exceeding this limit returns `InvalidParams` (`-32602`). Content is never silently truncated.
- **Task history preservation**: The original inbound parts are saved verbatim in task history. `GetTask` returns the unrendered input parts sent by the client.

## Protocol Version Policy and 0.3 Compatibility

- **A2A-Version header**: The server accepts `1.0`, numeric patch formats like `1.0.1`, explicit `0.3`, and missing headers. A missing `A2A-Version` header defaults to `1.0` (with a debug log). Any other explicit version returns `VersionNotSupported` (`-32009`).
- **Input compatibility only**: Legacy 0.3 method names and enum formats are accepted on input and translated before dispatch:
  - `message/send` → `SendMessage`
  - `message/stream` → `SendStreamingMessage`
  - `tasks/get` → `GetTask`
  - `tasks/cancel` → `CancelTask`
  - `tasks/resubscribe` → `SubscribeToTask`
  - Legacy `blocking` boolean is translated to `returnImmediately` (conflicting explicit values return `-32602`).
  - Lenient enum parsing accepts lowercase or unprefixed state and role values (for example, `working` → `TASK_STATE_WORKING`, `user` → `ROLE_USER`).
- **1.0 wire responses**: The server always emits canonical A2A 1.0 JSON-RPC responses, ProtoJSON task states, and event envelopes. Full 0.3 wire responses are not produced.

## Error Codes

The server emits JSON-RPC 2.0 error responses with structured `google.rpc.ErrorInfo` details:

| Code | Reason | Description |
|---|---|---|
| `-32000` | Server-specific | Missing or empty user identity header (HTTP 401), or busy context (parked `INPUT_REQUIRED` task or legacy context; a running task steers new input into its turn instead, issue #2774). |
| `-32001` | `TASK_NOT_FOUND` | Task or server-allocated context does not exist, or the caller can't access its agent, owner or export. |
| `-32002` | `TASK_NOT_CANCELABLE` | Task is already in a terminal state (`COMPLETED`, `FAILED`, `CANCELED`). |
| `-32003` | `PUSH_NOT_SUPPORTED` | Push notification configuration requested (push notifications unsupported). |
| `-32004` | `UNSUPPORTED_OPERATION` | `SubscribeToTask` called on a task that is already terminal, or extended cards requested. |
| `-32005` | `CONTENT_TYPE_NOT_SUPPORTED` | Unsupported raw file media type in message part. |
| `-32009` | `VERSION_NOT_SUPPORTED` | Unsupported explicit `A2A-Version` header. |
| `-32010` | Server-specific permission denial | Access rules are enabled and creating a context requires `prompt` scope (`session creation requires prompt scope`). |
| `-32600` | `INVALID_REQUEST` | Malformed JSON-RPC envelope or invalid parameters shape. |
| `-32601` | `METHOD_NOT_FOUND` | Unrecognized JSON-RPC method. |
| `-32602` | `INVALID_PARAMS` | Validation failure: oversized data part, missing required fields, `ListTasks` missing `contextId`, or duplicate `messageId` with different content. |
| `-32603` | `INTERNAL_ERROR` | Internal server or worker execution error. |
| `-32700` | `PARSE_ERROR` | Request body is not valid JSON. |
