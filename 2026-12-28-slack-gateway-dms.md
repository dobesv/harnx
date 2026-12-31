# Slack Gateway with DMs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Someone can send a Slack DM to a harnx agent and watch the reply stream into the thread, with several gateway replicas running and any of them allowed to die.

**Architecture:** A new binary, `harnx-slack-gateway`. Each replica holds Slack Socket Mode connections and saves every DM to a JetStream stream before Slack gets its ack. Any replica takes the DM, under a lease per Slack thread, and adds it to a harnx session as a prompt. Separately, replicas pull session notices, take a sync lease, follow the session with `SessionFollower` and write what's new to the Slack thread.

**Tech Stack:** Rust, Tokio, `slack-morphism` 2.36 (`hyper`, `rustls-native-certs-ring`), async-nats JetStream and KV, clap, nextest, axum for the fake Slack.

**Spec:** `docs/superpowers/specs/2026-12-27-slack-gateway-design.md`. This plan covers step 2 of its "Order of work" only.

## Scope

In: DMs as text, thread to session mapping, typed agent prefix, access rules, streamed text, takeover, hand-over at shutdown, a periodic check for missed notices, metrics, packaging, docs.

Not in this pull request, and where each goes:

| Left out | Goes to |
| --- | --- |
| Tool rows and sub-agent rows (until then the thread shows Slack's "processing" status) | a pull request of its own, straight after this one |
| Channels, files, forwarded posts, earlier thread messages as context, guests | design step 3 |
| Approval cards, pasted session links, the Stop button | design step 4 |
| Agent picker, search | design step 5 |

## Departures from the design

Each is my call, for the user to check when reviewing this plan.

- **Records live in the gateway's own KV bucket**, not under `sessions/<storage_key>/`. Listing sessions and cleaning one up both scan every key of the shared bucket, so a record per thread, written after each entry, would slow them down. The gateway bucket's expiry does the cleaning up.
- **A long reply moves to a new Slack message inside the same loop.** The design hands the session to another replica at each limit, but a replica that joins in the middle of a passage can't show its live text. Instead, a loop hands over after 10 minutes, at the next point where no passage is unfinished.
- **No pacing of start and stop calls across replicas.** Slack's 429 already is the shared limit. The gateway waits as told, then falls back to an ordinary message.
- **The periodic check sends a notice for each recently active thread** instead of comparing positions. The log's tail isn't public, and the follower makes that comparison anyway.
- **A deleted session is replaced by an empty new one, and the thread says so.** Seeding it with earlier messages needs the thread reader from step 3.

## Global Constraints

- New crate `crates/harnx-slack-gateway`. Changes elsewhere are limited to packaging, docs and removing `#[allow(dead_code)]` (with its comment) from `SessionFollower`.
- Public repository: no company, product, person or private agent name in code, tests, docs or commits. Test IDs are `T1`, `U1`, `D1`; test agents are `helper` and `coder`.
- Never log message text, tokens or whole Slack responses. Log IDs and error codes.
- Never write to a Slack thread without holding its sync lease.
- Never act for a shared identity. A DM without a user or team ID is dropped with a warning.
- A Slack event is acked only once it is stored. Storing may take 2.5 s at most (Slack allows 3 s).
- Every Slack Web API call has a 15 s timeout.
- A stored record or event that can't be decoded is skipped with a warning, never a crash.
- `anyhow::Result`, Tokio I/O. SPDX header `// SPDX-License-Identifier: MIT OR Apache-2.0` on each new file, as in `harnx-session-delivery`.
- Production modules stay under 300 lines. `cargo xtask quality` adds no finding.
- No issue numbers in code comments. No AI attribution in commits. Never `git stash`. Never commit `docs/superpowers/`. Stage files by name.
- `cargo nextest run`, never `cargo test`. Broker tests go under `tests/it/nats/`, so the existing nextest filter picks them up, and return early when `nats-server` is missing.
- Read `docs/development/sessions.md` ("Following a session from another process") before Task 7. It is the contract for the sync loop.

## Review Focus

- Two messages sent quickly to one new thread, handled by two replicas: one session, both prompts, in order (Task 3).
- The replica dies between storing the prompt and deleting the event: the prompt isn't added twice (Task 4).
- The model call is retried after some text was already streamed: the final text appears in full, once or marked as a repeat, never cut (Task 5).
- A replica takes over in the middle of a passage: no text is lost and none appears out of order (Tasks 5 and 7).
- A long session is compacted while the thread follows it: nothing that was already posted appears again (Tasks 5 and 7).
- Slack refuses the append because the 10 minutes are over or the person pressed Stop: the rest goes to a new message in the first case, and nothing more is posted for that turn in the second (Task 6).

## Files

| File in `crates/harnx-slack-gateway` | Responsibility |
| --- | --- |
| `src/main.rs`, `src/lib.rs`, `src/cli.rs` | flags, startup, shutdown |
| `src/harnx.rs` | harnx config, NATS, activation route, agent lookup |
| `src/slack/client.rs`, `src/slack/failure.rs` | the calls the gateway makes, error classes |
| `src/slack/socket.rs` | Socket Mode connections, storing events |
| `src/inbox.rs`, `src/inbox/worker.rs` | event stream, handling a thread's events in order |
| `src/records.rs` | the bucket: thread and sync records |
| `src/person.rs` | Slack user to harnx identity, access checks |
| `src/route.rs`, `src/prompt.rs` | which agent and session, adding the prompt |
| `src/passage.rs`, `src/render.rs` | what text is still to be sent (pure) |
| `src/reply.rs` | the current Slack message: start, append, move on, stop |
| `src/sync.rs`, `src/sync/thread.rs`, `src/sweep.rs` | notices, leases, following, periodic check |
| `src/metrics.rs` | metric names and helpers |
| `tests/it/fake_slack.rs` | fake Web API and Socket Mode server |

---

### Task 1: Crate, configuration and packaging

**Files:**
- Create: `Cargo.toml`, `src/{main,lib,cli,harnx,metrics}.rs`, `tests/it/main.rs`, `tests/it/cli.rs`
- Modify: root `Cargo.toml`, `.github/workflows/release.yaml` (`review` shard, and the "Verify extracted binaries" list), `docker/harnx.Dockerfile`

**Interfaces (produces):**

```rust
#[derive(clap::Parser)] pub struct Cli { /* below */ pub metrics: MetricsFlags, pub healthz: HealthzFlags }
pub struct Settings { pub bot_token: String, pub app_token: String, pub cluster: String, pub default_agent: String,
    pub web_url: Option<String>, pub open_access: bool, pub max_threads: usize, pub connections: usize,
    pub slack_api_url: Option<Url> }
impl Settings { pub fn from_cli(cli: &Cli) -> Result<Self>; }
pub struct Harnx { pub config: GlobalConfig, pub js: jetstream::Context, pub replicas: usize, pub cluster: String,
    pub metadata: SessionMetadataStore, pub route: SessionActivationRoute }
impl Harnx { pub async fn connect(settings: &Settings, abort: AbortSignal) -> Result<Self>;
    pub fn agent_exists(&self, name: &str) -> bool; }
pub async fn run(settings: Settings, shutdown: CancellationToken) -> Result<()>;
```

| Flag | Environment | Default |
| --- | --- | --- |
| `--bot-token-file` | `HARNX_SLACK_BOT_TOKEN_FILE`, or the token in `HARNX_SLACK_BOT_TOKEN` | required |
| `--app-token-file` | `HARNX_SLACK_APP_TOKEN_FILE`, or the token in `HARNX_SLACK_APP_TOKEN` | required |
| `--cluster` | `HARNX_SLACK_CLUSTER` | the local cluster |
| `--default-agent` | `HARNX_SLACK_DEFAULT_AGENT` | required |
| `--web-url` | `HARNX_SLACK_WEB_URL` | none |
| `--allow-everyone` | `HARNX_SLACK_ALLOW_EVERYONE` | false |
| `--max-threads` | `HARNX_SLACK_MAX_THREADS` | 50 |
| `--connections` | `HARNX_SLACK_CONNECTIONS` | 2 |
| `--slack-api-url` (hidden, for tests) | none | Slack |

There is no flag that takes a token itself, because command lines are visible to other processes.

- [ ] **Step 1: Write failing tests** in `cli.rs` and `tests/it/cli.rs`

`token_file_is_trimmed`, `both_token_file_and_value_is_an_error`, `missing_token_names_both_ways_to_give_it`, `empty_token_is_an_error`, `connections_must_be_1_to_10`, `max_threads_must_be_positive`, `debug_output_hides_tokens` (`format!("{settings:?}")` contains neither token), and `refuses_to_start_without_access_rules` (no `access.yaml` and no `--allow-everyone`: `run` returns an error naming both).

- [ ] **Step 2: Run them, expect failure to compile.** `cargo nextest run -p harnx-slack-gateway`
- [ ] **Step 3: Implement.** Follow `harnx-a2a-server/src/bootstrap.rs` for `Harnx::connect`, including keeping the local worker alive for the local cluster. Follow `harnx-k8s-sandbox-tools/src/main.rs` for startup order and for installing the `ring` provider. `run` fails when the default agent doesn't exist.
- [ ] **Step 4: Run the tests, expect a pass.** Then `cargo build --workspace`.
- [ ] **Step 5: Commit** `feat(slack-gateway): add the crate with its configuration`

---

### Task 2: Slack client and a fake Slack

**Files:** Create `src/slack.rs`, `src/slack/{client,failure}.rs`, `tests/it/fake_slack.rs`, `tests/it/slack_client.rs`

**Interfaces (produces):**

```rust
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadRef { pub channel: String, pub ts: String }   // ts of the thread's first message
#[derive(Debug, thiserror::Error)]
pub enum SlackFailure {
    RateLimited { retry_after: Duration },   // 429; 1 s when Slack names no time
    StreamEnded,                             // message_not_in_streaming_state, message_not_found
    StoppedByUser,                           // stopped_by_user
    TooLong,                                 // msg_too_long
    ThreadGone,                              // channel_not_found, is_archived, messages_tab_disabled, cannot_reply_to_message
    Temporary(String),                       // timeout, connection error, 5xx, internal_error, service_unavailable, fatal_error
    Refused(String),                         // every other code
}
pub struct Slack { /* client, token */ }
impl Slack {
    pub fn new(settings: &Settings) -> Result<Self>;
    pub async fn start_stream(&self, thread: &ThreadRef, user: &str, team: &str, text: &str) -> Result<String, SlackFailure>; // ts
    pub async fn append_stream(&self, thread: &ThreadRef, ts: &str, text: &str) -> Result<(), SlackFailure>;
    pub async fn stop_stream(&self, thread: &ThreadRef, ts: &str) -> Result<(), SlackFailure>;
    pub async fn post(&self, thread: &ThreadRef, text: &str) -> Result<String, SlackFailure>;
    pub async fn set_processing(&self, thread: &ThreadRef, processing: bool) -> Result<(), SlackFailure>;
}
```

Text always goes in a `markdown_text` chunk or, for `post`, the `markdown_text` field, unchanged.

The fake runs axum on loopback and answers the five methods plus `apps.connections.open`, whose URL is a `ws://` socket on the same server.

```rust
pub struct FakeSlack { pub url: Url, /* .. */ }
impl FakeSlack {
    pub async fn start() -> Self;
    pub fn fail_next(&self, method: &str, answer: FakeAnswer);       // FakeAnswer::{Code(&str), RateLimited(u64), Hang, Status(u16)}
    pub fn expire_streams(&self);                                    // later appends: message_not_in_streaming_state
    pub fn thread_text(&self, thread: &ThreadRef) -> Vec<String>;    // each message's text, appends joined
    pub fn calls(&self, method: &str) -> Vec<serde_json::Value>;
    pub async fn send_event(&self, event_id: &str, event: serde_json::Value) -> Acked;  // waits up to 3 s for the ack
}
```

The fake enforces what the docs state: a stream accepts at most 12,000 characters (`msg_too_long`), and appending to a stopped stream fails.

- [ ] **Step 1: Write failing tests.** `streams_text_to_a_thread` (start, append, stop; `thread_text == ["one two"]`), `each_error_code_maps_to_its_class` (table over the codes above), `rate_limit_carries_the_wait`, `a_hanging_call_times_out_as_temporary` (paused clock), `failures_never_contain_the_token`.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.** Use `SlackClientHyperConnector::with_connector(..).with_slack_api_url(..)`. Keep the library's own rate control off.
- [ ] **Step 4: Run, expect a pass.**
- [ ] **Step 5: Commit** `feat(slack-gateway): add the Slack client and a fake Slack for tests`

---

### Task 3: Receiving DMs and handling each thread in order

**Files:** Create `src/slack/socket.rs`, `src/inbox.rs`, `src/inbox/worker.rs`, `tests/it/nats/{mod,inbox}.rs`

**Interfaces:**
- Consumes: `ThreadRef`, `Settings`, `NatsSessionLease::acquire_scoped`.
- Produces:

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DmEvent { pub event_id: String, pub team: String, pub user: String, pub thread: ThreadRef, pub ts: String, pub text: String, pub has_files: bool }
pub fn dm_from_push(event: &SlackPushEventCallback) -> Option<DmEvent>;
pub struct Inbox { /* js, replicas */ }
impl Inbox { pub async fn open(js: &jetstream::Context, replicas: usize) -> Result<Self>; pub async fn save(&self, event: &DmEvent) -> Result<()>; }
pub trait HandleDm: Send + Sync + 'static { fn handle(&self, event: DmEvent, attempt: Attempt) -> impl Future<Output = Handled> + Send; }
pub enum Handled { Done, Retry }
pub enum Attempt { Normal, Last }    // Last once the event is 15 minutes old
pub async fn run_inbox<H: HandleDm>(inbox: Inbox, handler: Arc<H>, shutdown: CancellationToken) -> Result<()>;
pub async fn run_socket(settings: &Settings, inbox: Inbox, shutdown: CancellationToken) -> Result<()>;
```

Fixed values: stream `HARNX_SLACK_EVENTS`; subject `harnx.slack_events.<channel>.<thread ts with "." as "-">`; limits retention, 24 h maximum age, duplicate window 10 minutes; `Nats-Msg-Id` is the Slack event ID; durable consumer `gateway`, ack wait 30 s; thread lease scope `slack-events` on the ID `slack-<channel>-<ts>`.

**How order is kept.** A delivered message only means "look at this thread". The worker takes the thread's lease, then repeats: read the oldest stored message on the thread's subject (`get_first_raw_message_by_subject`, answered by the leader), handle it, delete it from the stream. When none is left it acks the delivery and releases the lease. If another replica holds the lease, it naks with a 2 s delay. `Retry` keeps the message and naks with a 5 s delay.

`dm_from_push` returns `None` unless the channel type is `im`, there's a user and a team, no `bot_id`, and the subtype is absent, `file_share`, `thread_broadcast` or `me_message`. The thread is `thread_ts`, or `ts` for a top-level message.

- [ ] **Step 1: Write failing tests**
  - Unit: `dm_from_push` over a table of payloads: plain, reply, bot, edit, delete, channel message, no user, file share, unknown body.
  - Broker: `an_event_is_acked_only_after_it_is_stored`; `an_event_that_cannot_be_stored_is_not_acked` (broker stopped, no ack within 3 s); `the_same_event_twice_is_handled_once`; `two_workers_handle_one_thread_in_order` (10 events, two `run_inbox`, random handler delays; the handled order equals the stored order and no two overlap); `threads_do_not_wait_for_each_other`; `an_event_is_handled_again_after_its_worker_dies`; `retry_keeps_the_event_at_the_front`; `an_old_event_gets_a_last_attempt_and_is_then_removed`; `an_unreadable_event_is_removed`.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.** Socket callbacks are plain function pointers, so pass the `Inbox` through the listener's user state. A failed or slow save returns an error, which leaves the envelope unacked. On shutdown, close the sockets first, then let running handlers finish for up to 20 s.
- [ ] **Step 4: Run, expect a pass.** Stress: `cargo nextest run -p harnx-slack-gateway -E 'test(nats::inbox)' --stress-count 20`.
- [ ] **Step 5: Commit** `feat(slack-gateway): store DMs and handle each thread in order`

---

### Task 4: From a DM to a prompt in a session

**Files:** Create `src/{records,person,route,prompt}.rs`, `tests/it/nats/prompt.rs`

**Interfaces:**
- Consumes: `DmEvent`, `HandleDm`, `Harnx`, `Slack::post`.
- Produces:

```rust
pub struct Records { /* kv::Store */ }     // bucket "harnx_slack", 90 day expiry, refreshed by each write
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadRecord { pub agent: String, pub session_id: String, pub storage_key: String, pub user: String, pub team: String, pub session_created: bool }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncRecord { pub thread: Option<ThreadRef>, pub user: String, pub team: String, pub agent: String, pub session_id: String,
    pub position: SessionPosition, pub session_created_at: Option<DateTime<Utc>>, pub message: Option<OpenMessage>,
    pub passage: String, pub skip_first_prompt: bool, pub copies: CopyFilter }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenMessage { pub ts: String, pub started_at: DateTime<Utc>, pub sent_chars: usize }
impl Records {
    pub async fn thread(&self, thread: &ThreadRef) -> Result<Option<ThreadRecord>>;   pub async fn put_thread(..) -> Result<()>;
    pub async fn sync_threads(&self, storage_key: &str) -> Result<Vec<SyncRecord>>;   pub async fn put_sync(..) -> Result<()>;
    pub async fn forget_sync(..) -> Result<()>;   pub async fn recent_storage_keys(&self, within: Duration) -> Result<BTreeSet<String>>;
}
pub struct Person { pub principals: UserPrincipals, /* expanded identities */ }
impl People { pub fn resolve(&self, team: &str, user: &str) -> Person; pub fn may_start(&self, person: &Person, agent: &str) -> bool;
              pub async fn may_use(&self, person: &Person, agent: &str, storage_key: &str) -> Result<bool>; }
pub enum Route<'a> { Default(&'a str), Named { agent: &'a str, text: &'a str } }
pub fn parse_route(text: &str) -> Route<'_>;
pub const LISTENER: &str = "slack";
pub struct DmHandler { /* .. */ }          // impl HandleDm
```

Keys: `threads.<channel>.<ts>` and `sync.<storage_key>.<channel>.<ts>`, with `-` for the `.` in a timestamp. The dots let `sync_threads` ask the server for one session's records (`$KV.harnx_slack.sync.<storage_key>.>`) and never list the whole bucket. A person's identity is `slack:<team>:<user>`, expanded through `users.yaml` as `harnx-serve/src/request_identity.rs` does. That string is the session's `user_id`, so the same person on the web owns it when `users.yaml` lists both.

Prefix: `^harnx/([a-z0-9][-a-z0-9]*):\s*(.*)`, only in the first message of a thread. In a thread that already has a session it's ordinary text.

**The handler's order matters.** Each step is safe to repeat after a crash:

1. Find or create the thread record, with a new session ID (UUID, simple form).
2. Check access: `may_start` for a new session, `may_use` for an existing one.
3. If the record says the session was created but its metadata is gone, use a new session ID and post `_The earlier session was deleted, so this starts a new one._`
4. Write the sync record, if there is none.
5. Open or create the session with `named(agent)`, `with_listener(LISTENER)`, `with_user_id` and `with_user_principals`. For an existing session, call `add_session_listener`. Then set `session_created` in the thread record.
6. `with_external_admission().with_admission_id("slack-<channel>-<ts>").with_steering_admission()`, then `enqueue_text`. When only the activation failed, return `Retry`: the same ID finds the stored prompt and activates again.
7. `session_notices::publish`, then `set_processing(true)`, whose failure is only logged.

| Situation | Reply in the thread |
| --- | --- |
| No such agent, or no access to it (same text for both) | ``There's no agent called `x`, or you don't have access to it.`` |
| Prefix without text | ``Add your message after `harnx/x:`.`` |
| Only files | `I can't read files here yet. Please send your message as text.` |
| Files and text | the text is used, and `I can't read files here yet, so I only used your text.` is posted |
| Last attempt failed | `I couldn't pass your message on. Please send it again.` |

