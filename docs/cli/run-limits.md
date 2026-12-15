# Bounding a one-shot run

[Documentation](../README.md) · [Command-Line Guide](../command-line-guide.md)

Set one-shot execution limits and interpret streaming and stderr output.

## Bounding a One-Shot Run

Non-interactive prompts (`harnx prompt` or `harnx -- <text>`) can set per-invocation controls using `--timeout-secs` and `--token-budget`. Worker-owned run deadlines also apply to TUI and Web UI admissions, with a finite 24-hour fallback when no positive policy is configured.

### Thought and Answer Streaming Output

On a TTY with highlight enabled, streamed thinking renders distinctly: a dim
`Thinking` label line opens each thought block, and the thought text prints in
dim italic gray without its `<think>`/`<thinking>` wrapper tags. Answer text
streams through the markdown renderer as before. Tags split across streamed
chunks are held back so they never appear on screen mid-stream.

In non-TTY (piped) output and with `--no-highlight`, nothing changes: thinking
stays embedded in the answer text with its literal `<think>…</think>` tags,
byte-for-byte, so scripts that parse the raw output keep working.

Bounding options:

- `--timeout-secs <SECONDS>`: A positive value sets the admission allowance and a caller-side observer timer. Passing `0` or omitting the option leaves that observer timer off; the worker still uses target/global policy and the finite 24-hour fallback.
- `--token-budget <TOKENS>`: Maximum budgeted tokens for the invocation. Passing `0` or omitting the option means unlimited tokens.

### Limit Exhaustion Behavior

The two limits end the turn differently. A `--timeout-secs` expiry is a
caller-side interrupt: the CLI appends a durable `Cancel` to the session log,
which terminates the turn wherever the worker is. `--token-budget` is enforced
worker-side at a round boundary, before a model call, so it ends the turn with
an `Error` entry instead — nothing is cut off mid-flight, and there is no
interrupt to deliver.

Either way, the caller-facing behaviour is the same:
1. Harnx writes a synthesized human-readable explanation to `stdout`.
2. Harnx writes a single compact JSON line to `stderr`.
3. The process exits with code **2** (distinct from generic error exit code 1).

If `--final-only` is active, normal startup headers and progress lines are suppressed, but on limit exhaustion Harnx still prints the synthesized text to `stdout` and the JSON line to `stderr`.

A turn can also be stopped without either flag. When loop protection (see
[Loop Detection](../configuration/behavior.md#loop-detection)) ends the turn because
the model kept making the same tool call with the same result or kept
repeating the same text, the one-shot run reports it like a budget stop: the
synthesized explanation on `stdout`, one JSON line on `stderr` with `kind` set
to `"repetition"`, and exit code **2**.

An agent that keeps compacting its context without new input is stopped the
same way when it reaches `max_compactions_without_input` (see
[Compaction limit](../configuration/behavior.md#compaction-limit)). The
one-shot run prints the synthesized explanation on `stdout`, one JSON line on
`stderr` with `kind` set to `"compaction_limit"`, and exits with code **2**.
The session keeps its saved summary. Pass the `session_id` from the JSON line
with the same `--agent` and a new prompt to continue. The new prompt resets the
count. The JSON line has the common fields only, and `retry_hint` names the
limit and the number of compactions:

```json
{"kind":"compaction_limit","session_id":"01948a3f-7b1c-7123-8901-abcdef123456","usage":{"input_uncached":120,"cache_write":0,"output":45,"budgeted":165},"thinking_excerpt":null,"retry_hint":"The agent paused after 20 compactions without new input (limit 20). Send another message to session id `01948a3f-7b1c-7123-8901-abcdef123456` to let it continue from its compacted context."}
```

### Stderr JSON Interface

The single stderr JSON line provides a stable, machine-readable contract for downstream scripts and tooling:

```json
{"kind":"timeout","session_id":"01948a3f-7b1c-7123-8901-abcdef123456","usage":{"input_uncached":120,"cache_write":0,"output":45,"budgeted":165},"thinking_excerpt":null,"retry_hint":"Inspect saved public results before sending revised or narrower instructions to the same session id `01948a3f-7b1c-7123-8901-abcdef123456` within a live run. Do not retry unchanged."}
```

A repetition stop adds `source` after `retry_hint`, and for repeated tool calls `tool` and `count` as well:

```json
{"kind":"repetition","session_id":"01948a3f-7b1c-7123-8901-abcdef123456","usage":{"input_uncached":120,"cache_write":0,"output":45,"budgeted":165},"thinking_excerpt":null,"retry_hint":"Inspect saved public results and change the repeated approach before continuing the same session id `01948a3f-7b1c-7123-8901-abcdef123456` within a live run. Do not retry unchanged.","source":"tool_calls","tool":"fs_read","count":4}
```

Field reference:
- `kind`: `"timeout"`, `"budget_exceeded"`, `"repetition"` or `"compaction_limit"`.
- `session_id`: Session ID of the cancelled turn. Pass this ID together with the same explicit `--agent` on a subsequent prompt command to retry in the same session. After a `"compaction_limit"` stop the new prompt continues from the saved summary.
- `usage`: Object containing token metrics for the cancelled turn:
  - `input_uncached`: Uncached input tokens.
  - `cache_write`: Tokens written to prompt cache.
  - `output`: Output tokens generated.
  - `budgeted`: Budget metric: `(input_tokens - cached_tokens) + output_tokens`. Excludes prompt cache reads.
- `thinking_excerpt`: String containing captured thinking text prior to cancellation, or `null` if none was captured.
- `retry_hint`: Human-readable text explaining how to retry the session.
- `source`, `tool`, `count`: `source` is present only when `kind` is `"repetition"` and says what kept repeating: `"tool_calls"`, `"answer"` or `"thinking"`. `tool` and `count` appear only with `"tool_calls"`: `tool` is the name of the repeated tool, and `count` is how many identical calls with identical results had run within the 10-minute window when the turn was stopped.

### Execution & Limitation Details

- **Budget metric & scope**: Token budget applies per invocation as a fresh delta. Each retry starts with a clean budget allowance. Workers evaluate token usage at turn boundaries before calling the model, so at least one model call executes when `--token-budget` is positive.
- **Worker-owned deadlines & CLI budgets**: `--timeout-secs` sets an admission deadline on the worker session while also maintaining a caller-side observer timer. Detached workers enforce this deadline independently and terminate even if the CLI process disconnects. In contrast, `--token-budget` is an independent token accounting limit evaluated worker-side before model calls for non-interactive CLI prompts.
- **Thinking excerpt limitation**: Non-streaming model calls do not yield partial thinking text during an active request. A mid-call timeout on a non-streaming request produces an empty thinking excerpt ("none captured"). Budget exhaustion triggers at turn boundaries and can include thinking text when streaming is enabled.
