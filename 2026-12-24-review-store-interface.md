# Review Store Interface (PR 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Put `harnx-review`'s review state (documents, viewed state, registrations, live invalidation) behind a small key-value trait with NATS as its only implementation, changing no behavior.

**Architecture:** A new `reviews::bucket` module defines `KvBucket` and `KeyWatch`. `reviews::bucket::nats` implements them by moving today's NATS calls (leader reads, checked CAS, header-only push consumer) behind the trait unchanged. `ReviewBucket`, `ReviewStore`, viewed state, `Registrations` and the events stream then depend only on the trait. Tools, delivery, plan source, auth storage and `Runtime` keep their NATS handles; later pull requests deal with those.

**Tech Stack:** Rust, `async-trait`, `async-nats` JetStream KV, `harnx_nats_common::{cas, leader_reads}`, `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-24-review-other-harnesses-design.md` (section "1. Store interface"). This plan covers only pull request 1 of the four listed there.

## Global Constraints

- No behavior change: every existing test in `crates/harnx-review/tests/it` passes unmodified, except where a test reaches into a field this plan removes.
- Bucket names, key formats, record size limits, TTL policy and error codes (`review_conflict`, the `gone` and `unavailable` errors) stay exactly as they are.
- Delete markers stay visible to callers as `Entry { value: None }`; `open_document` and viewed state recreate a deleted key by passing the marker's revision.
- All paths below are relative to `crates/harnx-review/`.
- Keep the `// SPDX-License-Identifier: MIT OR Apache-2.0` header on every new file.
- No issue numbers in code comments. No AI attribution lines in commits. Conventional Commits.
- Never commit anything under `docs/superpowers/`.
- No changeset: nothing user-visible changes. If `cargo xtask` reports one is required, stop and report rather than inventing user-facing text.
- Verification is the pipeline in `docs/development/verification.md`; run `cargo build --workspace --bins` before nextest. Tests need `nats-server` (see the crate README's "Verify" section; run `asdf install` if the shim reports no version).
- Use `cargo nextest run`, never `cargo test`.

## Review Focus

- A key deleted and then recreated: the recreate must succeed on the first attempt using the marker's revision, not loop to `review_conflict`. (Task 1 contract test `recreate_after_delete_uses_the_marker_revision`.)
- A write whose deadline has passed must fail as `Expired` even when the revision matches, on every resend. (Task 1 `update_past_its_deadline_is_refused`.)
- A watch must not lose a change that arrives while the caller is cancelled between receiving and acknowledging it. (Task 4 keeps the retained-ack logic verbatim; existing `tests/it/nats_reviews/events` cover it and must pass unmodified.)
- Dropping a watch must release its stream permit only after the consumer is deleted. (Task 4; existing stream-limit tests in `tests/it/nats_reviews/events` and `throttle.rs`.)
- Listing registrations while one row is unreadable must skip that row and return the rest. (Task 3; existing delivery and registration tests.)

---

## File Structure

- Create `src/reviews/bucket.rs`: `Entry`, `Unavailable`, `UpdateError`, `DeleteOutcome`, `KvBucket`, `KeyWatch`. No NATS imports.
- Create `src/reviews/bucket/nats.rs`: `NatsBucket` (implements `KvBucket`) and `NatsWatch` (implements `KeyWatch`).
- Modify `src/reviews.rs`: `pub mod bucket;`.
- Modify `src/reviews/storage.rs`: `ReviewBucket` holds `Arc<dyn KvBucket>`.
- Modify `src/reviews/store.rs`, `src/reviews/viewed.rs`: no `async_nats` types except in `ReviewStore::open`.
- Modify `src/reviews/registrations.rs`: no `async_nats` types except in `Registrations::open`.
- Modify `src/reviews/events.rs`; delete `src/reviews/events/watch.rs` (its body moves to `bucket/nats.rs`).
- Create `tests/it/kv_contract.rs`; modify `tests/it/main.rs` to add `mod kv_contract;`.

---

### Task 1: The trait and its NATS implementation (get, update, put, delete, keys)

**Files:**
- Create: `src/reviews/bucket.rs`, `src/reviews/bucket/nats.rs`
- Modify: `src/reviews.rs`
- Test: `tests/it/kv_contract.rs`, `tests/it/main.rs`

**Interfaces:**
- Produces (all `pub`, in `harnx_review::reviews::bucket`):

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry { pub revision: u64, pub value: Option<bytes::Bytes> }
impl Entry { pub fn is_live(&self) -> bool }          // value.is_some()

#[derive(Debug)] pub struct Unavailable;
#[derive(Debug)] pub enum UpdateError { Conflict, Expired, Unavailable }
#[derive(Debug, PartialEq, Eq)] pub enum DeleteOutcome { Deleted, Conflict }

#[async_trait]
pub trait KvBucket: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable>;
    async fn update(&self, key: &str, value: Bytes, expected: u64,
        not_after: Option<chrono::DateTime<chrono::Utc>>) -> Result<u64, UpdateError>;
    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable>;
    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable>;
    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable>;
}
```

```rust
// harnx_review::reviews::bucket::nats
pub struct NatsBucket { /* kv::Store, jetstream::Context */ }
impl NatsBucket {
    pub async fn open(js: &jetstream::Context, name: &str, ttl: Duration,
        record_bytes: usize, bucket_bytes: i64, replicas: usize) -> anyhow::Result<Self>;
}
```

`Bytes` is `bytes::Bytes`. Depend on the `bytes` crate directly (`bytes.workspace = true`, adding it to the workspace manifest if it isn't there); don't reach it through an `async_nats` re-export, which would put NATS back in the trait.

- [ ] **Step 1: Write the failing contract tests** in `tests/it/kv_contract.rs`. One `pub async fn` per behavior taking `Arc<dyn KvBucket>`, so pull request 2 can run the same functions against the file store, plus `#[tokio::test]` wrappers that open a `NatsBucket` named `kv_contract_<random>` on `ReviewFixture::new().await.auth.js` with `ttl` 60 s, `record_bytes` 4096, `bucket_bytes` 1 MiB, `replicas` 1.

