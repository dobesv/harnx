# Session Listeners and Session Follower Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a frontend be told when a session starts running, and follow that session from a saved position without loading its whole log.

**Architecture:** A listener is a name stored in a reserved extension of the session's metadata. When a worker has prepared a claimed run, it publishes an empty notice per listener to one JetStream stream that keeps only the newest notice per listener and session. `SessionFollower` wraps the existing private log follower, merges live events, and reports when no worker holds the session.

**Tech Stack:** Rust, Tokio, async-nats (JetStream), serde, nextest.

**Spec:** `docs/superpowers/specs/2026-12-27-slack-gateway-design.md` ("Keeping a thread in sync"). This plan covers step 1 of its "Order of work" only.

## Global Constraints

- Everything lives in `crates/harnx-runtime`. No Slack-specific names or behavior.
- Never add a typed field to `SessionMetadata`; use an extension namespace.
- No new `SessionLogEntry` variant.
- A failed or slow notice must never fail or delay a run.
- The follower must not reload or copy the whole log, and must hold no entry after returning it.
- `anyhow::Result`, Tokio I/O, SPDX header `// SPDX-License-Identifier: MIT OR Apache-2.0` on new files.
- No issue numbers in code comments. No AI attribution in commits.
- Never `git stash`. Never commit `docs/superpowers/`. Stage files by name.
- Tests use `cargo nextest run`, never `cargo test`. Broker tests return early when `nats-server` is missing, as existing ones do.
- Existing followers (`NatsSession`, A2A, serve) are not changed.

## Review Focus

- A notice arrives while an earlier one for the same session is still being handled: the later one is delivered too (Task 2).
- A caller wraps `next()` in a timer and drops it repeatedly: no entry or live event is lost (Task 5).
- The session is deleted while it's being followed: the follower returns an error and doesn't wait forever (Task 6).
- The session is deleted and created again between two follows: the saved position is refused, not applied to the new log (Task 4).
- An entry can't be decoded, for example one from a newer harnx: it's skipped and the position moves past it (Task 4).

## Files

| File | Responsibility |
| --- | --- |
| Create `src/nats_session_metadata/session_listeners.rs` | listener names in metadata: read, add, remove |
| Create `src/session_notices.rs` | the notice stream, publishing, a listener's consumer |
| Create `src/nats_worker/listener_notices.rs` | send notices for a claimed run, detached |
| Create `src/session_follower.rs` and `src/session_follower/tests.rs` | public follower, positions, idle detection |
| Create `tests/it/session_listeners.rs` | real worker: notices and following |
| Modify `src/nats_session_metadata.rs`, `initializer.rs`, `model.rs`, `view.rs`, `store/extension_validation.rs` | wire in the namespace |
| Modify `src/nats_worker/daemon_runtime.rs` (`prepare_claimed_activation`) | call the notice sender |
| Modify `src/nats_session_log.rs`, `follow.rs`, `ended.rs` | make the log identity and end reason public |
| Modify `src/lib.rs`, `tests/it/main.rs` | declare modules |

Paths are under `crates/harnx-runtime/`.

---

### Task 1: Listeners in session metadata

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_metadata/session_listeners.rs` (tests inline)
- Modify: `nats_session_metadata.rs`, `nats_session_metadata/{initializer,model,view}.rs`, `nats_session_metadata/store/extension_validation.rs`

**Interfaces:**
- Consumes: `SessionMetadataStore::patch`, as `tool_context.rs` uses it.
- Produces, re-exported from `nats_session_metadata`:

```rust
pub const SESSION_LISTENERS_NAMESPACE: &str = "dev.harnx.session_listeners";
pub fn validate_listener_name(name: &str) -> Result<()>; // 1-64 of [A-Za-z0-9_-]
pub fn session_listeners(metadata: &SessionMetadata) -> Result<BTreeSet<String>>;
impl SessionMetadataStore {
    pub async fn add_session_listener(&self, storage_key: &str, name: &str) -> Result<MetadataRecord>;
    pub async fn remove_session_listener(&self, storage_key: &str, name: &str) -> Result<MetadataRecord>;
}
impl SessionInitializer {
    pub fn with_listener(self, name: &str) -> Result<Self>;
}
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_listener_given_at_creation_is_in_the_first_record() {
    let init = SessionInitializer::named("a", Default::default()).with_listener("slack").unwrap();
    let metadata = SessionMetadata::new("s", init);
    assert_eq!(session_listeners(&metadata).unwrap(), BTreeSet::from(["slack".to_string()]));
    assert_eq!(metadata.extensions[SESSION_LISTENERS_NAMESPACE], json!({"version": 1, "names": ["slack"]}));
}

