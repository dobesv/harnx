# Review state API

Stores shared saved feedback and each reviewer's current readiness in NATS, or in a
local directory with [`--store files`](../README.md#file-store). Use browser
routes for all saved feedback; agents read currently submitted feedback through the
`reviews_feedback` tool. Reads don't
consume feedback, create a review round, or imply an agent received it.

All paths below are relative to `public_base` (for example `/review/`). Browser requests
require the OAuth cookie. Every browser POST/PATCH/PUT/DELETE also requires exact `Origin`
and `X-CSRF-Token` from `GET api/auth/session`, including read-only POSTs. Repository
Contents access is checked under both browser and service credentials. Positive grant cache
TTL is zero.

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
| `commit` (GitHub source) | No source parameters | Authorized browsers and linked agent sessions |
| `local_commit` (configured checkout) | `source=local` | Authorized browsers only |
| `worktree` | `mapping` and `fingerprint` from the target | Authorized browsers only |

Local routes require configured-local mode and the configured repository id. A browser
can submit a local review without publishing its feedback or approval to hosted agents.
Equal head SHAs do not join the three targets. Pushing a previously local commit does
not copy its generation, viewed state, comments or readiness into the pushed review.

A retained review read authorizes by immutable repository id, without fetching code. Saved
quotes remain readable when history removal/cache eviction makes pinned code return
`410 snapshot_unavailable`. Don't discard annotations or editor text when code is unavailable.

A stored review has one of two formats. Reviews without `submissions` use the selections and
readiness described under [Comments and readiness](#comments-and-readiness). Reviews that have it
are ledger reviews and use [Submissions](#submissions) instead. A setting turns the ledger format on
for plan reviews or for all reviews. It's off, so no deployment has ledger reviews yet. Once it
covers a review, an existing one is upgraded when it's read, and the next write saves the upgrade.
Clients must then use `/submissions`, not `/submit`. Turning the setting off again leaves reviews
with a saved ledger as they are. The types here are for both, except for the fields that
`Submissions` adds.

## Comments and readiness

| Method and suffix after `api/reviews/{repo_id}/{head_sha}` | JSON body |
| --- | --- |
| POST `/comments` | `{generation, body, locator: {snapshot, file}, lines: null \| {side: 'old' \| 'new', start, end}}` |
| PATCH `/comments/{id}` | `{generation, content_version, body}` |
| DELETE `/comments/{id}` | `{generation, content_version}` |
| POST `/comments/{id}/replies` | `{generation, version, body}` |
| PUT `/comments/{id}/completed` | `{generation, version, completed}` |
| POST `/submit` | `{generation, expected_revision, selected: [{id, content_version}]}`. Not for ledger reviews |
| POST `/submissions` | Only for ledger reviews, see [Submissions](#submissions) |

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

Browser mutations return a full `ReviewVersion`. POST `/comments` adds `comment_id` and
`replayed`, and POST `/comments/{id}/replies` adds `reply_id` and `replayed`. `replayed` is `true`
when an earlier request with the same key did the work; the id is then the one that request
created, even if other comments or replies were added since. The id is `null` only when replaying
a request recorded before ids were stored. Only an author can edit/delete their text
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

The next two paragraphs hold only for reviews without a ledger.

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
readiness. Agent feedback contains only currently ready authors' selected versions and
explicit empty approvals. Repeated polls may return the same feedback; later edits can
replace readiness. No historical reconstruction or exactly-once delivery guarantee exists.

Within one committed source, comparisons with the same repository id and head SHA share a document. Each
comment keeps its own base, merge base, paths, blob ids and permalink. Group/mark comments
from another comparison context; never relocate them silently. Whole-file outdated checks
compare both blob ids; line annotations compare the selected side's blob id. Keep quotes
visible even for outdated or unavailable code.

## Submissions

This section holds only for ledger reviews. There, comments, edits, replies and reopenings are
visible to other reviewers when saved, and to agents once their author submits them. Completing a
thread is visible to agents at once. `reviewers` is always empty and POST `/submit` answers
`400 page_outdated`.

`POST api/reviews/{repo_id}/{head_sha}/submissions` and `POST api/plans/{plan}/submissions` send
everything the reviewer hasn't submitted yet, with a verdict and an optional message:

```typescript
// Idempotency-Key header is required, 1-128 characters from A-Za-z0-9._:-
type SubmitRequest = {
  generation: string;
  verdict: 'comment' | 'approve' | 'request_changes';
  message: string;                    // blank means none
  expected: {
    last_submission: number | null;   // my highest-numbered submission on the page
    plan_version?: string | null;     // needed to approve a plan, otherwise ignored
    threads: {                        // threads with something of mine in `unsent`
      id: string;
      own: boolean;                   // I wrote the original comment
      content_version: number | null;
      replies: { count: number; last: string } | null;
      reopened: boolean;
    }[];
  };
};
type SubmitResponse = ReviewVersion & {
  outcome: 'submitted' | 'already_approved';
  replayed: boolean;
  submission: Submission;   // just made, the original of a replay, or the approval that stands
};
```

`expected` says what the reviewer has seen, so a submit never sends more than that. For each thread
copy the reviewer's own entry in `unsent`.

Authentication and route path/query checks run before the body is parsed. After those, some
requests are refused before the review is looked at: a body over 256 KiB (`413 resource_limit`),
one that isn't JSON of the right shape (400, 415 or 422 in plain text), a malformed
`Idempotency-Key` (`400 invalid_request`), and then a missing right to write to the review or an
expired `generation`. On plan routes, a token paired with a stale generation returns 404
`not_found`. After that the checks run in this order, and a refused submit writes nothing:

1. The review must be a ledger review, otherwise `404 not_found`. This comes before the next step,
   so a missing key or an oversized message also gets the 404.
2. The key must be there, and the message and `expected.threads` must be within their limits:
   `400 invalid_request` without a key, with more than 300 threads or with one listed twice, and
   `413 resource_limit` for a message over 16 KiB.
3. A key this reviewer already submitted with returns the original submission with
   `replayed: true` and submits nothing, whatever was saved since. `expected` isn't compared. With
   another verdict or message it's `422 idempotency_key_reused`. Keys belong to the GitHub user id,
   so a changed login doesn't matter, and unlike those of comments and replies they are never
   evicted.
4. Approving a plan without `expected.plan_version` is `400 invalid_request`. With it, the server
   loads the plan. `409 plan_changed` if its version isn't `expected.plan_version`;
   `404 plan_not_found`, `503 plan_store_unavailable` or `503 plan_store_error` if it can't be
   read. Before returning any of these, the server checks the key again in case the first
   request saved meanwhile. If the review expires or rotates during the load, the reread returns
   `410 review_expired`.
5. `409 submission_changed` if the reviewer's latest submission isn't `last_submission`, or if their
   unsent changes aren't the expected ones. Show the changes and ask again. Two differences are
   accepted, because someone else caused them: an expected reopening that is gone from a thread that
   still exists, and an expected thread with `own: false` that was deleted. A missing thread with
   `own: true` is always a change, even if only a reopening was expected in it.
6. With nothing unsent and no message, `comment` and `request_changes` get `422 nothing_to_submit`.
   `approve` is recorded, unless the reviewer's approval of the same head or plan version still
   stands: then the outcome is `already_approved`, `submission` is that approval, which can be older
   than their latest submission, and the key stays unused.

After a lost response, `503 review_unavailable` or `409 review_conflict`, send the same key, verdict
and message again. The submission may have been saved, and then the retry finds it and answers with
`replayed: true`. With a new key, the retry could get `submission_changed` or submit the message
twice.

Limits: the request 256 KiB, the message 16 KiB, and the whole stored review 512 KiB. Updates
leave 128 bytes free under the record limit; see [Limits and retention](#limits-and-retention).
Going over any of these gives `413 resource_limit` with a message that names the limit. A review can fill up with
unsent comments; deleting some makes room for the submit. Saving a comment, reply or edit that
doesn't fit gets the same error.

A submit opens a thread it reopens. It also opens one it adds text to, unless a human completed that
thread. Opening a thread settles another reviewer's pending reopening of it; otherwise that stays
pending.

Each submission to a pushed commit or a plan is sent to the linked agents in the background. The
response doesn't wait for that or say whether it worked. A failed send is tried again for a
few minutes, unless the server stops. A replay also tries again, for the agents that don't
have the submission yet. See
[Submit delivery](../../../docs/deployment/review.md#submit-delivery-in-the-new-review-format).

Ledger reviews add these fields. All of them are in every response that contains the review:

```typescript
type LedgerReviewDoc = Omit<ReviewDoc, 'comments'> & {
  comments: LedgerComment[];
  submissions: Submission[];          // oldest first
  standing: {                         // one per reviewer who has submitted
    author: GithubAuthor;
    verdict: 'comment' | 'approve' | 'request_changes';
    submission: number;
    plan_version: string | null;      // the plan text an approval was for
  }[];
};
type Submission = {
  number: number;
  author: GithubAuthor;
  verdict: 'comment' | 'approve' | 'request_changes';
  message: string | null;
  threads: number;                    // how many threads it sent something in
  submitted_at: string | null;        // null for submits made before the review had a ledger
};
type LedgerComment = Comment & {
  sent: boolean;                      // agents can see the thread
  original_sent: boolean;             // some version of the original text was submitted
  unsent: {                           // one per reviewer with something to submit here
    author: GithubAuthor;
    content_version: number | null;   // the original text is new or edited
    edited: boolean;                  // an earlier version was submitted
    replies: { count: number; last: string } | null;
    reopened: boolean;
    will_reopen: boolean;             // submitting opens the thread for agents
  }[];
};
```

A reviewer's standing verdict is their latest approval or request for changes, or their latest
comment if they made neither. It belongs to one review, so an approval of one commit doesn't appear
on the next. `completed` is `false` while a reopening is waiting to be submitted, although agents
still see the thread as completed. Submissions made before the review had a ledger can share a
number, including 0; author and number together identify one.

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

<a id="machine-operations"></a>

## Agent feedback

Agents don't use HTTP. The `reviews` tools (`reviews_feedback`, `reviews_reply`,
`reviews_resolve`) run in the agent's runtime against the same NATS review store, so a reply
or resolution written by an agent shows up in every replica's browser projection and SSE.
The machine HTTP API was removed; auth configs that still contain
`machines` fail at startup. Replies and resolutions are authored as
`{kind: 'machine', principal}`, where the principal is the agent session.

`reviews_feedback` returns the submitted projection:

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

Feedback is only read for a review that exists: `reviews_feedback` answers
`session_not_linked` when the calling session didn't link the target or its document has
expired, and the plan feedback route answers the uniform 404 `not_found`. A returned
projection therefore always has `review_exists: true`. Reads don't create reviews. Comment ordering is deterministic by reviewer/normalized selection, not
necessarily browser save order. Reply/resolve require a currently submitted comment and
check that predicate in the same CAS. Draft ids return `comment_not_submitted`.
Success never returns a shared document containing other reviewers' unsubmitted text.

On ledger reviews, agent tools and prompts never contain unsubmitted text. In old-format reviews,
human replies are visible to agents as soon as they're saved. Browser review routes can return
unsubmitted text to anyone they admit, but the plan feedback route returns only submitted content.
Stored documents hold drafts too, so an agent that can read the local store files or use the local
browser session can still read drafts.

#### Reviews with a ledger

For a review with submissions the shape is:

```typescript
type LedgerFeedback = {
  review_exists: true;
  ready: boolean;                    // something was submitted, if only a verdict or a message
  generation: string;
  submissions: {                     // oldest first
    number: number; author: GithubAuthor;
    verdict: 'comment' | 'approve' | 'request_changes';
    message: string | null; threads: number; submitted_at: string | null;
  }[];
  reviewers: {                       // standing verdicts, in user id order
    author: GithubAuthor; verdict: Submission['verdict']; submission: number;
    open_threads: number;            // open threads whose original comment they wrote and sent
    plan_version?: string;           // the plan text an approval was for, if known
  }[];
  comments: {                        // in saved order
    id: string; author: Author; version: number;
    body: string | null;             // null: someone replied to a draft
    anchor: Anchor;
    replies: {id: string; author: Author; body: string; created_at: string; submission?: number}[];
    completed: boolean; created_at: string;
    body_sent: {first: number; last: number} | null;
    reopened_in: number | null;
    unsubmitted_by: string[];
  }[];
  url: string;
  repo?: Repository; head_sha?: string; plan_url?: string;
  revision: number;
  current_plan_version?: string | null; approval_note?: string;
};
```

`submissions` being present is what tells the two shapes apart. Agents' replies have no `submission`.
Only the `approve` verdict is an approval; an empty `comments` list isn't.

`unsubmitted_by` has the logins of reviewers who still had unsent text in the thread at its last
submit. A pending reopening alone doesn't count. It isn't updated when someone starts, finishes or
discards a change after that, because agents must not be told about unsent writes, so a name can
outlast the change it stood for.

If a plan review has a standing approval, the server reads the plan's text, without its
attachments, and adds `current_plan_version` and `approval_note`. The note says how to compare that
version with each approval's `plan_version`. The version is null if the plan can't be read within
10 seconds; the read still succeeds.

### Standalone sessions

With `--mcp-stdio --store files` the same tools serve one MCP client over stdio, on the file store
instead of NATS (see [Use from an MCP client](../README.md#use-from-an-mcp-client-no-harnx)).
Generations, versions and errors work as described here. These parts differ:

- A link is a row in the file store's `registrations` bucket with `route: {"kind": "wait"}` and
  `cluster: "standalone"`. Its session key is a hash of the client's name and working directory, so
  a restarted server keeps its links. The machine principal is `<client>.<process id>`.
- Nothing is delivered on submit: delivery skips `wait` rows. The session polls the store with
  `harnx-review wait`, which compares the review's cursor with `--since`. The cursor is a digest of
  the generation and `submits`, a count in the stored review document. Every submit adds one, except
  a repeat of the reviewer's current submit. A document without the field counts as zero, and API
  responses leave it out.
- `reviews_link_plan` takes file paths and registers them as a plan, described in
  [File plans](#file-plans).

### Feedback pagination

GET `api/plans/{encoded_plan_url}/feedback` shares the submitted-feedback reader with
`reviews_feedback`. Both modes mount it behind the same checks as the plan view: the mode's
browser checks (local host/origin and token owner, or an OAuth session) plus the plan's
review token.
Native tools require a current linked session, generation and session incarnation.
Feedback reads use stored review state without preparing a Git cache, resolving moving refs
or loading current plan items, except for the version of a plan with a standing approval on a
ledger review. A cold replica can serve pinned pages while its clone is still
running; preparation failures don't become empty feedback or invalidate otherwise current pins.
Native `reviews_link` registers the session before starting background preparation, so
`reviews_feedback` is usable immediately, even before the review's code can be displayed.

Query fields: `generation?`, `revision?` (positive, from an earlier result), `comment_id?`,
`byte_offset?` (nonnegative). An omitted offset returns the existing small diff shape above
plus `revision`; a small plan result substitutes `plan_url` for `repo`/`head_sha`.
`comment_id` restricts comments to one currently submitted thread; draft/unknown ids return
404 `comment_not_submitted`, and a submitted thread that its reviewer deleted from a ledger review
returns 404 `comment_deleted`. Reviewer selections remain in the result. Reads don't consume.

Native tools and local plan HTTP reads page automatically above 32 KiB. Explicit
`byte_offset=0` requests this bounded envelope on every feedback route:

```typescript
type FeedbackPage = {
  format: "submitted_review_json";
  repo_id?: number; head_sha?: string; plan_url?: string;
  generation: string | null; revision: number | null;
  ready: boolean; review_exists: boolean;
  comment_id: string | null;
  byte_offset: number; next_byte_offset: number | null; total_bytes: number;
  text: string;
  current_plan_version?: string | null; approval_note?: string;  // as above, never inside text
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
Native tools and plan HTTP reads can also reject an expired or replaced link before reading feedback. Re-link
an expired review and use its new generation; never combine pages across these errors.
No history is retained. For a ledger review, `revision` is a digest of what agents can read, without
the plan version fields: unsent writes and plan edits leave it alone, and pages read around them still
fit together. Prompts print the same number. For other reviews, `revision` is the document's raw KV revision rather than
a submitted-only version: any KV write to the document—including another reviewer's private
draft create/edit/delete, idempotency-key updates, replies, completion and submissions—
advances `revision` and triggers `feedback_changed`, even when submitted feedback did not
change. Pages serialize stored anchor URLs and plan-item revisions, not rebased URLs or
current item lookups, so a review revision is byte-identical across replicas. Re-read a plan
item to check whether its quote is stale. Offsets beyond the end or inside a UTF-8 character
are rejected.

Malformed or oversized responses remain errors, never false no-feedback. Callers must treat
non-JSON/error responses as errors.

<a id="plan-reviews-local-mode-only"></a>

## Plan reviews

harnx-review reviews harnx plans (`cid:plan:<agent>/<session>/<slug>`) in both modes.
`reviews_link_plan` opens the review document and returns the only link that grants access:
`<public base>plans/{plan}?token=<token>`. The token is random, stored on the review
document, and stays the same for that document's generation; when the review expires and a
new generation starts, old links stop working. It never appears in the review document's
`url`, `page_url`, API responses, feedback output or delivery messages.

- `GET /plans/{plan}` always serves the content-free SPA shell, whatever the token or session,
  so a signed-out reviewer can follow a link, sign in with GitHub and come back to the same
  URL (path and `?token=` survive `return_to`).
- Every `/api/plans/...` request runs the mode's auth layer first (OAuth: a signed-in session,
  plus Origin and `X-CSRF-Token` on writes; local: the `Host`/`Origin` guard and CSRF on
  writes), then checks the token, which the client sends in an `X-Review-Token` header. An
  unlinked plan, a document without a token and a missing or wrong token all answer the same
  404 `not_found`. A write also needs `generation` to match the document the token opened,
  else the same 404.
- Comments are attributed to the signed-in GitHub user (OAuth) or the PAT owner (local).

Plan reviews have no viewed state and no `events` stream: reload after each mutation and
offer an explicit Refresh.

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
| POST | `/api/plans/{plan}/comments` | `CreatePlanComment` | Optional `Idempotency-Key` |
| PATCH | `/api/plans/{plan}/comments/{comment_id}` | `{generation, content_version, body}` | Same as commit reviews |
| DELETE | `/api/plans/{plan}/comments/{comment_id}` | `{generation, content_version}` | |
| POST | `/api/plans/{plan}/comments/{comment_id}/replies` | `{generation, version, body}` | Optional `Idempotency-Key` |
| PUT | `/api/plans/{plan}/comments/{comment_id}/completed` | `{generation, version, completed}` | |
| POST | `/api/plans/{plan}/submit` | `{generation, expected_revision, selected: [{id, content_version}]}` | Not for ledger reviews |
| POST | `/api/plans/{plan}/submissions` | `SubmitRequest` | Only for [ledger reviews](#submissions); required `Idempotency-Key` |

Writes pass the mode's write checks and the token check above. Every
mutation answers with the review version (`{revision, review}`), the same shape as
`/api/reviews/...`; the stored `generation`, `revision` and `content_version`/`version` rules
are unchanged. As for commit reviews, POST `/comments` also returns `comment_id`, POST
`/comments/{comment_id}/replies` returns `reply_id`, and both return `replayed`. A comment on the index, a task or a note of a plan whose index can
no longer be read is refused with 404 `plan_not_found`. Submitted feedback reads
(`GET /api/plans/{plan}/feedback` and `reviews_feedback`) need only the retained review
document, so submitted feedback and stored quotes stay readable during the review's retention
window even if the plan is deleted. Only a standing approval on a ledger review makes them load the
plan, for its version.

Read view:

```json
{
  "plan_url": "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling",
  "page_url": "http://127.0.0.1:4317/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling",
  "plan_version": "v1-nats-<sha256>",
  "max_attachment_bytes": 8388608,
  "attachments_enabled": true,
  "review": {"revision": 4, "review": {"target": {"kind": "plan", "plan_url": "..."}, "generation": "...", "comments": []}},
  "items": [
    {"url": "cid:plan:.../tasks/t1", "kind": "task", "title": "Build the thing", "content": "---\nid: t1\n...\n---\nBody\n", "revision": 12}
  ],
  "attachments": [
    {"url": "cid:media:.../<sha256>", "mime_type": "text/html", "size": 4211, "referenced_by": ["cid:plan:.../tasks/t1"], "preview": "html", "eligible": true, "href": "https://files.example/plans/cid%3Aplan%3A.../<credential>/media/pantheon%2Fdaedalus/ayLHiQ/<sha256>"}
  ],
  "stale_comments": {"<comment id>": {"current_revision": 13}}
}
```

- `plan_version` identifies the plan text in this response. Compare it only for equality. It
  covers the title, summary and body of the plan and its tasks, task dependencies and their
  order, note summaries and bodies, and which tasks and notes exist. Status, tags, author,
  assignee, executor, branch, issue links (`github_owner_repo`, `github_issue`,
  `external_task_url`) and timestamps don't change it, and neither does front matter the
  server doesn't know, although `content` shows them all. It starts with `v1-nats-` for a
  NATS plan and `v1-file-` for a [file plan](#file-plans). A file plan's files, and any NATS
  record that can't be parsed, are covered as a whole, so every edit to them changes it.
  Attachments are covered only through links in covered text: a link found only in excluded
  front matter isn't covered. File plan servers that share a store but allow different
  directories (the working directory and `--plan-dir`) can report different versions of one
  plan, because notes outside them are skipped.
- `items` lists the index first, then tasks, then notes. `content` is the stored record (front
  matter plus Markdown body); comment line numbers are 1-based over it. Render the body with
  the front matter stripped.
- `attachments[].preview` is `html` (opened in a new tab at `href`), `image` (`<img src=href>`,
  JPEG/PNG/GIF/WebP only, no SVG) or `none` (metadata only). `eligible` says whether the
  attachment listener serves the bytes; otherwise `reason` is `missing` (object gone), `unavailable` (the attachments store
  couldn't be read; retry later), `too_large` (over `max_attachment_bytes`, 8 MiB) or
  `no_preview`. `mime_type` and `size` are `null` when the object is missing or unavailable.
- `href` is set only for eligible attachments when attachments are enabled; use it as given.
  `attachments_enabled` is false only in OAuth mode without `--attachment-base`; show
  "Attachments aren't configured on this review server" instead of a preview then.
- `stale_comments` names comments whose item revision differs from the current one
  (`current_revision` is the new revision) or whose item or attachment is no longer in the plan
  (`current_revision: null`). Their stored quote stays as written; show it with an "item
  changed since comment" flag and never re-anchor.

### File plans

With the file store, a plan is a list of local files and its URL is `cid:plan:files/<hash>/<slug>`.
The hash covers the canonical paths, in order. The `plans` bucket holds one record per plan:

```typescript
type FilePlanRecord = {
  v: 1;
  slug: string;
  paths: string[]; // canonical, the index first, then the notes
  renewed_at?: string; // when the record was last written; absent in older records
};
```

Items are read from these paths on every request, and an item's `revision` is derived from its
content. A server treats a path outside its own allowed directories as a missing file, whoever
linked it. The record expires with review retention. Loading the plan, or using `reviews_feedback`,
`reviews_reply` or `reviews_resolve` on its review, rewrites the record when `renewed_at` is absent
or further from now, in either direction, than a day or a quarter of the retention, whichever is
shorter. Linking the files again always rewrites it. File plans have no attachments.

### Attachment origin

Attachments are never served by the review listener. A second listener with its own origin
serves them, so a mockup's scripts can't reach the review cookie, CSRF token or API:

- local mode binds the review IP on another random port and answers only to that exact `Host`
  (anything else gets 403 `host_rejected`);
- OAuth mode binds `--attachment-addr` (`HARNX_REVIEW_ATTACHMENT_ADDR`, default
  `127.0.0.1:8087`) for `--attachment-base` (`HARNX_REVIEW_ATTACHMENT_BASE`). The base must use
  a host other than the public base's (another port isn't enough: cookies ignore ports) and
  HTTPS unless loopback; it may have a path prefix. Without `--attachment-base` the server
  starts with the warning `plan attachments are disabled: set --attachment-base to a host other
  than the public base` and binds no attachment listener.

URLs are `<attachment base>plans/{plan}/<credential>/media/<agent>/<session>/<sha256>`, where
`<credential>` is `base64url(sha256("harnx-review-attachments:" + token))`: one value per review
generation that never reveals the token. The credential is a path prefix, so an HTML attachment
can load a sibling attachment from the same agent session with a relative URL (`./<sha256>`).
Anyone holding one attachment URL can fetch every attachment the plan references, without
GitHub sign-in, until the review generation expires; it grants nothing else. The holder can be
the attachment itself: an HTML attachment's scripts can read their own URL and send it
anywhere, so opening agent-written HTML hands that plan's attachments to whatever the HTML
talks to. It still can't reach the review API, the cookie or other plans. There's no revoke
command: purging the review document from `harnx_review_documents` (or letting it expire) ends
the generation, and the next link mints a new token and credential.

Only `GET` and `HEAD` are served (other methods 405; unknown paths 404). `healthz` under
the attachment base path answers `200 ok` for load balancer health checks; it reads nothing
from NATS. In order: an unlinked
plan, wrong or stale credential, malformed or non-media CID, a CID the current plan doesn't
reference, a missing object and a plan that no longer exists all answer the same 404
`not_found`. When NATS can't answer, the status is 503 and the code names the store that failed:
`review_unavailable` for the review KV, `plan_store_unavailable` (bucket unreachable) or
`plan_store_error` (read failed) for the plan bucket, whose lookup proves the CID is
referenced, and `attachment_unavailable` for the attachment object store or a failed byte read. An object over
`max_attachment_bytes` 413; a type without a preview 415. HTML gets `Content-Security-Policy:
sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'` (scripts run in an
opaque origin, without `localStorage` or cookies); raster images get `default-src 'none';
img-src 'self'; style-src 'unsafe-inline'; sandbox`. Every response carries `Referrer-Policy:
no-referrer`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY` and `Cache-Control:
private, no-store`, and never `Set-Cookie` or CORS headers. With attachments enabled, the plan
page's CSP adds exactly the attachment origin to `img-src`.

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

Errors use the usual body (`{"error": "<code>", "message": "..."}`). Besides the codes above:
404 `not_found` (plan not linked, or a missing or wrong token; one answer for all three so a
caller can't tell which), 404 `plan_not_found` (linked, token valid, but gone from the
store), 503 `plan_store_unavailable` (plans KV missing; diff review keeps working) and 503
`plan_store_error`. A missing attachments object store or a failed or timed-out attachment
lookup doesn't fail the plan: those attachments are listed with `reason: "unavailable"` and
the attachment listener answers 503 `attachment_unavailable` for them, as it does when the
bytes themselves can't be read.

## Limits and retention

Defaults: 512 KiB serialized review, 300 comments, 100 replies per comment, 300 ready
reviewers, 16 KiB comment/reply text and 16 KiB derived quote. On ledger reviews, an agent's
reply counts only replies agents can see, while a person's counts all replies, so a thread can
hold at most 200. Reaching the reply limit returns 413 `resource_limit` (`comment already has 100
or more replies`). A request body can be 128 KiB, and 256 KiB for `/submissions`. Updates leave 128
bytes of a record's limit free, because NATS counts message headers towards it. Viewed records are capped at 128 KiB/2,000 file entries. Each history-one
bucket has a 128 MiB capacity. Record/count limits reject the mutation without applying it; remove
feedback or clear viewed entries before retrying. Shared NATS failures return 503
`review_unavailable`; write outcome may be unknown, so refetch before retrying. Retry `/submissions`
with the same `Idempotency-Key` to recover a submission that may have been saved.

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
diff reads, comment creation (which needs the quoted code), after authorization. The server waits up to 3 seconds before answering; the clone or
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
`ReviewPolicy` for tests. The browser state routes keep no submission journal, sequence, cursor or consumption file;
agents reach the same documents through the natively registered `reviews` toolset, and
submit delivery prompts the linked session (see the deployment guide's
[Agent tools](../../../docs/deployment/review.md#agent-tools-reviews-toolset)). With the file store
there is no delivery; see [Standalone sessions](#standalone-sessions).

## Upgrade from mixed-source committed keys

Before `local_commit`, a committed row could contain local or pushed feedback, including
empty approvals without an anchor. Even a currently published SHA doesn't identify the
source of those submissions. New pushed keys use `r.<id>.pushed.<digest>`; service does
not read or migrate old `r.<id>.<commit-digest>` rows. Reopen the comparison and submit
in the intended source. Old generations and their viewed state cannot attach to the new
document. WORKTREE keys and generations are unchanged. Legacy rows are left to normal
retention, not deleted at startup. Stop old replicas before enabling agent traffic;
a mixed-version fleet still includes servers that can return the old rows.

## Offline fixtures

`tests/it/nats_reviews/fixture.rs::ReviewFixture` reuses the OAuth/GitHub mock in
`nats_auth::fixture::AuthFixture`, a real pinned NATS broker and authenticated Git smart
HTTP fixture. It runs two HTTP replicas with separate cache roots and NATS connections,
two user-7 device sessions and user 8. `ReviewFixture::agent()` starts a linked agent session
(`tests/support/review_agent.rs`) that calls the `reviews` tools against its own NATS
connection. `Replica` exposes HTTP URL, router, service, store and JetStream context for
explicit consumer/ack-floor barriers and fault injection. Tests assert final browser and
agent projections, not only write acks.
The fixture is suitable for extending packaged browser smoke; actual Pierre/Chromium UI
and proxy/mTLS deployment tests belong to frontend/client packaging work.