- [ ] **Step 1: Write failing tests**
  - Unit: `parse_route` table; key encoding; an undecodable record reads as `None` with a warning.
  - Broker, with a fake Slack and no worker running: `a_first_dm_creates_a_session_with_listener_and_owner`; `a_reply_goes_to_the_same_session`; `handling_an_event_twice_stores_one_prompt`; `a_crash_after_the_thread_record_reuses_its_session` (write the record by hand, then handle); `a_prefix_picks_the_agent_only_at_the_start_of_a_thread`; `an_agent_the_person_cannot_see_reads_like_a_missing_one`; `another_person_cannot_use_the_session`; `aliases_grant_access`; `a_deleted_session_is_replaced`; `a_reply_during_a_run_steers_it`; and one per row of the table above.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run, expect a pass.**
- [ ] **Step 5: Commit** `feat(slack-gateway): turn DMs into prompts in a harnx session`

---

### Task 5: Deciding what text to send

**Files:** Create `src/passage.rs`, `src/render.rs` (tests inline, no I/O)

A Slack stream can only be added to, while a log entry replaces the live text before it. `Passage` keeps what was sent of the current passage and works out the rest.

**Interfaces (produces):**

```rust
pub struct Passage { /* sent: String, live: bool */ }
impl Passage {
    pub fn new() -> Self;                         // live text is shown
    pub fn resumed(sent: String) -> Self;         // live text is held back until settle(), unless `sent` is empty
    pub fn live(&mut self, chunk: &str) -> Option<String>;   // text to send now
    pub fn settle(&mut self, full: &str) -> String;          // text still to send; the passage is then empty and live again
    pub fn sent(&self) -> &str;
}
pub enum Output { Text(String), Settle(String), EndReply, HandedOff { agent: String, session_id: String }, Nothing }
pub fn render_entry(entry: &SessionLogEntry, view: &View<'_>) -> Output;   // View { own_prefix, session_url, skip_prompt }
pub fn live_text(event: &AgentEvent) -> Option<String>;
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CopyFilter { pub compacted: bool, pub newest_reply: Option<DateTime<Utc>>, pub newest_prompt: Option<DateTime<Utc>> }
impl CopyFilter { pub fn is_copy(&mut self, entry: &SessionLogEntry) -> bool; }   // call once per entry, in order
```

