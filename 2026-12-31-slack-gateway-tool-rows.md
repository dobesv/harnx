# Slack gateway: tool calls and sub-agents in the thread

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** While an agent works, its Slack thread shows which tools it uses and which sub-agents work for it, with a link to each sub-agent's session.

**Architecture:** The session log decides which rows there are: a `ToolCalls` entry adds calls and its `ToolResults` entry settles them. Live events only add what the log lacks, which is a call's readable summary and a sub-agent's progress. The wanted rows are saved in the thread's sync record and what Slack shows of them in the open message, so any replica can send the difference.

**Tech Stack:** Rust, `slack-morphism` 2.36 (`SlackStreamChunk::TaskUpdate`, `PlanUpdate`, `SlackStreamTaskDisplayMode::Plan`), harnx-runtime's `SessionFollower`.

**Spec:** `docs/superpowers/specs/2026-12-27-slack-gateway-design.md` ("Writing to Slack"). It isn't published.

## What a person sees

```
▾ Working…
   ✓ Running a command ×2, Searching files
       cargo build
       cargo test
       fs_grep: pattern: TODO; path: src
   ✗ Fetching a URL
       https://example.com/missing
       Failed: https://example.com/missing
   ◌ coder                                   session ↗
The build passes. I'm waiting for the coder…
```

- Back-to-back tool calls share one row, titled by the tools with counts. Text from the agent, a new sub-agent or the end of the turn closes the row, and later calls start a new one.
- Each sub-agent has a row with its name and a link to its session in the Web UI, when `--web-url` is set. When it ends, the row says how, how long it took and how many tools it called.
- Tool results, reasoning and a sub-agent's text are never shown. **Arguments are**, shortened to one line of 200 characters.

## Global Constraints

