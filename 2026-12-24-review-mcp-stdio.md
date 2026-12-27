# harnx-review MCP stdio mode and `wait` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `harnx-review --mcp-stdio --store files` serves the five review tools to an MCP client such as Claude Code or Codex, and `harnx-review wait` returns submitted feedback to whichever agent session runs it.

**Architecture:** The review tools stop reading harnx session storage directly: what they need from the host (who is calling, how to wake them, which session incarnation) moves behind a `SessionHost` trait with today's code as the harnx implementation. A standalone implementation gives one fixed caller per client and working directory and a route that wakes nothing. The existing `McpToolsetAdapter` serves the toolset over stdio in the same process as the HTTP listeners. Delivery is a separate `wait` subcommand that reads the store directory, never the server, and compares a digest of the reviewers' submitted selections with the one the agent last saw.

**Tech Stack:** Rust, `rmcp` 3.12 (already in the workspace), `harnx-toolset-server::McpToolsetAdapter`, `clap`, the file store from the second pull request.

**Spec:** `docs/superpowers/specs/2026-12-24-review-other-harnesses-design.md`, sections 3 (carried items), 4 and 5. Published copy: `refs/plans/dobesv/review-file-store`.

This is pull request 3 of 4. Pull request 4 adds the example skill and config for Claude Code and Codex.

## Global Constraints

- All work is in `crates/harnx-review` unless a task says otherwise. Branch `dobesv/review-mcp-stdio`.
- No behavior change on the NATS path: local mode on NATS and OAuth mode keep their tool names, descriptions, schemas, results, errors and delivery. Existing tests pass unchanged except where a task says to change one.
- `--mcp-stdio` requires `--store files`. A `Route::Wait` row is never written to a NATS bucket.
- In `--mcp-stdio` mode nothing but MCP messages is written to stdout. Logs go to stderr.
- `wait` never writes to the store directory, never creates it, never sweeps, and opens no network connection.
- No harness push feature is used or required.
- A plan file path is read only if `link_plan` registered it. The HTTP API never accepts a path.
- The GitHub token still comes only from `HARNX_REVIEW_GITHUB_TOKEN_FILE`.
- Errors and comments name no issue numbers. No `qual:allow` markers without the controller's ruling. `cargo xtask quality` must report 0 added or made worse.
- Use `cargo nextest run`, never `cargo test`. Run `cargo build --workspace --bins` before nextest.
- Commits use Conventional Commits and carry no AI attribution lines.
- Never commit anything under `docs/superpowers/` or `.superpowers/`.

## Decisions this plan makes (the spec left them open)

