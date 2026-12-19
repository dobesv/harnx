# Review state API

Stores shared saved feedback and each reviewer's current readiness in NATS. Use browser
routes for all saved feedback, machine routes for currently submitted feedback. Reads don't
consume feedback, create a review round, or imply an agent received it.

All paths below are relative to `public_base` (for example `/review/`). Browser requests
require the OAuth cookie. Every browser POST/PATCH/PUT/DELETE also requires exact `Origin`
and `X-CSRF-Token` from `GET api/auth/session`, including read-only POSTs. Machine routes
reject browser cookies and require their own scoped Bearer key. Repository Contents access
is checked under both browser and service credentials; machine routes check the service
credential plus the configured immutable repository-id grant. Positive grant cache TTL is zero.

## Open and read

`GET/POST api/compare` adds `review: ReviewVersion` to the existing comparison response.
`POST api/snapshot` reopens pinned code; `POST api/reviews/open` takes a `Snapshot` and
opens its review explicitly. First opens use absent-key CAS, followed by a leader read;
concurrent replicas return the same generation. Existing reads never extend retention.

```typescript
type ReviewVersion = { revision: number; review: ReviewDoc };
type ReviewDoc = {
  repository: Repository;
  target: ReviewTarget;
  generation: string;
  url: string;
  comments: Comment[];
  reviewers: Record<string, { author: GithubAuthor; selected: Selection[] }>;
  created_at: string;
  updated_at: string;
};
type Selection = { id: string; content_version: number };
type GithubAuthor = { kind: 'github'; github_user_id: number; login: string };
type Author = GithubAuthor | { kind: 'machine'; principal: string };
```

Rust definitions live in `src/reviews/model.rs`; `Snapshot`, `FileEntry`, `Repository`
and tagged `ReviewTarget` remain in `src/model.rs`. Versions/revisions are opaque concurrency
tokens: preserve returned values exactly, never increment a document revision locally.

`GET api/reviews/{repo_id}/{head_sha}` returns the full current `ReviewVersion`, including
unsubmitted comments from every reviewer. Absent review returns `404 review_missing`.
Use the returned `target.kind` on **every** browser review route (including mutations,
viewed state and events):

| `target.kind` | Review route query | Who can read submitted feedback |
| --- | --- | --- |
| `commit` (GitHub source) | No source parameters | Authorized browsers and scoped machines |
| `local_commit` (configured checkout) | `source=local` | Authorized browsers only |
| `worktree` | `mapping` and `fingerprint` from the target | Authorized browsers only |

Local routes require configured-local mode and the configured repository id. A browser
can submit a local review without publishing its feedback or approval to machines.
Equal head SHAs do not join the three targets. Pushing a previously local commit does
not copy its generation, viewed state, comments or readiness into the pushed review.

A retained review read authorizes by immutable repository id, without fetching code. Saved
quotes remain readable when history removal/cache eviction makes pinned code return
`410 snapshot_unavailable`. Don't discard annotations or editor text when code is unavailable.

## Comments and readiness

| Method and suffix after `api/reviews/{repo_id}/{head_sha}` | JSON body |
| --- | --- |
| POST `/comments` | `{generation, body, locator: {snapshot, file}, lines: null \| {side: 'old' \| 'new', start, end}}` |
| PATCH `/comments/{id}` | `{generation, content_version, body}` |
| DELETE `/comments/{id}` | `{generation, content_version}` |
| POST `/comments/{id}/replies` | `{generation, version, body}` |
| PUT `/comments/{id}/completed` | `{generation, version, completed}` |
| POST `/submit` | `{generation, expected_revision, selected: [{id, content_version}]}` |