**Copies.** Compaction writes a `Compress` marker and then the messages it keeps once more (`relog_entries` in `config/session.rs`), which must not reach Slack again. A copy keeps its original timestamp. So once a `Compress` was seen, a `Message` or `ToolCalls` is a copy when its timestamp is missing or not newer than the newest one seen of its kind (replies, prompts). The two kinds are kept apart because prompts carry another machine's clock. A prompt can be appended between two copies, so the filter never switches off again. It's part of the sync record, so it survives a takeover.

`settle(full)`:
- `full` starts with what was sent: return the rest.
- What was sent ends with `full` (a retried call that streamed it all again): return nothing.
- Otherwise: return `"\n\n_(Some of that was incomplete. Here it is in full.)_\n\n"` and `full`.

| Entry | Output |
| --- | --- |
| `Message` from the assistant; `ToolCalls` with text | `Settle(text)` |
| `Message` from a user, ID starting with `slack-` | `Nothing` |
| `Message` from a user that no person sent: no ID, a fence token (the worker wrote it), `is_reserved_message_id` or `is_turn_resume_message_id` | `Nothing` |
| any copy made by compaction (`CopyFilter`) | `Nothing` |
| `Message` from a user, any other | `Text("> *From another client:* …")`, first 500 characters, every line quoted |
| `Error` | `Text("_(error: …)_")` |
| `HitlApprovalRequested`, `InteractionRequested` | `Text("_Waiting for an answer in the session._")` with a link when there's a web URL |
| `HandoffCommitted` | `HandedOff` |
| `TurnEnd`, `Cancel` | `EndReply` |
| everything else | `Nothing` |