- **Tool names over MCP are `reviews_link`, `reviews_link_plan`, `reviews_feedback`, `reviews_reply`, `reviews_resolve`.** harnx agents already see those names (toolset `reviews` plus tool name), and the feedback text says "Answer a comment with reviews_reply". Advertising the same names over MCP keeps one feedback text for both hosts.
- **`wait` takes explicit flags, not a `<review>` argument:** `--repo-id` with `--head-sha`, or `--plan-url`. `link` returns the full command, so nobody types it.
- **`wait` fires when the cursor differs from `--since`.** Without `--since` it fires as soon as any reviewer has a submitted selection. This matches the condition for harnx delivery (a reviewer's selection changed).
- **Standalone identity:** storage key = hex SHA-256 of the client name and the server's canonical working directory; session id = the process id; agent = the MCP client's name; session creation time = the Unix epoch, so a restarted server keeps its links.
- **A file plan's record is renewed** when the plan is linked again, viewed in the browser, or answered through a tool, at most once a day.
- **Timeout exit code is 3**, because `clap` uses 2 for usage errors.

## Review Focus

1. **Anything on stdout in MCP mode breaks the client.** A stray `println!` or a library banner corrupts the protocol. Expected: every stdout line is a JSON-RPC message. Test in Task 5.
2. **`wait` pointed at a directory it can't read or that doesn't exist** (a sandbox hiding the default store directory). Expected: exit 1 with a message naming `--store-dir`, nothing created, no hang. Test in Task 3.
3. **The server restarts on a new port mid-review.** Expected: the same client in the same directory keeps its links, so `reviews_reply` works without linking again, and a `wait` started before the restart still returns the feedback. Test in Task 4.
4. **The agent's own replies and resolves, and a human reply without a new submit, must not wake `wait`.** Expected: the cursor is unchanged. Test in Task 3.
5. **A store directory or binary path with spaces or quotes.** Expected: the returned `wait_command` runs as given in a POSIX shell, and `wait_args` carries the same arguments unquoted. Test in Task 3.

---

### Task 1: `SessionHost` seam and `Route::Wait`

A refactor with no behavior change. Existing tool and delivery tests are the proof.

**Files:**
- Create: `src/tools/host.rs`
- Modify: `src/tools.rs`, `src/tools/caller.rs`, `src/tools/dispatch.rs`, `src/tools/threads.rs`, `src/reviews/registrations.rs`, `src/delivery.rs`, `src/delivery/plan.rs`

**Interfaces:**
- Produces:

```rust
// src/tools/host.rs
/// What the review tools need from whatever hosts the calling agent session.
#[async_trait]
pub(crate) trait SessionHost: Send + Sync {
    /// The session a call acts for.
    fn caller(&self, context: &ToolInvocationContext) -> Result<Caller, ToolInvokeError>;
    /// The cluster and route a registration row records for `caller`.
    async fn route(&self, caller: &Caller) -> crate::error::Result<(String, Route)>;
    /// When the session stored under `storage_key` was created, or `None` if it is gone.
    async fn incarnation(&self, storage_key: &str)
        -> crate::error::Result<Option<DateTime<Utc>>>;
    /// The machine author name of `caller`'s replies.
    fn principal(&self, caller: &Caller) -> String;
}

/// harnx sessions: the caller the worker attests, routes from worker leases.
pub(crate) struct HarnxHost { /* js, session_cluster */ }
impl HarnxHost {
    pub(crate) fn new(js: async_nats::jetstream::Context, session_cluster: Option<String>) -> Self;
}
```

```rust
// src/reviews/registrations.rs, added to `Route`; serializes as {"kind":"wait"}
/// Nothing to wake: the session polls for feedback (`harnx-review wait`).
Wait,
```

```rust
// src/delivery.rs
/// The text a linked session gets for `committed`, with URLs on `url_base`. `None` for a
/// target that is never delivered or a commit review without a repository.
pub(crate) async fn feedback_text(
    committed: &ReviewVersion,
    url_base: &url::Url,
    plans: Option<&dyn PlanSource>,
) -> Option<String>;
```

- [ ] **Step 1: Write the failing tests.**
  - `registrations.rs`: `wait_route_round_trips` asserts `serde_json::to_value(Route::Wait) == json!({"kind":"wait"})` and that it parses back.
  - `delivery.rs` tests (with the existing test outbox): `a_waiting_session_is_not_prompted` links one row with `Route::Wait` and one with `Route::Local`, delivers, and asserts the outbox received exactly one prompt, for the local row.
  - `delivery.rs` tests: `feedback_text_matches_the_delivered_prompt` asserts `feedback_text` returns the same string the outbox received for a commit review and for a plan review.
- [ ] **Step 2: Run them.** `cargo nextest run -p harnx-review -E 'test(wait_route) or test(waiting_session) or test(feedback_text)'`. Expected: fail to compile (`Route::Wait`, `feedback_text` missing).
- [ ] **Step 3: Implement.**
  - Move `route`, `incarnation`, the `caller` function and `principal` behind `HarnxHost` with their bodies unchanged. `ReviewTools` holds `host: Arc<dyn SessionHost>` in place of `js` and `session_cluster`; `dispatch.rs` calls `self.host.caller(..)`; `threads.rs` calls `self.host.principal(..)` and `self.host.incarnation(..)`.
  - `Delivery::send` skips rows whose route is `Route::Wait` before building a `DeliveryTarget`.
  - `deliver_commit` and `deliver_plan` build their text through `feedback_text`.
- [ ] **Step 4: Run the crate's tests.** `cargo build --workspace --bins && cargo nextest run -p harnx-review`. Expected: all pass, including the existing `local_mode::tools` and `local_mode::delivery` suites unchanged.
- [ ] **Step 5: Commit.** `refactor(review): put the calling session behind a host interface`

---

### Task 2: File plan registration checks and renewal

The items carried from the second pull request's final review.

**Files:**
- Modify: `src/plan_source.rs`, `src/plan_source/files.rs`, `src/plan_source/files/disk.rs`
- Test: unit tests in `src/plan_source/files.rs`; `tests/it/local_mode/file_plans.rs`

**Interfaces:**
- Produces:

```rust
// src/plan_source.rs, added to PlanSourceError
/// A plan file that can't be part of a plan. `path` is as the caller gave it.
#[error("plan file {path}: {reason}")]
InvalidFile { path: String, reason: String },
```

`Error::message` is `&'static str`, so `From<PlanSourceError> for Error` maps `InvalidFile` to `Error::invalid("a plan file can't be read as plan text")`; Task 4 gives the tool caller the full text.

```rust
// src/plan_source/files.rs
impl FilePlans {
    /// Rewrites the plan's record when it was last written more than a day ago, so a plan
    /// that is still being reviewed outlives retention. Failures are logged, never returned.
    pub async fn renew(&self, plan: &PlanUrl);
}
```

The record gains `renewed_at: Option<DateTime<Utc>>` (`#[serde(default)]`, omitted when `None`), set by `register` and `renew`.

- [ ] **Step 1: Write the failing tests** (unit, with a temp directory and a `FileBucket`):
  - `registration_names_a_file_that_is_too_large`: a file of `max_file_bytes + 1` bytes; `register` returns `InvalidFile` whose `path` is the path as given and whose `reason` contains both byte counts.
  - `registration_names_a_file_that_is_not_utf8`: bytes `[0xff, 0xfe]`; `InvalidFile` with reason containing `UTF-8`.
  - `registration_tells_an_unreadable_file_from_a_missing_one` (`#[cfg(unix)]`, skipped when running as root): mode `0o000` gives `InvalidFile` with the OS error text; a missing path still gives the existing not-found error.
  - `a_failed_registration_stores_nothing`: after each failure above the bucket has no keys.
  - `renew_rewrites_only_a_record_older_than_a_day`: register, read the entry's revision, `renew` (revision unchanged), rewrite the record with `renewed_at` two days ago, `renew` (revision higher and `renewed_at` within a minute of now).
  - `renew_ignores_an_unknown_plan`: no panic, no record created.
  - `a_plan_load_stops_at_the_response_limit`: with a small limit injected for the test, a plan whose notes total more than the limit returns `PlanSourceError::TooLarge` without reading the remaining files.
  - In `tests/it/local_mode/file_plans.rs`: `viewing_a_plan_renews_its_record`: register, age the record on disk, `GET` the plan view, and the record's `renewed_at` is fresh.
- [ ] **Step 2: Run them.** `cargo nextest run -p harnx-review -E 'test(registration_) or test(renew_) or test(response_limit) or test(viewing_a_plan)'`. Expected: fail.
- [ ] **Step 3: Implement.**
  - `register` reads every file once with `PlanFile::read(max_file_bytes)` before writing the record, mapping too large, not UTF-8 and I/O errors to `InvalidFile`. A missing file keeps its current error.
  - `renew` as specified. `FilePlanSource::load` calls it after a successful load.
  - `FilePlanSource::load` logs `harnx-review plan file <item url> (<path>) failed: <error>` to stderr before returning a read error, and returns `TooLarge` once the items read so far exceed `policy::HTTP_RESPONSE_BYTES` (a field on `FilePlans`, so the test can lower it).
- [ ] **Step 4: Run the crate's tests.** Expected: all pass.
- [ ] **Step 5: Commit.** `fix(review): check plan files when they are linked and keep active plans registered`

---

### Task 3: Cursor, read-only store and the `wait` subcommand

**Files:**
- Create: `src/reviews/cursor.rs`, `src/wait.rs`, `src/wait/command.rs`, `tests/it/local_mode/wait.rs`
- Modify: `src/reviews.rs`, `src/reviews/bucket/files.rs`, `src/lib.rs`, `src/main.rs`, `tests/it/local_mode.rs`, `tests/it/local_mode/process.rs`

**Interfaces:**
- Consumes: `delivery::feedback_text` (Task 1), `ReviewStore::with_buckets`, `ReviewStore::read`, `FilePlans`, `FilePlanSource`.
- Produces:

```rust
// src/reviews/cursor.rs
/// A digest of the review's generation and every reviewer's submitted selection. It changes
/// exactly when a submit changes a selection or the review is reopened as a new generation.
/// 32 lowercase hex characters.
pub fn cursor(doc: &ReviewDoc) -> String;
```

The digest is SHA-256 over length-prefixed parts, in this order: the generation; then for each entry of `doc.reviewers` in key order, the user id, the number of selected comments, and each selected comment's id and content version. The first 16 bytes, as hex.

```rust
// src/reviews/bucket/files.rs
impl FileStore {
    /// An existing store directory, for reading only. Creates nothing. Buckets opened from it
    /// take no lock, refuse every write as unavailable, and read a missing bucket directory as
    /// empty. `sweep` does nothing.
    pub fn open_read_only(root: &Path, retention: Duration) -> anyhow::Result<Arc<Self>>;
}
```

```rust
// src/wait.rs
#[derive(clap::Parser, Clone, Debug)]
#[command(name = "harnx-review wait")]
pub struct WaitArgs {
    #[arg(long)] pub store_dir: PathBuf,
    /// Base of the review URLs in the printed feedback.
    #[arg(long)] pub url_base: Url,
    #[arg(long, requires = "head_sha", conflicts_with = "plan_url")] pub repo_id: Option<u64>,
    #[arg(long, requires = "repo_id")] pub head_sha: Option<String>,
    #[arg(long)] pub plan_url: Option<String>,
    /// The cursor from `reviews_link` or the last `wait`. Without it, existing submitted
    /// feedback is returned at once.
    #[arg(long)] pub since: Option<String>,
    #[arg(long, default_value_t = 21_600)] pub timeout_seconds: u64,
    #[arg(long, default_value_t = RETENTION_SECONDS)] pub retention_seconds: u64,
    #[arg(long, default_value_t = /* the server's default */)] pub max_file_bytes: usize,
}

pub enum Outcome {
    Feedback { text: String, cursor: String },
    TimedOut,
}

pub const TIMED_OUT_EXIT: u8 = 3;

/// Polls the review every `poll` until its cursor differs from `args.since` (or, without
/// `since`, until a reviewer has a submitted selection), or the timeout passes.
pub async fn wait(args: &WaitArgs, poll: Duration) -> anyhow::Result<Outcome>;

/// What `main` prints for an outcome, and the process exit code.
pub fn report(args: &WaitArgs, exe: &Path, outcome: &Outcome) -> (String, u8);
```

```rust
// src/wait/command.rs
/// The arguments that run `wait` for `args`, starting with the program, and the same as one
/// POSIX shell command line (each argument single-quoted unless it is plain).
pub fn command_line(exe: &Path, args: &WaitArgs) -> (Vec<String>, String);
```

`command_line` leaves out `--timeout-seconds`, and leaves out `--retention-seconds` and `--max-file-bytes` when they equal the defaults.

**Behavior:**
- Exactly one of `--repo-id`/`--head-sha` and `--plan-url` is required; otherwise a usage error (exit 2).
- `wait` builds a `ReviewStore` over read-only `documents` and `viewed` buckets and, for plan reviews, a `FilePlanSource` over a read-only `plans` bucket. It reads with `ReviewStore::read`. A missing or expired review keeps it waiting.
- A store directory that doesn't exist or can't be read is an error: `can't read the review store <dir> (--store-dir): <cause>. If this command runs in a sandbox, allow it to read that directory.` Exit 1.
- On feedback, stdout is the feedback text, a blank line, `cursor: <cursor>`, then `To wait for the next submit, run:` and the command line with `--since <cursor>`. Exit 0.
- On timeout, stdout is `No new feedback after <n> seconds. Run the same command again to keep waiting.` Exit 3.
- `main` dispatches to it when the first argument is `wait`, before `Cli::parse`, with a 1 second poll.

- [ ] **Step 1: Write the failing unit tests.**
  - `cursor.rs`: `a_submit_changes_the_cursor`; `a_reply_or_resolve_does_not` (mutate `comments[..].replies`, `completed`, `version`, `updated_at`; cursor equal); `a_new_generation_changes_it`; `reviewer_order_does_not_matter` (same reviewers inserted in a different order); `an_edited_selected_comment_changes_it` (content version bumped in the selection).
  - `files.rs`: `a_read_only_store_reads_what_a_writer_wrote`; `a_read_only_store_creates_nothing` (open on a missing root fails and the root still doesn't exist; opening a bucket whose directory is missing creates no directory and `get` returns `None`); `a_read_only_bucket_refuses_writes` (`update`, `put`, `delete` return unavailable and the directory listing is unchanged).
  - `command.rs`: `the_command_line_quotes_what_a_shell_would_split` with a store directory `/tmp/it's a dir` and asserts the string contains `'/tmp/it'\''s a dir'` and the vector holds the path unquoted; `defaults_are_left_out`; `the_arguments_parse_back` (`WaitArgs::try_parse_from(vector)` equals the input apart from the timeout).
  - `wait.rs`: `one_review_must_be_named` (neither, both, and `--repo-id` without `--head-sha` fail to parse).
- [ ] **Step 2: Write the failing integration tests** in `tests/it/local_mode/wait.rs`, using the file-store fixture (`file_store::start`) and the existing comment and submit helpers, with a 20 ms poll:
  - `wait_returns_feedback_submitted_before_it_started` (no `--since`).
  - `wait_with_the_link_cursor_returns_only_a_later_submit`: take `cursor` of the opened review, start `wait` in a task, assert it is still pending after 200 ms, submit a comment, and it returns text containing the comment body and a different cursor.
  - `the_agents_own_reply_and_resolve_do_not_wake_it` and `a_human_reply_without_a_submit_does_not_wake_it`: after a submit, wait with the new cursor and a 1 second timeout; reply and resolve through `ReviewStore`; outcome is `TimedOut`.
  - `two_waiters_on_one_review_both_get_it`.
  - `wait_times_out_with_its_own_exit_code`: `report` on `TimedOut` gives exit 3 and the "Run the same command again" line.
  - `wait_returns_plan_feedback`: a file plan with a submitted comment; the text matches `feedback_text` for it.
  - In `process.rs`: `wait_on_a_missing_store_directory_fails_and_creates_nothing` runs the binary with `wait --store-dir <missing> --url-base http://127.0.0.1:1/ --repo-id 1 --head-sha <40 a's> --timeout-seconds 1`; exit code 1, stderr names `--store-dir`, the directory still doesn't exist. `wait_on_an_empty_store_times_out` with an existing empty directory; exit code 3.
- [ ] **Step 3: Run them.** Expected: fail to compile.
- [ ] **Step 4: Implement** `cursor`, the read-only store, `WaitArgs`, `wait`, `report`, `command_line` and the `main` dispatch.
- [ ] **Step 5: Run.** `cargo build --workspace --bins && cargo nextest run -p harnx-review`, then `cargo nextest run -p harnx-review -E 'test(/local_mode::wait/)' --stress-count 20`. Expected: all pass.
- [ ] **Step 6: Commit.** `feat(review): add a wait command that returns submitted feedback from the file store`

---

### Task 4: Standalone tools

**Files:**
- Create: `src/tools/standalone.rs`, `tests/it/local_mode/standalone_tools.rs`
- Modify: `src/tools.rs`, `src/tools/specs.rs`, `src/tools/dispatch.rs`, `src/tools/threads.rs`, `src/tools/feedback.rs`, `src/tools/listing.rs`, `src/reviews/registrations.rs`, `tests/it/local_mode.rs`

**Interfaces:**
- Consumes: `SessionHost`, `Route::Wait` (Task 1); `FilePlans::register`, `FilePlans::renew`, `PlanSourceError::InvalidFile` (Task 2); `cursor`, `WaitArgs`, `command_line` (Task 3).
- Produces:

```rust
// src/tools/standalone.rs
/// One agent session talking to this process over MCP.
pub struct StandaloneHost { /* cwd, client name */ }
impl StandaloneHost {
    /// `cwd` is canonicalized; relative plan paths resolve against it.
    pub fn new(cwd: &Path) -> anyhow::Result<Arc<Self>>;
    /// The MCP client's name, from its `initialize` request. Until it is set the name is `mcp`.
    pub fn set_client(&self, name: &str);
    pub fn cwd(&self) -> &Path;
}
impl SessionHost for StandaloneHost { /* see below */ }

/// What `reviews_link` needs to build a `wait` command.
pub struct WaitLinks {
    pub exe: PathBuf,
    pub store_dir: PathBuf,
    pub url_base: Url,
    pub retention: Duration,
    pub max_file_bytes: usize,
}

pub struct StandaloneDeps {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub files: Arc<FileStore>,
    pub access: AccessMode,
    pub plans: Arc<dyn PlanSource>,
    pub file_plans: Arc<FilePlans>,
    pub host: Arc<StandaloneHost>,
    pub waits: WaitLinks,
}
```

```rust
// src/tools.rs
impl ReviewTools {
    /// The tools for one MCP client: links are kept in the file store's `registrations`
    /// bucket, and no delivery is enabled.
    pub fn open_standalone(deps: StandaloneDeps) -> anyhow::Result<Arc<Self>>;
}
```

```rust
// src/reviews/registrations.rs
impl Registrations {
    /// Session links in `store`'s `registrations` bucket.
    pub fn open_files(store: &FileStore) -> anyhow::Result<Self>;
}
```

**`StandaloneHost` behavior:**
- `caller`: ignores the context. `storage_key` = lowercase hex SHA-256 of `"harnx-review standalone\0" + client name + "\0" + canonical cwd` (64 characters). `session_id` = the process id. `agent` = the client name with every character outside `[A-Za-z0-9_.-]` replaced by `-`, at most 64 characters.
- `route`: `("standalone", Route::Wait)`.
- `incarnation`: always `Some(DateTime::UNIX_EPOCH)`.
- `principal`: `<agent>.<session id>`, limited like the harnx one.

**Tool surface in standalone mode** (`specs::standalone()`; `specs::all()` is unchanged):
- Names `reviews_link`, `reviews_link_plan`, `reviews_feedback`, `reviews_reply`, `reviews_resolve`. Dispatch accepts a name with or without the `reviews_` prefix in both modes.
- `reviews_link`: same schema. Description: "Create a review link for a pushed branch or commit. Give the user the returned URL, then run the returned wait_command in the background: it exits with the user's comments when they submit the review. Returns the repo, head_sha and generation that reviews_reply and reviews_resolve take." The result adds `cursor`, `wait_command` and `wait_args`.
- `reviews_link_plan`: schema `{"paths": {"type":"array","items":{"type":"string","minLength":1},"minItems":1,"maxItems":64}}`, required, no `plan_url`. Description: "Create a review link for a plan held in local files. The first path is the plan; the others appear as its notes, in order. Each file is UTF-8 text. Paths are absolute or relative to the directory the server was started in. Give the user the returned URL, then run the returned wait_command in the background. Returns the plan_url and generation that reviews_reply and reviews_resolve take." The result adds `cursor`, `wait_command` and `wait_args`.
- `reviews_feedback`, `reviews_reply`, `reviews_resolve`: schemas and descriptions unchanged.
- On the NATS path `link_plan` refuses `paths` with `invalid_request: paths needs the file store`. In standalone mode it refuses `plan_url` with `invalid_request: give paths, the plan's files`.
- A `PlanSourceError::InvalidFile` from registration reaches the caller as `invalid_request: plan file <path>: <reason>`.
- `reply`, `resolve` and `feedback` on a plan review call `FilePlans::renew`.
- `--list-tools` output is unchanged (the harnx specs).

- [ ] **Step 1: Write the failing unit tests.**
  - `standalone.rs`: `the_same_client_and_directory_are_the_same_session` (two hosts, same key; a different client name or directory gives a different key); `the_key_is_a_valid_storage_key` (64 hex characters); `the_client_name_is_sanitized` (`"Claude Code/2"` gives agent `Claude-Code-2`, principal `Claude-Code-2.<pid>`); `an_unnamed_client_is_mcp`.
  - `specs.rs`: `standalone_names_carry_the_toolset_prefix`; `standalone_link_plan_takes_paths_only`; extend `every_schema_closes_its_properties` to both lists; `the_harnx_specs_are_unchanged` compares `serde_json::to_value(all())` with a JSON fixture written from the current output before any change.
- [ ] **Step 2: Write the failing integration tests** in `tests/it/local_mode/standalone_tools.rs`. The fixture starts a file-store runtime (`file_store::start`), builds `ReviewTools::open_standalone`, and calls tools through `Toolset::invoke_with_context` with a default context:
  - `link_returns_a_cursor_and_a_wait_command`: `reviews_link` on the fixture repository; the result has the existing keys plus `cursor` equal to `cursor(&stored.review)`, and `WaitArgs::try_parse_from(wait_args)` names the same repository id, head, store directory, URL base and cursor.
  - `link_then_submit_then_wait_then_reply_and_resolve`: link, comment and submit over HTTP, `wait` with the returned arguments returns the comment, `reviews_reply` and `reviews_resolve` with the values from the feedback succeed, and the reply's author is the machine principal `<client>.<pid>`.
  - `a_restarted_server_keeps_its_links`: after linking, drop the tools and runtime, start a new runtime and tools on the same store directory and working directory (a new port), and `reviews_reply` succeeds without linking again. A host with a different working directory gets `session_not_linked`.
  - `link_plan_registers_paths_and_returns_a_wait_command`: two files; the returned `url` serves the plan view; a submitted plan comment comes back from `wait`.
  - `link_plan_names_the_file_it_cannot_read`: a non-UTF-8 file; the error text is `invalid_request: plan file <path as given>: …UTF-8…`.
  - `link_plan_refuses_a_plan_url_here`.
  - `a_link_records_a_waiting_route`: after `reviews_link`, the row read back through `Registrations::open_files` has `route == Route::Wait` and `cluster == "standalone"`, and a submit over HTTP succeeds.
  - In `tests/it/local_mode/tools/plan.rs` (NATS): `link_plan_refuses_paths_on_nats`.
- [ ] **Step 3: Run them.** Expected: fail to compile.
- [ ] **Step 4: Implement.**
- [ ] **Step 5: Run.** `cargo build --workspace --bins && cargo nextest run -p harnx-review`. Expected: all pass, the NATS tool suites unchanged.
- [ ] **Step 6: Commit.** `feat(review): review tools for a session that waits for feedback`

---

### Task 5: `--mcp-stdio`

**Files:**
- Create: `src/tools/mcp.rs`, `tests/it/local_mode/mcp_stdio.rs`
- Modify: `Cargo.toml` (add `rmcp.workspace = true`), `src/config.rs`, `src/runtime/cli.rs`, `src/runtime.rs`, `src/main.rs`, `src/tools.rs`, `tests/it/local_mode.rs`, `tests/it/local_mode/process.rs`

**Interfaces:**
- Consumes: `ReviewTools::open_standalone`, `StandaloneHost`, `WaitLinks` (Task 4); `harnx_toolset_server::McpToolsetAdapter`.
- Produces:

```rust
// src/config.rs, on Cli
/// Serve the reviews tools over MCP on stdin and stdout, for one agent session. Needs
/// --store files. The process exits when stdin closes.
#[arg(long)]
pub mcp_stdio: bool,
```

```rust
// src/tools/mcp.rs
/// Serves `tools` to one MCP client over `transport` until the client disconnects or `stop`
/// is cancelled. Records the client's name in `host`.
pub async fn serve_mcp<T>(
    tools: Arc<ReviewTools>,
    host: Arc<StandaloneHost>,
    transport: T,
    stop: CancellationToken,
) -> anyhow::Result<()>
where T: rmcp::transport::IntoTransport<rmcp::RoleServer, /* … */>;

/// `serve_mcp` on this process's stdin and stdout.
pub async fn serve_stdio(
    tools: Arc<ReviewTools>,
    host: Arc<StandaloneHost>,
    stop: CancellationToken,
) -> anyhow::Result<()>;
```

`rmcp`'s exact transport bound and the way to read the client's name (`InitializeRequestParams::client_info.name`, from the request context's peer info or an `initialize` override) must be taken from the `rmcp` 3.12.1 source in the Cargo registry, not from memory.

**Behavior:**
- The handler wraps `McpToolsetAdapter`: `list_tools` and `call_tool` delegate to it; `get_info` is the adapter's with the server name `harnx-review` and these instructions: "Review tools. After pushing a branch, call reviews_link (or reviews_link_plan for plan files), give the user the URL, and run the returned wait_command in the background. When it exits with comments, act on them, answer each with reviews_reply and reviews_resolve, then run the command it printed to wait again."
- Before delegating a call, the handler passes the client's name to `host.set_client`.
- `--mcp-stdio` without `--store files` is refused before anything is bound: `--mcp-stdio needs --store files (HARNX_REVIEW_STORE)`.
- `main`: with `--mcp-stdio`, the tool server unit given to `serve_with_http` is `serve_stdio`. When it returns because stdin closed, the existing supervision stops the listeners and the process exits 0. `SIGTERM` and Ctrl-C still stop it.
- The stderr line for the file store says the tools are not served only when they aren't. With `--mcp-stdio` it is `harnx-review file store at <dir>; serving the reviews tools over MCP on stdio`.
- `WaitLinks.exe` is `std::env::current_exe()`; `url_base` is the resolved public base; `store_dir` is the file store's root.

- [ ] **Step 1: Write the failing tests.**
  - `runtime/cli.rs`: `mcp_stdio_needs_the_file_store` (refused with `--store nats` and by default, with the message above; accepted with `--store files`).
  - `tests/it/local_mode/mcp_stdio.rs`, in process, with `tokio::io::duplex` as the transport and an `rmcp` client:
    - `an_mcp_client_lists_the_five_tools` by their `reviews_` names.
    - `an_mcp_client_links_and_gets_a_wait_command`: `reviews_link` through the client; then submit over HTTP and `wait` with the returned arguments returns the comment.
    - `the_client_name_becomes_the_reply_author`: a client that initializes as `claude-code` replies, and the reply's author principal starts with `claude-code.`.
    - `serving_ends_when_the_client_disconnects`: dropping the client makes `serve_mcp` return `Ok`.
  - `tests/it/local_mode/process.rs`, spawning the binary with piped stdin and stdout, `--mcp-stdio --store files --store-dir <temp>`:
    - `tools_list_carries_the_cache_fields_claude_code_requires`: write an `initialize` request with `protocolVersion` `2026-07-28`, the `notifications/initialized` notification and a `tools/list` request as JSON lines; the `tools/list` result has a numeric `ttlMs`, a `cacheScope` of `public` or `private`, and five tools.
    - `stdout_carries_only_json_rpc`: every line read from stdout during that exchange parses as a JSON object with `"jsonrpc":"2.0"`.
    - `the_process_exits_when_stdin_closes`: close stdin; the process exits with code 0 within 10 seconds.
    - `mcp_stdio_without_the_file_store_is_refused`: exit code 1 and the message on stderr, nothing on stdout.
- [ ] **Step 2: Run them.** Expected: fail to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run.** `cargo build --workspace --bins && cargo nextest run -p harnx-review`, then `cargo nextest run -p harnx-review -E 'test(/local_mode::mcp_stdio/) or test(/local_mode::process/)' --stress-count 10`. Expected: all pass.
- [ ] **Step 5: Commit.** `feat(review): serve the review tools over MCP on stdio`

---

### Task 6: Documentation and changeset

**Files:**
- Modify: `crates/harnx-review/README.md`, `docs/deployment/review.md`, `docs/state-api.md` (only if it describes registration rows or plan records)
- Create: `.changeset/review-mcp-stdio.md`

- [ ] **Step 1: README.** Add a section "Use from an MCP client (no harnx)" after the file store section: what `--mcp-stdio --store files` starts, the five tool names, the link, wait, reply, resolve loop, the `wait` flags and its exit codes (0 feedback, 1 error, 2 usage, 3 timed out), that the review page stops when the agent session ends and a new session gets a new port (call `reviews_link` again for a fresh URL; existing links and comments are kept), that the same client in the same directory is the same session, the file-plan limits (1 to 64 files, each at most `--max-file-bytes`, UTF-8 text, no attachments or images), and that a sandboxed `wait` must be allowed to read the store directory (`--store-dir`). State that the example skill and config arrive separately.
- [ ] **Step 2: Deployment guide.** In `docs/deployment/review.md`, add `--mcp-stdio` and `wait` to the options the file store section lists, and replace the sentence saying the tools are not served with the file store. Don't touch the `text` block under `## NATS permissions`.
- [ ] **Step 3: State docs.** Where registration rows are documented, add the `wait` route. Where the file store's records are documented, add the plan record's `renewed_at`.
- [ ] **Step 4: Changeset.** `.changeset/review-mcp-stdio.md` with key `harnx: minor`: `harnx-review --mcp-stdio --store files` serves the review tools to MCP clients such as Claude Code and Codex with no NATS broker, including plan reviews of local files; `harnx-review wait` returns submitted feedback.
- [ ] **Step 5: Check.** `python3 scripts/check_changesets.py` prints `Changesets OK.`; `cargo nextest run -p harnx-review -E 'test(documented_permissions_match_the_test_config)'` passes.
- [ ] **Step 6: Commit.** `docs(review): describe the MCP stdio mode and the wait command`

---

## After the last task

Run the full verification pipeline from `docs/development/verification.md`, then ask the developer to check one thing no test here can: that a current Claude Code lists the tools. From the repository root:

```sh
claude mcp add harnx-review-check -- "$PWD/target/debug/harnx-review" --mcp-stdio --store files --store-dir "$TMPDIR/harnx-review-check"
claude mcp list
claude mcp remove harnx-review-check
```

`claude mcp list` should show the server as connected, not "tools fetch failed".

## Decisions and learnings

Written at delivery from the session that executed this plan, its task and whole-branch reviews, and the branch's commits.

### Decisions

- **`wait` fires when the cursor differs from `--since` and a reviewer is ready, not on any difference.** The plan said any difference. Decided by the agent during Task 3. Deleting a submitted comment changes the cursor without a submit, and firing there would print a false "approved"; harnx delivers only on submit too.
- **The cursor is a digest of the review's generation and a stored count of committed submits, not of the reviewers' selections.** Decided by the agent after an independent review showed that resubmitting the same selection repeated a cursor already seen, and that one of two reviewers withdrawing replayed the other's feedback. The count is a new field on the stored review document, left out while zero.
- **A plan path containing `..` is refused.** Decided by the agent after an independent review showed that collapsing `..` from the text could register a different file than the path names when a component is a link.
- **`wait` reports a plan file it is not permitted to reach as "current revision unknown", while the server treats an unresolvable recorded path as gone.** Decided by the agent; `wait` runs with the agent's possibly sandboxed access, and "gone" would be a false statement there.
- **A plan file's record is renewed after the smaller of one day and a quarter of the retention.** The plan said once a day. Decided by the agent; with a retention under a day a plan in use would have expired.
- **Reading a single plan item renews the record too, not only loading the plan.** Decided by the agent after the review's second round; a reviewer who only writes comments reads items and may never load the plan again.
- **The server opens a plan file through a handle on the allowed directory that holds it.** Decided by the agent after the pull request's review showed that checking the path and then opening it by name follows a parent directory swapped for a link in between. The handle is opened once, when the server starts, after the review's third round showed that reopening the directory by name on each read lets whoever can rename it or a directory above it put a link there; a directory that is moved or recreated afterwards isn't served until a restart. `wait` has no allowed directories and opens by name with the agent's own access.
- **That open turns off link following in cap-std itself (`cap-fs-ext`), not only with `O_NOFOLLOW`.** Decided by the agent after the review's second round; where the system can't confine an open to a directory (macOS), cap-std walks the path itself and follows a final link that `O_NOFOLLOW` refused, to another file inside the directory.
- **Stdin is read ahead of the MCP session into a backlog of at most 8 MiB, and a client that sends more while it leaves replies unread has its session ended with an error.** Decided by the agent over two rounds of the pull request's review. rmcp stops taking requests while its reply to a malformed one is blocked behind unread output, so a reader that waits for the session never sees stdin close. The first fix, an 8 MiB buffer between the two, only raised the input needed to stall; blocking at the limit was the alternative to failing, and it would have kept the stall.
- **Each read of stdin counts for 64 bytes more than its length in that backlog.** Decided by the agent after the review's third round; a client writing a byte at a time would otherwise have an allocation and a queue entry held per byte, many times the limit.
- **`--plan-dir` needs `--store files`, not `--mcp-stdio`.** Decided by the agent after the review's third round. Only the MCP tools register plans, but a server without them that shares the store serves those plans, and could not be given the directories they are in.
- **Not addressed: two MCP clients with the same name started in the same directory are one session, and a link operation that finishes late can overwrite a newer registration of that session.** Decided by the agent after the review's third round; the design makes the client name and directory the session so that a restarted client keeps its links, and the store has no attested session to tell two clients apart.
- **The standalone tools are marked cooperative on cancel.** Decided by the agent; a cancelled call's file store write can still commit.
- **Not addressed: an older binary serving or rewriting a store a newer one has written** (it applies no plan directories and drops the submit count). Decided by the agent from the developer's standing position that rollback compatibility isn't required.
- **The returned wait command omits `--since` when feedback already exists at link time.** Decided by the agent in the Task 4 review. A session that links again after an unseen submit would otherwise skip it.
- **Plan files may come only from the server's working directory or a repeatable `--plan-dir`.** The design allowed any absolute path; the alternatives were documenting the risk or adding the limit in a follow-up. Decided by the developer after the whole-branch review showed the MCP client could have the server, which runs outside the agent's sandbox, read any file the user can.
- **The plan directories are applied at every read as well as at link time, and a recorded path that no longer resolves to itself is treated as gone.** Decided by the agent after two reviews found ways around a link-time check: swapping a parent directory for a link, and plan records in the shared store written by another project or rewritten by the agent. This reverses the earlier call that parent directories of a plan file are trusted.
- **Left open: a crafted link can reveal whether a directory outside the plan directories exists; hard links into them are served; a short window remains between the path check and the read.** Decided by the agent; closing them needs per-component path resolution. The README states the last two.
- **The process exits about 3 seconds after stdin closes or a stop signal, even with a tool call running or stdout unread.** Decided by the agent in the Task 5 review; without a bound the process outlived a client that stopped reading.
- **Standalone and NATS `link_plan` take different argument sets** (`paths` only, `plan_url` only), with separate argument types so NATS error texts stay as they were. Decided by the agent in the Task 4 review.
- **The server refuses a non-UTF-8 store directory or binary path at startup**, so the wait command it returns can always be run as printed. Decided by the agent.
- **A plan whose files together exceed the page's response limit is refused when linked.** Decided by the agent after the whole-branch review; it used to link and then fail to load.
- **`wait` tolerates five failed polls in a row, and a failing last poll exits 1, not 3.** Decided by the agent; exit 3 means "no new feedback", which a failed read can't show.
- **Dropped the planned test comparing the harnx tool specs with a fixture.** Decided by the agent before Task 1; the repository forbids tests that mirror static configuration.
- **Deferred to pull request 4:** the example config must pass a `--store-dir` the agent's sandbox can read but not write, and `--plan-dir` for the harness's plan directory.

### Learnings

- rmcp 3.12 answers an `initialize` at 2026-07-28 with 2025-11-25 and then leaves `ttlMs` and `cacheScope` out of `tools/list`; they appear only when the request itself carries the 2026-07-28 metadata, including the client capabilities. Claude Code connects (checked by hand with `claude mcp list`).
- Tokio writes stdout on its blocking pool, and dropping the runtime waits for a blocked write. A client that stops reading keeps the process alive unless stdout has its own thread and the exit is bounded.
- An allowlist checked only when a path is registered is not a limit when the records live in a store other processes share: every reader has to apply it.
- The default store directory is under the home directory, which a harness sandbox may hide from the `wait` command the agent runs.
- `std::path::absolute` rewrites POSIX-looking paths on Windows, so tests that compare command lines must build their paths from the host's temp directory.
- On Windows, `canonicalize` returns a verbatim path, and joining onto one removes `.` and `..`, so a test of dotted paths has to build them as text.
- A tool call through the real binary can't be tested without a GitHub identity, because every tool checks the token first; the wiring is tested in process.