POST `/comments` and POST `/comments/{id}/replies` accept an optional `Idempotency-Key`
header (1-128 characters from `A-Za-z0-9._:-`). The review stores the key, scoped to the
acting user (and the target comment for replies), inside the NATS review document, so every
replica sees it; the newest 128 keys per review are kept, and older ones are evicted early
when a write would otherwise push the document past its 512 KiB limit. A repeat with the same
key and the same request returns the current `ReviewVersion` without creating another comment or reply,
even when the reply `version` is now stale. A create replay answers before fetching the pinned
file, so it still succeeds when that fetch would fail (pinned objects gone, worktree changed).
It still goes through the usual browser authorization, which can call GitHub, so it isn't
immune to a GitHub rate limit. Reusing a key
for a different body, locator or line range returns `422 idempotency_key_reused`; refetch
before posting again. Keys from other users never match. Omitting the header keeps the
non-idempotent behavior. Keys aren't returned in any response. Replicas running an older
build drop the records when they rewrite a review, so deduplication holds once every replica
runs a version that stores them.

Browser mutations return a full `ReviewVersion`. Only an author can edit/delete their text
or select it for Submit. Any repo-authorized browser user can reply or complete/reopen a
comment. Identity comes from GitHub's immutable user id, not the device or request body.

Create accepts no client quote text. Receiving replica reconstructs/verifies the exact
pinned locator, then derives the selected inclusive line range from server bytes. Missing
pinned objects return 410, never current-branch bytes. Binary/large/symlink/submodule
placeholders permit file comments, not line comments. An edit changes saved text only;
reanchoring requires a new verified comment.

```typescript
type Comment = {
  id: string;
  author: Author;
  content_version: number;
  version: number;
  body: string;
  anchor: {
    snapshot: Snapshot;
    file: FileEntry;
    quote: null | { side: 'old' | 'new'; start: number; end: number; text: string; blob_id: string };
    url: string;
  };
  replies: {id: string; author: Author; body: string; created_at: string}[];
  completed: boolean;
  created_at: string;
  updated_at: string;
};
```

`content_version` changes on text edits. `version` changes on text edits, replies and
completion. Text edits use content versions, so unrelated replies don't overwrite editor
text or force text conflicts. Replies/completion use the thread version and conflict if
that thread changed. Unrelated document edits may retry CAS internally; stale same-comment
versions return 409. Preserve local editor text and refetch instead of silently overwriting.

Submit is an explicit current selection, not an immutable copied batch. Selection order
is irrelevant; duplicate ids are rejected. An empty selection is explicit approval. If
selection and content versions exactly match the author's already-ready state, Submit is
a semantic no-op, even if unrelated changes advanced `expected_revision`. Every other
Submit requires the exact current document revision. Two devices selecting different
comments: first accepted selection wins; delayed device/refetch must reconfirm before
changing it. Don't silently retry with a new revision.

Editing/deleting any selected comment clears that author's **entire** readiness. Creating
feedback clears their readiness too. An edit after empty approval clears that approval.
Other authors are unaffected. Replies and completion neither create nor invalidate
readiness. Machine output contains only currently ready authors' selected versions and
explicit empty approvals. Repeated polls may return the same feedback; later edits can
replace readiness. No historical reconstruction or exactly-once delivery guarantee exists.

Within one committed source, comparisons with the same repository id and head SHA share a document. Each
comment keeps its own base, merge base, paths, blob ids and permalink. Group/mark comments
from another comparison context; never relocate them silently. Whole-file outdated checks
compare both blob ids; line annotations compare the selected side's blob id. Keep quotes
visible even for outdated or unavailable code.

## Viewed/collapse state

`GET .../viewed?generation=<generation>` returns `ViewedVersion & {review: ReviewVersion}`;
`PUT .../viewed` returns a plain `ViewedVersion`:

```typescript
type ViewedVersion = {
  revision: number;
  viewed: {generation: string; github_user_id: number; files: Record<string, ViewedFile>};
};
type ViewedFile = {
  base_sha: string;
  merge_base_sha: string;
  path: string;
  old_id: string | null;
  new_id: string | null;
  viewed: boolean;
  collapsed: boolean;
};
```

`review` is the review document this read fenced the viewed state against: the GET reads the
review, then the viewed key, then checks the review's generation again, and returns that review
version. A client can apply it like any other `ReviewVersion` (keep whichever revision is
newer) instead of making a separate review GET.

`old_id` and `new_id` accept null, full lowercase 40-hex Git blob ids, or
`worktree:<40 lowercase hex digits>` content ids returned by local comparisons.
`base_sha` and `merge_base_sha` always require full lowercase 40-hex Git commit ids.