#[test]
fn a_session_has_no_listeners_by_default() {
    let metadata = SessionMetadata::new("s", SessionInitializer::named("a", Default::default()));
    assert!(session_listeners(&metadata).unwrap().is_empty());
    assert!(!metadata.extensions.contains_key(SESSION_LISTENERS_NAMESPACE));
}

#[test]
fn listener_names_are_one_subject_token() {
    for bad in ["", "a.b", "a b", "*", ">", &"x".repeat(65)] {
        assert!(validate_listener_name(bad).is_err(), "{bad}");
    }
    validate_listener_name("slack-gateway_1").unwrap();
}

// broker test
async fn listeners_are_added_once_and_removed() {
    // create a session, then:
    store.add_session_listener(&key, "slack").await.unwrap();
    store.add_session_listener(&key, "slack").await.unwrap();
    let record = store.add_session_listener(&key, "other").await.unwrap();
    assert_eq!(session_listeners(&record.metadata).unwrap().len(), 2);
    store.remove_session_listener(&key, "slack").await.unwrap();
    let record = store.remove_session_listener(&key, "other").await.unwrap();
    assert!(!record.metadata.extensions.contains_key(SESSION_LISTENERS_NAMESPACE));
}

// broker test
async fn clients_cannot_write_or_see_listeners() {
    let error = store.replace_extension(&key, SESSION_LISTENERS_NAMESPACE, json!({})).await.unwrap_err();
    assert!(error.to_string().contains("reserved"));
    let redacted = serde_json::to_value(RedactedSessionMetadata::new(record, None)).unwrap();
    assert!(redacted["extensions"].get(SESSION_LISTENERS_NAMESPACE).is_none());
}
```

- [ ] **Step 2: Run them and see them fail to compile**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_listeners::/)'`
Expected: build error, `session_listeners` not found.

- [ ] **Step 3: Implement the interface above**

Model the file on `tool_context.rs`: a private serde struct `{ version: u32, names: BTreeSet<String> }` with version 1, an error naming the namespace when decoding fails, and the extension removed when `names` is empty. `SessionInitializer` gets `pub(super) listeners: BTreeSet<String>`, empty in `for_agent`; `SessionMetadata::new` writes the extension only when it isn't empty. Add the namespace to `validate_mutable_namespace` and to the removals in `RedactedSessionMetadata::new`. Child sessions must not inherit listeners; since nothing copies this extension, no code is needed.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_listeners::/) | test(/nats_session_metadata/)'`
Expected: PASS, with a nonzero test count.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/nats_session_metadata.rs crates/harnx-runtime/src/nats_session_metadata
git commit -m "feat(runtime): record listeners in session metadata"
```

---

### Task 2: The notice stream

**Files:**
- Create: `crates/harnx-runtime/src/session_notices.rs` (tests inline)
- Modify: `crates/harnx-runtime/src/lib.rs` (`pub mod session_notices;`)

**Interfaces:**
- Consumes: `validate_listener_name` (Task 1).
- Produces:

```rust
pub const STREAM: &str = "HARNX_SESSION_NOTICES";
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub fn subject(listener: &str, storage_key: &str) -> Result<String>; // harnx.session_notices.<listener>.<storage_key>
pub fn storage_key_of(subject: &str) -> Option<&str>;
pub async fn ensure(js: &jetstream::Context, replicas: usize) -> Result<Stream>;
pub async fn publish(js: &jetstream::Context, replicas: usize, listener: &str, storage_key: &str) -> Result<()>;
pub async fn consumer(js: &jetstream::Context, replicas: usize, listener: &str) -> Result<Consumer<pull::Config>>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_subject_names_the_listener_and_session() {
    assert_eq!(subject("slack", "abc123").unwrap(), "harnx.session_notices.slack.abc123");
    assert_eq!(storage_key_of("harnx.session_notices.slack.abc123"), Some("abc123"));
    assert_eq!(storage_key_of("harnx.session_notices.slack"), None);
    assert_eq!(storage_key_of("sessions.abc123.events"), None);
    assert!(subject("a.b", "abc123").is_err());
}
```

Broker tests, using `cohort_test_support::broker`, each pulling with a bounded `fetch`:

| Test | Assertion |
| --- | --- |
| `repeated_notices_collapse_into_one` | publish 3 times for one session, then fetch: exactly 1 message |
| `a_notice_sent_while_one_is_being_handled_is_delivered` | publish, fetch without acking, publish, fetch: a second message arrives; ack both; a third fetch is empty |
| `each_listener_gets_its_own_notice` | publish to `one` and `two`; each consumer gets 1 |
| `two_processes_share_a_listeners_notices` | two `consumer(.., "slack")` handles, notices for 2 sessions: together they get 2 messages with different storage keys |
| `a_notice_sent_before_the_consumer_exists_is_delivered` | publish, then create the consumer, then fetch: 1 message |
| `an_incompatible_stream_is_refused` | create `HARNX_SESSION_NOTICES` with `max_messages_per_subject: 5`; `ensure` fails and names the stream |

- [ ] **Step 2: Run them and see them fail to compile**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_notices::/)'`
Expected: build error.

- [ ] **Step 3: Implement**

Stream: subjects `["harnx.session_notices.*.*"]`, `RetentionPolicy::Limits`, `DiscardPolicy::Old`, `max_messages_per_subject: 1`, `max_age: MAX_AGE`, file storage, `num_replicas: replicas`. Limits retention, not work-queue: a listener with no consumer yet must not lose notices.

`ensure` uses `get_or_create_stream` with attempts bounded at 2, 4 and 8 seconds, retrying only on a timeout, because a lookup racing a stream's creation can go unanswered (`docs/development/nats.md`). It checks subjects, retention and `max_messages_per_subject` on the result, and doesn't raise replicas on an existing stream.

`publish` sends an empty payload and waits for the ack. `consumer` is a durable named after the listener, filter `harnx.session_notices.<listener>.*`, `DeliverPolicy::All`, explicit acks, 30-second ack wait, unlimited deliveries.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_notices::/)'`
Expected: 7 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/session_notices.rs crates/harnx-runtime/src/lib.rs
git commit -m "feat(runtime): add a coalescing stream of session notices"
```

---

### Task 3: Workers send a notice when a run starts

**Files:**
- Create: `crates/harnx-runtime/src/nats_worker/listener_notices.rs`, `crates/harnx-runtime/tests/it/session_listeners.rs`
- Modify: `crates/harnx-runtime/src/nats_worker.rs` (module), `crates/harnx-runtime/src/nats_worker/daemon_runtime.rs` (`prepare_claimed_activation`), `crates/harnx-runtime/tests/it/main.rs`

**Interfaces:**
- Consumes: `session_listeners` (Task 1), `session_notices::{publish, consumer, storage_key_of}` (Task 2).
- Produces: `pub(super) fn send_listener_notices(js: &jetstream::Context, replicas: usize, metadata: &SessionMetadata)`, which returns at once.

- [ ] **Step 1: Write the failing integration tests**

Use `worker::{require_nats_server, local_nats_runtime_config, spawn_worker_daemon_with_call_fn, counting_stub_call_fn}`. Create the session with `SessionMetadataStore::create` before opening it. Copy how `nats_worker_web_session_url.rs` builds a `NatsSession` and calls `enqueue_text`.

| Test | Assertion |
| --- | --- |
| `a_run_notifies_the_sessions_listener` | session made `.with_listener("test")`, `enqueue_text("hi")`: a notice arrives within `CI_SAFE_TIMEOUT` whose `storage_key_of` is the session's key |
| `a_prompt_to_an_idle_session_notifies_again` | ack the first notice, `wait_for_worker_session_cleanup`, enqueue from a second `NatsSession`: another notice arrives |
| `a_session_without_listeners_sends_nothing` | enqueue and wait until the call counter is 1 and cleanup is done: `get_stream("HARNX_SESSION_NOTICES")` is an error, so nothing was created |
| `a_broken_notice_stream_does_not_stop_the_run` | create an incompatible `HARNX_SESSION_NOTICES` first, enqueue with a listener: the call counter reaches 1 |

- [ ] **Step 2: Run them and see the first two fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_listeners::a_/)'`
Expected: the first two time out waiting for a notice.