`live_text` is `Some` only for `Model(MessageChunk)` at the top level: no thoughts, no sub-agent events.

- [ ] **Step 1: Write failing tests:** one per `settle` case and per table row, plus `text_around_tool_calls_is_two_passages`, `a_resumed_passage_holds_live_text_until_it_settles`, `a_missed_chunk_is_repaired_by_the_entry`, `settle_splits_on_characters_not_bytes` (emoji and combining marks), `messages_kept_by_compaction_are_not_sent_again`, `a_prompt_between_two_copies_is_sent`, `the_reply_after_a_compaction_is_sent`. Before the user rows, list every place in `harnx-runtime` that appends one, and check each against the table.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run, expect a pass.**
- [ ] **Step 5: Commit** `feat(slack-gateway): work out which reply text is still to be sent`

---

### Task 6: Writing a reply to Slack

**Files:** Create `src/reply.rs`, `src/reply/split.rs`, `tests/it/reply.rs`

**Interfaces:**
- Consumes: `Slack`, `SlackFailure`, `OpenMessage`, `ThreadRef`.
- Produces:

```rust
pub struct Reply { /* .. */ }
impl Reply {
    pub fn new(slack: Slack, thread: ThreadRef, user: String, team: String, open: Option<OpenMessage>) -> Self;
    pub fn push(&mut self, text: &str);            // buffers
    pub async fn flush(&mut self) -> Result<(), ReplyError>;
    pub async fn end(&mut self) -> Result<(), ReplyError>;     // flush, stop the stream, forget it
    pub fn next_flush(&self) -> Option<Instant>;   // 1 s after the last flush, when something is buffered
    pub fn open_message(&self) -> Option<&OpenMessage>;
}
pub enum ReplyError { ThreadGone, Slack(SlackFailure) }
```