`PUT .../viewed` takes `{generation, expected_revision, file: ViewedFile}`. Revision zero
means absent viewed state. Different devices for one GitHub user share a watched key and
version; independent users don't share state. Context keys include comparison base,
merge base and path. Apply saved viewed/collapse flags only when **both** blob ids match
current file, otherwise expand it. Sending both flags false removes that entry and frees
space. Old-generation rows can't attach to a recreated review; stale requests return 410.

## Live invalidations

`GET .../events?generation=<generation>` returns authenticated SSE, with `Cache-Control:
no-store` and `X-Accel-Buffering: no`. Proxy must disable response buffering. Browsers
never connect to NATS.

First event bridges any GET-to-connect gap:

```text
event: invalidate
data: {"reason":"initial","generation":"...","review_revision":123,"viewed_revision":0}

```

Periodic `reconcile` events carry the same complete revision tuple:

```text
event: invalidate
data: {"reason":"reconcile","generation":"...","review_revision":123,"viewed_revision":0}

```

Tuple fields come from authoritative leader reads: a generation check, current user's
viewed read, then a final generation-checked review read. This is not a cross-key atomic
snapshot. A concurrent write can make a tuple stale; active watches and later periodic
reconciliation still report changes. Revision zero is valid absent viewed state.

A browser may skip rereading on `initial` or `reconcile` only when a valid, complete tuple
matches **successfully applied** review and viewed state for the current actor, target and
page epoch. Advertised revisions are hints, never applied data. A failed or partial reread
must not advance applied revisions: the next identical periodic tuple must retry. Missing,
malformed or mismatching tuples require refetching **both** authorized states. Older clients
that always reread remain compatible.

Other `invalidate` events carry only a `reason`: `review`, `viewed`, `overflow` or `resync`.
They always require refetching **both** authorized states. No comment, quote, cookie or
OAuth token appears in an event. Watch both review and current user's viewed state before
initial leader reads. Also do full rereads on error, EOF, reconnect or page resume; there
is no Last-Event-ID replay contract. Preserve editor text during conflicts, authentication
errors and reloads.

Watches are exact-key header-only KV consumers. Subscription precedes consumer activation;
one unacked notification per watch plus a one-slot SSE queue bounds buffering independently
of document size. Overflow forces invalidation. Watch errors reopen before authoritative
reread; 15-second reconciliation covers silent stalls/reconnect gaps. Browser session and
both repository grants are rechecked at most 30 seconds apart, and never after grant expiry.
An expired/revoked grant or unrecoverable error closes the stream. Reconnect authorization
fails closed. Stream permits remain held through consumer cleanup; shutdown closes bodies.
Reconciliation still reopens both consumers every 15 seconds; this protocol change avoids
redundant browser GETs, not watch churn. Authorization remains uncached and independently
rechecked; matching tuples do not extend grants or change the 30-second bound. Stream limits
bound resources per replica, not aggregate GitHub quota across replicas/tabs.

## Machine operations

| Route | Scope | Body/result |
| --- | --- | --- |
| POST `api/machine/url` | `reviews:read` | `CompareRequest` -> `{repo: Repository, head_sha, url, generation}` |
| GET `api/machine/reviews/{repo_id}/{head_sha}` | `reviews:read` | Current submitted projection below |
| POST `.../comments/{id}/replies` | `reviews:reply` | `{generation, version, body}` -> `{ok: true}` |
| PUT `.../comments/{id}/completed` | `reviews:resolve` | `{generation, version, completed}` -> `{ok: true}` |

Machine replies accept the same optional `Idempotency-Key` header as browser replies,
scoped to the machine principal, and return `{ok: true}` for a replay. A replay reports the
reply that already committed, so it succeeds even if the comment has since been unsubmitted;
a reply under a new key still needs a submitted comment.