- [ ] **Step 3: Implement `send_listener_notices` and call it**

Read the listeners from `metadata`. If there are none, return without touching NATS. Otherwise `tokio::spawn` one task that publishes each notice in turn, bounded at 20 seconds overall. Log failures, including an undecodable extension, with `log::warn!` and the storage key.

Call it in `prepare_claimed_activation` straight after `prepare_controlled_agent` succeeds, with `&agent.metadata` and `self.lease.replicas`. The lease is already held there, so whoever gets the notice sees a running session, and the metadata is already loaded. Every claim passes this point, including a resumed approval and a takeover after a crash.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo build --workspace --bins`, then `cargo nextest run -p harnx-runtime -E 'test(/session_listeners::/)'`
Expected: PASS, with a nonzero test count.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/nats_worker.rs crates/harnx-runtime/src/nats_worker/listener_notices.rs crates/harnx-runtime/src/nats_worker/daemon_runtime.rs crates/harnx-runtime/tests/it/main.rs crates/harnx-runtime/tests/it/session_listeners.rs
git commit -m "feat(runtime): notify a session's listeners when a run starts"
```

---

### Task 4: Follow a session's entries from a saved position

**Files:**
- Create: `crates/harnx-runtime/src/session_follower.rs`, `crates/harnx-runtime/src/session_follower/tests.rs`
- Modify: `crates/harnx-runtime/src/lib.rs`, `crates/harnx-runtime/src/nats_session_log.rs`, `nats_session_log/{follow,ended}.rs`

**Interfaces:**
- Consumes: `NatsSessionLog::follow_after(&client, after, same_as)`, `Follower::{next, log}`, `deserialize_entry`.
- Produces:

```rust
pub use crate::nats_session_log::{FollowedLog, LogEnded, LogEndedError};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPosition {
    /// The last entry the caller has dealt with, 0 for none.
    pub entry: u64,
    /// The log `entry` belongs to; None only before anything was followed.
    pub log: Option<FollowedLog>,
}

pub enum FollowItem {
    Entry { number: u64, entry: Box<SessionLogEntry> },
    Live(Box<AgentEvent>), // Task 5
    Idle,                  // Task 6
}

pub struct SessionFollower { /* private */ }
impl SessionFollower {
    pub async fn open(js: jetstream::Context, storage_key: &str, from: SessionPosition) -> Result<Self>;
    pub async fn next(&mut self) -> Result<FollowItem>;
    pub fn position(&self) -> SessionPosition;
}
```

`FollowedLog`, `LogEnded` and `LogEndedError` become `pub`. `FollowedLog` gains serde with `#[serde(tag = "layout", rename_all = "snake_case")]`.

- [ ] **Step 1: Write the failing tests**

Take the broker, session and deletion helpers from `nats_session_log::cohort_test_support`. Give each `next()` a 10-second bound.

```rust
#[test]
fn a_position_round_trips_through_json() {
    let position = SessionPosition { entry: 7, log: Some(FollowedLog::Cohort { incarnation: "ab".into() }) };
    let json = serde_json::to_value(&position).unwrap();
    assert_eq!(json, json!({"entry": 7, "log": {"layout": "cohort", "incarnation": "ab"}}));
    assert_eq!(serde_json::from_value::<SessionPosition>(json).unwrap(), position);
}
```