Rules:
- `flush` starts a stream on first text, then appends.
- Start a new message when the current one would pass 11,000 characters or is 9 minutes old. Split at a paragraph, else a line, else a space, else a character. A code fence open at the split is closed and opened again with its language.
- `StreamEnded` or `TooLong`: send the same text in a new message.
- `StoppedByUser`: drop all text until `end`.
- `RateLimited` and `Temporary`: wait and try again, for up to 60 s in total. When starting a stream still fails after that, use `post`. When appending does, return the error.
- `Refused` when starting: use `post`, in parts of 11,000 characters.
- Text leaves the buffer only after Slack accepted it.

- [ ] **Step 1: Write failing tests** against the fake with a paused clock: `one_message_per_reply`; `long_text_continues_in_a_second_message`; `a_code_block_survives_the_split`; `a_message_older_than_nine_minutes_is_replaced`; `an_expired_stream_continues_in_a_new_message`; `stopping_drops_the_rest_of_the_turn_only`; `a_rate_limit_is_waited_out`; `falls_back_to_a_plain_message_when_streams_are_refused`; `text_is_not_lost_when_an_append_fails`; `resumes_an_open_message`; `a_deleted_channel_is_reported`.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run, expect a pass.**
- [ ] **Step 5: Commit** `feat(slack-gateway): stream a reply into a Slack thread`

