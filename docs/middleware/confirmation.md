# Confirmation and resume

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Suspend a call for confirmation and resume it without duplicate effects.

## Confirm and resume

Worker turns persist confirmation requests and checkpoints, then suspend until a
frontend answers. The interpreter stops while waiting, so human response time
doesn't consume its script timeout. The invocation's execution deadline still
counts down. An engine context outside worker turns without an interaction driver
returns `interaction not supported here`.

The [Tool Confirmation Guide](../tool-confirmation-guide.md) covers TUI, serve/web,
A2A and ACP responses, including notes and reconnects.

Before dispatching a tool, branch on the user's answer:

```bash
if confirm --id gate 'Proceed?'; then
  next --id run
else
  deny 'not approved'
fi
```

Python equivalent:

```python
if confirm('Proceed?', id='gate'):
    call_next(id='run')
else:
    deny('not approved')
```

With no accepted answer, `confirm` records an interaction tagged
`harnx.kind: confirm`, stops the interpreter, and returns the host checkpoint.
It doesn't wait inside the interpreter. A denial is an ordinary false result:
use an `if` branch, since a bare Bash `confirm` returning 1 follows `set -e`.
Fatal outcomes and suspension bypass `on_error`, even with `on_error: allow`.
Printing interaction-shaped JSON to stdout cannot request or answer anything.

A resume starts the chain from the beginning with accepted responses supplied by
the host, never injected into `tool_input().arguments`. An answer is bound to the
session storage key, round sequence, original tool-call ID, chain version,
middleware name, enclosing `next` step path, interaction key, kind and canonical
payload. Changing the message prompts again. `answer('gate')` returns the latest
accepted response for that key in this frame as
`{interaction_id, action, data, note?}`; an unanswered key returns nothing. It
never suspends and can't turn model-authored arguments into an accepted response.

Use explicit `--id` / `id` values whenever a rerun can skip or reorder `next`
calls or confirmations. Unlabeled operations use separate 1-based ordinals for
`next` and interactions within each frame. If a rerun skips its first `next`,
ordinal 1 now labels a different operation and can select the earlier operation's
answer. Explicit logical keys keep that operation's identity stable. Loop
iterations need distinct keys. Keys don't cache execution.

### Keep a downstream result without running the tool twice

Save the envelope before confirming. On resume, restore it rather than calling
`next` again:

```bash
if saved result > /tmp/r.json; then
  :
else
  next --id run > /tmp/r.json
  save result "$(cat /tmp/r.json)"
fi
if confirm --id keep 'Keep this result?'; then
  respond "$(cat /tmp/r.json)"
else
  deny 'Result discarded. The command already ran.'
fi
```

Python equivalent:

```python
result = saved('result')
if result is None:
    result = call_next(id='run')
    save('result', result)
if confirm('Keep this result?', id='keep'):
    respond(result)
else:
    deny('Result discarded. The command already ran.')
```

`saved` reads the previous attempt's stash, not values newly saved in the current
attempt. Envelopes can be nested inside saved JSON; restoring them reactivates
only their retained refs in this frame. Private media, execution observations
and control metadata stay in host snapshots, not script JSON or interaction
payloads. Nested suspension checkpoints ancestors and completed frames as well
as the frame issuing the request.

Limits are **256 KiB of serialized JSON stash per frame** and **8 MiB per call
checkpoint**, including frame metadata and retained snapshots (with private
observations). Exceeding a limit fails the call rather than returning a partial
checkpoint. Plain `next; confirm 'Keep?'` still executes `next` again on resume.
Neither helper provides exactly-once effects across crashes.