| Broker test | Assertion |
| --- | --- |
| `it_starts_after_the_saved_position` | 3 entries, follow from the start, read 2, save the position, drop; reopen: the first item is entry 3, then an entry appended later is 4 |
| `it_follows_a_session_with_its_own_stream` | the same with `SessionLogLayout::Legacy` |
| `an_undecodable_entry_is_skipped` | legacy log: entry 1, raw `not json` published to `subject_for_session(key)`, entry 3. Items are 1 then 3, and `position().entry` is 3 |
| `a_position_from_a_deleted_incarnation_is_refused` | save a position, delete the session and create it again: `open` fails, downcasts to `LogEndedError` with `LogEnded::CreatedAgain` |
| `a_deleted_session_is_refused` | the same without creating it again: `LogEnded::Deleted` |

- [ ] **Step 2: Run them and see them fail to compile**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/)'`
Expected: build error.

- [ ] **Step 3: Implement the interface, without live events or idle**

Keep only the current `Follower`, the position and the reopen state. On an error or a clean end, reopen after 250 ms from `position` with `same_as` set to its log. Return a `LogEndedError` at once; return any other open error after 20 failures in a row, and reset that count when an open succeeds. Log and skip an undecodable entry, moving the position past it.

A session with no entries may have no log yet, so `open` can fail on it. That's fine: a notice is only sent once a prompt is in the log. Say so in `open`'s doc comment.

`next()` must be cancel-safe: keep the reopen deadline and every received item in `self`, never in a local across an `.await`. Say so in its doc comment.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/) | test(/follow_tests/) | test(/session_watcher/)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/lib.rs crates/harnx-runtime/src/session_follower.rs crates/harnx-runtime/src/session_follower crates/harnx-runtime/src/nats_session_log.rs crates/harnx-runtime/src/nats_session_log
git commit -m "feat(runtime): follow a session's log from a saved position"
```

---

### Task 5: Merge live events

**Files:**
- Modify: `crates/harnx-runtime/src/session_follower.rs`, `crates/harnx-runtime/src/session_follower/tests.rs`

**Interfaces:**
- Consumes: `events_subject`, `AdvisoryEnvelope`, `LiveEventState::{accept_interrupt, should_render_after}`.
- Produces: `FollowItem::Live(Box<AgentEvent>)` from `next()`.

- [ ] **Step 1: Write the failing tests**

Publish `AdvisoryEnvelope::new(after_seq, event)` to `events_subject(key)` with core NATS and flush. Events are `ModelEvent::MessageChunk`.

| Test | Assertion |
| --- | --- |
| `live_text_follows_the_entry_it_came_after` | entry 1, then a chunk with `after_seq` 1: items are entry 1, then the chunk |
| `a_live_event_waits_for_its_entry` | entry 1 read, publish a chunk with `after_seq` 2, then append entry 2: items are entry 2, then the chunk |
| `live_text_a_later_entry_covers_is_dropped` | entries 1 and 2 read, then chunks with `after_seq` 1 and 2: only the second is returned |
| `live_text_from_before_a_cancel_is_dropped` | entry 1, `Cancel` as entry 2, read both, then chunks with `after_seq` 1 and 2: only the second is returned |
| `dropping_next_loses_nothing` | a task appends 20 entries and publishes 20 chunks, each stamped with the newest entry; the reader wraps every `next()` in a 5 ms timeout and retries: entries 1 to 20 arrive once each, in order, and no chunk arrives before its entry |

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/)'`
Expected: the 5 new tests fail on their timeouts or missing chunks.

- [ ] **Step 3: Implement**

In `open`, subscribe on `js.client()` and flush before opening the log, bounded as `SessionObserver`'s `subscribe` is. In `next`, use a biased `select!` with the log first and the subscription second. Hold at most one envelope in `self`: while its `after_seq` is above the position, don't read the subscription; once the log catches up, return it if `should_render_after(after_seq, position.entry)`, otherwise drop it. Call `accept_interrupt(number)` when a `Cancel` entry is returned.