```rust
pub async fn absent_key_reads_none(b: Arc<dyn KvBucket>) {
    assert_eq!(b.get("a.b").await.unwrap(), None);
}
pub async fn create_then_update_checks_the_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    assert!(r1 > 0);
    assert!(matches!(b.update("k", "x".into(), 0, None).await, Err(UpdateError::Conflict)));
    assert!(matches!(b.update("k", "x".into(), r1 + 99, None).await, Err(UpdateError::Conflict)));
    let r2 = b.update("k", "two".into(), r1, None).await.unwrap();
    assert!(r2 > r1);
    let e = b.get("k").await.unwrap().unwrap();
    assert_eq!((e.revision, e.value.as_deref()), (r2, Some(&b"two"[..])));
}
pub async fn update_past_its_deadline_is_refused(b: Arc<dyn KvBucket>) {
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    assert!(matches!(b.update("k", "v".into(), 0, Some(past)).await, Err(UpdateError::Expired)));
    assert_eq!(b.get("k").await.unwrap(), None);
}
pub async fn delete_only_at_the_expected_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    let r2 = b.update("k", "two".into(), r1, None).await.unwrap();
    assert_eq!(b.delete("k", r1).await.unwrap(), DeleteOutcome::Conflict);
    assert_eq!(b.delete("k", r2).await.unwrap(), DeleteOutcome::Deleted);
    assert_eq!(b.delete("k", r2).await.unwrap(), DeleteOutcome::Deleted); // already gone
    assert!(!b.get("k").await.unwrap().is_some_and(|e| e.is_live()));
}
pub async fn recreate_after_delete_uses_the_marker_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    b.delete("k", r1).await.unwrap();
    let expected = b.get("k").await.unwrap().map_or(0, |e| e.revision);
    let r2 = b.update("k", "again".into(), expected, None).await.unwrap();
    assert!(r2 > r1);
}
pub async fn put_overwrites_and_keys_lists_by_prefix(b: Arc<dyn KvBucket>) {
    b.put("r.1.s.a", "1".into()).await.unwrap();
    b.put("r.1.s.a", "2".into()).await.unwrap();
    b.put("r.1.s.b", "3".into()).await.unwrap();
    b.put("r.2.s.a", "4".into()).await.unwrap();
    let mut keys = b.keys("r.1.s.").await.unwrap();
    keys.sort();
    assert_eq!(keys, ["r.1.s.a", "r.1.s.b"]);
    assert_eq!(b.get("r.1.s.a").await.unwrap().unwrap().value.as_deref(), Some(&b"2"[..]));
    assert_eq!(b.keys("").await.unwrap().len(), 3);
}
```

