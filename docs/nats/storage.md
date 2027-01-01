# Session identity and JetStream storage

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Understand session keys, JetStream resources, and session properties.

### Session identity

A session is identified by its exact agent name and local session ID within a
cluster. For example, `alpha/review-12345` and `beta/review-12345` have independent
transcripts, metadata, leases, interruption state, and attachments.
Both components are case-sensitive. Commands require an explicit agent:

```sh
harnx --agent alpha --session review-12345 prompt "Review this change"
harnx info session alpha review-12345
harnx delete session review-12345 --agent alpha --cluster local
```

The TUI command is `.info session <agent> <id>`; it does not infer the selected
agent. Agent-specific subagent tools already identify the agent in their toolset.

`harnx_core::session_identity::session_key` hashes the JSON tuple
`[agent, local_id]` to a lowercase SHA-256 key. Internal inline agents use JSON
`null`, which is distinct from every named agent. All broker protocols use this
key: transcript subjects, metadata/activity, leases, execution and parent references,
invocation journals, controls, events, and attachment ownership. In the resource
and protocol descriptions below, `{id}` and internal `session_id` fields refer to
this storage key. Public metadata, tool results, and handoff targets retain the
readable local ID and its agent. Hook and tool-confirmation payloads also retain
the readable ID; their internal execution references carry the storage key. Derive a key once at the public boundary; never
hash a key again as though it were a local ID or resolve a bare ID across agents.

Earlier unscoped sessions are not migrated. Restart sessions after upgrading and
upgrade clients and workers together.