URL operation accepts `{repo: {owner, name}, base?, head}` and optional T1 pins/branch
labels. It resolves name, checks the canonical immutable-id grant, and returns an encoded
public URL under configured subpath. No raw code/diff data is returned. Local sources,
WORKTREE targets and cross-repository comparisons aren't supported by machine operations.
Feedback GET accepts `source=github` as equivalent to omitting `source`, including with
pagination fields. Local sources, worktree selectors (`mapping`/`fingerprint`) and unknown
query fields are rejected.

```typescript
type SubmittedReview = {
  repo: Repository;
  head_sha: string;
  review_exists: boolean;
  ready: boolean;
  reviewers: {author: GithubAuthor; selected: Selection[]}[];
  comments: Comment[];
  url: string;
  generation: string | null;
};
```

No document returns HTTP 200 with `review_exists: false`, `ready: false`, empty reviewers
and comments, and null generation, **after** machine/repository authorization. Reads don't
create reviews. Comment ordering is deterministic by reviewer/normalized selection, not
necessarily browser save order. Reply/resolve require a currently submitted comment and
check that predicate in the same CAS. Draft ids return `404 comment_not_submitted`, except
for a keyed replay of a reply that already committed (see Machine operations).
Success never returns a shared document containing other reviewers' unsubmitted text.
Scopes are independent; reply-only keys don't implicitly acquire read scope.

### Feedback pagination

GET `api/machine/reviews/{repo_id}/{head_sha}` and local-only GET
`api/plans/{encoded_plan_url}/feedback` share the submitted-feedback reader with
`reviews_feedback`. The plan route uses existing local
host/origin checks and the local token owner's identity; hosted mode never mounts it.
The machine diff route still requires `reviews:read` and repository access on every page.
Native tools additionally require a current linked session, generation and session incarnation.
Feedback reads use stored review state without preparing a Git cache, resolving moving refs
or loading current plan items. A cold replica can serve pinned pages while its clone is still
running; preparation failures don't become empty feedback or invalidate otherwise current pins.
Native `reviews_link` registers the session before starting background preparation, so
`reviews_feedback` is usable immediately, even before the review's code can be displayed.

Query fields: `generation?`, `revision?` (positive KV revision), `comment_id?`,
`byte_offset?` (nonnegative). An omitted offset returns the existing small diff shape above
plus `revision`; a small plan result substitutes `plan_url` for `repo`/`head_sha`.
`comment_id` restricts comments to one currently submitted thread; draft/unknown ids return
404 `comment_not_submitted`. Reviewer selections remain in the result. Reads don't consume.

Machine diff HTTP reads without `byte_offset` preserve the legacy full-result shape up to
64 KiB, including results between 32 and 64 KiB. Larger results return HTTP 413
`review_output_too_large` with the review URL, not a page an older client can't interpret.
HTTP callers opt into bounded pages with `byte_offset=0`; arbitrary oversized
or non-JSON transport responses are still errors. Native tools and local plan HTTP reads
page automatically above 32 KiB. Explicit `byte_offset=0` requests this bounded envelope
on every feedback route:

```typescript
type FeedbackPage = {
  format: "submitted_review_json";
  repo_id?: number; head_sha?: string; plan_url?: string;
  generation: string | null; revision: number | null;
  ready: boolean; review_exists: boolean;
  comment_id: string | null;
  byte_offset: number; next_byte_offset: number | null; total_bytes: number;
  text: string;
};
```

Concatenate `text` in order and parse JSON only after `next_byte_offset` is null.
The combined JSON has the small-result shape, with complete bodies, quotes, replies and
reviewer selections. `ready` on a page describes the entire submitted projection, not an
approval: a partial page must never be interpreted as an empty comment list.
All variable metadata lives inside the pageable JSON. Each serialized envelope (including
escaped text) is at most 32 KiB, Unicode boundaries are preserved, and even one oversized
thread can be retrieved. `byte_offset`/`total_bytes` count UTF-8 bytes in the combined text.

