# Async delegation implementation

[Documentation](../README.md) · [Contributor guide](README.md)

Change prompt-scoped send, wait, bounded reads, or progress watchers.

### Sub-agent async delegation (session_send / session_wait)

`session_send` and `session_wait` (issue #1550) add durable dispatch and
prompt-specific observation on top of the unchanged synchronous
`session_prompt`; `session_load` gained a bounded `read` contract.
Implementation: `nats_worker/subagent_toolset/async_session/`,
`nats_session/dispatch.rs`, `nats_session_log/window.rs`,
`nats_worker/subagent_toolset/session_read.rs`.

1. **The handle is prompt identity, not execution identity** — `prompt_id` is
   the original `AppendedPrompt.user_msg_id`; `invocation_id` stays diagnostic
   only. Steering can bind several messages to one invocation, so waiting must
   never key on the latest `invocation_prompt_seq` or session result. Repeated
   waits recover the same terminal result without consuming it.

2. **Soft wait is an observation budget, not execution time** — `seconds`
   (1 to 240, default 240) or `forever: true` builds one absolute deadline at
   observer entry that covers repair, polling and broker I/O
   (`observation/budget.rs`); there is no zero-second wait, and `session_load`
   with `prompt_id` is the snapshot that never waits. A wait also ends early
   with `stopped_by: "new_message"` or `"caller_deadline"`. A deadline that cuts a
   scan short leaves the last complete observation's status in the result; the
   status is `unknown` only when no scan finished, the state could not be proven,
   or the broker failed. Expiry never cancels the child and
   never extends the inherited hard `timeout_secs` policy. The send receipt is
   a tool result, not child progress: terminal truth stays runtime-owned, and
   `is_subagent_launcher` (`harnx-toolset`) deliberately excludes
   `session_send` from the generic tool-call timer while `session_wait` and
   `session_load` are observation tools, not launchers.

3. **Authorization is transport-attested, never caller-claimed** — observation
   (`session_wait`, prompt-scoped `session_load`) is namespace-wide: any caller
   in the agent namespace may wait on a prompt handle, and observation must
   never check that the caller is the dispatching parent (issue #2672).
   Dispatch replay and activation still validate caller identity against the
   joined record and `admission.parent_storage_key` via the trusted
   `ToolInvocationContext` session identity (`observation/scope.rs`,
   `nats_session/dispatch.rs`), not user arguments. A missing trusted scope
   fails closed; there is no privileged bypass.

4. **Repair is bounded and separated from the snapshot scan** — a wait may run
   at most one idempotent exact-sequence activation repair
   (`observation/repair.rs`), only for a valid pending prompt with uncertain
   activation; it never appends, changes the deadline, or resumes an
   approval. That side effect is why `session_wait` is classified `Read` but
   cannot claim the read-only hint. `session_load` is a pure read — it never
   resumes, activates or repairs.

5. **Waits return the final reply, never a transcript** — a settled wait
   carries the child's last assistant reply as `response` (found in the 32
   rows before the terminal, `observation/output.rs`), the way
   `session_prompt` returns it; a running one carries a ~2 KiB `activity`
   sample built from the tool round the snapshot already holds, so a poll
   costs no extra read (`async_session/activity.rs`). Waits take no `read`
   option. The first version paged the turn forward from its prompt, so
   every repeated wait on a long child returned the same oldest 128 KiB and
   a finished child's reply was cut off; `session_load` is the only
   transcript reader.

6. **Bounded read contract (`session_load`)** — the entire serialized result,
   metadata included, fits `max_output_bytes` (default 131072, range
   1024..307200).
   Per-event previews default to 250 head lines and 750 tail lines;
   physical scans cap at 1000 records / 8 MiB per page
   (`nats_session_log/window.rs`); holes are explicit `omitted_ranges`
   recoverable through the `entry_index` + `byte_offset` continuation, with
   cuts landing on UTF-8 boundaries. Nested nullable schemas must be verified
   through the production MCP export path
   (`harnx-mcp-server/src/connection/tests.rs::production_subagent_async_specs_export_with_nullable_nested_options`),
   not synthetic conversion tests — strict-mode clients send `null` for
   omitted nested objects (see [Tool parameter schemas](providers.md#tool-parameter-schemas)).

7. **Async admissions are detached from parent interruption** (issue #2779) —
   `session_send` sets `InvocationAdmission.detached` before durable append for
   new invocations. Joined messages keep the existing invocation's admission.
   Parent `Cancel`/`Error`, including restart recovery's prompt-scoped stop,
   cannot refuse the child's next turn or worker resume. An inline soft wait
   doesn't change this. Cancelling `session_send` or `session_wait` stops only
   observation; `SubagentToolset::cancel` interrupts children only for
   `session_new`/`session_prompt`. Ancestor checks
   (`TurnWorker::refuse_resume_under_interrupted_parent`,
   `nats_worker/daemon_turn_input.rs`) stop at a detached admission,
   after checking that invocation's own terminal state for synchronous
   descendants. Explicit `session_cancel` and inherited deadlines still stop
   detached work. The default-false field preserves old admission JSON without
   adding an `InvocationEdgeKind` variant that older readers would reject.

8. **Dispatched prompts report progress from a parent-side watcher, not from
   the child's turn** (issue #2664) — successful dispatch and an authorized
   `session_wait` start (`async_session/progress.rs`) a
   `SubagentProgressReporter` watcher, deduplicated per prompt in-process.
   Keyed on `prompt_id` (the shared `invocation_id`), so dispatch and later
   waits upsert one row. Terminal rows come only from the child prompt's
   durable terminal evidence — a dispatch receipt and a soft-wait expiry are
   tool results and never produce one. The watcher publishes out-of-band on
   the parent's advisory subject and must re-stamp `after_seq` per publish
   (`NatsEventSink::with_live_seq_tracking`), or caught-up clients fence its
   advisories away silently; its durable scan builds a fresh `Budget` per
   pass (`WatchScan::refresh`) because a budget deadline is absolute from
   construction.

### Shared completed-response fitting

Synchronous `session_new` and `session_prompt` share `termination::result_value`.
After its unchanged blocked/no-response branches, `completed_output::fit`
reserves metadata, `response_truncated` and recovery guidance before fitting
only `response`. `response_fit::response_prefix` measures complete serialized
envelopes on UTF-8 boundaries; async observation uses the same helper and keeps
its existing activity/reply/failure priority. Both use `RESULT_MAX_BYTES`.

`run_prompt` preflights the minimal requested/checkpoint identity before metadata
or dispatch side effects. Completed metadata overflow is a bounded recoverable
error, never truncated identity/title/termination. Diagnostics reserve the
engine's optional 4 KiB partial result. Normal sync recovery is unscoped
`session_load(session_id=<returned session_id>)`, then history continuations;
progress invocation IDs are not prompt handles. Synthetic termination text
must not be advertised as verbatim durable history.
