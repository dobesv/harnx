# harnx-review for Claude Code, Codex and other harnesses

Status: draft for approval, 2026-12-24. Not committed (`docs/superpowers/` is excluded).

## Intent

The review UI and workflow in `harnx-review` are good and worth using from coding agents
that don't run on harnx. Today the service needs a NATS broker for its state, serves its
agent tools only over the harnx tool protocol, and delivers submitted feedback by writing
into a harnx session log. This project puts those harnx-specific parts behind interfaces
and adds a second implementation that needs no broker and no harnx session, so the same
binary and the same web UI work from Claude Code and Codex, and later from other harnesses.

The workflow stays the one used with harnx agents: the agent pushes a branch, links a
review, the human comments in the browser and submits, the agent receives the feedback,
replies and resolves.

## Goals

- Run `harnx-review` from Claude Code and Codex with no NATS broker and no harnx worker.
- Same web UI (`review-web`), same five tools (`link`, `link_plan`, `feedback`, `reply`,
  `resolve`), same review semantics (generations, revisions, submit, idempotency).
- Submitted feedback reaches the session that is waiting for it without any harness push
  feature.
- Plan review of plans held in local files.
- No behavior change for harnx deployments (local mode on NATS, hosted OAuth mode).

## Non-goals (first pass)

- Reviewing unpushed commits or uncommitted changes from these harnesses. Wanted later; see
  [Later](#later).
- Hosted or multi-user use without NATS. The file store is single-user, local mode only.
- Sharing review state between a file-store instance and a NATS deployment.
- A CLI front end for harnesses without MCP (Pi). The design keeps it cheap to add.
- Keeping the server alive after the agent session ends. The user accepted that the review
  page stops when the session does.

## Anti-goals

- A second copy of the review rules (threads, submit, validation, idempotency) for the file
  store. One implementation, two stores.
- A regression or a new required setting for existing harnx users.
- Anything that needs a harness-specific push feature (Claude Code channels, MCP events) to
  work at all.

## Constraints found in the code

- `ReviewBucket` (`src/reviews/storage.rs`) is the narrow wrapper most review state goes
  through: `entry`, `decode`, `write`, `write_before`, `delete`. NATS types still leak past
  it: `kv::Entry` and `kv::Operation::Put` filters in `reviews/store.rs`, `viewed.rs` and
  `registrations.rs`; `Registrations` calls `kv.put` and lists keys by JetStream subject;
  `events/watch.rs` builds a push consumer on the KV stream for live page invalidation.
- `ReviewStore`, `ReviewTools`, `Delivery` and `Runtime` hold an `async_nats::Client` or a
  JetStream context directly.
- Tool calls require the session identity a harnx worker attests
  (`tools/caller.rs`); `Toolset::invoke` without context is refused. `link` also reads the
  session's route and creation time from harnx session storage (`tools.rs`: `route`,
  `incarnation`).
- Delivery already has a seam: the `Outbox` trait (`delivery/outbox.rs`). Plan content
  already has one: the `PlanSource` trait (`plan_source.rs`), with `NatsPlanSource` behind it.
- Plan identity is a harnx `cid:plan:<agent>/<session>/<slug>` URL throughout: the review
  target, page URLs, the HTTP routes and the web UI. Plans have an index, tasks, notes and
  attachments.
- Every commit review is keyed by a GitHub repository id and needs a GitHub token
  (`HARNX_REVIEW_GITHUB_TOKEN_FILE` in local mode).
- "No application batch history, submission sequence, journal, cursor or consumption state
  is stored. Readiness is current state" (crate README). A waiter therefore needs its own
  notion of "new".
- The OAuth mode's buckets (`harnx_review_oauth_flows`, `harnx_review_browser_sessions`) are
  hosted-only and stay on NATS.
- The workspace already depends on `rmcp` 3.x (`harnx-mcp-server`). Issue #1488 records
  Claude Code rejecting harnx MCP stdio responses built with rmcp 3.1.2 (`resultType`).
  Check whether that still applies before building on it.
- Claude Code runs a stdio MCP server for the life of the session and outside the Bash
  sandbox. Background shell commands run inside the sandbox when one is on: private network
  on Linux, and reads limited to allowed directories.

## Approaches

1. **One binary, a key-value interface under the review logic (chosen).** The review rules
   stay shared and talk to a small store interface. NATS implements it for harnx; a
   directory of files implements it elsewhere. Tool logic is separated from the harnx tool
   protocol so an MCP stdio mode can serve it. Cost: about six files that use NATS types
   directly are reworked, with regression risk on the harnx path; the file store must
   reproduce revision, expiry and delete behavior.
2. **Interface at the review-store level.** "Save comment", "submit" and so on become the
   interface, with a file-backed implementation of each. Leaves today's NATS code nearly
   untouched, but the concurrency and validation rules are written twice and drift.
   Rejected for that reason.