---

### Task 7: Keeping threads in sync

**Files:** Create `src/sync.rs`, `src/sync/thread.rs`, `src/sweep.rs`, `tests/it/nats/sync.rs`. Modify `crates/harnx-runtime/src/session_follower.rs` (remove the attribute).

**Interfaces:**
- Consumes: `session_notices`, `SessionFollower`, `Records`, `Passage`, `render_entry`, `Reply`.
- Produces:

```rust
pub struct SyncDeps { pub harnx: Arc<Harnx>, pub records: Records, pub slack: Slack, pub web_url: Option<String> }
pub async fn run_sync(deps: Arc<SyncDeps>, max_threads: usize, shutdown: CancellationToken) -> Result<()>;
pub async fn sync_thread(deps: &SyncDeps, record: SyncRecord, stop: &CancellationToken) -> Result<SyncEnd>;
pub enum SyncEnd { Idle, StoppedEarly, SessionGone, ThreadGone, Busy }
pub async fn run_sweep(deps: Arc<SyncDeps>, shutdown: CancellationToken) -> Result<()>;
```

For each notice: load the session's sync records and run `sync_thread` for each, at the same time. Ack progress every 10 s. Pull only as many notices as there are free slots.

| Every thread ended with | Then |
| --- | --- |
| `Idle` or `ThreadGone` (forget that record) | ack |
| any `Busy` | nak with a 5 s delay |
| any `StoppedEarly` | `publish` a fresh notice, then ack; if `publish` fails, leave it unacked |
| `SessionGone` | forget the record, ack |
| an error | leave unacked |

A session with no sync records: remove the listener and ack.

`sync_thread` takes the lease `acquire_scoped` with the storage key and scope `slack-<channel>-<ts with "-">`, and reads the record again under it. It then follows the session:
- `Live`: `passage.live`, `reply.push`.
- `Entry`: `render_entry`; for `Settle`, `passage.settle` then push; flush; then save the record. A record is never saved ahead of text Slack hasn't accepted.
- After a flush of live text, save `message` and `passage` too, so another replica knows what was sent.
- `EndReply`: `reply.end()`, then `set_processing(false)`.
- `Idle`: end an open reply, save, return.
- Lost lease (`lost_watch`): return at once and write nothing more to Slack.
- `stop`, or 10 minutes with no unfinished passage: flush, save, return `StoppedEarly`. The Slack message stays open, for the next replica to continue.
- `created_at` differs from the record's, or `LogEndedError`: look the session up as the guide says. Start from the default position, or return `SessionGone`.
- `HandedOff`: post `_Handed off to x._` with a link. If the new session is newer than this one, point the thread record at it, add its listener and a sync record with `skip_first_prompt`, and publish a notice. If it's older, post only the link, because following it would post its whole history.

