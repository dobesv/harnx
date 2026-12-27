# Behavior, appearance, and session titles

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Configure appearance, terminal status, loop detection, and titles.

## Other Settings

### RAG

See the [RAG Guide](../rag-guide.md) for detailed setup instructions.

### Appearance

- **highlight**: Whether to enable syntax highlighting.
- **light_theme**: Whether to use the light theme.

### Terminal Status

Harnx signals agent status (working, blocked, done, interrupted, error) to
compatible terminals via OSC escape sequences:

- **Terminal support**: Orca renders status in panes via OSC 9999. kitty (v0.40+),
  JetBrains IDEs (2024+), and Windows Terminal render progress indicators in
  tabs/docks via OSC 9;4 (ConEmu progress). Zed is unsupported (alacritty
  backend drops OSC sequences).
- **terminal_status**: Boolean to enable/disable emission. Defaults to `true`.
  Set to `false` in `config.yaml` or via `HARNX_TERMINAL_STATUS=0` environment
  variable to disable.
- **Auto-disable**: Emission is suppressed when stdout is not a TTY,
  `TERM=dumb`, or `CI` is set in the environment.

Error state renders as a red progress bar (OSC 9;4 state=2). In OSC 9999, both
interrupted and failed turns are sent as `{"state":"done","interrupted":true}`,
because Orca has no separate state for a failed turn.

Example `config.yaml`:

```yaml
terminal_status: false  # Disable terminal status emission
```

Or via environment:

```sh
HARNX_TERMINAL_STATUS=0 harnx
```

### Loop Detection

Harnx stops an agent that keeps making the same tool call and getting the same
result. Two calls are the same when they use the same tool with the same
arguments (the order of keys does not matter) and return the same result, and
only calls from the last 10 minutes are compared. A call that returns something
new, such as a poll of a job that is making progress, is not a repeat. A poll
that keeps getting the same answer is a repeat, such as a status check that
always says "still running". `time_wait` and `time_wait_until` report when they
started and ended, and a still-running `bash_wait` reports how long the process
has been running, so their results differ from one call to the next.
Every `bash_exec` result for a command that ran carries a fresh execution id,
so a repeated `bash_exec` command is never counted. A `bash_exec` call that
fails before its command starts, such as one with an empty command, returns
the same error each time and does count.
A failed call's result is compared without the `partial_result` that names what
the attempt started, so a sub-agent call that times out every time counts even
though each attempt started a different child session. The rest of the result,
including the error, must still match. For a failed `bash` script or script tool,
`partial_result` holds the script's own output, so it is compared too.

- The 2nd to 4th identical call runs, and harnx appends a `[harnx]` note to its
  result saying how many times the call has repeated.
- The 5th is refused. It does not run, and the model gets an error that says
  when the call may run again.