3. **No MCP; a CLI and a skill.** The agent starts `harnx-review serve` as a background
   command and calls subcommands. Works in any harness with a shell, but on Linux Claude
   Code's sandbox gives each command a private network, so the browser can't reach a
   server started that way, and every call is a shell permission decision. Kept as a
   possible later front end for harnesses without MCP, not as the main path.

The user picked approach 1.

## Decisions made by the user

- Approach 1.
- The server only needs to live while the agent session is open.
- Delivery by long polling: a command the agent runs in the background that returns when
  feedback is submitted, taught by a skill, in the style of `agent-gh pr wait-stable`.
- State in a filesystem store.
- Plans are one or more local files per plan, given as a list of paths.
- Pushed-to-GitHub review only for now; local and uncommitted review is likely wanted later.

## Design

Everything below this line that isn't in the list above is my proposal.

### 1. Store interface

A crate-internal trait, one instance per bucket, replacing `kv::Store` inside
`ReviewBucket`:

```rust
/// A key's current record. `value` is `None` for a delete marker, whose `revision` is what
/// a recreate must pass (NATS keeps one; the file store never returns markers).
struct Entry { revision: u64, value: Option<Bytes> }

#[async_trait]
trait KvBucket: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable>;
    /// Writes only if the key's revision is `expected` (0 = never written). `not_after` is
    /// rechecked before every resend. Returns the new revision.
    async fn update(&self, key: &str, value: Bytes, expected: u64,
        not_after: Option<DateTime<Utc>>) -> Result<u64, UpdateError>; // Conflict | Expired | Unavailable
    /// Unconditional write (registrations).
    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable>;
    /// Deletes only at `expected`: Deleted, or Conflict when a newer live value exists.
    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable>;
    /// Keys under a prefix; may include keys whose entry is a marker.
    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable>;
    /// Change notifications for one key. Carries no values.
    async fn watch(&self, key: &str, permit: Arc<OwnedSemaphorePermit>)
        -> Result<Box<dyn KeyWatch>, Unavailable>;
}
```

- The NATS implementation keeps today's behavior exactly: leader reads, the checked CAS
  with its deadline check, the header-only push consumer for `watch`, the bucket policy
  check at open. Delete markers stay visible as `Entry { value: None }` because
  `open_document` and viewed state recreate a deleted key by passing the marker's
  revision; hiding markers would change that write.
- `ReviewStore`, `Registrations`, viewed state and `ReviewEvents` take
  `Arc<dyn KvBucket>` (through `ReviewBucket`) and drop their `async_nats` fields. The
  stream-limit semaphore stays in `ReviewEvents`.
- A `Stores` factory opens buckets by name: `documents`, `viewed`, `registrations`. Hosted
  auth storage is not part of this interface.

The first pull request is this refactor alone, with NATS behind it and no behavior change.

### 2. File store

- Layout: `<store dir>/<bucket>/<encoded key>.json`, each file
  `{ "revision": n, "written_at": ..., "value": ... }`.
- Writes take an exclusive `flock` on a per-bucket lock file, compare the revision, write
  a temp file and rename it into place. Revisions come from a per-bucket counter kept under
  the same lock, so they never repeat after a delete and recreate (NATS revisions behave
  that way and the review rules may rely on it).
- Garbage collection has to replace two things NATS does for free: the bucket's maximum
  age, which is the only thing that removes viewed state and session links today, and the
  bucket's size cap.
  - Review documents: the existing hourly maintenance task in `main.rs` already calls
    `ReviewStore::sweep`, which deletes documents not updated within the retention period
    (30 days by default). It runs through the store interface, so it works unchanged. Its
    first tick is at startup, which matters because a session-scoped server may never run
    for an hour.
  - Every other record (viewed state, session links, the file-plan path lists): a record
    not written within the bucket's retention reads as absent, and the same maintenance
    task deletes such files, under the bucket lock, rechecking the age after taking it.
  - Leftovers from a killed writer: temp files older than a few minutes are removed by the
    sweep. Lock files and the revision counter are permanent and tiny.
  - `wait` never sweeps; only a server does.
  - No total size cap in the first pass. Records keep the NATS per-record limits (512 KiB
    per review, 128 KiB viewed, 4 KiB per link), so growth is bounded by how many reviews
    are opened in 30 days. Cloned repositories are the large thing on disk and already
    have their own quota and idle eviction in the cache.
- `watch` polls the file's revision (default every 500 ms). Polling is my call over a
  file-notification dependency: it is simple, works on any filesystem, and there are only
  a handful of watchers.