`run_sweep`: every 15 minutes, one replica (lease scope `slack-sweep`) publishes a notice for each session whose record changed in the last 24 hours, 10 a second.

- [ ] **Step 1: Write failing tests**, with a real worker and the mock model as `harnx-runtime/tests/it/session_listeners.rs` uses them, and two `run_sync` where it says "replica":
  - `a_reply_streams_into_the_thread_once`
  - `a_prompt_from_another_client_is_shown_and_answered_in_the_thread`, on a session that had gone idle
  - `two_replicas_never_write_one_thread_at_the_same_time` (the fake records overlapping calls)
  - `a_replica_that_dies_mid_reply_is_replaced`: abort its task and lease, then expect the full text once and in order
  - `shutdown_mid_reply_hands_over_and_continues_the_same_message`
  - `a_replica_that_lost_its_lease_stops_writing`
  - `a_notice_during_the_last_check_is_not_lost`
  - `a_missed_notice_is_repaired_by_the_sweep`
  - `a_deleted_session_is_forgotten`, `a_recreated_session_starts_from_the_beginning`
  - `a_handoff_moves_the_thread_to_the_new_session`
  - `a_failed_append_does_not_advance_the_position`
  - `a_compaction_posts_nothing_twice`, with a real compaction, and again with a takeover right after the marker
  - `no_more_than_max_threads_at_once`
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.** Hold no log entry after rendering it.
- [ ] **Step 4: Run, expect a pass.** Stress `test(nats::sync)` with `--stress-count 20`.
- [ ] **Step 5: Commit** `feat(slack-gateway): keep Slack threads in sync with their sessions`

---

### Task 8: The whole service, metrics and documentation

**Files:** Modify `src/{lib,metrics}.rs`. Create `tests/it/nats/service.rs`, `docs/slack-gateway.md`, `docs/deployment/slack-gateway.md`, `.changeset/slack-gateway.md`. Modify `README.md`, `docs/README.md`, `docs/deployment/overview.md`, `docs/development/architecture.md`, `docs/{healthz,metrics,environment-variables}.md`, `docs/nats/storage.md`, `docs/configuration/identity.md`.

`run` starts the socket, inbox, sync and sweep tasks. If one ends with an error, the process exits with it. Ready means NATS is connected and a Slack connection has said hello. Shutdown order: not ready, close the sockets, stop pulling events and notices, let handlers finish, hand threads over, exit. All within 25 s, under Kubernetes' default 30 s.

Metrics: `harnx_slack_events_total{result}`, `harnx_slack_events_waiting` (gauge), `harnx_slack_event_age_seconds`, `harnx_slack_threads_followed` (gauge), `harnx_slack_takeovers_total`, `harnx_slack_api_errors_total{method,kind}`, `harnx_slack_output_delay_seconds` (from reading an entry to Slack accepting it).

- [ ] **Step 1: Write failing tests:** `a_dm_gets_a_streamed_reply_end_to_end` (event in through the fake socket, text out in the thread); `two_gateways_share_the_work_and_one_can_stop` (20 DMs in 20 threads, one gateway stopped half way; every thread has exactly its full reply); `not_ready_until_slack_says_hello`; `metrics_have_no_ids_in_labels`.
- [ ] **Step 2: Run, expect failure.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Write the docs.** The guide covers the Slack app (manifest below, the app token needs `connections:write`), settings, `users.yaml` with `slack:<team>:<user>`, access rules and `--allow-everyone`, what isn't supported yet, and the known issue about work started elsewhere showing up in the thread. The deployment page covers replicas (Slack allows 10 connections per app, so at most 5 replicas at the default 2), NATS permissions, and upgrading workers first. The changeset is `harnx: minor`.
- [ ] **Step 5: Run the full pipeline** in `docs/development/verification.md`. Stress the new broker tests 20 times.
- [ ] **Step 6: Commit** `docs: describe the Slack gateway`

```yaml
display_information: { name: Harnx }
features:
  app_home: { messages_tab_enabled: true, messages_tab_read_only_enabled: false }
  agent_view: { agent_description: Chat with harnx agents. }
  bot_user: { display_name: Harnx }
oauth_config:
  scopes: { bot: [assistant:write, chat:write, im:history] }
settings:
  socket_mode_enabled: true
  interactivity: { is_enabled: true }
  event_subscriptions: { bot_events: [message.im] }
```

---

## Trial on a test Slack app, before the push