- If the model's next response asks for a call that would be refused too, or
  the same call would be refused a third time, harnx ends the turn with an
  error naming the tool. A parent agent that delegated to the agent receives
  this as a `termination` of kind `"repetition"` (see the
  [Agent Guide](../agent-guide.md)), and a one-shot `harnx prompt` exits with
  code 2 (see
  [Limit Exhaustion Behavior](../cli/run-limits.md#limit-exhaustion-behavior)).

The count covers one turn. It starts over when a message arrives mid-turn or the
session is compacted. [Results repeated across
compactions](#results-repeated-across-compactions) are handled separately.

The guard is on by default. To turn it off everywhere, set this in
`config.yaml`:

```yaml
loop_detection:
  tool_calls: false
```

or start harnx with `HARNX_LOOP_DETECTION=0`, which takes precedence over
`config.yaml`. The guard runs in the worker that executes the turn, so a
separately deployed worker needs the setting in its own `config.yaml` or
environment. An agent can override the global setting in its front matter, for
example an agent whose job is polling:

```yaml
---
loop_detection:
  tool_calls: false
---
```

The agent's own value wins over the global one in both directions. An agent
that sets `tool_calls: true` keeps the guard on even when
`HARNX_LOOP_DETECTION=0`, and an agent that does not set it follows the global
value.

To see where the guard would have stepped in on a stored session:

```sh
harnx dump session <agent> <session-id> --check-loop-detection
```

The [Command Line Guide](../command-line-guide.md) describes the output and its
limits.

#### Results repeated across compactions

Compaction replaces old messages with a summary, and a summary keeps little of
a large tool result. An agent that needs the result again asks for it again,
the context fills, and the session compacts again. The count of identical
calls can't catch this, because it starts over at each compaction. A second
guard, `repeated_results`, keeps a record for the whole turn of the large
results the agent was sent, and compares results by content, so the same file
fetched with a different length limit still matches. It has three parts.

- **A list after the summary.** Each request after a compaction lists the
  large results the compaction removed, with the tool, its arguments, the size
  and the arguments to search inside that result (`view: "body"` with `grep` when
  a `call_id` is present) or read the log entry back with
  `harnx_agent_session_history_read`. The list holds at most 40 results and
  6 KiB, the most recent ones, and is built from the archived messages for each
  request, so nothing is added to the session log.
- **A pointer instead of the body.** The first time a call returns a large
  result the agent already had before a compaction, the result comes back in
  full with a `[harnx]` note. After that, the same content comes back as a
  short pointer to the earlier result in the session log, with the arguments
  to search inside it first when a `call_id` is available, or read the bounded
  entry. An agent without `harnx_agent_session_history_read` in its
  `use_tools` could not follow a pointer, so it always gets the body and the
  note. Repeated `harnx_agent_session_history_read` results are withheld with
  a short note instead of a pointer, so pointers never nest into other history
  reads.
- **A stop.** The first pointer to a result (or first withholding of a history
  read) tells the agent where it is. If three responses in a row only ask again
  for results harnx has already pointed to or withheld, harnx ends the turn. A
  parent agent receives a `termination` of kind `"repetition"` with `source`
  set to `"repeated_results"`.

Only results of 8 KiB or more are tracked, so a status poll is never touched,
and a call whose result changed is returned in full. The record covers one
turn and at most 2,000 results. A message arriving mid-turn clears it. It is
not rebuilt when a turn continues after a worker restart or an approval. The
guard sees each tool call the model makes, so a fetch made inside a `bash`
script is not tracked; only the script's own result is.

This guard is on by default. To turn it off, set `repeated_results: false` in
`config.yaml` or in an agent's front matter:

```yaml
loop_detection:
  repeated_results: false
```

#### Repeated output

Harnx also stops a model that streams the same text over and over, which some
models do in their answer or in their reasoning. When the last 2,000 or more
characters of either one are the same piece of text repeated at least four
times back to back, harnx stops the response and sends the request again with
a short note telling the model it was repeating itself. If the model repeats
itself again, harnx tries the agent's next fallback model with the same note,
and when no model is left it ends the turn. A parent agent receives this as a
`termination` of kind `"repetition"` with `source` set to `"answer"` or
`"thinking"`, and a one-shot `harnx prompt` exits with code 2. The text
streamed before a stop stays on screen, but only a reply that finished is
saved.

When a provider streams its reasoning through an OpenAI chat-completions API,
clients such as `openai-compatible` and `llama-server` put that reasoning in
the answer text, wrapped in `<think>` tags. A reasoning loop from such a
provider is still stopped, but harnx sees it as a repeating answer: the note
says the reply repeated, and `source` is `"answer"`.

Only exact repetition counts, so a list that repeats a pattern with different
values, such as numbered steps, is never stopped. Legitimate output that
repeats one block verbatim for 2,000 or more characters is stopped, though,
such as a zero-filled matrix or array initializer, an empty table or grid
template with identical rows, or identical log lines pasted into an answer. An
agent that writes output like that needs this guard turned off.

This guard is on by default too. `HARNX_LOOP_DETECTION=0` turns off all three
guards. To turn off only this one, set `output: false`, in `config.yaml` or in
an agent's front matter:

```yaml
loop_detection:
  output: false
```

The `--check-loop-detection` replay described above also reports the saved
replies this guard would have stopped.

### Compaction limit

An agent that works on its own for a long time keeps compacting its context. If
it isn't getting anywhere, it can summarize, re-read the same files and
compact again indefinitely, with no one watching. `max_compactions_without_input`
stops a turn after that many compactions with no new input from outside the
turn. This is the one place the limit's behavior is described; other pages link
here.

```yaml
# config.yaml
max_compactions_without_input: 8
```

An agent can set its own value in its front matter, which wins over the global
one in both directions, so `0` in an agent turns the limit off for it. An unset
key or `0` means no limit. `HARNX_MAX_COMPACTIONS_WITHOUT_INPUT` sets the
global value and takes precedence over `config.yaml`. Every shipped agent that
compacts, through a `compaction_agent` or by compacting itself, sets a limit:
`50` for the orchestrators `atlas`, `sisyphus` and `daedalus`; `30` for the
long-running implementers `iris`, `hephaestus`, `plato` and `coder`; and `20`
for the rest.

How the count works:

- **What counts.** Every compaction adds one: threshold compactions, overflow
  recovery, a manual compact, post-turn maintenance, and an agent compacting
  itself with `harnx_agent_session_compact`.
- **What resets it.** A new user prompt, or a message sent while the turn runs
  that the turn picks up. Compacting never resets it, and neither does a
  stop-hook or pending-context resume of the same turn.
- **When it is checked.** At the start of each round, before each model call,
  and before the retry that follows an overflow compaction. A turn stops before
  the model call that follows the Nth compaction. It does not stop after the
  (N-1)th.
- **Input always gets a response.** A round that delivers new input to the
  model is exempt from the check, even when the count is at the limit. If a
  message has been admitted but the turn hasn't picked it up yet, the stop waits
  one round so the turn can.
- **Restarts.** The count is rebuilt from the session log when a session is
  loaded, so a crash, an approval or a stop-hook resume doesn't give the turn a
  fresh allowance.

The limit ends the turn with the termination kind `compaction_limit`. The
[run limits](../agents/run-limits.md#compaction-limit-stops) page describes what
a parent agent receives, and a one-shot `harnx prompt` exits with code 2 (see
[Limit Exhaustion Behavior](../cli/run-limits.md#limit-exhaustion-behavior)).
The saved summary and the session stay intact. To continue, send another message
to the same session, which resets the count. The summarizer also compares each
compaction with the previous summary and says whether the agent is
progressing, stalled or looping; see the [progress check](../agents/prompts.md#progress-check).
The limit is the backstop for the case where that judgment doesn't stop the
agent.

### Session Titles

Harnx can automatically generate a short, human-readable title for each session
using an LLM. For NATS-backed sessions, titles and regeneration bookkeeping are
stored in canonical session metadata rather than in the conversation transcript.
Titles are shown in session listings, and the active title is also used to set
the terminal window title in the TUI and the browser tab title in the web UI (as
`harnx — <title>`).

The title agent receives the first and latest user messages plus excerpts of
intermediate user requests, assistant activity, tool arguments, and tool results. Long sessions retain initial
discoveries and recent progress within an 8,000-character transcript budget, so
fetched issue contents can inform the title even after a follow-up request. After
compaction, the conversation summary supplies earlier context.

- **title_agent**: Name of the agent used to generate titles. When unset, no
  titles are generated. Can be set globally in `config.yaml` or per-agent in an
  agent's front matter (the agent-level value takes precedence). Point it at a
  small, fast chat model.
- **title_update_threshold**: Number of tokens of context growth after which a
  running tool loop regenerates the title. Defaults to `50000`. Set to `0` to
  disable automatic title generation entirely.

Titles follow events, not a clock. Harnx generates a title:

- **First title**: after the tool round in which the conversation reaches about
  1,000 tokens (the system prompt and tool definitions don't count). A prompt
  that is just an issue link is titled after the tools fetch the issue. A longer
  prompt is titled after the first tool round.
- **Final reply**: whenever a turn ends, so the title follows a change of
  subject. This also titles short sessions that never reach 1,000 tokens. If a
  title is still being generated when the turn ends, another follows it.
- **Compaction**: after every compaction, because the summary replaces the
  transcript the title came from. Growth is then counted from the compacted
  context.
- **Growth**: during a tool loop, once the context has grown by
  `title_update_threshold` tokens since the last attempt. A first title that
  fails or comes back empty is also retried on growth, not on every tool round.

Waiting on a sub-agent adds little to the conversation, so it no longer causes
title requests by itself; the triggers above still apply to a session that
waits. A title set with `.set title` stops automatic titling for the rest of the
session.

Example `config.yaml`:

```yaml
title_agent: title-writer      # an agent configured with a small, fast model
title_update_threshold: 50000
```

You can also override the title agent for a specific agent in its front matter:

```yaml
---
model: openai:gpt-6.2-sol
title_agent: title-writer
---
```

**Do not configure a model that reasons at length** (a `:high` or `:max`
effort alias, DeepSeek-R1) as the `title_agent`. Such models spend their token
budget on internal reasoning and often return an empty or truncated title. Use
a small, fast model such as `openai:gpt-6-luna`.

To set a title manually, use the [`.set title`](../tui-guide.md) command in the
TUI. A manually set title freezes automatic regeneration for the rest of the
session.