Continue with the **same target, generation, revision and comment_id**, passing returned
`next_byte_offset` as `byte_offset`. Nonzero offsets without generation and revision are
400 `invalid_request`. Generation/revision mismatch returns 409 `feedback_changed`
with no feedback text: discard collected pages and restart without revision or byte_offset.
Expired diff HTTP reads with pins also return `feedback_changed`; native tools and local plan
HTTP reads can instead reject an expired or replaced link before reading feedback. Re-link
an expired review and use its new generation; never combine pages across these errors.
No history is retained, and `revision` is the review document's raw KV revision rather than
a submitted-only version: any KV write to the document—including another reviewer's private
draft create/edit/delete, idempotency-key updates, replies, completion and submissions—
advances `revision` and triggers `feedback_changed`, even when submitted feedback did not
change. Pages serialize stored anchor URLs and plan-item revisions, not rebased URLs or
current item lookups, so a review revision is byte-identical across replicas. Re-read a plan
item to check whether its quote is stale. Offsets beyond the end or inside a UTF-8 character
are rejected.

Other machine JSON retains the 64 KiB defensive cap; malformed/oversized upstream responses
remain errors, never false no-feedback. Callers must treat non-JSON/error responses as errors.


## Plan reviews (local mode only)

`harnx-review --local-mode` also reviews harnx plans (`cid:plan:<agent>/<session>/<slug>`).
Only `LocalRuntime::router` mounts these routes. Hosted routers don't: a GET to any path
below returns 404 from the asset fallback, and other methods are rejected with 405 or an
auth/CSRF error before routing. A plan is served only after its review document exists (linked through
`reviews_link_plan`), and an attachment only when a `cid:media:` link in the plan's index, tasks
or notes names it. Plan reviews have no viewed state and no `events` stream: reload after each
mutation and offer an explicit Refresh.

`{plan}` is the canonical plan index URL encoded once with `encodeURIComponent`. The agent
segment's `%2F` becomes `%252F`:

```text
cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling
→ cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling
```

The server decodes the path segment exactly once. `GET /plans/{plan}` serves the SPA shell
(same as `/{owner}/{repo}/compare/...`) after checking the decoded value is a plan index URL;
anything else is 400.