- [ ] **Step 2: Run them and confirm they fail to compile** (`reviews::bucket` does not exist).

Run: `cargo nextest run -p harnx-review -E 'test(kv_contract)'`

- [ ] **Step 3: Write `src/reviews/bucket.rs`** with the types and trait above, and `pub mod nats;`. Add `pub mod bucket;` to `src/reviews.rs`.

- [ ] **Step 4: Implement `NatsBucket`** in `src/reviews/bucket/nats.rs` by moving code, not rewriting it:
  - `open`: the body of `ReviewBucket::open` (`crate::kv::open_review_bucket` with `ReviewKvPolicy`), keeping the `jetstream::Context` for `keys`.
  - `get`: `leader_reads::retry_transient(|| leader_reads::entry(&kv, key))`; map `Operation::Put` to `value: Some(..)`, anything else to `value: None`, keeping the revision.
  - `update`: `cas::update_checked` exactly as in `ReviewBucket::write_before`; the check closure returns an error when `not_after` has passed. Map the check failure to `Expired`, `WrongLastRevision` to `Conflict`, everything else to `Unavailable`.
  - `put`: `kv.put`.
  - `delete`: the body of `ReviewBucket::delete` (`delete_expect_revision`, then on failure reread: not live → `Deleted`, different revision → `Conflict`, same revision → `Unavailable`).
  - `keys`: `leader_reads::subjects(&js, "KV_<bucket>", "$KV.<bucket>.<prefix>>")` and strip the subject prefix. Registrations today filter with `<prefix>*` (one token); an empty or dotted prefix must return every key beneath it, so use `>` and, when `prefix` does not end in `.`, filter the stripped keys with `starts_with(prefix)`. Check `leader_reads::subjects` for how it treats the filter before choosing.

- [ ] **Step 5: Run the contract tests and confirm they pass.**

Run: `cargo nextest run -p harnx-review -E 'test(kv_contract)'`
Expected: 6 passed.

- [ ] **Step 6: Commit** `refactor(review): add a key-value interface for review state`.

---

### Task 2: Review documents and viewed state on the trait

**Files:**
- Modify: `src/reviews/storage.rs`, `src/reviews/store.rs`, `src/reviews/viewed.rs`

**Interfaces:**
- Consumes: `KvBucket`, `Entry`, `UpdateError`, `DeleteOutcome`, `NatsBucket::open` from Task 1.
- Produces:

```rust
// storage.rs
pub(super) struct ReviewBucket { pub(super) kv: Arc<dyn KvBucket>, max_bytes: usize }
impl ReviewBucket {
    pub fn new(kv: Arc<dyn KvBucket>, max_bytes: usize) -> Self;
    pub fn max_bytes(&self) -> usize;
    pub async fn entry(&self, key: &str) -> Result<Option<Entry>>;       // may be a marker
    pub fn decode<T: DeserializeOwned>(&self, entry: &Entry) -> Result<T>; // marker → unavailable()
    pub async fn write<T: Serialize>(&self, key: &str, value: &T, revision: u64) -> Result<u64>;
    pub async fn write_before<T: Serialize>(&self, key: &str, value: &T, revision: u64,
        expires: Option<DateTime<Utc>>) -> Result<u64>;
    pub async fn delete(&self, key: &str, revision: u64) -> Result<bool>;
    pub async fn keys(&self, prefix: &str) -> Result<Vec<String>>;
}
pub(super) const BUCKET_BYTES: i64 = 128 * 1024 * 1024;

// store.rs
impl ReviewStore {
    /// Unchanged signature: opens the two NATS buckets and calls `with_buckets`.
    pub async fn open(js: &jetstream::Context, replicas: usize, policy: ReviewPolicy)
        -> anyhow::Result<Arc<Self>>;
    pub fn with_buckets(docs: Arc<dyn KvBucket>, viewed: Arc<dyn KvBucket>,
        policy: ReviewPolicy) -> anyhow::Result<Arc<Self>>;
}
```

`ReviewStore` keeps its `client` field in this task (Task 4 removes it); `with_buckets` is completed there. In this task `with_buckets` may be private and take the client as an extra argument.

- [ ] **Step 1: Rework `ReviewBucket`.** Error mapping stays what it is today: `Unavailable` → `super::unavailable()`, `UpdateError::Conflict` → `super::conflict()`, `UpdateError::Expired` → `super::gone()`, oversize value → the existing `Error::limit` text, `DeleteOutcome::Conflict` → `Ok(false)`. Move the `review_write_deadline` unit test to `bucket/nats.rs` next to the check it now covers.
- [ ] **Step 2: Update callers.** In `store.rs` and `viewed.rs` replace every `.filter(|e| e.operation == kv::Operation::Put)` with `.filter(|e| e.is_live())` and every `kv::Entry` with `Entry`. Leave every `entry.map_or(0, |e| e.revision)` exactly as written: it must keep using a marker's revision. `sweep` iterates `self.docs.keys("")`.
- [ ] **Step 3: Confirm `store.rs` and `viewed.rs` import nothing from `async_nats` except what `ReviewStore::open` and the `client` field need.**

Run: `grep -n "async_nats\|kv::" src/reviews/store.rs src/reviews/viewed.rs src/reviews/storage.rs`
Expected: hits only in `ReviewStore::open` and the `client` field.

- [ ] **Step 4: Run the review-state tests.**

Run: `cargo build --workspace --bins && cargo nextest run -p harnx-review -E 'test(nats_reviews) | test(local_mode) | test(kv_contract)'`
Expected: all pass, with no test file edited.

- [ ] **Step 5: Commit** `refactor(review): read and write review documents through the interface`.

---

### Task 3: Registrations on the trait

**Files:**
- Modify: `src/reviews/registrations.rs`

**Interfaces:**
- Consumes: `ReviewBucket::{new, entry, decode, keys}`, `BUCKET_BYTES`, `KvBucket::put`.
- Produces:

```rust
impl Registrations {
    /// Unchanged signature.
    pub async fn open(js: &jetstream::Context, replicas: usize, retention: Duration)
        -> anyhow::Result<Self>;
    pub fn with_bucket(bucket: Arc<dyn KvBucket>) -> Self;
}
```

Every other public method keeps its signature.

- [ ] **Step 1: Replace the NATS calls.** `put_key` uses `bucket.kv.put`. `list_prefix` uses `bucket.keys(prefix)` and then reads each key as today (`join_all` of `entry`, `row` to skip deleted, failed and unreadable rows with the same log lines). `get_key` and `row` use `Entry::is_live`. Remove the `js` field, `SUBJECT_PREFIX` and `keys_of`; if `keys_of` has unit tests, move the cases that still mean something to a test of `NatsBucket::keys` prefix stripping in `bucket/nats.rs`.
- [ ] **Step 2: Run the tests that exercise linking and delivery.**

Run: `cargo nextest run -p harnx-review -E 'test(local_mode) | test(nats_reviews) | test(delivery) | test(registrations)'`
Expected: all pass, no test file edited.