The user creates the app from the manifest and saves the two tokens in files. They give me the file paths, not the tokens. Two gateways run against the local cluster. Check:

1. A DM streams a reply. A reply in the thread continues the session.
2. Kill one gateway in the middle of a long reply. The other continues **the same Slack message**. This settles the open question from the design. If Slack refuses, the text continues in a new message and nothing else changes.
3. Let a reply run past 10 minutes.
4. Send a prompt from the web UI to the same session. It appears in the thread with its answer.
5. Post an ephemeral message with a dropdown by hand. This settles the picker question for step 5 of the design.

If the user would rather not wait for a test app, everything except this section can be done and pushed without it.

## Decisions and learnings

Written from the working session, its ledger, the task and review reports, and the branch's commits. The design this plan refers to isn't published. Unless an entry says otherwise, the agent decided and the developer hasn't objected; the developer approved the plan as a whole.

### Decisions

- **One Slack app for all agents, and several active replicas.** A single active gateway was the alternative. The developer, because processes are redeployed often and have been under heavy load before.
- **The gateway has Socket Mode connections of its own.** The library's client waits without limit for a connection, hides lost ones, and logs addresses with their tickets.
- **The sweep compares positions after all.** The plan had it announce every recently active session, which cost a full look and a Slack call per thread every 15 minutes. The final review showed the cost. harnx-runtime got one small public function for the comparison.
- **A hand-off opens a new thread; a thread never changes its session.** The first version moved the thread to the new session, as the Web UI and the TUI do, but only when the hand-off had created that session. The developer decided against it: a hand-off should work as if the agent had posted the session's link and the person had connected to it, only automatically. That also removed the code for messages caught between two sessions.
- **The new thread starts at the hand-off's prompt, and a session that has a thread in the conversation already gets no second one.** Showing a long history would flood the conversation, and two agents that hand work back and forth would open a thread each time. The developer was told and didn't object.
- **A person who may not use the new session only gets a note.** Connecting by hand would be refused too.
- **After a crash, the last piece of a reply may appear twice,** at most about a second of live text or 2,000 bytes. Smaller pieces would cost more calls to Slack. The developer confirmed that occasional repeats are fine.
- **Once Slack refuses streaming, the rest of that reply is posted as ordinary messages,** only when a passage is complete. Otherwise a message would go out every second.
- **Failures are counted per thread in each replica's memory,** and start anew when progress is saved. Counting deliveries made an ordinary first failure wait 5 minutes. Resetting when Slack accepted text repeated it every few seconds while saving failed.
- **A replica hands a thread over after 10 minutes, or 20 in the middle of a passage.** Without the second limit, a stuck consumer would hold a thread for good.
- **A compaction's summary is kept out of the live reply in harnx-runtime,** not filtered in the gateway. A gateway that joins during a compaction can't know what the text is. The CLI therefore no longer prints the summary either.
- **The gateway checks the bot token once at the start.** A wrong token would otherwise pass readiness and replace working replicas in a rollout. Outages and rate limits don't stop the start.
- **The documented NATS user may create streams under any name.** Session logs get their stream names at runtime. The deny list prevents accidents and doesn't stop an attacker, and the guide says so. The developer confirmed it: only system operators have NATS access.
- **The gateway has its own shard in the release build.** Linking it next to the two review tools peaked at about 16 GB together.
- **Left for later or accepted:** a fragment before the full text when a replica joins in the middle of a model call, which needs an offset in harnx's live events; a message that NATS delivers in the moment a replica stops waits 30 seconds; two Slack apps on one NATS account; pacing of Slack calls, which waits for the load test.
- **Tried on real Slack before the push.** With two gateways, one was killed in the middle of a long answer. The other went on in the same Slack message, with no line missing or repeated, and the manifest's scopes were enough. A hand-off opened its thread, and replies in both threads reached the right agent. Not tried: a reply that runs into Slack's 10-minute limit, and Slack's Stop button.

### Learnings

- After a compaction, harnx writes the kept messages to the log again. Prompts from clients have no timestamp, so the copies can't be told by time. They carry a fence token, which client prompts don't.
- A notice that is answered with "busy" raises its delivery count, so that count says nothing about failures.
- Slack ends its "working" sign when a stream is stopped or runs out, not only when it is told to.
- Slack escapes `&`, `<` and `>` in the text of events. A fake Slack that sends plain text hides that.
- A test with a paused clock and real sockets fires its timeouts while data is still on the way. Short real timings work.
- NATS permissions that let a user update any stream let it empty any stream, through `max_age`. A test that only shows what works doesn't notice.
- The review of each task found real mistakes in most tasks, several of them in the plan's own rules. The final reviews found others that no single task showed, such as the cost of the sweep and a message added to two sessions around a hand-off.
- A prompt that steers a running turn has the same admission as the prompt that began the turn. Only the one whose ID is the invocation's ID began it.
- The takeover test needs a worker of its own. On the local cluster each gateway starts a worker that ends with it, so killing the gateway stops the agent too.