- Everything in `crates/harnx-slack-gateway/AGENTS.md` applies: save only what Slack has accepted, `Waits::on` around every step, serde defaults for new fields, no message text, arguments or tokens in logs or errors, no IDs in metric labels.
- **Rows never cost text.** If Slack refuses a call that has rows, the same text goes out without them, and that reply shows no more rows.
- Slack's limits: 50 different row IDs in a message (extra ones are dropped), 12,000 characters in a row's `details` (a longer field isn't shown), 12,000 characters of text in a message, 10 minutes for a stream. When a stream times out, Slack turns rows in progress into errors.
- Slack **appends** a row's `details` and `sources` when the same ID is sent again, and replaces `title` and `status`. So details only ever grow, and only the new part is sent.
- Own limits: a row's details 3,000 characters after escaping, then `…more calls not listed`; a line 200 characters, then `…`; a title 256 characters after escaping. `&`, `<` and `>` are escaped in titles, details and link texts.
- A sync record must stay small however long a turn is (NATS takes 1 MB): settled calls are only counted, and a row that is over and that Slack shows is dropped from the record.
- The harnx-runtime and harnx-core crates don't change.
- Nothing company-specific in code, fixtures or docs. No issue numbers in comments. No AI attribution in commits. Never commit `docs/superpowers/`. Never `git stash`.

## Review Focus

1. **A turn with hundreds of tool calls:** the record stays small, and rows past 50 go on in another message. (Tasks 1, 2)
2. **A tool that runs longer than 9 minutes:** the message is finished before Slack marks the row as failed, and the result shows in the next message. (Task 2)
3. **A gateway dies while a tool runs:** another one settles the same row, without repeating its details. (Task 3)
4. **A session is compacted during a turn:** the calls that harnx writes to the log again add no rows. (Task 3)
5. **A tool whose name, arguments or summary contain `<`, `&`, line breaks or very long text:** the row stays one line per call and shows them literally. (Task 1)

---

### Task 1: Working out the rows

**Files:**
- Create: `crates/harnx-slack-gateway/src/rows.rs`, `src/rows/group.rs`, `src/rows/child.rs`, `src/rows/line.rs`, `src/rows/tests.rs`
- Modify: `crates/harnx-slack-gateway/src/lib.rs` (module)

**Interfaces:**
- Consumes: `harnx_core::{tool::ToolCall, session::ToolOutput, event::{SubAgentProgress, SubAgentProgressStatus}}`.
- Produces:

```rust
/// The rows of a turn that aren't over yet, or that Slack doesn't show yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rows { /* private */ }

impl Rows {
    /// The agent calls tools. From a `ToolCalls` entry.
    pub fn call(&mut self, calls: &[ToolCall]);
    /// A call began. Lists it by its rendered summary. Only for a call that `call` added.
    pub fn started(&mut self, call_id: &str, summary: Option<&str>);
    /// Calls ended. From a `ToolResults` entry. Results of unknown calls are ignored.
    /// `link` gives the address of a session of an agent.
    pub fn settle(&mut self, results: &[ToolOutput], link: &dyn Fn(&str, &str) -> Option<String>);
    /// A sub-agent of this session reported progress.
    pub fn child(&mut self, progress: &SubAgentProgress, link: Option<String>);
    /// The agent goes on with text, so later calls get a new row.
    pub fn close_group(&mut self);
    /// The turn is over. What is still running gets its last state.
    pub fn end_turn(&mut self);
    /// All rows, oldest first, with their text already escaped and within its limits.
    pub fn all(&self) -> Vec<Row>;
    /// Forget the rows that are over and for which `is_shown` holds.
    pub fn forget(&mut self, is_shown: impl Fn(&Row) -> bool);
    pub fn is_empty(&self) -> bool;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// `tool:<ID of the first call>` or `agent:<invocation ID>`.
    pub id: String,
    pub title: String,
    pub status: RowStatus,
    /// Only ever grows.
    pub details: String,
    pub link: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus { Running, Done, Failed }
```

Rules the tests pin:

| Case | Row |
| --- | --- |
| A group with calls running, or that may still get more | `Running` |
| A closed group, all calls settled | `Done`, or `Failed` if any call failed |
| A failed call | adds a line `Failed: <its line>` |
| Failed means | the output has `is_error`, `isError` or `blocked_by_hook` set to `true` |
| A call's line | the summary on one line, else `<name>: <key>: <value>; …`, else no line if it has no arguments |
| When a call is listed | when it started, or when it settled if its start was missed |
| Title | friendly titles in order of first use, ` ×N` from the second on, joined with `, ` |
| A sub-agent that runs | title is the agent's name, `Running`, no details |
| A sub-agent that ended | `Done` for `done`, `Failed` for `failed` and `cancelled`; details `done · 1m 5s · 3 tool calls`, without a time of 0 |
| A settled sub-agent | later progress is ignored, except that `done` and `cancelled` correct `failed` |
| `end_turn` with calls running | `Failed`, title + ` (stopped)` |
| `end_turn` with a sub-agent running | `Done`, title + ` (still running)` |

A result's `sub_agent_progress` (the field `completed_subagent_progress` in harnx-runtime reads) is applied like `child`, but only for a call that was running, because compaction writes old results to the log again.

Friendly titles cover only the tools harnx itself ships: `bash_exec` "Running a command", `bash_read_exec_log` "Reading command output", `bash_spawn` "Running a background command", `bash_status` "Checking a background command", `bash_terminate` "Stopping a background command", `bash_wait` "Waiting on a background command", `fetch_fetch_html` and `fetch_fetch_markdown` "Fetching a URL", `fs_edit`, `fs_insert` and `fs_re_replace` "Editing a file", `fs_find` "Finding files", `fs_grep` "Searching files", `fs_ls` "Listing a directory", `fs_read` "Reading a file", `fs_write` "Writing a file", `attachments_attachment_create` "Adding an attachment", `attachments_attachment_read` "Reading an attachment". Any other tool keeps its name.

- [ ] **Step 1: Write the failing tests** in `src/rows/tests.rs`, one per table row, plus:

```rust
#[test]
fn back_to_back_calls_share_a_row_until_the_agent_writes() {
    let mut rows = Rows::default();
    rows.call(&[call("a", "bash_exec", json!({"command": "ls"}))]);
    rows.started("a", Some("ls"));
    rows.settle(&[ok("a")], &no_link);
    rows.call(&[call("b", "fs_grep", json!({"pattern": "x", "path": "src"}))]);
    rows.settle(&[ok("b")], &no_link);
    rows.close_group();
    rows.call(&[call("c", "bash_exec", json!({"command": "pwd"}))]);

    let all = rows.all();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "tool:a");
    assert_eq!(all[0].title, "Running a command, Searching files");
    assert_eq!(all[0].status, RowStatus::Done);
    assert_eq!(all[0].details, "ls\nfs_grep: path: src; pattern: x");
    assert_eq!(all[1].status, RowStatus::Running);
}

#[test]
fn a_long_turn_keeps_the_record_small() {
    let mut rows = Rows::default();
    for n in 0..5_000 {
        let id = n.to_string();
        rows.call(&[call(&id, "bash_exec", json!({"command": "x".repeat(500)}))]);
        rows.settle(&[ok(&id)], &no_link);
    }
    let row = &rows.all()[0];
    assert_eq!(row.title, "Running a command ×5000");
    assert!(row.details.chars().count() <= 3_000);
    assert!(row.details.ends_with("…more calls not listed"));
    assert!(serde_json::to_vec(&rows).unwrap().len() < 10_000);
}

#[test]
fn text_from_tools_stays_on_one_line_and_is_shown_literally() {
    let mut rows = Rows::default();
    rows.call(&[call("a", "x<y", json!({}))]);
    rows.started("a", Some("grep '<a & b>'\n  src"));
    let row = &rows.all()[0];
    assert_eq!(row.title, "x&lt;y");
    assert_eq!(row.details, "grep '&lt;a &amp; b&gt;' src");
}
```

  Also: a line of 201 characters is cut to 199 and `…`; escaping never splits an entity at a limit; `started` and `settle` for an unknown ID change nothing; `forget` keeps a row that is still running; an old record without the field reads as `Rows::default()`.
- [ ] **Step 2: Run them.** `cargo nextest run --workspace -E 'package(=harnx-slack-gateway) & test(rows::)'`. Expected: they don't compile.
- [ ] **Step 3: Implement `Rows`.** A group holds counts by title, the running calls (ID, title, line for the case that no summary comes, whether listed), whether a call failed, whether it is closed, and its details. Objects list their arguments in the order `serde_json` has them; the test above sorts with `Value::sort_all_objects()` first, and so must the code.
- [ ] **Step 4: Run them again.** Expected: PASS.
- [ ] **Step 5: Commit** `feat(slack-gateway): work out rows for tools and sub-agents`.

### Task 2: Rows in a reply

**Files:**
- Create: `crates/harnx-slack-gateway/src/reply/cards.rs`, `tests/it/reply/rows.rs`
- Modify: `src/reply.rs`, `src/reply/finish.rs`, `src/reply/message.rs`, `src/slack/client.rs`, `src/records/types.rs`, `tests/it/fake_slack.rs`, `tests/it/fake_slack/tests.rs`

**Interfaces:**
- Consumes: `Rows`, `Row`, `RowStatus` (Task 1).
- Produces:

```rust
// records/types.rs, in OpenMessage:
/// The rows the message has, at most 50.
#[serde(default)]
pub rows: Vec<ShownRow>,

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShownRow {
    pub id: String,
    pub title: String,
    pub status: RowStatus,
    /// How many bytes of the details Slack has.
    pub details: usize,
    pub has_link: bool,
}

// reply.rs
impl Reply {
    /// Go on with these rows, the first time after a takeover too.
    pub fn set_rows(&mut self, rows: Rows);
    pub fn rows(&self) -> &Rows;
}

// slack/client.rs: the three stream calls take chunks instead of text.
pub enum Chunk<'a> { Text(&'a str), Row(RowUpdate), PlanTitle(&'a str) }
/// What changes in a row: `details` is only the new part.
pub struct RowUpdate { pub id: String, pub title: String, pub status: RowStatus, pub details: Option<String>, pub link: Option<String> }
```

Behavior:

- Streams start with `task_display_mode: plan`.
- `flush` sends the changed rows and the text in one call. A row that hasn't changed isn't sent.
- `next_flush` is due when text waits, when a row differs from what the message shows, and **at `started_at + message_age` while the message shows a running row**. That flush finishes the message.
- A row that no longer fits (51st ID) goes into the next message, after the current one is finished.
- Before a message is finished with an agent still working, its running rows become `complete` with the title + ` (continued below)`, and the plan gets the title `Working…`. The row appears in the next message when it changes next, with all of its details, so a long call leaves no empty message.
- At the end of a reply, rows are as `Rows::end_turn` left them.
- `SlackFailure::Refused` for a call with rows: send the text alone, and no rows for the rest of this reply. Without rows in the call it means what it means today.
- In plain mode (`is_plain`), and after the person pressed Stop, rows are dropped.
- After an accepted flush, `Rows::forget` drops what is over and shown.

- [ ] **Step 1: Teach `FakeSlack` about rows.** Per message: `rows: Vec<FakeRow { id, title, status, details, links }>` and `plan_title`. `title` and `status` replace, `details` and `sources` append. A 51st ID is dropped. `expire_streams` turns `in_progress` into `error`. A `task_update` with an unknown status, or a chunk without `id` or `title`, gives `invalid_chunks`. New: `pub fn rows(&self, thread: &ThreadRef) -> Vec<Vec<FakeRow>>`. Test each in `fake_slack/tests.rs`.
- [ ] **Step 2: Write the failing tests** in `tests/it/reply/rows.rs`, against `FakeSlack`:
  - `a_row_grows_without_repeating_itself`: two flushes with one more line; details are `"ls\npwd"` once, and the second call's chunk has only `"\npwd"`.
  - `an_unchanged_row_is_not_sent_again`: the second `flush` makes no call, and `next_flush()` is `None`.
  - `rows_and_text_go_out_together`: one `chat.startStream` with both.
  - `refused_rows_do_not_cost_text`: `fail_next("chat.appendStream", Code("invalid_chunks"))`; the text arrives in the same message, later rows aren't sent, and `is_plain()` is `false`.
  - `a_message_is_finished_before_slack_fails_its_rows`: `message_age` 200 ms; without new text the message ends with the row `complete` and titled `Running a command (continued below)`, and the plan title is `Working…`. After the call settles, a second message has the row `complete` with all details.
  - `the_fifty_first_row_goes_into_another_message`.
  - `another_replica_goes_on_with_a_row`: serialize `open_message()` and `rows()`, build a second `Reply` from them, settle; one row, details once.
  - `a_reply_with_only_rows_starts_a_message`.
- [ ] **Step 3: Run them.** `cargo nextest run --workspace -E 'package(=harnx-slack-gateway) & test(/reply::rows|fake_slack/)'`. Expected: the reply tests fail.
- [ ] **Step 4: Implement** `cards.rs` (`fn changes(rows: &Rows, shown: &[ShownRow], free: usize) -> Vec<RowUpdate>` and `fn accepted(shown: &mut Vec<ShownRow>, updates: &[RowUpdate])`), then the behavior above in `Reply`.
- [ ] **Step 5: Run the crate's tests.** Expected: PASS, the existing reply tests unchanged except for the new argument type.
- [ ] **Step 6: Commit** `feat(slack-gateway): send rows with a reply`.

### Task 3: Following tools and sub-agents

**Files:**
- Create: `crates/harnx-slack-gateway/tests/it/nats/sync/rows.rs`
- Modify: `src/render.rs`, `src/render/tests.rs`, `src/sync/thread.rs`, `src/sync/writer.rs`, `src/records/types.rs`, `src/sweep.rs`, `tests/it/nats/sync/model.rs`, `tests/it/nats/sync/support.rs`

**Interfaces:**
- Consumes: `Reply::{set_rows, rows}`, `Rows`.
- Produces: `SyncRecord.rows: Rows` (serde default); `Output::Calls { text: String, calls: Vec<ToolCall> }` for `ToolCalls` entries and `Output::Results(Vec<ToolOutput>)` for `ToolResults`; `pub enum LiveRow<'a> { Started { id: &'a str, summary: Option<&'a str> }, Child(&'a SubAgentProgress) }` with `pub fn live_row(event: &AgentEvent) -> Option<LiveRow<'_>>`.

Behavior:

- `ToolCalls`: settle its text as today. If the passage had text, close the group. Then `Rows::call`, flush and save.
- `ToolResults`: `Rows::settle`, then flush and save.
- Live text that `Passage` lets through closes the group.
- `live_row` takes `ToolEvent::Started`, and `TurnEvent::SubAgentProgress` directly or inside `AgentEvent::SubAgent`. All other events of sub-agents stay ignored.
- `TurnEnd`, `Cancel` and idle call `Rows::end_turn` before the message is finished. Then the record's rows are empty.
- Entries that `CopyFilter` calls copies, and everything before `start_at`, add no rows.
- The record is saved with `rows` as wanted and `message.rows` as accepted. So a position may be ahead of what Slack shows of the rows, and whoever goes on sends the rest.
- `sweep::finished_log` counts a record with rows as unfinished.

- [ ] **Step 1: Give the test model tools.** Register a tool server in the sync tests with `slow_tool`, which waits until the test lets it go, `failing_tool`, and a call template on `slow_tool`. Let `with_call` take several calls with their own IDs. Reuse the tool server helpers in `crates/harnx-runtime/tests/it/` as a pattern.
- [ ] **Step 2: Write the failing tests** in `tests/it/nats/sync/rows.rs`:
  - `a_tool_shows_while_it_runs_and_when_it_is_done`: `Running` with its summary while the tool waits, `Done` later, and the answer below it.
  - `a_failed_tool_shows_as_failed`, and the tool's error text is in no Slack call.
  - `results_and_thoughts_are_never_sent`: search all recorded calls for the tool's result and the model's thought.
  - `a_second_gateway_settles_the_row_of_the_first`: `kill()` the first while the tool waits; one message, one row, details once.
  - `a_second_gateway_shows_a_row_the_first_could_not_send`: `fail_next` for the append, then kill.
  - `a_compaction_adds_no_rows`: compact in the middle of a turn with two settled calls.
  - `a_cancelled_turn_stops_its_rows`: title ends with ` (stopped)`, status `error`.
  - `a_sub_agent_has_a_row_with_a_link`: `helper` calls `coder` with a web URL set; `Running`, then `Done` with `1 tool call`, and the link is the child's session.
  - `the_row_of_a_sub_agent_is_settled_by_its_result`: the live progress of the end is missed because a second gateway takes over in between.
  - `the_sweep_repairs_rows_that_were_never_sent`.
  - `an_older_thread_shows_no_rows_from_before_it_starts`: a session with calls before `start_at`.
- [ ] **Step 3: Run them.** `cargo build --workspace --all-targets`, then `cargo nextest run --workspace -E 'package(=harnx-slack-gateway) & test(/sync::rows/)'`. Expected: FAIL, no rows.
- [ ] **Step 4: Implement** the behavior above.
- [ ] **Step 5: Run the crate's tests, then stress the new ones:** `cargo nextest run --workspace -E 'package(=harnx-slack-gateway) & test(/sync::rows|reply::rows/)' --stress-count=20`. Expected: PASS.
- [ ] **Step 6: Commit** `feat(slack-gateway): show tools and sub-agents in the thread`.

### Task 4: Documentation, real Slack and the full checks

**Files:**
- Create: `.changeset/slack-gateway-tool-rows.md`
- Modify: `docs/slack-gateway.md`, `crates/harnx-slack-gateway/AGENTS.md`, `docs/deployment/slack-gateway.md` (only if a permission or setting changed)

- [ ] **Step 1: User guide.** Add the rows to the table of what a person sees. Say that arguments are shown in the thread, that results aren't, that a link needs `--web-url`, and that a row that says "(continued below)" goes on in the next message.
- [ ] **Step 2: Contributor rules.** Add: the log decides which rows there are and live events only add detail; Slack appends details, so a row's details may only grow; the record has the wanted rows and the message has the accepted ones; rows never cost text; a row that is over leaves the record.
- [ ] **Step 3: Changeset** (`harnx: minor`), for users.
- [ ] **Step 4: A script for real Slack,** outside the repository, that starts everything, waits for one DM and says what to look at. It has an agent run two commands, a failing one, one whose text contains `<`, `>` and `&`, and a sub-agent, and stops one gateway while a command runs. It checks the calls it can see, and asks the person only about what is on the screen: that escaped characters look right in titles and details, that details aren't repeated, and that a finished message has no row that still spins.
- [ ] **Step 5: The full pipeline** in `docs/development/verification.md`, with every step.
- [ ] **Step 6: Commit** `docs(slack-gateway): describe the rows`.

## Not in this pull request

- Approving a tool from Slack, and showing that a sub-agent waits for an answer: with approvals, links and Stop.
- Hiding arguments in channels: decided with channels, where other people read the thread.
- Settings for how much of a tool call is shown.
- Steps of a script tool as rows of their own.

## Decisions and learnings

Written from the work's conversation and ledger, the task reviews, a review of the whole branch, two reviews by other model families, a trial on real Slack, and the branch's commits.

### Decisions

- **A row's ID is `tool:<n>`, counted, and not the ID of its first call as planned.** Providers use call IDs again, and Slack would then change an old row. Decided by the agent.
- **The numbers start over only when the message is finished, not with each turn.** After a failed turn the message stays open, and the next turn's row overwrote the old one. Found in review.
- **Idle pauses running rows ("(waiting)") and doesn't end the turn, as planned.** harnx is idle while an approval waits, and the result still comes. The plan would have shown "(stopped)" and dropped the result. Decided by the agent, and the developer was told.
- **An `Error` entry ends the rows too.** A failed turn has no `TurnEnd`. Found by the agent during the work.
- **`Clear` ends the rows only while the session waits.** In a turn that runs, harnx goes on and writes its `TurnEnd`. Ending the reply there repeated text. Found in review.
- **Rows wait on their own after a temporary failure,** for 0.5 to 60 seconds, and the text goes without them. Waiting together would have held up the text. Decided by the agent.
- **A call with rows has the same 15-second limit as any other.** So a Slack that doesn't answer can hold up the text once for that long. A shorter limit was considered. Decided by the agent, because a Slack that hangs holds up text calls too.
- **A replica of the last release that saves a record in between drops its rows,** and one can come out garbled. Row numbers from the log position would avoid it. Left as it is, because it only happens during a deployment and no text is lost. Decided by the agent.
- **The end of a turn waits once for a row that just failed to go out,** for at most half a second and not after a timeout. Without that, one short failure before a brief answer left the old row running, which Slack then shows as failed, and added a message with the right one. First left as it was, then changed on the reviewer's suggestion. An old row can still mislead after a longer problem, and the guide says so.
- **The gateway writes its own heading above the rows:** the running row's title, then for example "4 steps, 1 failed", "Waiting…" or "Working…". Slack's own heading says "Something went wrong" as soon as one tool failed, also when the answer is fine. Found in a trial on real Slack; the agent chose the wording.
- **The details of a row are escaped as Markdown, titles aren't escaped at all.** The plan escaped only `&`, `<` and `>`, in both. Found in the same trial.
- **Deferred:** the "(waiting)" note on a row that only an earlier message has, and remembering rows of a message that was posted whole when another replica takes over.

### Learnings

- Slack's limits for a stream are on the page of `chat.startStream`: a field of a row with more than 12,000 characters is left out without an error, rows past the 50th are dropped with a warning, and rows that still run when a stream times out become errors.
- Slack doesn't document how it formats rows. Measured: `details` is Markdown, so `rm *.o *.a` loses its stars, and a backslash before each special character keeps it as it is. `title` is plain text and shows entities and backslashes. A row that still runs when the message is finished becomes an error. The warning sign next to the heading stays when a row failed, whatever the heading says.
- A shell command that ends with an error is a successful call for harnx. Only an error of the tool itself or a blocked call counts as failed.
- While an approval waits, harnx delivers the session to a worker again every few seconds. Anything the gateway does on each delivery adds up: a failing last call once started another message each time.
- The quality gate matches calls by type name across crates. A `struct Row` here added a finding in the TUI, which uses ratatui's `Row`.
- A worker that is started alone needs `HARNX_NATS_URL` for the tools it serves itself. Without it, it looks for script and sub-agent tools on the local broker.
