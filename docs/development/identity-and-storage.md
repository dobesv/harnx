# Identity, authorization, and storage cleanup

[Documentation](../README.md) · [Contributor guide](README.md)

Preserve session ownership, claim safety, CID access, and deletion order.

### Session user identity

`user_id` is a read-only session property set only when canonical metadata is
first created. It is never overwritten on later prompts, handoffs into an
existing session, or reconnects. Concurrent creators race; the first successful
metadata write wins and stamps the identity.

**User identity is immutable**. Access rules may grant additional scopes via
group or role memberships, but these memberships never replace or extend the
session owner. The persisted `user_id` remains the sole owner for all session
access checks requiring ownership match (admin scope can bypass ownership). See
`crates/harnx-runtime/src/nats_session_metadata/session_properties.rs` where
`user_id` is defined with `read_only: true`, and tests in
`session_properties_tests.rs` guarding this invariance.

The caller's resolved principals (user id, expanded aliases, groups, roles)
are snapshotted at the same creation moment into a second read-only session
property, `user_principals` (`USER_PRINCIPALS_PROPERTY` in
`nats_session_metadata/session_properties.rs`, inherit-by-default). Only
trusted creation code writes it: `RequestIdentity::stampable_principals`
(harnx-serve, harnx-a2a-server) through
`SessionInitializer::with_user_principals`. A2A stores it with the
first-message reservation, so retries and background recovery stamp the
original caller, never the retrying caller's current memberships. No client
request field, session override, session variable, or tool can set it.
Sub-agent and handoff sessions copy it verbatim (`inherited()` /
`inherited_identity()`) and never recompute it — group or role revocations
reach only new sessions. Reads go through
`nats_session_metadata::user_principals` / `SessionProperties::user_principals`,
which never fail: a missing snapshot reads as a legacy fallback derived from
`user_id` (pre-snapshot sessions, CLI/TUI/ACP), so does a property value that
can't be parsed, and an extension that fails to decode entirely reads as
anonymous (warn-logged). The snapshot drives agent `patches` and the
`__user__` template variable. It is customization, never authorization —
access checks keep using live request memberships. See [Agent patches](../agents/patches.md#agent-patches-patches) for the user-facing semantics.

Shared request identity resolution lives in `harnx_runtime::identity`
(`identity.rs`), used by `harnx-a2a-server` and `harnx-serve`. It extracts from
configured headers, cookies, or `Authorization: Bearer` tokens (`forge-fit`,
`bearer-claim:CLAIM` — decoded without any signature check) and is fail-closed:
an empty, malformed or unusable matching source returns an error rather than
falling back. Bearer verification is async (JWKS fetch and cache), so it lives
only in `harnx-a2a-server` (`bearer_verify.rs`, the `--bearer-*` flags, off by
default); while a verifier is configured, that crate's sync decode-only
resolution paths fail closed rather than decode tokens. User aliases
(`users.yaml`) may also assign configured `groups` and `roles` to matched callers;
these are merged with header memberships but never grant ownership. See
[User aliases](../configuration/identity.md#user-aliases-usersyaml) for the merge semantics.

Precedence at metadata creation:

1. Explicit/inherited `user_id` in `SessionInitializer` (A2A caller identity,
   sub-agent inheritance, handoff).
2. Request identity resolved by `harnx-serve` from configured sources.
3. `user_id` in `nats_servers/<cluster>.yaml` for the destination cluster.
4. Global `user_id` in `config.yaml` / `HARNX_USER_ID`.

Blank explicit or inherited strings count as absent, so defaults apply. Handoffs
use `SessionProperties::inherited_identity` to copy only the identity —
`user_id` plus the `user_principals` snapshot — not execution-context
properties like `git_branch`.

Control commands in `harnx-serve` (cancel, compact) must not create metadata.
They check for an existing canonical record via `control_session()` before
opening a control handle; without metadata they return idle/not-found rather
than creating one. Creating it there would stamp only the defaults, and the
next prompt's request identity could never replace them.

Under access rules, the session guard
(`crates/harnx-serve/src/session_access.rs::guard_session_request`) renders
the same 404 for a missing and a foreign ID once the owner lookup succeeds
and decodes. A lookup or decode error never becomes that 404 and never
defers: it propagates through `guard_error_status` — 503 for a recognized
broker outage, 400 otherwise. Only a confirmed absence (`Ok(None)`) can
defer, and only for a claim-candidate item POST. The `/v1/cid/*` blob route
returns its own 404 for missing, foreign, undecodable and broker-unavailable
source records (`crates/harnx-serve/src/cid.rs::can_access_cid`). The
deferral is a `POST` to exactly `/v1/agents/{agent}/sessions/{session}` with
a claimable ID, which the guard hands to the claim path: classification rows
a–g are inline comments in
`crates/harnx-serve/src/session_claim.rs`, and rows h–i — a live registered
actor forces a leader reread of the canonical record, otherwise the ID is
reserved via `create_or_read_session_metadata` — live in
`crates/harnx-serve/src/session_claim_reservation.rs`. Pinned by
`crates/harnx-serve/tests/it/access_sessions/claim_matrix.rs` and
`crates/harnx-serve/src/nats_session_claim_tests.rs`:

- A request that doesn't qualify as a creating prompt never reaches actor or
  stream code on an unseen ID.
- Refused outcomes are identical for missing and foreign IDs: same 404
  status, body and application headers, and — for claim-candidate item
  POSTs after a successful owner lookup — the same bounded body read (with
  its cap and deadline) before any owner-dependent answer. That is
  final-response parity, not a no-oracle guarantee — processing time can
  still differ for prompt-scope callers, and the 403 for an admin-only
  creating prompt and the 503 for a broker outage are intentional
  exceptions.
- An owner denial on the claim path is the guard's 404, never the actor's 409
  `Rejected`.
- Owner decoding is strict on the claim path
  (`session_claim_reservation.rs::claim_record_owner`): undecodable
  properties and a present non-string `user_id` fail closed, admins
  included. The guard's own owner read (`read_session_owner`) is more
  lenient — it treats a present non-string `user_id` as a legacy owner.
- Owners are matched only through `rules.can_access_session`, never raw
  `user_id` equality: prompt scope requires the stored owner to be among the
  caller's `CallerView::users` (aliases included), admin scope reaches any
  existing session, and groups/roles grant scope — never ownership.
- **Guard-to-actor incarnation binding**: When `guard_session_request` authorizes
  an existing record, it attaches `AuthorizedIncarnation(record.metadata.created_at)`
  to the request. Deferred claims take the same timestamp from the record
  that passed `authorize_claim_record`, including a registered actor's leader
  reread. Only unguarded requests carry `None`.
  For prompts, decisions, surface actions, cancellation and compaction,
  `ag_ui_rpc/actor.rs::ActorRequest::resolve` asks the actor to confirm its
  observer before sending any command, including a prompt's resume decisions.
  A cold actor attaches to the authorized cut. A warm actor validates its
  existing cut. Keep the returned handle for the entire request because a
  second lookup by key can return a replacement actor. Interaction conflict
  recovery checks the original timestamp again on its separate read.
  Guarded `session/get`
  (`crates/harnx-serve/src/ag_ui_rpc.rs::handle_get`) and AG-UI SSE `POST` runs
  (`crates/harnx-serve/src/ag_ui/actor_calls.rs::attach_for_run`) verify
  `AuthorizedIncarnation::admits(authorized, attached)` against
  `LocalObserver::incarnation()`, returning HTTP `503` (`INCARNATION_CHANGED`)
  if the attached incarnation differs or is unconfirmed (including a same-owner
  delete/recreate, which clears on retry). A failed read leaves the incarnation
  unconfirmed too, so the client gets that same `503`; the actor logs a warning
  naming the session and the cause. When `attach_for_run` carries `resume`
  decisions, it attaches first via `subscribe_current`, routes decisions to that
  same `SessionHandle` rather than re-looking up the key, resubscribes on that
  handle (returning `503` if `handle.tx.is_closed()` so a retired actor's
  `observer_error` doesn't become `500`), and only then drops the first
  `UnsubscribeOnDrop` guard so subscriber count never hits zero and releases
  external follow mid-handoff. Pinned by
  `crates/harnx-serve/tests/it/access_sessions/incarnation.rs`,
  `crates/harnx-serve/src/nats_session_claim_tests/guard_incarnation.rs`, and
  `crates/harnx-serve/src/ag_ui_tests/resume_handoff.rs`.

A new session's log is usually a prefix of a shared cohort stream, which the
record names when it is created, so that log can't exist before its metadata.
A session that gets a stream of its own instead (on a server older than 2.15,
or when the stream already exists; see
[sessions](sessions.md#session-log-entries-and-transcript-protocol)) follows
this rule: a `SESSION_` JetStream stream must never exist before canonical
metadata does
(`sessions/<storage_key>/meta` in `harnx_sessions`). The stream name is
`SESSION_<sha256(storage_key)>` and cannot be reversed, and the remote GC
enumerates KV metadata — a stream whose metadata write never landed is
invisible to it forever (GH #2650). Inspect transcripts read-only
(`NatsSessionLog::new` reads a missing stream as empty), reserve metadata with
`SessionMetadataStore::create`, and only then touch the stream through a
creation-capable handle (`new_with_replicas`/`with_replicas`). Failure-recording
paths use `NatsSessionLogBackend::append_event_existing`, which appends only to
an existing stream. Leftover orphans are collected by the periodic GC pass and
`harnx list|delete orphan-streams` (`session_stream_gc.rs`; listing in
`session_stream_orphans.rs`): an orphan goes once its last write is older than
the retention window, empty or not, through the full session cascade, with
metadata, leases, A2A and the stream's age re-read immediately before each
delete, at most 100 deletions per pass. The sweeps enter the cascade through
`delete_orphan_session_state`, which reads the record from the leader itself
and changes nothing for a key that has one. The same pass and commands sweep
cohort logs that no record names, by prefix rather than by stream, and delete
old, empty cohort streams, each with its own batch limit
(`cohort_stream_gc.rs`; listing in `cohort_stream_orphans.rs`; rules in
[Cohort Stream Sweep](../nats/retention.md#cohort-stream-sweep)).

See [Session user identity](../configuration/identity.md#session-user-identity) and
[Request identity](../../crates/harnx-serve/docs/identity.md#request-identity) for user-facing config.

Coordinated A2A admission stores active identity/snapshot in `sessions/{storage_key}/a2a/context` with an owner-checked CAS, then repairs `sessions/{storage_key}/a2a/index`. Admission reads the authority even when index repair lagged. Terminal records use create-only `a2a/archive/{uuid}` projections. Legacy `a2a/tasks/{uuid}` creation keeps index-first ordering and skippable creation intents. First-message reservations are shared create-only keys under `a2a/first-messages/{scope-hash}`, written after a scoped candidate lease but before session effects. Every emitted A2A update commits its snapshot/cursor and one pending event in that context. Independent leader-backed readers capture global watermark before authoritative snapshot, then read task events from watermark+1; no subscriber queue is shared. Retirement requires confirmed stop, archive, mapping and terminal publication. Exact remote cancellation intent lives in the same context document. Create-only `a2a.registry.{storage-hash}` discovery records precede work, and bootstrap starts a bounded leader-read background sweep; worker lease renewal never blocks A2A takeover. See `crates/harnx-a2a-server/src/runner/README.md` for scope, recovery and coordinated GC, and the crate README for upgrade/size limits.

Parked `INPUT_REQUIRED` tasks release A2A ownership but keep their fixed admission busy. Missing A2A ownership alone does not prove an interrupted invocation when a HITL checkpoint exists. Recovery checks `fixed_prompt_progress` before interrupting. Upgrade all A2A replicas together, since old replicas can mistake parked tasks for ordinary orphans and fail them. See `crates/harnx-a2a-server/src/store/context/README.md` for the HITL checkpoint fields and recovery rules.

Session-prefix keys are purged by `delete_remote_session_by_key` through
`purge_session_prefix`. Coordinated session deletion also removes global first-message reservations, recovery registrations, task event subjects and the scoped A2A lease. It refuses unsettled work and revision-purges authority before the log; purge tombstones fence stale writers. Those A2A tombstones (under `sessions/<key>/a2a/`, `a2a/first-messages/` and `a2a.registry.`) are permanent on purpose: A2A records are created with strict creates (`update(key, value, 0)`), which a marker blocks but an expired one doesn't, so a deleted record could come back. Delete other KV keys through `harnx_nats_common::markers::purge` (in a bucket created with `limit_markers` or reconciled with `allow_expiring_markers`) rather than a plain `delete` or `purge`, whose marker stays forever, and only when nothing guards the key with a strict create. Remove an object-store object by purging its chunk and metadata subjects, reading its metadata from the stream leader (`harnx_blob_store::media`), since the object store's `delete` leaves a metadata entry behind. Checkpoint cleanup retains subject predecessors and never purges an active pending envelope. Stream policy, measured payload limits, permissions and drain rollout live in `docs/a2a-operations.md`. New per-session storage
should use the session prefix to reuse existing GC, and each new per-session
bucket must be added to the `delete_session_leftovers` cascade
(`harnx-runtime/src/nats_admin.rs`), opened without creating it since an absent
bucket has nothing to purge. When the bucket has no TTL, purge its subjects
physically with a stream purge plus subject filter (like
`CheckpointStore::purge_session` for `harnx_interaction_checkpoints`) instead
of per-key KV purge: a per-key PURGE marker leaves the subject listed forever,
which "keys gone" checks and listings then misreport.

`delete_session_leftovers` never touches the canonical record: the final
revision-conditional purge of `sessions/<key>/meta` runs in
`delete_session_state` (`harnx-runtime/src/nats_admin.rs`), after the leftovers
cascade and the A2A cleanup, conditioned on the KV revision captured when
deletion started (#2855). While the canonical record remains — any earlier
failure leaves it in place, with the session still owned by its old owner —
other prompt-scope callers cannot claim a partially deleted ID, and re-running
`harnx delete session` or retention GC can finish the job. A deletion that saw
no canonical record at start skips the final purge, so it never removes a
record a later creator wrote. The reorder protects the canonical key only while
the owner record remains; it does not fence later incarnations of a reused ID
in storage. Media, plans, raw transcript streams, in-flight workers, direct
storage routes, and live NATS advisories before an open stream's next durable
cut check remain outside the guard-to-actor check above. One case is caught: a
cohort session deleted and created again between a deletion's record read and
its close, or its second read of a record it found already closed, is left
alone by that deletion, apart from the old prefix (see below).

### Deleting a cohort session's transcript

A cohort session's transcript is its prefix of a shared stream, so the cascade
can't stop writers by deleting a stream. `SessionMetadataDeletion::begin` (and
`begin_guarded`, for `harnx delete expired-sessions`) reads the canonical
record from the leader, takes the A2A fence, and only then closes the location
the record names (`nats_admin/transcript.rs`): `recorded_log_to_close` decodes
the location alone and sets its `closed` flag in the record's JSON, leaving
every other field as stored, and a CAS on the revision read writes it. The
close comes after the fence because a deletion the fence refuses must leave the
session usable.

When the close's CAS finds the record changed, `harnx delete session` and the
GC passes (`begin`) read it again and act on what it holds now:

- A live record naming the same stream, prefix and incarnation (a metadata
  patch): the close is retried at its revision, at most 3 times in all; a
  third conflict fails the deletion without reading the record again. The
  record is in place as its last writer left it: open after a metadata patch,
  closed if another deletion closed it.
- No live record (another deletion removed it): the cascade goes on, since
  every step is safe to repeat, and the final purge reports `RevisionChanged`.
- A live record naming another location, none, or one that can't be read: the
  session was deleted and created again meanwhile. The deletion that let it be
  created again already removed everything of the old incarnation except, at
  most, the prefix this cascade read. Everything else the cascade removes is
  keyed by the session ID and now belongs to the new session, so the cascade
  purges only that prefix, releases the A2A fence without finishing it, skips
  the session's own stream, lease, journal, metadata keys, checkpoints, plans,
  media and A2A rows, and reports `RevisionChanged`, with `stream_deleted` true
  only if the purge removed entries. The fence ran before the close, so a new
  session that already had A2A state by then has lost its A2A context key, as
  after any deletion that fails past the fence.

A record `begin` finds already closed, left by an interrupted deletion, has no
close to write, so no CAS would notice a record removed or written while the
fence was taken. `begin` reads it once more after the fence and acts on what it
holds by the same three cases; a record that still names the location closed is
taken as it is, with no write.

`harnx delete expired-sessions` (`begin_guarded`) does not retry: it chose the
session by the revision it listed, and a record written since may be a session
that became active again. Its first conflict fails the cascade entry with
`changed while the cleanup was closing its log`; the pass counts a failed
attempt and picks the session up again on a later run. So the guarded cascade
never reaches the "created again" branch. For a record an interrupted deletion
already closed, `begin_guarded` makes the same read after the fence, and fails
the same way unless the record is still live at the listed revision. A legacy
record gets no such read in either entry. An entry that fails after the fence
took the session's A2A state, or whose close failed without saying whether it
was written, fails as `EntryFailedPartway`, and the pass reports the session
failed with `partial_possible` set; a refused close of a session with no A2A
state changed nothing and is reported without it.

A failed close leaves what any failure after the fence leaves, for a legacy
session too: the fence has already purged the session's A2A context, if it had
one. The entry releases the fence's scoped A2A lease before it returns the
error, so a retry started at once is not refused for it; a later step that
fails leaves the lease to the task the dropped fence spawns, or to expire.
After a close, the final purge is conditioned on the revision the close wrote,
so a record changed after the close survives, closed, and the deletion reports
`RevisionChanged`. A failure after the close leaves the record in place and
closed, and a second run finishes the deletion without writing the record
again. The final purge is the exception: when the broker applied it and its
reply was lost, the deletion fails with the record already gone, and a second
run finds nothing left to remove. A location that can't be read (not a JSON
object, malformed, or minted for another session) is logged as a warning; the
close and the prefix purge are skipped and everything else, the record
included, is deleted.

`delete_transcript` then always deletes the session's own `SESSION_<hash>`
stream if it exists, whatever the record said, and for a cohort session purges
`<prefix>.*` with `purge_cohort_log` (`nats_session_log/cohort/purge.rs`), a
filtered purge with no sequence. The cascade never deletes the cohort stream
itself, which the orphan sweep removes once it is old and empty, and never
creates a missing one. `SessionDeleteResult::stream_deleted` is true when
the own stream was deleted or the purge removed at least one entry.

The close stops every append that reads the record. An append from a cached
open location doesn't read it while the prefix holds entries, so such a writer
keeps appending until the purge; its next append then finds the prefix empty,
reads the record and fails. The one gap is entry 1 of a session with no
entries: an append that read the record before the close publishes it with
nothing to conflict with, so it can land after the purge, and appends from a
cached open location follow it. Once the record is gone, the orphan sweep
purges those entries when they are idle. Which reads
of a closed location fail is set out in
[sessions](sessions.md#deleting-a-cohort-session).

Once the record is purged, a fresh read takes the session for legacy, and
nothing in the broker says it was cohort. For an hour, the deletion marker the
purge leaves at the record's key stops a `SESSION_<hash>` stream being created
for it in every process; after that, only a process that knew the session as
cohort refuses it, and only through connections to the server it learned that
from, since a process keeps what it knows of a session's location per server.
See [sessions](sessions.md#deleting-a-cohort-session).

### Canonical `cid:` URL scheme

Attachments and plans use canonical `cid:` URLs that identify resources by owning session and path or content digest:

- `cid:media:<agent>/<session-id>/<hash>`: Immutable media blob stored in the `harnx_attachments` JetStream object store. Worker hydration (`validate_attachment_digest`) checks `<hash>` as the lowercase 64-character SHA-256 digest of the canonical `data:<mime>;base64,<STANDARD>` URI produced by media externalization, bridge offloads and `create_attachment` (the filesystem server's and the sandbox gateway's), whereas `attachment_create` hashes the decoded content bytes (re-store before handing such a link to a model). Cached permanently.
- `cid:plan:<agent>/<session-id>/<slug>`: Plan index document stored in the `harnx_plans` JetStream KV bucket. Resolves to rendered markdown containing the plan description, tasks table, and notes list.
- `cid:plan:<agent>/<session-id>/<slug>/tasks/<id>` and `.../notes/<id>`: Mutable plan task and note documents stored in `harnx_plans`.

URL components:
- `<agent>`: Percent-encoded agent name (`pantheon%2Fatlas`), matching Web UI route segments. Sessions without an agent use `_temp`.
- `<session-id>`: 6-character local session ID (`[A-Za-z0-9_-]+`, which may start with a hyphen).
- `<slug>` and `<id>`: URL-safe slug identifiers (`[a-z0-9-]+`).

Operational properties:
- **Capability URL**: When access rules are off, the URL is the capability (bearer token) — possession grants access without per-resource ACLs. When access rules are enabled, `/v1/cid/*` requires a valid session-authorization check against the caller identity (see `cid.rs` — authorization runs before blob resolution and ETag handling). The exception is the optional attachment origin (`serve_attachment_base`): its listener serves 10-minute HMAC-signed `/v1/cid/<exp>/<sig>/<cid>` links as bearer URLs with no identity check. The primary listener checks identity before it mints such a link and redirects to it (see `attachment_origin.rs`).
- **Activity renewal**: An attachment or plan write touches the owning session's activity timestamp (`SessionActivity.last_activity_at`), debounced in-process to at most one write per hour. Reads don't, so a session that is only read still expires; a write is what resets the retention clock.
- **Session deletion cascade**: Session deletion (`delete_owner`) purges both `media/<owner>/` objects in `harnx_attachments` and `plan/<owner>/` keys in `harnx_plans`.
- **Plans storage location**: Plans live exclusively in NATS JetStream KV (`harnx_plans`); previous filesystem storage under `.agent` is retired.