| Method | Path | Body | Notes |
| --- | --- | --- | --- |
| GET | `/api/plans/{plan}` | | Plan review view, below |
| GET | `/api/plans/{plan}/feedback` | | Submitted feedback (or `FeedbackPage`), see [Feedback pagination](#feedback-pagination) |
| GET | `/api/plans/{plan}/attachment?url=<cid:media URL>` | | Attachment preview bytes |
| POST | `/api/plans/{plan}/comments` | `CreatePlanComment` | Optional `Idempotency-Key` |
| PATCH | `/api/plans/{plan}/comments/{comment_id}` | `{generation, content_version, body}` | Same as commit reviews |
| DELETE | `/api/plans/{plan}/comments/{comment_id}` | `{generation, content_version}` | |
| POST | `/api/plans/{plan}/comments/{comment_id}/replies` | `{generation, version, body}` | Optional `Idempotency-Key` |
| PUT | `/api/plans/{plan}/comments/{comment_id}/completed` | `{generation, version, completed}` | |
| POST | `/api/plans/{plan}/submit` | `{generation, expected_revision, selected: [{id, content_version}]}` | |

Writes need the same `Host`, `Origin` and `X-CSRF-Token` checks as other local writes. Every
mutation answers with the review version (`{revision, review}`), the same shape as
`/api/reviews/...`; the stored `generation`, `revision` and `content_version`/`version` rules
are unchanged. POST `/comments` also returns `comment_id`, the id of the comment it created,
so the client can select it without diffing the comment list. A replay with the same
`Idempotency-Key` returns the same id; it is `null` only when replaying a create recorded
before the field existed. A comment on the index, a task or a note of a plan whose index can
no longer be read is refused with 404 `plan_not_found`. Submitted feedback reads
(`GET /api/plans/{plan}/feedback` and `reviews_feedback`) read only the retained review
document without consulting `harnx_plans`, so submitted feedback and stored quotes stay
readable during the review's retention window even if the plan is deleted.

Read view:

```json
{
  "plan_url": "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling",
  "page_url": "http://127.0.0.1:4317/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling",
  "max_attachment_bytes": 8388608,
  "review": {"revision": 4, "review": {"target": {"kind": "plan", "plan_url": "..."}, "generation": "...", "comments": []}},
  "items": [
    {"url": "cid:plan:.../tasks/t1", "kind": "task", "title": "Build the thing", "content": "---\nid: t1\n...\n---\nBody\n", "revision": 12}
  ],
  "attachments": [
    {"url": "cid:media:.../<sha256>", "mime_type": "text/html", "size": 4211, "referenced_by": ["cid:plan:.../tasks/t1"], "preview": "html", "eligible": true}
  ],
  "stale_comments": {"<comment id>": {"current_revision": 13}}
}
```

- `items` lists the index first, then tasks, then notes. `content` is the stored record (front
  matter plus Markdown body); comment line numbers are 1-based over it. Render the body with
  the front matter stripped.
- `attachments[].preview` is `html` (eligible HTML attachment opened directly in a new tab via `/attachment`), `image` (`<img>`, JPEG/PNG/GIF/WebP
  only, no SVG) or `none` (metadata only). `eligible` says whether the preview route serves the
  bytes; otherwise `reason` is `missing` (object gone), `unavailable` (the attachments store
  couldn't be read; retry later), `too_large` (over `max_attachment_bytes`, 8 MiB) or
  `no_preview`. `mime_type` and `size` are `null` when the object is missing or unavailable.
- `stale_comments` names comments whose item revision differs from the current one
  (`current_revision` is the new revision) or whose item or attachment is no longer in the plan
  (`current_revision: null`). Their stored quote stays as written; show it with an "item
  changed since comment" flag and never re-anchor.

Comment anchors are stored as `anchor.plan`:

```json
{"url": "<page_url>", "plan": {"item_url": "cid:plan:.../tasks/t1", "revision": 12, "lines": {"start": 14, "end": 15}, "quote": {"start": 14, "end": 15, "text": "line 14\nline 15\n"}}}
```

`CreatePlanComment` is `{generation, body, item_url, revision?, lines?: {start, end}}` (unknown
fields rejected):

- Plan items (`cid:plan:` index/task/note of this plan) need `revision`. If the item's current
  revision differs, or the item is gone, the server answers 409 `plan_item_changed`: keep the
  draft, reload and try again. With `lines`, the server derives the quote from the current
  content; out-of-range or inverted lines, or a span over 201 lines, are 400.
- Attachments (`cid:media:`) take no `revision` or `lines` (400 otherwise) and must be linked
  from the plan (400 otherwise). Omitting `lines` on an item makes a whole-item comment.
- Items of another plan, or malformed URLs, are 400.

Attachment serving: 404 `attachment_not_referenced` when the plan doesn't link the URL, 404
`attachment_missing` when the object is gone, 503 `attachment_unavailable` when its metadata
can't be read right now, 413 over 8 MiB and 415 `attachment_no_preview`
for other types. Both HTML and raster images are served with `Content-Disposition: inline`,
`Cache-Control: no-store`, `Referrer-Policy: no-referrer`, and `X-Content-Type-Options: nosniff`:

- HTML (`text/html`): returns the original attachment bytes and MIME type without an injected
  `Content-Security-Policy` header and with `X-Frame-Options: DENY`. Because HTML opens directly on
  the review origin without CSP or sandboxing, any script in an opened HTML attachment (including
  agent-produced HTML) executes with the logged-in user's same-origin read and write authority
  (including access to `/api/auth/session` CSRF tokens and local service-token mutations);
  `rel="noopener noreferrer"` and `X-Frame-Options: DENY` do not isolate the serving origin.
- Images (`image/jpeg`, `image/png`, `image/gif`, `image/webp`): served with the `harnx-serve`
  `cid.rs` preview CSP plus `frame-ancestors 'self'`
  (`default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox; frame-ancestors 'self'`)
  and `X-Frame-Options: SAMEORIGIN`.

Image previews are the only local responses sent with `X-Frame-Options: SAMEORIGIN`; every other
response (including HTML attachments and refusals) keeps `DENY`.

Errors use the usual body (`{"error": "<code>", "message": "..."}`). Besides the codes above:
404 `plan_review_missing` (plan not linked), 404 `plan_not_found` (linked but gone from the
store), 503 `plan_store_unavailable` (plans KV missing; diff review keeps working) and 503
`plan_store_error`. A missing attachments object store or a failed or timed-out attachment
lookup doesn't fail the plan: those attachments are listed with `reason: "unavailable"` and
their preview answers 503 `attachment_unavailable`.

## Limits and retention

Defaults: 512 KiB serialized review, 300 comments, 100 replies per comment, 300 ready
reviewers, 16 KiB comment/reply text and 16 KiB derived quote. Viewed records are capped
at 128 KiB/2,000 file entries. Each history-one bucket has a 128 MiB capacity. Record/count
limits return 413 without partially applying the mutation; remove/shorten old feedback or
clear viewed entries before retrying. Shared NATS failures return 503 `review_unavailable`;
write outcome may be unknown, so refetch before retrying.

### Preparing

While a managed repository is being cloned, or a commit the request needs is still being
fetched, routes that read repository content answer:

```http
HTTP/1.1 503 Service Unavailable
Retry-After: 2
Content-Type: application/json

{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}
```

This covers compare (GET and POST), snapshot reopen, `POST /api/reviews/open`, file and
diff reads, comment creation (which needs the quoted code) and `POST /api/machine/url`,
after authorization. The server waits up to 3 seconds before answering; the clone or
fetch keeps running in the background, and retrying the same request after
`retry_after_seconds` succeeds once it lands. Nothing was written, so retrying is always
safe. The server doesn't retry comment creation itself. Writer admission saturation,
capacity held by active readers/writers, and a busy cleanup read lock at writer handoff
also return `preparing`, without clone-failure backoff. Capacity permanently occupied by
unbound/corrupt cache directories returns terminal `413 resource_limit` requiring operator
removal, without recording a clone failure. A failed clone or fetch returns its real error
instead (for example 413 `resource_limit` for an oversize repository, or
`github_unavailable`), not `preparing`. Configured-local sources never answer `preparing`.

Inactive retention defaults to 30 days (`--review-retention-seconds` /
`HARNX_REVIEW_RETENTION_SECONDS`). Broker expiry and revision-fenced maintenance delete
inactive rows. Reads/heartbeats don't renew retention. Recreation always uses a new random
generation; every mutation includes generation, and stale updates never fall back to blind
put. Viewed keys include that generation. Replicas must use identical retention/bucket
policy; incompatible startup fails rather than silently changing live policy.

`--review-stream-limit` / `HARNX_REVIEW_STREAM_LIMIT` defaults to 128 per replica.
Reconciliation/auth intervals are fixed in production, configurable only through Rust
`ReviewPolicy` for tests. No submission journal, sequence, cursor, consumption file,
runtime/session integration or native tool registration is involved.

## Upgrade from mixed-source committed keys

Before `local_commit`, a committed row could contain local or pushed feedback, including
empty approvals without an anchor. Even a currently published SHA doesn't identify the
source of those submissions. New pushed keys use `r.<id>.pushed.<digest>`; service does
not read or migrate old `r.<id>.<commit-digest>` rows. Reopen the comparison and submit
in the intended source. Old generations and their viewed state cannot attach to the new
document. WORKTREE keys and generations are unchanged. Legacy rows are left to normal
retention, not deleted at startup. Stop old replicas before enabling machine traffic;
a mixed-version fleet still includes servers that can return the old rows.

## Offline fixtures

`tests/it/nats_reviews/fixture.rs::ReviewFixture` reuses the OAuth/GitHub mock in
`nats_auth::fixture::AuthFixture`, a real pinned NATS broker and authenticated Git smart
HTTP fixture. It runs two HTTP replicas with separate cache roots and NATS connections,
two user-7 device sessions, user 8 and a scoped machine key. `Replica` exposes HTTP URL,
router, service, store and JetStream context for explicit consumer/ack-floor barriers and
fault injection. Tests assert final browser and machine projections, not only write acks.
The fixture is suitable for extending packaged browser smoke; actual Pierre/Chromium UI
and proxy/mTLS deployment tests belong to frontend/client packaging work.