- [ ] **Step 3: Commit** `refactor(review): keep session links behind the interface`.

---

### Task 4: Live invalidation on the trait; `ReviewStore` without a NATS client

**Files:**
- Modify: `src/reviews/bucket.rs`, `src/reviews/bucket/nats.rs`, `src/reviews/events.rs`, `src/reviews/store.rs`, `README.md`
- Delete: `src/reviews/events/watch.rs`
- Test: `tests/it/kv_contract.rs`

**Interfaces:**
- Produces:

```rust
// bucket.rs
#[async_trait]
pub trait KeyWatch: Send {
    /// Resolves once per change to the key. An error means the watch is dead: the caller
    /// must close its stream so the client rereads.
    async fn changed(&mut self) -> Result<(), Unavailable>;
}
// added to KvBucket
async fn watch(&self, key: &str, permit: Arc<tokio::sync::OwnedSemaphorePermit>)
    -> Result<Box<dyn KeyWatch>, Unavailable>;

// store.rs: now public, no client argument
pub fn with_buckets(docs: Arc<dyn KvBucket>, viewed: Arc<dyn KvBucket>,
    policy: ReviewPolicy) -> anyhow::Result<Arc<Self>>;
```

The permit is held by the watch and released only after its cleanup finishes, as `WatchCleanup` does today.

- [ ] **Step 1: Add the failing contract test.**

```rust
pub async fn watch_reports_each_change_to_its_key_only(b: Arc<dyn KvBucket>) {
    let permit = Arc::new(Arc::new(tokio::sync::Semaphore::new(1)).acquire_owned().await.unwrap());
    let mut w = b.watch("k", permit).await.unwrap();
    b.put("other", "x".into()).await.unwrap();
    b.put("k", "1".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.changed()).await.unwrap().unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), w.changed()).await.is_err());
    b.put("k", "2".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.changed()).await.unwrap().unwrap();
}
```

Run: `cargo nextest run -p harnx-review -E 'test(kv_contract)'` — expected: compile failure, no `watch`.

- [ ] **Step 2: Move `events/watch.rs` into `bucket/nats.rs`** as `NatsWatch` (was `InvalidationWatch`) with `WatchCleanup`, the constants `WATCH_HEARTBEAT` and `WATCH_SILENCE`, and the comments. The consumer config, the retained-ack loop in `changed` and the `Drop` cleanup are moved verbatim; only the error type changes to `Unavailable`. `NatsBucket` gains the `async_nats::Client` it needs (from `js.client()` in `open`).
- [ ] **Step 3: Update `events.rs`.** `open_watches` calls `store.docs.kv.watch(&key, permit.clone())` and `store.viewed.kv.watch(...)`; the two watch fields become `Box<dyn KeyWatch>`; map `Unavailable` to `super::unavailable()` where `changed` is awaited. Nothing else in the session loop changes.
- [ ] **Step 4: Remove `ReviewStore::client`** and finish `with_buckets`. `ReviewStore::open` becomes: validate policy, open two `NatsBucket`s (`harnx_review_documents` with `REVIEW_BYTES`, `harnx_review_viewed` with `VIEWED_BYTES`, both `policy.retention` and `BUCKET_BYTES`), call `with_buckets`.
- [ ] **Step 5: Run the contract and events tests, then stress the timing-sensitive ones.**

Run: `cargo nextest run -p harnx-review -E 'test(kv_contract) | test(events) | test(throttle)'`
Then: `cargo nextest run -p harnx-review -E 'test(watch_reports_each_change) | test(events)' --stress-count 20`
Expected: all pass in every run.

- [ ] **Step 6: Document the seam.** In `README.md` under "Shared review state", add one short paragraph: review documents, viewed state and session links are read and written through `reviews::bucket::KvBucket`; NATS is the only implementation; the contract any implementation must meet is `tests/it/kv_contract.rs`.
- [ ] **Step 7: Run the full verification pipeline** from `docs/development/verification.md` (build, format, Clippy with `-D warnings`, `cargo xtask test`, `cargo xtask quality`, changeset check). The quality gate must not get worse; if moving the watch code raises a finding in `bucket/nats.rs`, split the watch into `src/reviews/bucket/nats/watch.rs`.
- [ ] **Step 8: Commit** `refactor(review): watch review changes through the interface`.

