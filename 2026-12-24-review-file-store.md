# Review File Store and File-Backed Plans Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `harnx-review --store files` serves the review UI with its state in a directory of files and no NATS connection, and can show plans held in local files.

**Architecture:** A second `KvBucket` implementation (`FileBucket`) keeps each record in its own file under a per-bucket directory, guarded by a per-bucket OS file lock and a per-bucket revision counter. `Runtime` learns to start without a NATS client when the file store is selected. A `FilePlanSource` implements `PlanSource` over lists of local paths recorded in a `plans` bucket and addressed by a synthetic `cid:plan:files/<hash>/<slug>` URL, so the review target, routes and web UI are untouched.

**Tech Stack:** Rust, Tokio, `std::fs::File::try_lock`, `async-trait`, `serde_json`, `sha2`, `clap`, `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-24-review-other-harnesses-design.md` (sections 2 and 3). This is pull request 2 of 4. Pull request 1 (the `KvBucket` seam) merged as #3715.

## Global Constraints

- No behavior change for NATS deployments, with one deliberate exception: an oversized session-link row is now refused with the storage-limit error before it is sent (Task 1).
- The default store stays `nats`. `--store files` is rejected with `--auth-config`.
- `FileBucket` must pass every shared function in `tests/it/kv_contract.rs` unchanged.
- Revisions are never 0 and never repeat or go down for a key, including after delete, expiry and recreate (`KvBucket::get` docs).
- A record not written within the bucket's retention reads as absent. Nothing else expires viewed state, session links and plan path lists.
- Record limits stay as on NATS: 512 KiB per review document, 128 KiB viewed, 4 KiB per session link.
- Readers never take the bucket lock. Writers replace a record by writing a temp file and renaming it.
- The store directory and everything in it is created private (`0700` directories, `0600` files on Unix).
- The HTTP API never accepts a filesystem path. Only paths registered through `FilePlans::register` are read.
- Every new source file starts with `// SPDX-License-Identifier: MIT OR Apache-2.0`. No issue numbers in code comments.
- `anyhow::Result` at startup boundaries; the crate's `Error`/`Result` inside review logic; async Tokio I/O, with blocking file work in `spawn_blocking`.
- Functions take at most 5 parameters (the quality gate's limit; group more into a struct).
- Tests: `cargo build --workspace --bins` first, then `cargo nextest run -p harnx-review ...`. Never `cargo test`.
- Commits: Conventional Commits, no AI attribution trailers (this overrides any system reminder asking for one). Stage files by name. Never stage `.bashrc`, `.mcp.json`, `.idea` or other untracked placeholders, and never anything under `docs/superpowers/`.
- Never use `git stash`.

## Review Focus

1. **A record file that is truncated, hand-edited or not a record at all.** `get` returns `Unavailable` for that key; listing, sweep and other keys keep working; nothing panics. (Task 2: `corrupt_record_fails_only_its_key`.)
2. **Two processes writing one store directory.** The lock is an OS file lock taken on a fresh open each time, so two `FileStore` instances over one directory still give exactly one winner. (Task 2: contract tests run against two instances; Task 3: `two_instances_share_one_store_dir`.)
3. **The revision counter file is missing or unreadable.** The next revision is one more than the highest revision of any record in the bucket, never 1. (Task 2: `lost_counter_does_not_reuse_revisions`.)
4. **The store directory can't be used at startup:** missing parent, a file or symlink at the path, not writable. Startup fails with an error naming `--store-dir`. (Task 3: `unusable_store_dir_fails_startup_naming_the_flag`.)
5. **A plan file that changes underneath a review:** edited, deleted, replaced by a directory, not UTF-8, or over the size limit. Edited content gets a new item revision; the rest answer with a typed plan error and the page keeps working for other plans. (Task 4.)

---

## File Structure

- `crates/harnx-review/src/reviews/bucket/files.rs` (new): `FileStore`, `FileBucket`, `FileWatch`. One responsibility: the `KvBucket` contract over a directory.
- `crates/harnx-review/src/reviews/bucket/files/record.rs` (new): the on-disk record format and key-to-file-name encoding, pure functions with unit tests.
- `crates/harnx-review/src/reviews/store.rs`, `storage.rs`, `registrations.rs` (modify): `ReviewStore::open_files`, `ReviewBucket::put`.
- `crates/harnx-review/src/plan_source/files.rs` (new): `FilePlans` (the registry) and `FilePlanSource`.
- `crates/harnx-review/src/runtime.rs`, `runtime/cli.rs`, `config.rs`, `main.rs` (modify): store selection, startup without NATS, maintenance.
- `crates/harnx-review/tests/it/kv_contract.rs` (modify), `tests/it/file_store.rs` (new), `tests/it/local_mode/file_store.rs` (new), `tests/it/local_mode/file_plans.rs` (new).
- `crates/harnx-review/README.md`, `docs/deployment/review.md`, `.changeset/review-file-store.md`.

---

### Task 1: Tighten the contract tests and size-check session links

**Files:**
- Modify: `crates/harnx-review/tests/it/kv_contract.rs`
- Modify: `crates/harnx-review/src/reviews/storage.rs`, `crates/harnx-review/src/reviews/registrations.rs`
- Test: `crates/harnx-review/tests/it/kv_contract.rs`, `crates/harnx-review/tests/it/local_mode/link.rs` (or the nearest existing registrations test)

**Interfaces:**
- Produces: `ReviewBucket::put<T: Serialize>(&self, key: &str, value: &T) -> Result<u64>`: serializes, refuses more than `max_bytes` with the same `Error::limit` text `write_before` uses, then calls `KvBucket::put`.

- [ ] **Step 1: Rewrite three contract functions** so they match the `KeyWatch` docs (a change may be reported more than once):

  - `watch_reports_each_change_to_its_key_only`: open the watch; `put("other", ..)`; assert `changed()` does **not** resolve within 300 ms; `put("k", ..)`; assert it resolves within 5 s. Remove the "no second notification within 300 ms" assertion and the second write.
  - `cancelled_wait_does_not_lose_a_change`: keep the existing case, then add the in-flight case: `put("k", "2")`, poll `w.changed()` exactly once with `futures_util::poll!` on a pinned future and drop it; if that poll was `Pending`, the next `changed()` must resolve within 5 s.
  - `watch_reports_update_and_delete`: after the update notification, open a **second** watch, then delete, and wait on the second watch for the delete.

- [ ] **Step 2: Run them on NATS.**

Run: `cargo nextest run -p harnx-review -E 'test(kv_contract)'`
Expected: all pass (14 tests).

- [ ] **Step 3: Write the failing test** `oversized_session_link_is_refused_before_it_is_stored`: build a `Registrations::with_bucket` over a NATS bucket from the fixture, `put_for` a row whose `agent` is 5,000 `a` characters, and assert the error's `code` is `"resource_limit"` and that `list_for` returns no row.

- [ ] **Step 4: Run it.** Expected: FAIL (today the broker rejects it and the error is `review_store_unavailable`).

- [ ] **Step 5: Add `ReviewBucket::put` and use it in `Registrations::put_key`** in place of the direct `self.bucket.kv.put`.

- [ ] **Step 6: Run** `cargo nextest run -p harnx-review -E 'test(kv_contract) or test(session_link) or test(link)'`. Expected: PASS.

- [ ] **Step 7: Commit** `test(review): match watch contract tests to the documented guarantees` (one commit for the three tests) and `fix(review): refuse an oversized session link with the storage limit error`.

---

### Task 2: The file bucket

**Files:**
- Create: `crates/harnx-review/src/reviews/bucket/files.rs`, `crates/harnx-review/src/reviews/bucket/files/record.rs`
- Modify: `crates/harnx-review/src/reviews/bucket.rs` (`pub mod files;`), `crates/harnx-review/src/cache/privacy.rs` (make `open_lock_file` `pub(crate)`)
- Test: `crates/harnx-review/tests/it/kv_contract.rs`, `crates/harnx-review/tests/it/file_store.rs`, unit tests in `record.rs`

**Interfaces:**
- Consumes: `KvBucket`, `KeyWatch`, `Entry`, `Unavailable`, `UpdateError`, `DeleteOutcome` from `reviews::bucket`; `cache::privacy::open_lock_file`.
- Produces:

```rust
/// A directory of buckets. Every process that opens the same directory shares its records.
pub struct FileStore { /* root, retention */ }
impl FileStore {
    /// Creates `root` (0700) if missing. Fails if it is not a real directory or can't be written.
    pub fn open(root: &Path, retention: Duration) -> anyhow::Result<Arc<Self>>;
    /// `name` is `[a-z_]+`. Creates `<root>/<name>/` (0700).
    pub fn bucket(&self, name: &str, record_bytes: usize) -> anyhow::Result<Arc<FileBucket>>;
    /// Removes expired records and stale temp files from every bucket directory under the root.
    pub async fn sweep(&self) -> Result<(), Unavailable>;
    pub fn root(&self) -> &Path;
}
pub struct FileBucket { /* dir, retention, record_bytes, poll */ }
impl KvBucket for FileBucket { /* all six methods */ }

// record.rs
pub(super) struct Record { pub revision: u64, pub written_at: DateTime<Utc>, pub value: Bytes }
pub(super) fn encode(record: &Record) -> Vec<u8>;
pub(super) fn decode(bytes: &[u8]) -> Option<Record>;
pub(super) fn file_name(key: &str) -> String;          // "k-<encoded>.rec"
pub(super) fn key_of(file_name: &str) -> Option<String>;
```

**Decisions this task carries (not left to the implementer):**

- **Record format:** one line of JSON, `{"revision":N,"written_at":"<RFC 3339>"}`, a `\n`, then the value bytes verbatim. `decode` returns `None` for anything else. Values are opaque bytes in the trait, so they are not embedded in JSON.
- **File names:** `k-` + the key with each uppercase letter `X` written as `+x` and each `/` written as `++`, + `.rec`. Everything else in the key grammar (`[-_=.a-z0-9]`) is kept. This keeps names unique on case-insensitive filesystems and never produces a reserved Windows device name. `key_of` reverses it and returns `None` for any other file.
- **Other files in a bucket directory:** `.lock` (opened with `open_lock_file`, never deleted), `.revision` (decimal text), temp files named `t-<16 hex>.tmp`.
- **Writes** (`update`, `put`, `delete`) run in `spawn_blocking`: check `not_after`; take the exclusive lock by opening `.lock` afresh and polling `try_lock` with the backoff `cache/locks.rs` uses, giving up with `Unavailable` after 10 s; check `not_after` again; read the current record; compare revisions; take the next revision from `.revision` and write the counter (temp file and rename) **before** the record; write the record to a temp file, `sync_all`, rename over the final name; drop the lock. On Windows, retry a rename that fails with `PermissionDenied` up to 5 times, 20 ms apart.
- **Next revision** = the number in `.revision` + 1. If `.revision` is missing or unparsable, it is 1 + the highest revision of any decodable record in the directory (0 when there are none).
- **Expiry:** a record whose `written_at + retention <= now` is treated as absent everywhere: `get` returns `None`; `update` with `expected == 0` succeeds over it and with any other `expected` conflicts; `delete` returns `Deleted` and removes the file.
- **Delete** removes the file. There are no delete markers: `get` after a delete returns `None`, and a recreate passes 0.
- **`update` when the key is absent and `expected != 0`:** `Conflict`. **`delete` when absent:** `Deleted`.
- **Size:** `update` and `put` with a value over `record_bytes` return `Unavailable` (the NATS broker's rejection maps the same way); callers check sizes first through `ReviewBucket`.
- **`get`** reads the file without the lock. `NotFound` is `None`. A file that fails `decode`, or any other I/O error, is `Unavailable`.
- **`keys(prefix)`** lists the directory, maps names through `key_of`, keeps those starting with `prefix`. Expired records may be listed (the trait allows it).
- **`watch`** returns a `FileWatch` holding the permit and the last seen state, read when it opens: `Option<u64>`, the revision in the file's header or `None` when there is no file (expiry is not consulted). `changed()` loops: read the state; if it differs from the last seen one, store it and return; otherwise sleep 500 ms. The check comes before the sleep so a change made while no call was pending is reported at once. A read error is `Unavailable`.
- **`sweep`**, per bucket directory under the root, in `spawn_blocking`: take the lock; remove each record that is expired when re-read under the lock; remove `t-*.tmp` files whose modification time is more than 5 minutes old; leave undecodable `k-*.rec` files alone and log one line (`harnx-review cleanup skipped an unreadable record in <bucket>`). A directory without `.lock` is not a bucket and is skipped.

- [ ] **Step 1: Write the failing unit tests in `record.rs`:**

```rust
#[test]
fn record_round_trips_arbitrary_bytes() {
    let record = Record { revision: 7, written_at: at("2026-12-24T10:00:00Z"), value: Bytes::from_static(b"\xff\n{\"a\":1}\n") };
    let decoded = decode(&encode(&record)).unwrap();
    assert_eq!((decoded.revision, decoded.written_at, decoded.value), (7, record.written_at, record.value));
}
#[test]
fn decode_refuses_anything_that_is_not_a_record() {
    for bad in [&b""[..], b"{}", b"{\"revision\":0,\"written_at\":\"2026-12-24T10:00:00Z\"}\nx", b"not json\nvalue", b"{\"revision\":3}\nvalue"] {
        assert!(decode(bad).is_none(), "{bad:?}");
    }
}
#[test]
fn file_names_are_unique_whatever_the_filesystem_folds() {
    assert_eq!(file_name("r.42.pushed.abc"), "k-r.42.pushed.abc.rec");
    assert_eq!(file_name("a.B/c"), "k-a.+b++c.rec");
    assert_ne!(file_name("ab").to_lowercase(), file_name("aB").to_lowercase());
    for key in ["k", "a.b", "r.1.s.a", "v.p.X_y-z=1", "CON", "a/b/C"] {
        assert_eq!(key_of(&file_name(key)).as_deref(), Some(key));
    }
    for other in [".lock", ".revision", "t-0123456789abcdef.tmp", "k-a.rec.bak", "k-a+.rec"] {
        assert_eq!(key_of(other), None, "{other}");
    }
}
```

- [ ] **Step 2: Run** `cargo nextest run -p harnx-review -E 'test(record_) or test(decode_refuses) or test(file_names)'`. Expected: FAIL to compile (module missing).

- [ ] **Step 3: Implement `record.rs`.** Run again. Expected: PASS.

- [ ] **Step 4: Add the file-store runs of the contract.** In `kv_contract.rs` add `async fn file_bucket(dir: &tempfile::TempDir) -> Arc<dyn KvBucket>` (opens `FileStore::open(dir.path(), 60 s)` and `bucket("contract", 4096)`) and one `#[tokio::test]` per shared function named `files_<function>`, with `flavor = "multi_thread"` on the two race tests, mirroring the `nats_*` block. For `concurrent_updates_have_exactly_one_winner` and `delete_racing_update_has_one_winner`, add a second variant `files_two_instances_<function>` that gives half the writers a bucket from a **second** `FileStore::open` on the same directory (write a small local copy of the function that takes two buckets).

- [ ] **Step 5: Run** `cargo nextest run -p harnx-review -E 'test(/kv_contract::files_/)'`. Expected: FAIL to compile.

- [ ] **Step 6: Implement `files.rs`** to the decisions above.

- [ ] **Step 7: Run the contract** on both stores: `cargo nextest run -p harnx-review -E 'test(kv_contract)'`. Expected: PASS.

- [ ] **Step 8: Write the file-specific tests** in `tests/it/file_store.rs` (register it in `tests/it/main.rs`):

  - `deleted_key_reads_absent_and_recreates_from_zero_with_a_higher_revision`: update → r1; delete; `get` is `None`; `update(.., 0, ..)` → r2 with `r2 > r1`.
  - `expired_record_reads_absent_and_is_replaced_from_zero`: store with 200 ms retention; put; sleep 300 ms; `get` is `None`; `update` with the old revision is `Conflict`; `update` with 0 succeeds with a higher revision.
  - `sweep_removes_expired_records_and_old_temp_files_only`: 200 ms retention; one expired record, one fresh record, one `t-*.tmp` with its mtime set 10 minutes back (`File::set_modified`), one fresh `t-*.tmp`; after `sweep`, only the fresh record, the fresh temp file, `.lock` and `.revision` remain.
  - `corrupt_record_fails_only_its_key`: write garbage to `k-bad.rec`; `get("bad")` is `Err(Unavailable)`; `get`/`put` on another key work; `keys("")` lists both; `sweep` succeeds and leaves the file.
  - `lost_counter_does_not_reuse_revisions`: three writes (highest revision r); remove `.revision`; the next write's revision is greater than r. Repeat with `.revision` containing `x`.
  - `oversized_value_is_refused`: `record_bytes` 16; a 17-byte `put` and `update` are `Err(Unavailable)` / `Err(UpdateError::Unavailable)` and no file appears.
  - `records_survive_reopening_the_store`: put; drop the store; open again; `get` returns the value and the next write's revision is higher.
  - `store_root_must_be_a_real_writable_directory` (`#[cfg(unix)]`): `FileStore::open` fails on a path whose parent is missing a writable bit, on a regular file, and on a symlink to a directory; a fresh path is created with mode `0700` and its record files are `0600`.
  - `watch_sees_a_write_from_another_instance`: watch on store A; `put` through a second `FileStore` on the same directory; `changed()` resolves within 5 s.

- [ ] **Step 9: Run** `cargo nextest run -p harnx-review -E 'test(file_store) or test(kv_contract)'`. Expected: PASS. Then stress the timing-sensitive ones: `cargo nextest run -p harnx-review -E 'test(file_store) or test(/kv_contract::files_/)' --stress-count 20`. Expected: 20/20.

- [ ] **Step 10: Commit** `feat(review): keep review state in a directory of files`.

---

### Task 3: Select the store and start without NATS

**Files:**
- Modify: `crates/harnx-review/src/config.rs`, `src/runtime.rs`, `src/runtime/cli.rs`, `src/main.rs`, `src/reviews/store.rs`
- Modify (compile fixes only): `tests/it/local_mode.rs`, `tests/it/local_mode/permissions.rs`, `tests/local_plan_fixture.rs`
- Test: `crates/harnx-review/tests/it/local_mode/file_store.rs` (new, `mod file_store;` in `local_mode.rs`), `tests/it/local_mode/process.rs`, unit tests in `config.rs`

**Interfaces:**
- Consumes: `FileStore`, `FileBucket` (Task 2).
- Produces:

```rust
// config.rs
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum StoreKind { #[default] Nats, Files }
// on Cli:
#[arg(long, value_enum, env = "HARNX_REVIEW_STORE", default_value = "nats")] pub store: StoreKind,
#[arg(long, env = "HARNX_REVIEW_STORE_DIR")] pub store_dir: Option<PathBuf>,
/// `<dirs::data_dir()>/harnx-review/store`; an error naming --store-dir when there is no data dir.
pub fn default_store_dir() -> anyhow::Result<PathBuf>;

// runtime.rs
pub enum StoreSettings { Nats(NatsEndpoint), Files { dir: PathBuf } }
// RuntimeSettings: `pub store: StoreSettings` replaces `pub nats: NatsEndpoint`.
// Runtime: `pub nats: Option<async_nats::Client>` (None with the file store),
//          `pub file_store: Option<Arc<FileStore>>`. `replicas` is 1 with the file store.

// reviews/store.rs
impl ReviewStore {
    /// Review documents and viewed state in `store`'s `documents` and `viewed` buckets.
    pub fn open_files(store: &FileStore, policy: ReviewPolicy) -> anyhow::Result<Arc<Self>>;
}
```

**Decisions:**

- `settings_from_cli`: with `--store files`, local mode builds `StoreSettings::Files { dir }` from `--store-dir` or `default_store_dir()` and does **not** read `HARNX_NATS_*`. Errors, each naming the flags and their variables:
  - `--store files` with `--auth-config`: `the file store is single-user: remove --auth-config or use --store nats`.
  - `--store-dir` without `--store files`: `--store-dir needs --store files`.
  - `--session-cluster` with `--store files`: `--session-cluster needs --store nats`.
- `Runtime::start` with `StoreSettings::Files`: `FileStore::open(dir, policy.retention)` (wrap a failure as `open review store directory <dir> (--store-dir, HARNX_REVIEW_STORE_DIR): <cause>`), `ReviewStore::open_files`, no NATS connection, no `probe_plan_stores`. Until Task 4, `plans` is a `PlanSource` that answers `PlanSourceError::Unavailable` for everything (a private `NoPlans` in `runtime.rs`; Task 4 replaces it).
- `Runtime::start` with `ModeSettings::OAuth` and `StoreSettings::Files` is an error (defense in depth behind the CLI check).
- `main::serve`: when `runtime.nats` is `None`, open no `ReviewTools` and pass `None` as the tool server to `serve_with_http`. The listening lines are unchanged. Add one stderr line after them: `harnx-review file store at <dir>; the reviews tools are not served in this mode`.
- `main::maintenance` also calls `file_store.sweep()` each tick when there is one, logging `harnx-review store cleanup failed` on error. The interval's first tick is immediate, so a short-lived server still sweeps once at startup.

- [ ] **Step 1: Write the failing CLI tests** in `config.rs`'s test module and `runtime/cli.rs` (follow the existing `ENV_LOCK`/`EnvGuard` pattern, clearing `HARNX_REVIEW_STORE`, `HARNX_REVIEW_STORE_DIR`, `HARNX_REVIEW_AUTH_CONFIG`, `HARNX_REVIEW_SESSION_CLUSTER`, `HARNX_NATS_URL`):

  - `store_defaults_to_nats_and_files_takes_a_directory`: `["harnx-review"]` → `StoreKind::Nats`; `["harnx-review","--store","files","--store-dir","/s"]` → `Files`, `Some("/s")`; `HARNX_REVIEW_STORE=files` → `Files`.
  - `file_store_settings_need_no_nats_environment`: with `HARNX_NATS_URL` unset, `settings_from_cli` for `--store files --store-dir <tmp>` returns `StoreSettings::Files { dir }` with that dir; for no `--store-dir` it returns `default_store_dir()`.
  - `file_store_refuses_hosted_and_harnx_only_options`: the three error cases above, asserting each message contains the quoted text.

- [ ] **Step 2: Run.** Expected: FAIL to compile.

- [ ] **Step 3: Implement** the CLI, settings, `ReviewStore::open_files`, `Runtime::start` and `main` changes. Fix the three test files that build `RuntimeSettings { nats: .. }` or read `runtime.nats` (`StoreSettings::Nats(..)`, `runtime.nats.clone().expect("nats store")`).

- [ ] **Step 4: Run** `cargo build --workspace --bins && cargo nextest run -p harnx-review -E 'test(store_defaults) or test(file_store_settings) or test(file_store_refuses)'`. Expected: PASS.

- [ ] **Step 5: Write the HTTP tests** in `tests/it/local_mode/file_store.rs`. Add to `local_mode.rs` a `settings_files(f, cache_root, store_dir)` beside `settings` (same GitHub fixture endpoints and token file, `StoreSettings::Files`) and `Local::start_files`. `AuthFixture` still supplies the fake GitHub and the git remote; nothing in these tests may use its NATS URL.

  - `comments_submit_and_viewed_state_live_in_the_store_directory`: start on files; `local.comment("first")`; submit it (follow `tests/it/local_mode/delivery.rs` for the submit request shape); `PUT` viewed state for one file and read it back (request shape in `tests/it/nats_reviews/viewed.rs`); assert `store_dir/documents` and `store_dir/viewed` each hold exactly one `k-*.rec`.
  - `a_restarted_instance_reads_what_the_last_one_wrote`: comment, drop the `Local`, start another on the same store and cache directories, `GET` the review and find the comment with the same generation.
  - `two_instances_share_one_store_dir`: two `Local`s on one store directory; a comment saved through one is returned by the other; two concurrent first opens of the same comparison return the same generation.
  - `events_report_a_change_made_by_another_instance`: open the event stream on instance A over real HTTP (follow `tests/it/nats_reviews/events.rs` for reading SSE frames), save a comment through instance B, and expect an `invalidate` event within 5 s.
  - `an_expired_review_is_gone_and_swept`: `ReviewPolicy { retention: 1 s, ..Default::default() }`; comment; sleep 1.2 s; the review route answers as the NATS store does for an expired review (find the expected status in the retention tests in `tests/it/nats_reviews/storage.rs` and `races.rs`; a mutation carrying the old generation is a 410); `runtime.store.sweep()` and `runtime.file_store.sweep()` leave no `k-*.rec` in `documents` or `viewed`.
  - `plan_routes_answer_unavailable_until_file_plans_exist`: a `GET /api/plans/<any canonical plan URL>` is a 404 (no review document), and startup did not need a plan store.

- [ ] **Step 6: Write the process tests** in `tests/it/local_mode/process.rs`:

  - `file_store_starts_without_nats_and_serves_http`: `command(root)` with `--store files --store-dir <root>/store` and a token file, no `HARNX_NATS_*`; read the listening line with `listening_base`; `GET <base>healthz` is 200; stderr also carried the `file store at` line; `<root>/store/documents/.lock` exists.
  - `unusable_store_dir_fails_startup_naming_the_flag`: `--store-dir` pointing at a regular file; the process exits non-zero and stderr contains `--store-dir`.
  - Extend `local_mode_rejects_hosted_only_options`-style coverage with one case: `--store files --auth-config auth.json` exits non-zero with `--auth-config` in stderr.

- [ ] **Step 7: Run** `cargo build --workspace --bins && cargo nextest run -p harnx-review -E 'test(/local_mode::file_store/) or test(/local_mode::process/)'`. Expected: PASS. Stress the event test: `--stress-count 20` on `test(events_report_a_change_made_by_another_instance)`. Expected: 20/20.

- [ ] **Step 8: Run the whole crate** `cargo nextest run -p harnx-review`. Expected: PASS (NATS paths unchanged).

- [ ] **Step 9: Commit** `feat(review): add --store files to run without NATS`.

---

### Task 4: File-backed plans

**Files:**
- Create: `crates/harnx-review/src/plan_source/files.rs`
- Modify: `crates/harnx-review/src/plan_source.rs` (`mod files; pub use files::{FilePlanSource, FilePlans};`), `src/runtime.rs` (replace `NoPlans`; add `pub file_plans: Option<Arc<FilePlans>>` to `Runtime`)
- Test: unit tests in `files.rs`, `crates/harnx-review/tests/it/local_mode/file_plans.rs` (new)

**Interfaces:**
- Consumes: `FileStore::bucket("plans", 64 * 1024)`, `ReviewBucket`-free direct `KvBucket` use, `PlanSource`, `PlanUrl`, `ItemContent`, `PlanContent`, `PlanSourceError`, `Limits::max_file_bytes`.
- Produces:

```rust
/// Which local files make up each file plan. A plan exists once its path list is registered.
pub struct FilePlans { /* bucket: Arc<dyn KvBucket>, max_file_bytes: usize */ }
impl FilePlans {
    pub fn new(bucket: Arc<dyn KvBucket>, max_file_bytes: usize) -> Self;
    /// Records `paths` (the first is the index, the rest are notes, in order) and returns the
    /// plan's URL. Relative paths are resolved against `cwd`. Registering the same canonical
    /// list again returns the same URL and renews the record.
    pub async fn register(&self, cwd: &Path, paths: &[PathBuf]) -> Result<PlanUrl, PlanSourceError>;
}
/// [`PlanSource`] over registered file plans. Knows no other plan.
pub struct FilePlanSource { /* plans: Arc<FilePlans> */ }
impl FilePlanSource { pub fn new(plans: Arc<FilePlans>) -> Self; }
```

The `link_plan` tool argument (`paths`) is **not** part of this pull request. The tools are not served with the file store until the MCP stdio mode exists (pull request 3), which wires `FilePlans::register` into `link_plan`. Tests here call `register` directly.

**Decisions:**

- **URL:** `cid:plan:files/<session>/<slug>`. `<session>` is the first 32 hex characters of SHA-256 over the JSON array of canonical path strings. `<slug>` is the index file's stem lowercased, every run of characters outside `[a-z0-9]` replaced by one `-`, leading and trailing `-` removed, `plan` if that leaves nothing. Build the URL as text and return it through `PlanUrl::parse`, so an invalid one is `PlanSourceError::InvalidUrl` rather than a bad URL.
- **Registration checks:** 1 to 64 paths; each must canonicalize (`tokio::fs::canonicalize`) to a regular file; the canonical path must be valid UTF-8; no duplicates after canonicalizing. A violation is `PlanSourceError::NotFound(<the path as given>)` for a path that isn't a readable regular file, and `PlanSourceError::InvalidUrl` is never used for these. Add one variant for the rest: `PlanSourceError::InvalidPaths(&'static str)`, mapped to `Error::invalid` with that text (`"give 1 to 64 plan file paths"`, `"a plan file is listed twice"`, `"plan file paths must be valid UTF-8"`).
- **Record:** key `f.<session>`, value `{"v":1,"slug":"<slug>","paths":["<canonical>", ...]}`, written with `KvBucket::put`.
- **Item URLs and kinds:** the index is the plan URL with `PlanItemKind::Index`. Each later path is a note, `<plan url>/notes/<id>`, where `<id>` is its stem slugged as above (`note` if empty), made unique in list order by appending `-2`, `-3`, ….
- **Item content:** the file's text verbatim, so comment line numbers are the file's line numbers. **Title:** the text of the first line that starts with `# `, trimmed, else the file name. **Revision:** the first 8 bytes of SHA-256 of the content as a big-endian `u64`, masked to its low 53 bits (the browser sends it back as a JSON number, which is exact only up to 2^53), with 0 replaced by 1.
- **Reads** happen at request time. A registered path that is missing or no longer a regular file is `NotFound(<item url>)`. A file over `max_file_bytes` is `TooLarge { size, max }`. Content that isn't UTF-8 is `Read(anyhow!("plan file is not UTF-8"))`. Read at most `max_file_bytes + 1` bytes so an oversized file is never loaded whole.
- **`load`** returns the index then the notes; a missing **note** file is skipped (the plan still loads), a missing **index** fails the load. `attachments` is always empty.
- **`item(url)`** resolves the URL to its plan record and path, and is `NotFound` for a task URL, an unknown note id, an unregistered plan, or any URL whose agent segment isn't `files`.
- **`linked_attachment`** is `Ok(None)`. **`attachment`** is `NotFound`.
- A record whose `slug` differs from the URL's slug is `NotFound` (one plan, one URL).
- `Runtime::start` with the file store builds `FilePlans::new(file_store.bucket("plans", 64 * 1024)?, service.limits.max_file_bytes)` and `plans: Arc::new(FilePlanSource::new(..))`.

- [ ] **Step 1: Write the failing unit tests** in `files.rs` (a `FileStore` in a temp dir supplies the bucket):

  - `registering_returns_a_stable_canonical_url`: files `Design Doc.md` and `notes/Open_Questions.md`; the URL matches `^cid:plan:files/[0-9a-f]{32}/design-doc$`; registering again, and registering the same files through a relative path and a `./` spelling with `cwd`, returns the same URL; reversing the order returns a different one.
  - `items_are_the_index_then_notes_with_file_line_content`: `load` returns two items; item 0 is `Index` with the plan URL, title from its `# ` heading, content equal to the file bytes; item 1 is `Note` with URL `<plan>/notes/open-questions` and title equal to the file name when it has no heading; `attachments` is empty.
  - `note_ids_are_unique_in_list_order`: `a/Notes.md`, `b/notes.md`, `c/NOTES.md` after an index give ids `notes`, `notes-2`, `notes-3`.
  - `editing_a_file_changes_only_that_items_revision`.
  - `a_missing_note_is_skipped_and_a_missing_index_fails`: delete the note → `load` returns one item and `item(note url)` is `NotFound`; delete the index → `load` is `NotFound`.
  - `bad_files_get_typed_errors`: a registered file replaced by a directory → `NotFound`; grown past `max_file_bytes` → `TooLarge`; rewritten as `b"\xff\xfe"` → `Read`.
  - `registration_refuses_bad_path_lists`: empty list, 65 paths, a duplicate through a symlink, a directory, a missing file; the error kinds above.
  - `only_registered_file_plans_resolve`: `item` and `load` are `NotFound` for `cid:plan:files/<32 zeros>/x`, for `cid:plan:pantheon%2Fdaedalus/ayLHiQ/some-plan`, for a registered plan's URL with a different slug, and for `<plan>/tasks/t1`.

- [ ] **Step 2: Run** `cargo nextest run -p harnx-review -E 'test(/plan_source::files/)'`. Expected: FAIL to compile.

- [ ] **Step 3: Implement `files.rs`** and the runtime wiring; delete `NoPlans` and update `plan_routes_answer_unavailable_until_file_plans_exist` from Task 3 to its lasting form: rename it `an_unlinked_file_plan_is_not_served` (register a plan, don't open a review, expect 404).

- [ ] **Step 4: Run.** Expected: PASS.

- [ ] **Step 5: Write the HTTP tests** in `tests/it/local_mode/file_plans.rs` (follow `tests/it/local_mode/plan_api.rs` for the plan routes, the `X-Review-Token` header and comment bodies). A helper links a plan the way `link_plan` will: `runtime.file_plans.register(..)`, then `runtime.store.open_plan_review(&ReviewTarget::Plan { plan_url }, &plan_page_url(base, &plan))`, storing the returned token in `local.plan_token`.

  - `a_file_plan_is_read_commented_and_submitted_in_the_browser_api`: `GET /api/plans/{plan}` lists both items; create a line comment on the note anchored at its current revision; submit; `GET .../feedback` returns the comment with its quoted lines.
  - `a_comment_on_an_edited_file_is_reported_stale`: comment, rewrite the file, `GET` again; the comment is reported the way a changed harnx plan item's comment is (copy the assertion from the matching test in `plan_api.rs`), and a new comment anchored at the old revision gets `plan_item_changed`.
  - `the_plan_page_needs_the_review_token`: without the token header the API answers the same 404 as an unknown plan.
  - `a_second_instance_on_the_same_store_serves_the_plan`: register and link through instance A, read through instance B with the same token.

- [ ] **Step 6: Run** `cargo nextest run -p harnx-review -E 'test(/local_mode::file_plans/) or test(/local_mode::file_store/)'`. Expected: PASS.

- [ ] **Step 7: Commit** `feat(review): review plans held in local files`.

---

### Task 5: Documentation, changeset and full verification

**Files:**
- Modify: `crates/harnx-review/README.md`, `docs/deployment/review.md`
- Create: `.changeset/review-file-store.md`

- [ ] **Step 1: README.** Under "Local mode", add a short subsection "File store": what `--store files` does and doesn't (no NATS, single user, no tools yet, no OAuth), `--store-dir`/`HARNX_REVIEW_STORE_DIR` and the default, that several local instances may share a directory, and that file plans are registered by the server, not by URL. Under "Bounds and storage", add the file store's layout (bucket directories, one record per file, `.lock`, `.revision`), how expiry and the hourly sweep work, and that there is no total size cap. Update the "Shared review state" paragraph written in pull request 1 to name both implementations.

- [ ] **Step 2: Deployment guide.** In "CLI flags and environment variables" add `--store` and `--store-dir` rows. In "Local mode (single-user tool server)" add a paragraph pointing to the README section and saying the NATS permissions in that guide don't apply to the file store. Do not touch the `text` block under `## NATS permissions` (a test parses it).

- [ ] **Step 3: Changeset.** Follow `docs/development/releases.md#changeset-files`; package `harnx-review`, minor: `harnx-review --store files keeps review state in a local directory and runs without NATS (single user, local mode). Plans held in local files can be reviewed once registered; the tools that register them arrive with the MCP mode.` Add a patch line for the session-link size check.

- [ ] **Step 4: Run the required pipeline** from `docs/development/verification.md`, in order: `cargo build --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, the stress runs from Tasks 2 and 3 again, `cargo xtask quality`, the changeset check. Expected: all clean, quality "0 added or made worse".

- [ ] **Step 5: Commit** `docs(review): describe the file store` with the changeset.

## Decisions and learnings

Written at delivery from the session's record, the branch's commits, the task and whole-branch reviews, and two independent reviews (Gemini and GPT).

### Decisions

- **The `link_plan` `paths` argument moved to the third pull request.** The design had it here. The developer approved the plan with this change. The tools aren't served with the file store until the MCP mode exists, so nothing could call it; `paths` will be accepted only with the file store, so a hosted deployment never reads server files for an agent.
- **The existing `nats_reviews` suite does not run on the file store.** The design said one fixture would run it on both stores. Decided by the agent while planning and approved with the plan: that fixture is two OAuth replicas with an agent on the NATS tool protocol, and the file store has neither. The shared contract tests run on both stores and new local-mode HTTP tests cover the review lifecycle on files.
- **A file plan item's revision is a 53-bit content hash, not 64-bit.** Decided by the agent before implementation. The browser sends the revision back as a JSON number, which is exact only up to 2^53, so a full hash would never match and every comment would be refused as stale.
- **`files.rs` was split into `files.rs`, `files/directory.rs` and `files/record.rs`; `runtime/backing.rs` was added.** The plan named fewer files. Decided by the agent: the quality gate's file-length limit outranks the plan's layout, and no exception marker was accepted.
- **A failed directory sync is logged and the write still succeeds.** Alternative: fail the write. Decided by the agent after the first hardening round made it an error: the record is already in place, and some filesystems refuse directory syncs, which would fail every write.
- **A key's next revision is one more than the larger of the bucket counter and the key's own stored revision,** and a delete brings a lagging counter up to date first. Added after the task review, so a counter file restored from a backup can't give a key a repeated or lower revision.
- **The sweep covers only the buckets this server opened.** The plan said every subdirectory with a `.lock` file. Changed after GPT's review: `--store-dir` may point at an existing directory, and an unrelated child with a `.lock` file could have had its temp files deleted.
- **Plan file reads don't re-check parent directories for links.** A reviewer suggested canonicalizing again at read time. Declined by the agent: only someone the user lets write to those directories can replace them. A link at the final path component is not followed.
- **The default store directory is under the local, non-roaming data directory.** The plan said the data directory. Changed after the whole-branch review: a store with lock files shouldn't roam on Windows; the path is the same on Linux.
- **The changeset is filed under `harnx`,** not `harnx-review` as the plan said, because the release tooling accepts only `harnx`, `pantheon` and `coding`.
- **Not fixed, by the agent's decision:** threading the write deadline into the rename (the NATS store has the same window between its check and its send); a separate durable high-water mark for revisions (reuse needs every key deleted and then the counter lost); `ReviewStore::sweep` stopping at the first record it can't read (it did so before this change, and the file store's own sweep still expires records).
- **Deferred to the third pull request,** where file plans first become reachable: renew a plan's record while its review is active; read each file at registration with the same limits and name the one that fails; tell an unreadable file from a missing one; log which item failed to read; stop a plan load once it passes the response limit; document the file-plan limits.

### Learnings

- In file mode the file store's own sweep is the only thing that reclaims disk. `ReviewStore::sweep` can't delete an expired document there, because an expired record already reads as absent, and it never touched viewed state or plan records. A process test now proves the startup sweep runs.
- Until non-test code used the new types, the quality gate reported them as dead, and an API marker only swapped that for a stale-marker finding. The findings cleared once startup used them, so a type added one task ahead of its first caller fails the gate in between.
- A record file must be read with a bound. Reading it whole before checking its size let one oversized file exhaust memory during the startup sweep, with no request involved.
- Opening the lock file doesn't show that a bucket directory is writable. Startup now creates and removes a temp file in each bucket.
- On Windows a rename blocked by another process holding the file is a sharing violation (OS error 32), which Rust does not report as `PermissionDenied`, so a retry keyed on that kind never fires for the case it was written for. Not compiled or run on Windows locally.
- `O_NOFOLLOW` reports a link swapped in between the metadata check and the open as `ELOOP`, not as a missing file.
- Docs text placed mid-section can change what the next sentence means: the file-store block landed just before a sentence about cache locks, which then read as describing the store.
