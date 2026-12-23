# Run limits and sub-agent termination

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Bound execution, inherit deadlines, and interpret termination results.

### Run Limits & Sub-Agent Termination

Harnx bounds autonomous agent executions and runaway loops using runtime-owned wall-clock deadlines. Generated delegation tool metadata describes the target's allowance and when to set an override. Stopped invocations return continuation advice with available public results; shared agent prompts don't need run-limit instructions. CLI `--token-budget` remains an independent accounting limit for non-interactive one-shot prompts.

#### Delegation Parameters and Policy Precedence

When delegating via `{agent}_session_prompt`, callers can pass:
- `message` (required string): The prompt message for the sub-agent.
- `attachments` (optional array of strings): Canonical `cid:` URLs.
- `session_id` (optional string): Prior session ID to continue, or omitted to start a fresh session.
- `timeout_secs` (optional integer, seconds): Per-call timeout override.

Effective deadlines follow a four-tier precedence hierarchy:

1. **Global configuration**: `run_limits.timeout_secs` set in `config.yaml`.
2. **Target agent configuration**: `run_limits.timeout_secs` set in the target agent's Markdown front matter. The publishing target worker's effective configuration (including package patches) is authoritative; target policy is never inferred from caller heuristics.
3. **Call-level override**: `timeout_secs` passed in `{agent}_session_prompt`.
4. **Ancestor deadline clamp**: `min(admitted_at + local allowance, ancestor deadline)`. Target configuration and call overrides cannot extend a frozen ancestor deadline.

The `timeout_secs` field accepts integers, not strings:
- **Omitted, `null`, zero or negative integer**: Inherits the next policy level. Delegation uses the target's effective policy; the target inherits global configuration. With no positive configuration, the finite fallback is **86,400 seconds (24 hours)**.
- **Positive integer**: Sets an explicit finite local allowance in seconds, clamped by any ancestor deadline. Large values such as `604800` (7 days) or `2592000` (30 days) are allowed; overflow is rejected.

There is no deadline-disable setting. The 24-hour fallback is user-chosen policy, not a workload-calibrated threshold. New root admissions, including macros and incoming MCP requests, always receive finite deadlines; replay and config reload retain existing frozen records.

#### Runtime-Owned Deadlines & Worker Enforcement

Autonomous run deadlines belong to the runtime, not the delegating model:

- **Root run boundary**: A trusted external admission (such as an interactive user command, a top-level CLI prompt, or an HTTP request via `harnx-serve`) mints an immutable `RunIdentity` and sets the initial run deadline. HTTP callers can only shorten this deadline at admission; they cannot extend it beyond configured policy. The worker enforces this against the target agent's limit, so it holds when `harnx-serve` has no agent files. A CLI `--timeout-secs` sets the allowance instead, and may be longer than the agent's limit.
- **Inheritance across delegations**: All child delegations, handoffs, and resumed sessions within that autonomous run inherit the root run's deadline (`parent.deadline`). Autonomous activity cannot renew or extend this deadline.
- **Worker-owned enforcement**: The worker daemon enforces deadlines independently while awaiting models, tool executions, retries, and nested sub-agents. If a calling process disconnects or dies while waiting, the detached worker continues running under its independent deadline and terminates cleanly when that deadline expires.

Delegation results omit a leading `<think>...</think>` block from the child's response. A thinking-only response returns an empty `response`. Child session logs retain the original response, including thinking.

#### Result Envelope on Limit Reached

When a sub-agent invocation reaches a timeout, repetition or compaction limit:
1. The child session turn ends. A timeout cancels it through the worker cancellation path; repetition and compaction-limit stops end it with a terminal error entry instead, so no cancel is logged.
2. The sub-agent tool completes as a normal `Ok` tool result (not an unhandled tool error).
3. The returned JSON object includes a synthesized explanation in `response`, terminal progress in `sub_agent_progress`, and structured metadata in `termination`:

```json
{
  "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
  "response": "The invocation was stopped after reaching its time limit.\n\nPublic progress (partial):\nAnalysis complete for auth middleware. Drafted fix in plan.\nReferences: cid:plan:pantheon%2Fatlas/armDRA/issue-2222\n\nNo thinking text was captured (the non-streaming path produces none mid-call).\n\nLocal invocation allowance expired. Inspect saved public results and revise or narrow instructions before continuing the same session id `01948a3f-7b1c-7123-8901-abcdef123456`, only while the outer run remains live. Do not retry unchanged.\n\nUsage: used 165 budgeted tokens.",
  "sub_agent": {
    "agent": "researcher",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456"
  },
  "sub_agent_progress": {
    "invocation_id": "8aa9a68a-034e-4df3-a9cf-6db978644f30",
    "agent": "researcher",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "status": "failed",
    "elapsed_ms": 30012,
    "usage": {
      "input_tokens": 120,
      "output_tokens": 45,
      "cached_tokens": 0
    },
    "tool_call_count": 1
  },
  "termination": {
    "kind": "timeout",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "usage": {
      "input_uncached": 120,
      "cache_write": 0,
      "output": 45,
      "budgeted": 165
    },
    "thinking_excerpt": null,
    "retry_hint": "Local invocation allowance expired. Inspect saved public results and revise or narrow instructions before continuing the same session id `01948a3f-7b1c-7123-8901-abcdef123456`, only while the outer run remains live. Do not retry unchanged.",
    "scope": "local_invocation",
    "deadline": "2026-10-02T05:30:00Z",
    "run_id": "01948a3f-7b1c-7000-8000-000000000001",
    "invocation_id": "8aa9a68a-034e-4df3-a9cf-6db978644f30",
    "public_progress": {
      "available": true,
      "output_excerpt": "Analysis complete for auth middleware. Drafted fix in plan.",
      "references": [
        "cid:plan:pantheon%2Fatlas/armDRA/issue-2222"
      ]
    }
  }
}
```