Document on `FollowItem::Live` that it's a preview that may be missed, and that the following entry carries the full text, so a caller must not append both.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/session_follower.rs crates/harnx-runtime/src/session_follower/tests.rs
git commit -m "feat(runtime): merge live events into the session follower"
```

---

### Task 6: Report when the session goes idle

**Files:**
- Modify: `crates/harnx-runtime/src/session_follower.rs`, `crates/harnx-runtime/src/session_follower/tests.rs`, `crates/harnx-runtime/tests/it/session_listeners.rs`

**Interfaces:**
- Consumes: `open_lease_bucket`, `lease_holder_in`, `session_has_active_lease`, `NatsSessionLog::tail_number_async`.
- Produces: `FollowItem::Idle` from `next()`.

- [ ] **Step 1: Write the failing tests**

Take and release the lease with `NatsSessionLease::acquire` and the default bucket.

| Test | Assertion |
| --- | --- |
| `everything_in_the_log_comes_before_idle` | 5 entries, no lease: 5 entries, then `Idle`, with `position().entry` 5 |
| `a_held_session_is_not_idle` | lease held, entry 1 read: no `Idle` within 4 seconds; release it: `Idle` arrives |
| `a_run_after_idle_is_followed` | after `Idle`, append an entry: `next()` returns it |
| `a_deleted_session_ends_the_follower` | open, read all, delete the session with no lease held: `next()` returns a `LogEndedError` within 10 seconds |

Integration, in `tests/it/session_listeners.rs`: `a_notice_leads_to_the_whole_reply`. With a real worker and the stub model, wait for the notice, follow from the default position, and collect until `Idle`. The entries include the user's `hi` and the assistant's `done`. Save the position, prompt again from a second `NatsSession`, wait for the next notice, and follow from the saved position: the first entry's number is the saved one plus 1.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/) | test(/session_listeners::/)'`
Expected: the new tests time out waiting for `Idle`.

- [ ] **Step 3: Implement**

Check the lease every second from an interval kept in `self`, reusing one opened bucket. The session is idle when both hold:

1. Two checks in a row found no lease. One isn't enough: a replica can answer with an old read just after a worker takes the lease.
2. The position has reached the log's tail, read *after* the second check, so entries written just before the release are returned first.

A held lease resets the count. Return a tail read's `LogEndedError`. Tolerate two lease-read failures in a row, and return the third.

Document that a queued prompt no worker has claimed counts as idle, because claiming it sends a new notice; that a session waiting for an approval may still be held; and that callers may stop at any time and continue from `position()`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo nextest run -p harnx-runtime -E 'test(/session_follower::/) | test(/session_listeners::/)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-runtime/src/session_follower.rs crates/harnx-runtime/src/session_follower/tests.rs crates/harnx-runtime/tests/it/session_listeners.rs
git commit -m "feat(runtime): report when a followed session goes idle"
```

---

### Task 7: Documentation and full verification

**Files:**
- Modify: `docs/nats/storage.md`, `docs/development/sessions.md`, `docs/development/nats.md`
- Create: `.changeset/session-listeners.md`

- [ ] **Step 1: Document**

- `docs/nats/storage.md`: add `HARNX_SESSION_NOTICES` to the JetStream resources (subject, newest notice per listener and session, 7-day age, no content) and to the list that honors `replicas`. Add `dev.harnx.session_listeners` next to the other reserved extensions. State that brokers with per-user permissions must let workers create the stream and publish to `harnx.session_notices.>`.
- `docs/development/sessions.md`: a section, "Following a session from another process": register the listener in the initializer, or register and then follow at once for an existing session; take a notice, follow from the saved position until `Idle`, save the position, ack. Cover the limits: notices are best effort, so keep a slow check; a `Cancel` written to a session no worker holds sends no notice; a handoff's new session has no listener.
- `docs/development/nats.md`, "Following a session's log": name `SessionFollower` as the public way in.

- [ ] **Step 2: Add the changeset**

```markdown
---
harnx: minor
---