### JetStream Resources
Harnx automatically manages the following JetStream resources:
- **KV Bucket**: `harnx_leases` — session leases, each with its own TTL,
  which every renewal and every acquisition sets, including one taken over a
  marker. Releasing, reclaiming or deleting a lease leaves a purge marker
  that expires after an hour, the same TTL nats-server gives the markers it
  leaves for expired leases (not a bucket-wide TTL). This bucket coordinates
  single-active-worker ownership via lease-key revision CAS on acquisitions,
  renewals, releases, and reclaims: durable log writes check the worker's
  local held state (`is_held()`) and publish with session-log tail CAS
  (`append_fenced`: `Nats-Expected-Last-Sequence` on a `SESSION_*` stream, a
  per-subject expectation on the session's prefix for a cohort session), not
  an atomic broker-side lease check, and a worker aborts once local renewal or
  revalidation detects lease loss (see [Leases & Fencing](failover.md#leases--fencing)). If this bucket can't
  survive a node loss, neither can a session mid-turn on that node.
- **KV Bucket**: `harnx_sessions` — canonical session state. Each session uses
  `sessions/{storage_key}/meta` for immutable identity plus CAS-updated title,
  variables, overrides, and extensions, and `sessions/{storage_key}/activity`
  for frequently renewed lifecycle timestamps. No expiry for live keys, but
  the bucket allows per-message TTLs so that a deletion's purge marker expires
  after an hour (`harnx_nats_common::markers`); opening the metadata store
  turns that on for an older bucket. A2A records keep permanent tombstones,
  since they are created with strict creates that only a standing marker
  stops from reviving a deleted record. Keys separate their
  parts with `/`, not `.`, so a whole key is one subject token: a consumer or
  publish/subscribe permission rule can't select one kind of key, such as every
  session's `meta` or `activity`, and NATS never filters on values. Session
  listings therefore read the whole bucket in one pass (`store/listing.rs`) and
  filter in memory. The
  `sessions/{storage_key}/read/{viewer}` key
  stores session-level unread state (see [Session Unread State](unread.md#session-unread-state)):
  - `viewer="default"` — the only viewer in current use; session-level (global) unread.
  - Value shape: `{ "last_attention_seq": u64, "last_read_seq": u64, "manual_unread": bool }`
  - `is_unread = (last_attention_seq > last_read_seq) || manual_unread`
  - Monotonic: `last_read_seq` never moves backward; manual unread is a separate flag.
  - Workers bump `last_attention_seq` on `TurnEnd` (final message) and `HitlApprovalRequested`.
  - Invalidation subject: `harnx.session.{storage_key}.read.invalidated` (separate from metadata invalidation).
- **KV Bucket**: `harnx_tool_registry` — tool server discovery, with a
  per-registration TTL. One server identity can hold several registrations:
  global (bare `{scope}.{identity}`), user-scoped (`{scope}.{identity}.u.{user}`)
  and ownerless-only (`{scope}.{identity}.anon`); a session sees the global ones
  plus the one registration in its audience. Workers re-read the bucket's
  stream sequence before every completion, so a registration published before
  `<server>_connect` returns is visible on the very next completion without
  waiting out the 30 s discovery cache; the async KV watch is only best-effort
  early invalidation, never the guarantee (`crates/harnx-runtime/src/tool_registry_watch.rs`).
  See [Tool Server Credentials](../tool-credentials.md).
- **Session log streams**: a session's log, the durable append-only
  conversation history, is in one of two layouts. Agent identity, settings,
  rendered prompts, and titles do not belong in either. New sessions use a
  shared stream; the session's metadata record says which layout it has, and
  a record that names no location is a session with its own stream. Harnx
  reads, writes, deletes, sweeps and reports both layouts, and a session keeps
  its layout for its whole life, so sessions with their own stream stay where
  they are until they are deleted or expire. Both kinds of stream honour the
  cluster's configured `replicas` count at creation. To move a deployment to
  shared streams, see
  [Upgrading to shared session streams](#upgrading-to-shared-session-streams).
- **Shared session streams**: `SESSIONS_<yyyymmdd>_<label>`
  (Subjects: `slog.<yyyymmdd>.<label>.*.*.*`) holds the logs of one agent's
  sessions created on one UTC day, so a broker holds a few streams per agent
  per day instead of one per session. The code and the contributor docs call
  this the cohort layout. `<label>` is the agent name lowercased with
  `/` replaced by `__`, or `inline` for a session with no agent. A session's
  prefix is `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>`, where
  `<incarnation>` is a 32-character lowercase hex token minted with the
  session's log location; a session deleted and created again gets a new
  incarnation and so a new prefix. Each entry is its own subject,
  `<prefix>.<n>`, and its number `n` is that last token, counting from 1
  within the session. Readers treat a missing number in the middle of a log as
  corruption, so the stream is created with `deny_delete` set and the server
  refuses to delete a single message; purges stay allowed. The session GC
  reports a `SESSIONS_` stream without `deny_delete` (one made by hand, or by
  a development build older than the setting) as "it allows single messages
  to be deleted" and leaves it alone, while the sessions in it are read and
  written as before. To have it listed as a shared stream, run
  `nats stream edit <stream> --deny-delete`. NATS lets `deny_delete` be turned
  on for an existing stream but never off again. A session uses this layout
  when its metadata record carries the `dev.harnx.session_log` extension
  naming the stream and prefix. Generic extension
  APIs cannot replace or delete this namespace, and redacted HTTP session
  metadata omits it. Earlier releases let clients write any namespace, so a
  stored location is used only when it names the stream and prefix its own
  session would be given (that session's storage key, agent label and
  creation date, with the prefix ending in the location's own incarnation,
  which must be 32 lowercase hex characters as minted); any other is an
  error, never a fall back to the session's own stream. Deleting such a session
  marks its location closed in the record, purges the entries under its prefix
  and then the record; the stream stays, even once it holds no sessions, until
  the session GC finds it old and empty (see
  [Cohort Stream Sweep](retention.md#cohort-stream-sweep)). The layout needs
  nats-server 2.15 or newer: appends are fenced with
  `Nats-Expected-Last-Subject-Sequence-Subject` set to the wildcard
  `<prefix>.*`, which nats-server 2.11 doesn't enforce reliably.
- **Streams of their own**: `SESSION_<sha256(id)>` (Subject:
  `sessions.{id}.log`) holds one session's log. Sessions created before the
  release that creates shared streams have one, and a new session gets one in
  two cases: the connected nats-server is older than 2.15 (harnx logs one
  warning per process, saying new sessions keep a stream of their own), or a
  `SESSION_<sha256(id)>` stream already exists for its ID. The second is
  ordinary, not corruption: reading a session that has no record yet creates
  an empty stream of its own. The new session then keeps its log in that
  stream, and where the stream refused the ID before, it still does: one that
  holds entries but has no record refuses a claim of a named ID, and
  `harnx-serve` refuses to claim an ID with any such stream. A generated
  short ID is skipped for the next one when its stream exists. A sub-agent
  session takes such an ID and keeps its log in that stream, so a retry of
  the same call finds the same session there. Skipping it would leave the ID
  without a record, the orphan-stream sweep could then remove the stray
  stream, and a retry would find the ID free and create a second session.
  A sub-agent session never looked at what the stream holds, and still
  doesn't: entries already in it become the start of that session's log.
  Hash the exact, case-sensitive storage key to lowercase hexadecimal with
  `stream_name_for_session`. JetStream uses stream names as directory names,
  so simply preserving case still aliases distinct IDs on case-insensitive
  filesystems. The fixed-length digest also avoids filename length limits.
  Subjects carry the storage key; user-visible local IDs remain unchanged.
  Releases before v0.34.0 named these streams differently, and their streams
  are not migrated.

  On nats-server 2.15 or newer, a new session for an agent whose name can't
  form a label (empty, longer than 100 bytes, or with a character other than
  an ASCII letter or digit, `-`, `_` or `/`) is refused with
  `cannot create a session for agent '<name>': <reason>`. Rename the agent to
  create new sessions. Sessions created earlier for an agent whose name is
  only too long keep working.
- **A2A event stream**: `HARNX_A2A_TASK_EVENTS` (`a2a.tasks.>`) uses finite 128 MiB Limits/DiscardNew storage, configured replicas, checkpoint cleanup and coordinated session GC. No event TTL or silent eviction. See [A2A replica operations](../a2a-operations.md) for supported versions, budgets, permissions and rollout.
- **Session notice stream**: `HARNX_SESSION_NOTICES` (Subjects:
  `harnx.session_notices.<listener>.<storage key>`) tells a listener that a run
  of a session started. A notice has no content. The stream keeps only the
  newest notice for each listener and session, for up to 7 days. A session's
  listeners are named in its metadata record, in the reserved
  `dev.harnx.session_listeners` extension. Generic extension APIs cannot
  replace or delete it, and redacted HTTP session metadata omits it. The stream
  is created when first needed, by a worker or a listening process, with the
  `replicas` count that process was given. See
  [Following a session from another process](../development/sessions.md#following-a-session-from-another-process).
  If your NATS users have restricted permissions:
  - Workers open or create the stream and publish to it:
    `$JS.API.STREAM.INFO.HARNX_SESSION_NOTICES`,
    `$JS.API.STREAM.CREATE.HARNX_SESSION_NOTICES` and
    `harnx.session_notices.>`.
  - A listening process opens or creates the stream too, creates the consumer
    named after its listener, and pulls and acks notices. It publishes to the
    same two stream subjects,
    `$JS.API.CONSUMER.CREATE.HARNX_SESSION_NOTICES.<listener>.>`,
    `$JS.API.CONSUMER.MSG.NEXT.HARNX_SESSION_NOTICES.<listener>`,
    `$JS.ACK.HARNX_SESSION_NOTICES.<listener>.>` and, for the notices it sends
    itself, `harnx.session_notices.<listener>.*`. It also subscribes to
    `_INBOX.>`. Reading the sessions takes further permissions.
- **Slack message stream**: `HARNX_SLACK_EVENTS` (Subjects:
  `harnx.slack_events.<channel>.<thread>`) holds the direct messages that
  `harnx-slack-gateway` has received and not handled yet, with their text. The
  gateway deletes a message once it is handled, and the stream drops one after
  24 hours. The gateways share the durable consumer `gateway`. The stream has
  the cluster's configured `replicas` count when it is created, and the gateway
  never changes it afterwards.
- **KV Bucket**: `harnx_slack` stores which session a Slack thread belongs to,
  and how much of the session the thread shows. An entry expires 90 days after
  it was last written, and each message to the app writes its thread's entry
  again. A reply in a thread whose entry has expired starts a new session. See
  [NATS permissions](../deployment/slack-gateway.md#nats-permissions) of the
  gateway.
- **Object Store**: `harnx_attachments` stores binary attachment payloads under
  session-scoped object names. Conversation entries contain only `cid:`
  references; workers hydrate the matching blobs into their local
  content-addressed cache before calling a model. Object names follow
  `media/<owner>/<hash>` where `owner` is `session_key(agent, sid)` (see
  `harnx_core::cid_url::CidUrl::kv_key`). Session deletion purges each object's
  chunk and metadata subjects, leaving nothing; the object store's own `delete`
  would leave a metadata entry marked deleted that stays forever. Object-store
  reads (`get_media`) are direct gets that a lagging follower can answer with
  "not found" for an already-acknowledged write; read-after-write checks confirm
  misses with stream-leader reads (see "Read a record that was just written"
  under [Recovery contract](recovery.md#recovery-contract-and-shared-implementation)).
- **KV Bucket**: `harnx_plans` — stores plan index, task, and note documents
  under `plan/<owner>/<slug>/...` keys. The bucket honours the cluster's configured
  `replicas` count (`ensure_plans_bucket`). Documents are retained indefinitely
  until explicitly deleted or purged when the owning session is cleaned up. The
  bucket allows per-message TTLs, which `ensure_plans_bucket` turns on for an
  older bucket, so a deleted document's purge marker expires after an hour.
- **Persistent activation streams**: `WORK_NOTIFY_<cluster>` captures
  `cluster.<cluster>.sessions.notify` with cluster-shared work-queue dispatch.
  All cluster workers bind to one shared durable pull consumer; per-worker
  durables would have overlapping filters and be rejected by the work-queue
  stream. The session lease deduplicates dispatch. Honours the cluster's
  configured `replicas` count. A worker starting up, or a process publishing an
  activation, raises an existing stream that has fewer replicas. The shared
  consumer follows the stream's count; the server can take about 20 seconds to
  copy it to the new peers, and it keeps delivering meanwhile. The server
  refuses to create a consumer for a moment after a raise ("insufficient
  resources"), so a worker retries that for up to 15 seconds. If the raise
  fails, harnx logs a warning and uses the stream at its current count. Each
  process waits 10 minutes before it tries the same raise again.

  Rollout note: clusters that ran an older build have a stale `worker-<id>`
  durable per worker on this stream. Those durables are inert once workers move
  to the shared consumer and self-clear after the 1h inactive threshold. If a
  rollout must not wait, delete the old `worker-*` consumers on
  `WORK_NOTIFY_<cluster>` after the last old worker stops.
- **Local activation stream**: `LOCAL_WORK_NOTIFY_V2` captures
  `session_scope.__local__.workers.*.sessions.notify` with interest retention
  and one exact durable consumer per frontend worker ID. Intentionally R1
  (single-node by design; frontend-local).

The following JetStream resources honour the cluster's configured `replicas`
count (`None` means 1, no HA):

- **Honour `replicas`**:
  - All KV buckets (`harnx_leases`, `harnx_sessions`, `harnx_tool_registry`,
    and `harnx_tool_invocations`)
  - Attachment object store (`harnx_attachments`)
  - Plans KV bucket (`harnx_plans`)
  - Session log streams, shared (`SESSIONS_<yyyymmdd>_<label>`) and
    of their own (`SESSION_<sha256(id)>`)
  - Cluster activation stream (`WORK_NOTIFY_<cluster>`)
  - A2A task events (`HARNX_A2A_TASK_EVENTS`)
  - Session notices (`HARNX_SESSION_NOTICES`)
  - Slack messages (`HARNX_SLACK_EVENTS`) and the Slack KV bucket (`harnx_slack`)
- **Do not honour `replicas` (by design)**:
  - Local activation stream (`LOCAL_WORK_NOTIFY_V2`) — intentionally R1
    (single-node by design; frontend-local)

Set `replicas` to 3 to match a 3-node cluster; a mismatch between the two leaves
resources unable to tolerate a node loss.

For NATS sessions, a local `cid:` file is only a cache entry. Inline user
payloads are uploaded before their `cid:` is appended to the transcript. Locally
created tool images are uploaded before the durable turn boundary. Web UI
multipart uploads (`POST /v1/agents/<agent>/sessions/<sid>/attachments`) are
published to `harnx_attachments` by the upload handler itself, so the returned
ref is readable by any replica even before the prompt is sent. Tool images that
middleware or the tool server externalizes are uploaded to the object store
directly, without ever existing in the worker's local cache, so the end-of-round
sync checks JetStream for those refs instead of requiring a local blob. A worker
can backfill a legacy local-only blob, but fails the turn if the blob exists in
neither place. HTTP(S) attachment URLs remain external references and are
intentionally not copied into the object store.

Offloaded image `resource_link` parts (from native NATS tool replies or
`harnx-mcp-bridge`) use canonical `cid:media:` URLs.
Workers hydrate missing image blobs before each agent model call, including the next
call in the same turn, and when replaying a session on another worker. Cached
and downloaded blobs are checked against the SHA-256 of the full data URI,
including the exact stored MIME type. Malformed media image URLs, missing blobs,
and digest mismatches fail explicitly instead of sending an unavailable-image
placeholder. Valid cached blobs don't need another download. Arbitrary network
resource links stay in tool text; they aren't fetched as images.

**Internal `cid:media:` capability model.** The storage path `media/<owner>/<hash>`
uses `<owner>` (`session_key(agent, sid)`) for lifecycle management — session
deletion garbage-collects attachments under that prefix. Workers do not restrict
hydration to the current session. Legitimate parent-to-child attachment handoff
relies on cross-session reads. Because worker hydration lacks an internal session
equality check, a tool-returned CID referencing another session also hydrates.
The hash provides content integrity, not secret-key authorization: a known
session ID plus known content bits constructs a valid CID. HTTP API access
(`/v1/cid/*`) remains governed by `AccessRules` ACLs; internal cluster hydration
has no HTTP boundary. Deployments requiring isolation from untrusted MCP output
must use separate storage or delegated-read grants beyond the current
implementation.

**A bucket that has never existed before is created, not reconciled**, so
`replicas` above what the cluster can actually provide (e.g. a production
`replicas: 3` config pointed at a single-node dev server, before any of
these buckets exist) makes creation fail outright, and harnx will not start
against that cluster. This is intentional: failing loudly on a
misconfiguration is better than silently running at `replicas: 1` while an
operator believes they have HA. It only affects buckets that don't exist
yet — a bucket created earlier at a lower `replicas` and later pointed at a
higher one gets raised in place instead.

Because KV buckets are created at startup at the configured `replicas` count,
a cluster that cannot support the count fails loudly at startup before any
session log stream is created. Session log streams, shared or of their own,
are created lazily, when a session first needs one, at the same replica count;
if the cluster later loses placement capacity, stream creation surfaces the
error rather than silently falling back to R1.

**Reconcile only ever raises `replicas`, never lowers it.** Some callers
(the hourly remote-session GC lease, for one) don't necessarily know the
cluster's actual configured value at the point they touch a bucket; if
reconcile lowered on request, one of those callers could silently downgrade
an already-correctly-replicated bucket's fault tolerance. Genuinely scaling
a bucket down requires recreating it. The cluster activation stream
(`WORK_NOTIFY_<cluster>`) follows the same rule.

### Upgrading to shared session streams

From the release that creates shared streams on, new sessions keep their log in
a shared `SESSIONS_<yyyymmdd>_<label>` stream instead of a `SESSION_` stream of
their own (see [JetStream Resources](#jetstream-resources)). Existing sessions
keep their streams and expire as before; nothing is migrated. Follow these steps
before deploying that release to a cluster that already runs harnx.

1. **Run v0.37.0 in every process that uses the broker.** That means every
   `harnx-worker`, `harnx-serve`, `harnx-a2a-server`, tool server, CLI and
   TUI. Restart any TUI or `harnx-serve` that has been running since before
   v0.37.0 was installed. v0.37.0 is the first release that reads, writes,
   deletes and sweeps sessions in shared streams; an older process knows only
   streams of their own. It takes a session in a shared stream for one with
   its own stream: it reads its transcript as empty, and the first time it
   opens or writes to the session, it creates a `SESSION_<sha256(id)>` stream
   for it, a second log beside the shared one. A process of a later release
   that has not read the session's record looks for that stream first, so it
   can read the second log in place of the shared one. An older process's
   deletion of such a session leaves its entries in the shared stream until
   the [cohort stream sweep](retention.md#cohort-stream-sweep) removes them.
2. **Run nats-server 2.15 or newer on every server of the cluster.** harnx
   checks only the version of the server it is connected to, when it creates
   a session. The server that leads a stream applies the append check that
   shared streams depend on, and any server can lead one, so upgrade every
   server to 2.15 before deploying the release that creates shared streams.
   A harnx process connected to an older server keeps creating sessions with
   a stream of their own and logs once per process:
   `nats-server "<version>" is older than 2.15, so new sessions keep a stream of
   their own instead of sharing their agent's stream for the day; a later harnx
   release requires nats-server 2.15 or newer`.
3. **Give the worker's NATS user `$JS.API.STREAM.LIST`** if your deployment
   restricts NATS permissions, for example with a copy of an earlier
   permission sample. The hourly session GC finds `SESSION_` and `SESSIONS_`
   streams in a stream listing, and a failed listing fails both sweeps before
   anything is deleted. Without it, old empty shared streams, orphan
   `SESSION_` streams and logs that no session record names are never removed.
   Also add the flow-control subjects, `$JS.FC.>` for the worker and
   `$JS.FC.KV_harnx_sessions.>` and `$JS.FC.KV_harnx_leases.>` for the A2A
   backend: without them a session log follower or KV watch stops after its
   first window of messages, whichever layout the session has. See
   [A2A permissions](../a2a-operations.md#permissions) for the full sample.
4. **Deploy the release that creates shared streams**, once nothing older than
   v0.37.0 is left, every server runs nats-server 2.15 or newer, and, where
   NATS permissions are restricted, the users have the permissions in step 3.

To check the result, list the streams with `nats stream ls --names`.
`SESSIONS_<yyyymmdd>_<label>` streams appear as agents create sessions, and
with session retention configured the number of `SESSION_` streams falls as
the older sessions expire. `harnx info sessions --cluster <cluster>` prints a
`cohort streams: ...` line once the cluster has one (see
[session storage commands](../cli/storage.md)).

If `harnx list orphan-streams --cluster <cluster>` lists a `SESSIONS_` stream
as unmapped with the reason "it allows single messages to be deleted" (`harnx
info sessions` counts it under `not readable as cohort streams`), the sweep
leaves it alone, though its sessions are read and written as usual. Run
`nats stream edit <stream> --deny-delete` to have it swept again. NATS can't
turn that setting off afterwards.

To go back, deploy v0.37.0. It keeps reading, writing and deleting the
sessions that are in shared streams, and the sweep keeps removing those
streams once they are old and empty; new sessions get a stream of their own
again. Don't go back to a release older than v0.37.0 while any session is in a
shared stream, for the reasons in step 1.

### Session properties

The reserved `dev.harnx.session_properties` extension records what a session
is working on: the user it acts for (`user_id`), the caller principals
snapshot (`user_principals`), the GitHub repository, branch, issue and pull
request, an external task URL, a working directory, the Web UI address,
labels, and custom properties agents define. Agents read and change it with
the `harnx_read_session_meta` and `harnx_write_session_meta` built-in tools
(see the [Agent Guide](../agents/tools.md#session-metadata-tools)). Read-only
properties like `user_id` and `user_principals` are stamped by Harnx at
session creation and cannot be changed by agents.

The extension is one object keyed by property name. Each entry holds the
value, an `inherit` flag, and a `source` when Harnx recorded the value itself
rather than an agent or a person supplying it:

```json
{
  "github_issue": {"value": 2296, "inherit": true},
  "web_session_url": {"value": "https://harnx.example.com/agents/pantheon%2Fatlas/sessions/abc123", "inherit": false, "source": "configured"}
}
```

Properties live in an extension rather than in typed fields of the metadata
record because that record denies unknown fields: a field written by a newer
frontend would stop an older worker from reading the session at all. An older
Harnx keeps the extension as opaque JSON, and a writer keeps names and entry
attributes it doesn't know when it rewrites the object, so adding a property
needs no migration. The well-known properties, their types, inheritance and
descriptions are one table, `PROPERTY_DEFINITIONS` in
`crates/harnx-runtime/src/nats_session_metadata/session_properties.rs`; a new
row there is all a new property needs.

Internal experiment lifecycle state uses the reserved key `_experiment` inside
`dev.harnx.session_properties`, deliberately outside `PROPERTY_DEFINITIONS` and
outside the public custom-property name grammar (which requires a leading
lowercase ASCII letter). Public writes, clears, inheritance toggles, and raw
extension replacements cannot set or alter `_experiment`; generic `inherited()`
and `inherited_identity()` skip it so trusted child creation handles cohort
inheritance explicitly, and upgraded writers exclude it from the
32-custom-property limit. User-written custom `properties.experiment` text and
arbitrary `dev.harnx.experiment` extension values remain separate user data and
are never treated as enrollment state. See
[Agent A/B experiments](../agents/experiments.md).

Writes go through the same compare-and-swap loop as other mutable metadata. A
worker writes under its lease fence, so a worker that lost its session can't
overwrite the properties its replacement recorded. Generic extension APIs
cannot replace or delete this namespace, and redacted HTTP session metadata
returns it unchanged under `extensions`.

When a sub-agent creates a new session, the child starts with the parent's
properties whose `inherit` flag is set, alongside the tool context. The table
says which properties are copied by default, which only on request, and which
never: `web_session_url` names one session's page, so it is never copied,
even from a record that says otherwise. A parent whose properties can't be
decoded still delegates; the child starts without them.

During a rolling upgrade, update workers before upgrading frontends
(`harnx-serve`, `harnx-a2a-server`) or deploying agent `patches`. Older
workers treat `user_principals` as an unknown custom property rather than a
read-only property, and they ignore `patches` in agent front-matter (running
the unpatched configuration). Once all workers are upgraded, update frontends
to capture caller principals at session creation, and enable agent `patches`
last. When rolling back, remove `patches` from agent definitions before
rolling back workers.

For agent `experiment` declarations, upgrade session-creation writers
(`harnx-serve`, `harnx-a2a-server`, frontends) and workers **before** enabling
`experiment` in agent definitions. Old workers preserve `_experiment` as an
unknown extension entry, ignore `experiment` front matter (running baseline
without enforcing treatments), and count `_experiment` as one custom property
against the 32-custom-property limit because only upgraded writers exclude it
from custom-property quota accounting. Upgrade all property writers before
filling custom properties near 32 on new sessions.

harnx-serve records `web_session_url` when it sends a session a prompt. It
builds the address from `serve_public_url` (`HARNX_SERVE_PUBLIC_URL`, or
`harnx-serve --public-url`) when that is set, and the entry's `source` is
then `configured`. Otherwise it infers the address from the prompt's request,
with `source` `inferred`: the host from `X-Forwarded-Host`, or else `Host`,
and the scheme from `X-Forwarded-Proto`, or else http. It fills in a missing
address, and a configured address replaces one Harnx recorded earlier, whether
inferred or configured differently. It never replaces an address an agent or a
person set. A client can send the forwarded headers itself when no proxy
overwrites them, so treat an inferred address as a hint: set the public URL
when harnx-serve sits behind a proxy, or when clients reach it at an internal
address.

Workers also read `serve_public_url` / `HARNX_SERVE_PUBLIC_URL`. When set, a
worker records `web_session_url` for each named-agent session it runs before its
first turn starts, provided no address was recorded yet. This gives sessions
started by handoff, sub-agent prompts, or A2A tasks a web link right away. When
`serve_public_url` is unset on the worker, the worker records nothing and raises
no error. Worker recording is best effort: storage failures or timeouts (2s) log
a warning and allow the turn to run.

The URL is constructed from the session's own agent name and bare session ID
(never the parent session's ID). The agent name appears bare when running on
`__local__`; otherwise it is formatted as `name@cluster`. Workers include the
cluster even when it matches their own `HARNX_NATS_SERVER`, because the Web UI
may use a different default cluster.

Entries recorded by a worker carry `"source": "configured"` along with
`"recorded_by": "worker"`, visible in `harnx_read_session_meta`. A worker never
overwrites an existing value. Any value recorded by harnx-serve (whether inferred
or configured) replaces a worker-recorded value and clears the marker. Explicit
writes by an agent or person via `harnx_write_session_meta` also clear the marker
and protect the property from being overwritten by Harnx. Because older versions
of harnx-serve do not replace worker-recorded entries with inferred URLs, deploy
harnx-serve and workers from the same release.