Field reference for `termination`:
- `kind`: `"timeout"`, `"repetition"` or `"compaction_limit"` (or `"budget_exceeded"` in CLI contexts).
- `session_id`: Session ID of the stopped turn.
- `usage`: Token metrics for the turn (`input_uncached`, `cache_write`, `output`, `budgeted`).
- `scope`: Timeout scope derived from the worker's frozen record:
  - `"local_invocation"`: Only the local invocation allowance expired while the outer run deadline remains live.
  - `"inherited_deadline"`: An ancestor run deadline expired.
  - `"outer_run"`: The top-level run deadline expired.
- `deadline`: Absolute UTC ISO-8601 timestamp of the frozen deadline.
- `run_id`: UUID of the root run.
- `invocation_id`: UUID of this specific invocation.
- `public_progress`: Available partial output and artifact references:
  - `available`: Boolean indicating whether public output or artifact references were captured.
  - `output_excerpt`: Bounded public assistant text (up to 4 KiB).
  - `references`: Array of up to 16 canonical `cid:` URLs discovered during execution (up to 1,024 bytes per URL).
  - If no output or artifact references were captured, `available` is `false` and public progress is reported as unavailable.
- `thinking_excerpt`: Always `null` in sub-agent delegation results. Child reasoning is not returned to the parent; the child session's own log and events retain it. CLI termination diagnostics can still include a bounded thinking excerpt.
- `retry_hint`: Guidance describing continuation rules based on termination scope.
- For `"repetition"` stops: `source` (`"tool_calls"`, `"answer"`, or `"thinking"`), and for tool calls `tool` and `count`.
- For `"compaction_limit"` stops there are no extra fields. The limit and the number of compactions are in `retry_hint` and `response`.

#### Compaction Limit Stops