Frontends can register a listener on a session. Workers then send a small notice to the new `HARNX_SESSION_NOTICES` stream whenever that session starts running, and the new session follower reads the session from a saved position. Sessions without a listener are unaffected. If your NATS users have restricted permissions, let workers create that stream and publish to `harnx.session_notices.>`.
```

- [ ] **Step 3: Run the full pipeline**

```bash
cargo build --workspace
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask test
cargo nextest run -p harnx-runtime -E 'test(/session_listeners::/) | test(/session_notices::/) | test(/session_follower::/)' --stress-count=20
cargo xtask quality
python3 scripts/check_changesets.py
```

Expected: every command exits 0, the stress run's `Starting N tests` line shows a nonzero N, and `quality` reports no new or worse findings.

- [ ] **Step 4: Commit**

```bash
git add docs/nats/storage.md docs/development/sessions.md docs/development/nats.md .changeset/session-listeners.md
git commit -m "docs: describe session listeners and the session follower"
```

Delivery (independent review, squash, push, compare link) follows the `ship` workflow afterwards.


## Decisions and learnings

Written from the working session, the task and whole-branch reviews, two independent model reviews and the branch's commits. The design document this plan refers to covers later work and isn't published here.

### Decisions

- **Workers send an empty notice, and the listener reads the session's own log.** Alternatives: consuming every session log directly (new streams appear all the time and every entry would need filtering), or scanning a list of sessions (cost grows with every session ever linked). The developer suggested a listener on the session that the worker notifies.
- **A notice stream keeps only the newest notice per listener and session, with limits retention rather than a work queue.** Bursts collapse into one, and a listener that has no consumer yet loses nothing. Decided by the agent in the plan.
- **An activation that fails before its run starts sends no notice.** The session's metadata is often what failed, and the listener needs a periodic check anyway because notices are best effort. Decided by the agent.
- **Work in progress (reopening the log, the idle check) is a boxed future kept in the follower.** The plan only kept deadlines and received items. A caller that drops `next()` every few milliseconds would have restarted a reopen forever. Decided by the agent.
- **`Idle` needs more than the plan's two lease checks.** The answer must be at most 2 seconds old, the position must not have moved since the check before, the deciding check asks the leader, and the log must still be the one that was followed. Reviewers showed a false `Idle` was possible without the first two. The others came from a later review and the agent.
- **No `LiveEventState` in the follower.** Comparing an event's `after_seq` with the position decides every case the plan's cancel fence covered. Decided by the agent.
- **A session deleted and created again can leak live preview text to a follower of the old log until the follower notices.** Accepted by the agent, because it is only a preview and needs a re-created session with the same number of entries. An independent reviewer raised it again.
- **A stuck consumer gives neither `Idle` nor an error.** The NATS client recovers it, callers set their own time limit, and reporting `Idle` would drop entries. Decided by the agent.
- **A listener that stops early sends itself a fresh notice before it acks, and one that finds the session already followed naks with a delay.** This replaced the plan's simpler "follow until `Idle`, save, ack". See the first learning.
- **`SessionFollower` carries `#[allow(dead_code)]` until its first caller lands.** None of the quality gate's own markers fits. The next pull request must remove it.
- **No SPDX headers on the new files**, although the plan asked for them. No file in the crate has one.

### Learnings

- Acking a newer notice also ends redelivery of an older unacked one for the same subject, because the stream dropped the older message. So a process that acks a notice it didn't handle can remove the only trigger left when the process that did handle an earlier one crashes. Confirmed on nats-server 2.15.3.
- With one message per subject, a notice published while an earlier one is unacked is still delivered.
- An ordered push consumer that never delivered anything starts again from the first entry when async-nats recreates it, wherever it was configured to start. The follower has to discard what it already returned.
- A stream handle from `get_or_create_stream` inherits its context's request timeout. A short retry timeout leaked into message acks that way, so the notice module returns no handle.
- `STREAM.INFO` can be answered by a replica while a stream has no leader. A tail number read from it can be too low, so the answer must name a leader.
- The quality gate's `qual:api` and `qual:test_helper` markers are reported as stale on a public type that only tests use. `docs/development/quality.md` now says what to do instead.