- Session links are written with an unconditional `put` that today relies on the NATS
  bucket's maximum value size. The file store pull request adds the record size check to
  that write (a `ReviewBucket::put`), so an oversized row is refused rather than stored
  and then dropped as unreadable.
- Several processes may share one store directory (two agent sessions on one machine).
- Default directory `<user data dir>/harnx-review/store`, created `0700`; override with
  `--store-dir` / `HARNX_REVIEW_STORE_DIR`. It must be configurable because the `wait`
  command runs inside the harness sandbox and has to read it.
- Selected with `--store files` (`HARNX_REVIEW_STORE`). The default stays `nats`. `files`
  is rejected with `--auth-config`. `--store files` without `--mcp-stdio` is valid: the
  HTTP service alone, with no NATS connection and no tools. `--mcp-stdio` requires
  `--store files`, so `Route::Wait` rows never land in a shared NATS bucket where harnx
  delivery or an older binary would read them. `Runtime`, `ToolDeps` and `main` therefore
  have to start without a NATS client in this mode.
- Readers never take the lock: a rename is atomic, so a reader sees the old or the new
  record. `wait` is strictly read-only and runs no sweep.
- The default directory may be hidden by a harness sandbox (Claude Code's can deny most of
  the home directory). The example's documentation says so and shows how to point
  `--store-dir` at a directory the sandbox can read.

Before any file-store code, the second pull request tightens three contract tests in
`tests/it/kv_contract.rs` that the first pull request's last review found too loose or too
strict (they all pass on NATS today):

- `watch_reports_each_change_to_its_key_only` asserts no second notification within 300 ms
  of one change, but the `KeyWatch` docs allow a change to be reported more than once.
  Assert silence after the write to the *other* key instead, then expect a notification
  after the write to the watched key.
- `cancelled_wait_does_not_lose_a_change` cancels a wait before any change exists. Add the
  in-flight case: write, poll `changed()` once and drop it, and require the next call to
  resolve if that poll didn't.
- `watch_reports_update_and_delete`: open a second watch after the update and wait on that
  one for the delete, so a repeated update notification can't stand in for it.

The file store is held to the same contract in two ways: every shared function in
`tests/it/kv_contract.rs` runs against it, and a set of local-mode HTTP tests runs the
review lifecycle on it (comment, submit, viewed state, events, expiry, two instances on one
directory). Revised 2026-12-24 while planning: the `tests/it/nats_reviews` suite can't run
on the file store, because its fixture is two OAuth replicas with an agent on the NATS tool
protocol, and the file store has neither OAuth nor, before the third pull request, tools.

### 3. File-backed plans

- A `FilePlanSource` implementing `PlanSource`.
- `link_plan` gains `paths: [string]` (absolute, or relative to the server's working
  directory) as an alternative to `plan_url`. The second pull request builds the source and
  its registration function; the tool argument is wired in the third, because the tools
  aren't served with the file store until the MCP mode exists. `paths` is accepted only
  with the file store, so a hosted harnx deployment never reads server files for an agent. The first path is the plan's index; the rest
  appear as its notes, in order, with note ids derived from their file names (made unique
  when two collide). File plans have no attachments in this project: the UI and
  `plan_source/links.rs` recognize only `cid:media:` links, and rewriting relative image
  links would shift the lines comments are anchored to. Relative images are left for
  later.
- To keep the review target, routes and web UI unchanged, the server gives each file plan a
  synthetic plan URL of the existing shape: `cid:plan:files/<hash of the canonical path
  list>/<slug of the index file name>`, built to pass `CidUrl` validation
  (`harnx-core/src/cid_url.rs`: the session segment at least 6 characters of
  `[A-Za-z0-9_-]`, the slug `[a-z0-9-]`). The path list is stored in a `plans` bucket
  under that URL, so any instance sharing the store can reopen it. This is my call; the
  alternative is a new `ReviewTarget` variant, which touches the web UI and every route.
- Carried from the second pull request's final review, for the third (where file plans
  first become reachable): call the registration on every `link_plan` and renew the plan
  record when its review document is written, so an active plan review doesn't lose its
  plan at retention; read each file once at registration with the same limits, so a
  binary, oversized or unreadable file fails the link naming its path; log the item that
  failed to read; stop loading once the total passes the response limit; document the
  limits (1 to 64 files, each at most `--max-file-bytes`, UTF-8, no attachments).
- Content is read at request time. A comment whose file changed since it was made is marked
  the way changed harnx plan items are today.
- Only paths that were linked through `link_plan` can be read; the HTTP API never accepts a
  path.

### 4. Tool front ends

- Split `ReviewTools` into the tool logic, which takes a `Caller`, and the harnx `Toolset`
  face, which stays as is.