An agent that keeps compacting its context without any new input is stopped once it reaches `max_compactions_without_input`. [Compaction limit](../configuration/behavior.md#compaction-limit) describes the key, how compactions are counted and when the limit is checked.

A synchronous `{agent}_session_prompt` returns the stop as an ordinary result, like a timeout. `termination.kind` is `"compaction_limit"` and `sub_agent_progress.status` is `"done"`, because the child stopped cleanly with its session intact. For example, with a limit of 20 (`response` abridged: it also carries the public progress, thinking and usage sections that every synthesized stop has):

```json
{
  "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
  "response": "The invocation was stopped because the session compacted its context 20 times since the last outside input (limit 20).\n\n…\n\nThe agent paused after 20 compactions without new input (limit 20). Send another message to session id `01948a3f-7b1c-7123-8901-abcdef123456` to let it continue from its compacted context.\n\n…",
  "termination": {
    "kind": "compaction_limit",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "usage": { "input_uncached": 120, "cache_write": 0, "output": 45, "budgeted": 165 },
    "thinking_excerpt": null,
    "retry_hint": "The agent paused after 20 compactions without new input (limit 20). Send another message to session id `01948a3f-7b1c-7123-8901-abcdef123456` to let it continue from its compacted context."
  }
}
```

To resume, send another message to the same session. The message resets the count and the agent continues from its saved summary. Before sending the same task again, read what the agent produced and say what to change, because an unchanged retry tends to compact the same way.

The asynchronous `{agent}_session_send` and `{agent}_session_wait` don't synthesize this result yet. A settled `session_wait` for a stopped turn reports a failed prompt whose `failure` is the worker's raw error text, which ends with the machine-readable marker:

```text
Stopped: the session compacted 20 times without new input (limit 20); send another message to continue. harnx:compaction_limit {"limit":20,"compactions":20}
```

The same resume rule applies: send another message to that `session_id` with `session_send` or `session_prompt`.

#### Tool-Local Continuation Advice

The tool's `response` and `termination.retry_hint` explain each stop. An expired inherited or outer deadline says not to retry and to return to the user to confirm continuation with a new external instruction. A local timeout allows revised instructions to the same `session_id` only while the ancestor run remains live; local scope alone doesn't guarantee it is still live when the reply arrives. Repetition stops ask for a changed approach. A compaction-limit stop asks for another message to the same `session_id`. Available durable public output and artifact references accompany the advice; missing output is reported as unavailable.

Expired admission or pre-dispatch failures also identify the exhausted scope and explain continuation, even when returned through an error envelope rather than a completed worker result. They don't claim that new tool output was produced. These are tool-local responses, not policies to copy into every agent prompt.

#### System Boundaries and Operational Invariants

- **Trusted frontend boundary**: Trusted external admissions establish run boundaries. Mid-turn user inputs steer an active turn without resetting or extending the autonomous run deadline.
- **Persisted run records & replay recovery**: Admission records (`RunLimitsRecord`) are persisted durably before execution. On replay or worker restart, the saved record is loaded rather than computing `now + timeout`. Completed child results are recovered before checking expiry, ensuring successful historical work is not converted into a false timeout.
- **Every prompt needs an admission**: A worker runs only a prompt with a durable admission. One without, such as a prompt sent before run admissions existed, ends its session's turn with an error asking for it to be sent again, which admits it as a new run. It never runs under default limits.
- **Cancellation is not rollback**: Terminating an invocation interrupts pending turns, but does not revert side effects already executed (such as files created or edited, git commits, or external tool executions).
- **Bounded clock skew**: Distributed nodes assume bounded clock skew across machines for UTC deadline evaluation.
- **Tool metadata snapshots**: Tool descriptions advertise target policy resolved at worker registration. Modifying agent front-matter or package patches after registration requires re-registering or restarting the worker to advertise updated descriptions, though worker admissions resolve against current files on disk.

#### Current-Run Timing Notices

The runtime delivers timing notices when due at safe boundaries before model calls. These are informative messages about the current run's elapsed time and deadline progress, not executable prompts. They don't advance the turn cursor, require admissions, or create new invocations.

Each notice line has three segments separated by `|`: the structured JSON receipt (harness bookkeeping used for recovery), machine-parsed timing fields, and guidance prose. The prose is self-contained on every notice: it identifies the note as harness-generated rather than a user message, explains what `elapsed`, `deadline`, `remaining`, and `budget` mean, and gives pacing guidance. Urgency follows the run's current position (the strongest covered 50%/75%/90% milestone in the receipt's cumulative coverage), not just why this notice fired, so a threshold that fires late or coalesces with a periodic bucket still gets the right wrap-up instruction, and later notices after 90% never revert to normal-pace wording. Runs without a deadline get elapsed-only context. The guidance stays within verified behavior: an expired deadline ends the run with a result a retry cannot renew, and it never claims in-flight tools are forcibly stopped at the deadline instant. Compact display helpers (TUI and CLI rendering) parse only the fields segment, so the prose never corrupts their one-line form, and legacy notices without guidance prose render unchanged.

The clock measures the current run, not the conversation's lifetime. Admitted runs start at the saved admission timestamp, including setup time before execution. A child run uses its own admission timestamp and its effective deadline, clamped to its ancestor's deadline. Retries and worker recovery don't reset or extend these saved limits.

**What gets delivered:**
- **Initial notice** (after the first user prompt in a run): The run's start timestamp, current timestamp, elapsed time, and effective deadline, remaining time, and total budget when a deadline exists.
- **Deadline warnings** (at 50%, 75%, 90% of the deadline budget): Updated timing context, including elapsed time, remaining time, and total budget.
- **Elapsed updates** (every 15 minutes of run time): The total elapsed time, even when there's no deadline.

**Delivery behavior:**
- Timing notices are delivered at the **safe boundary** between tool result return and the next model call. Long-running tools may delay these notices — they don't interrupt in-progress work or create additional model calls.
- Notices are coalesced: if multiple milestones are reached before a safe boundary, the notice covers all of them in a single receipt.
- Unmanaged runs without a deadline receive initial and elapsed-time notices, not deadline warnings. Admitted roots still have a finite deadline, including the default 24-hour fallback.
- The initial notice repeats on every new run. A new root admission (external prompt), child invocation, or handoff invocation starts a fresh timing context; retries within the same invocation don't re-emit already-covered milestones.
- Timing notices are persisted in the session log as `[Runtime note]` messages with a reserved identity, even when ordinary user-input appends are skipped (`skip_user_log_append`). Stable append IDs prevent retry duplicates. Recovery reads receipts from the raw log, so compaction can archive old timing context without losing milestone progress.

**What this doesn't guarantee:** Timing notices inform the model about remaining budget, but they don't guarantee the model can finish before the deadline. Long tools may still run beyond the boundary where a warning would be delivered.

**Deployment compatibility:** Pre-receipt workers treat durable timing rows as executable prompts and can refuse activation for missing admission. Writers are always on, so use the [hard-cutover and retained-reader rollback procedure](../deployment/timing-rollout.md#timing-receipt-compatibility-cutover-and-rollback). Draining sessions alone does not permit an old-reader rollback; completed histories still contain receipts. Readers older than the guidance prose also render it imperfectly: the JSON receipt still parses (it ends at the first `|`), but their compact one-line form doesn't know the second separator, so the prose is appended to the last timing field's value (`budget` on bounded runs, `elapsed` on unmanaged ones). The artifact is display-only.