---

## After this plan

Pull request 2 (file store and file-backed plans) starts from the updated default branch once this one merges, with its own plan. It implements `KvBucket` for a directory of files and runs the `tests/it/kv_contract.rs` functions against it.

## Decisions and learnings

Written from the planning conversation, the branch's commits, the per-task and whole-branch reviews, and two independent model reviews run before delivery.

### Decisions

- **Put the interface at the key-value level, not at the review-store level.** The alternative was an interface of review operations ("save comment", "submit") with a second implementation of each, which would have left the NATS code alone but duplicated the concurrency and validation rules. A CLI-only front end with no MCP was also considered and set aside. The developer chose the key-value interface. Reason: one implementation of the review rules, two stores.
- **Delete markers stay visible as an entry with no value.** The first sketch hid deleted keys from callers. The agent changed it while planning, because `open_document` and viewed state recreate a deleted key by passing the marker's revision, so hiding markers would have changed that write on NATS.
- **`NatsBucket::open` takes one `BucketPolicy` value.** The plan gave it six parameters, which failed the quality gate's limit of five. Decided by the agent during the last task.
- **`KeyWatch` is `Send + Sync`, not `Send`.** The events session holds its watches across an await in a spawned task. Decided by the agent.
- **The watch contract is "one or more changes since the last return", not "once per change".** The whole-branch review pointed out that NATS redelivers and a polling store merges quick writes, so neither could meet the stricter wording. Decided by the agent; the trait docs are what the file store is built against.
- **Six more contract tests were added before delivery** (concurrent writers, delete racing update, absent-key edges, watch on update and delete, cancellation, permit lifetime). The whole-branch review found the first set would pass a store that got concurrent writes wrong. Decided by the agent.
- **The watch's cleanup is spawned on the runtime it was opened on, and `NatsBucket::open` refuses a record limit that doesn't fit the broker's i32.** Both came from an independent review, now that these are public. Decided by the agent.
- **The trait's error types implement `Display` and `Error`, and its docs spell out the key grammar and that revisions only grow.** From the second independent review. Decided by the agent. The same review suggested dropping `Sync` from `KeyWatch`; that was declined because the events session doesn't compile without it.
- **Deferred to the file-store pull request:** a size check on session-link writes (adding it now would change which error an oversized row gets on NATS), and three contract-test refinements from the last re-review (one watch test is stricter than the corrected docs; the cancellation test misses a change in flight; a repeated update notification can stand in for a delete). Decided by the agent; recorded in the design.
- **Accepted as they are:** the expiry sweep lists keys in one leader read where it used to stream them, so a listing failure skips the whole tick; session-link listing uses a plain string prefix, wider than the old one-token subject filter; a random-source failure while opening a watch answers 503 where it answered 500.
- **No changeset.** Nothing user-visible changes. Decided by the agent from the repository's rule.

### Learnings

- NATS KV keeps a marker for a deleted key, and a recreate must pass the marker's revision, not 0. Any other store has to either do the same or accept 0 for a deleted key; the shared contract test reads the revision to use and so allows both.
- A subject listing includes keys whose latest record is a delete or expiry marker, so anything listing keys must read each one and skip the ones that aren't live.
- Session links and viewed state are removed only by the bucket's maximum age. The interface has no TTL parameter, so expiry is an obligation on each implementation, and the docs now say so.
- The independent review tool skips test files and Markdown, so the contract tests and the README change were covered only by the in-session reviews.
- An independent reviewer noted that if an authorization deadline cancels the events session while it is replacing a failed watch, the loop can poll the old watch again until the next reconcile tick. The code is unchanged by this work and was left alone.