- What `link` needs from the host (the session's route and incarnation) moves behind a
  small `SessionHost` trait. The harnx implementation is today's code. The standalone
  implementation returns a fixed caller: an id derived from the client name and the server's working
  directory, so a restarted or reconnected MCP server keeps its links and `reply` and
  `resolve` keep working on feedback already received (two sessions in one directory share
  the identity, which is harmless for one user), an agent name taken from the MCP client's name (`claude-code`, `codex`), and a new
  `Route::Wait` meaning "nothing to wake".
- Reply and resolve keep requiring a registration row, written by `link` as today, so their
  rules are unchanged. Replies are authored as `<client name>.<process id>` through the
  existing `principal` function, generalized from the `harnx.` prefix.
- `--mcp-stdio` serves the tools over MCP on stdin/stdout using `rmcp`, with the HTTP
  listeners in the same process, supervised by the existing `serve_with_http`. Logs go to
  stderr only. The process exits when stdin closes.
- Tool results in this mode include the cursor described below and the exact `wait` command
  to run.

### 5. Delivery by waiting

- In standalone mode no `Delivery` is enabled; nothing is pushed.
- New subcommand: `harnx-review wait --store-dir <dir> <review> [--since <cursor>]
  [--timeout <seconds>]`. `<review>` is `owner/repo@head_sha` or a plan URL, as returned by
  `link`/`link_plan`.
- It reads the store directly, never the HTTP server, so it works inside a sandbox with no
  network. It polls the review document and exits 0 printing the submitted feedback (the
  same text harnx delivery builds, from the shared prompt code in `delivery.rs`) and a new
  cursor when the cursor differs from `--since`.
- The cursor is a digest of every reviewer's ready selection (comment ids and content
  versions, `doc.reviewers`) plus the generation. That is exactly the condition that
  triggers harnx delivery today (`ReviewStore::submit` in `reviews/mutation.rs` delivers
  only when a reviewer's selection changed), so the agent's own replies and resolves never
  wake it, and a human reply without a new submit doesn't either, as on harnx.
- The command `link` returns carries what an offline waiter can't look up: the store
  directory, the review's store key (repository id and head) and the server's URL base.
  `link` returns the current cursor, so a waiter started right after linking sees only
  later submits. Without `--since`, any existing submitted feedback is returned at once.
- On timeout (default long, for example 6 hours; harnesses that cap background commands can
  pass less) it exits with a distinct code and a line telling the agent to run it again
  with the same cursor.
- Whichever session runs `wait` gets the feedback. No session id is needed. Two sessions
  waiting on one review both get it, as two linked harnx sessions do today.

### 6. Example integration, in this repository

The user decided the harness-side pieces live in this repository, next to the binary they
drive, as examples to copy. Not a published plugin.

- `crates/harnx-review/integrations/claude-code/`: an example skill and the MCP server
  entry (`harnx-review --mcp-stdio --store files`). The skill says: after pushing, call
  `link`, give the user the URL, start `wait` in the background, end the turn; when it
  returns, act on the feedback, `reply` and `resolve`, and wait again with the new cursor.
- `crates/harnx-review/integrations/codex/`: the `[mcp_servers.harnx-review]` config
  snippet and the same instructions as an `AGENTS.md` section.
- The directory name is my call. A test loads the example MCP config and checks that its
  arguments parse with the binary's own argument parser, so the examples can't drift from
  the flags.
- Optional later: a Stop hook that checks for unseen submitted feedback as a safety net.

### Pull requests, one at a time

1. Store interface with NATS behind it. No behavior change.
2. File store and file-backed plans, with the shared test fixture.
3. MCP stdio mode, `SessionHost`, and `wait`. Starts by checking the #1488 `rmcp` problem
   against current Claude Code.
4. Example skill and config for Claude Code and Codex, and user documentation.

Each needs a changeset and updates to `crates/harnx-review/README.md`,
`docs/deployment/review.md` and `docs/state-api.md` where contracts change.

## Later

- Local and uncommitted review: `configured-local` mode and `ReviewTarget::Worktree` exist;
  what's missing is linking them from a tool, delivering their feedback, and a repository
  identity that doesn't need GitHub.
- A CLI front end for harnesses without MCP.
- A harness push path (Claude Code channels) as another `Outbox`, if it becomes generally
  available.

## Left to the builder

- Exact trait names and error types; whether `ReviewBucket` survives as a wrapper.
- File name encoding for keys; lock file layout; sweep cadence.
- The poll interval for `watch` and `wait`, and whether `wait` backs off.
- How `wait` shares prompt-building code with `delivery.rs` without pulling NATS into the
  subcommand.
- Windows locking (the cache already has cross-process locks to follow).

## GitHub token

Decided by the user: unchanged. The token comes from `HARNX_REVIEW_GITHUB_TOKEN_FILE`, as in
local mode today, with no `gh auth token` fallback. The example MCP config sets the
variable.
