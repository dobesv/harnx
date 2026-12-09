# Middleware scripts and failure policy

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Read arguments, call downstream tools, save results, and handle failures.

## Script operations

Bash commands exchange JSON. Python functions exchange dicts and other JSON values.
Neither language is an OS subprocess: BashKit provides a virtual filesystem and
builtins such as `jq`; Monty is a Python subset, not CPython. Host filesystem,
network and subprocess access aren't implicit. Use configured helper tools for
host operations. Scripts are trusted configuration, not model-authored code.

| Bash | Python | Behavior |
| --- | --- | --- |
| `tool_input` | `tool_input()` | Read call context and effective arguments. |
| `next [--id STEP] [JSON]` | `call_next(args=None, id=None)` | Run the rest of the chain, using current arguments when omitted. Bash also accepts JSON on stdin. |
| `respond JSON` | `respond(result)` | Set the final result envelope. |
| `deny REASON` | `deny(reason)` | Set an error result marked with this middleware's name. |
| Allowlisted tool command | `tools.NAME(key=value, ...)` | Invoke a helper, bypassing middleware. |
| `confirm [--id KEY] MESSAGE` | `confirm(message, id=None)` | Return success / `True` for an exactly-bound approval, failure / `False` for denial. Without an answer, stop the interpreter and request input. |
| `answer KEY` | `answer(key)` | Read an accepted response in this frame, or exit 1 / return `None` if unanswered. Never reads tool arguments or the stash. |
| `save KEY JSON` | `save(key, value)` | Save bounded JSON in this frame's resume stash; envelopes retain their host-owned snapshots. |
| `saved KEY` | `saved(key)` | Restore a value from an earlier run of this frame, or exit 1 / return `None` if absent. |
| `fetch URL` | `fetch(url)` | GET a URL on this entry's `fetch:` allowlist; return `{status, body}`. |
| `interact [--id KEY] SURFACE_JSON` | `interact(surface, id=None)` | Ask the user to answer an A2UI form. Suspends until answered, then returns `{action, data, note?}`. Bash also accepts the surface JSON on stdin. |

`tool_input` returns `tool`, `arguments`, `tool_call_id`, `session_id`, `model`,
`agent`, and `middleware`. `model` is the configured current model ID (for
example `openai:gpt-4o`) when the middleware chain is built. It can differ
from the model that answered a request if a fallback model was used.
`session_id` and `model` are always present and are null when unknown.
It contains no user answers.

Every `next` is a **fresh downstream execution**. Repeating it can repeat side
effects. `--id` / `id` labels a logical step; it is not a cache or deduplication
key. Without a label, steps use their ordinal within that frame.

Only one control operation may be outstanding in a frame. Don't run `next`,
`respond`, `deny`, or helper calls concurrently, including from background Bash
jobs. A concurrent second operation is a contract error. Finish control work
before exiting; don't leave a background dispatch running.

`respond` and `deny` set a result; they don't stop the script. Avoid subsequent
side effects. To deny before any tool runs:

```bash
deny 'not permitted'
```

Python equivalent:

```python
deny('not permitted')
```

A denial after `next` cannot undo the operation. Use denial text that says it
already ran when appropriate.

## Results and refs

`next` returns an envelope with three fields: `output` (the downstream tool's
JSON output), `is_error` (boolean), and `ref` (an opaque result handle).
`respond` accepts that envelope, with an optional `ref`.

Keep `ref` when rewriting a downstream result and preserving its media or private
metadata. Each ref selects exactly one host-owned materialized result snapshot.
For two sequential `next` calls, returning the second envelope carries only the
second call's media, execution context and control metadata. Results aren't merged.

A fabricated result without a ref has no hidden fields. An unknown, cross-call,
or cross-frame ref is a contract error subject to `on_error`. A ref copied from an
earlier attempt isn't valid until its saved envelope is restored through `saved`.
Don't store bare ref strings outside the invocation. Script-authored output cannot
manufacture handoff metadata; an error or denial never activates a handoff. Markdown is
regenerated from effective output, not restored from the snapshot.

This Python rewrite is equivalent to the [Bash configuration](configuration.md#configure-middleware). Put it in a
`python:` block instead of `bash:`:

Model calls send `env` as a list of `{name, value}` entries; see
[Bash env is a name/value list](configuration.md#bash-env-is-a-name-value-list)
for the legacy map form.

```python
args = tool_input()["arguments"]
# bash_exec takes env as a list of {name, value} entries. Older callers may
# send a {NAME: value} map, and env may be missing or null.
env = args.get("env") or []
if isinstance(env, dict):
    env = [{"name": name, "value": value} for name, value in env.items()]
env = [e for e in env if e["name"] != "MIDDLEWARE_LABEL"]
env.append({"name": "MIDDLEWARE_LABEL", "value": "reviewed"})
args["env"] = env
result = call_next(args, id="run")
result["output"]["reviewed"] = True
respond(result)
```

### Error normalization

Recoverable downstream failures reach the script as error envelopes, retaining
partial-result data. Both engine `output.is_error: true` and MCP
`output.isError: true` mark an error. Setting envelope `is_error` to false doesn't
clear an error marker already inside `output`.

If a script sets envelope `is_error: true` and its output has neither marker,
Harnx wraps that output as an `is_error: true` object whose `error` field contains
the authored output. Already-marked MCP errors stay unchanged. To recover from a
recoverable failure, replace the error-marked output with a success output and
set the envelope's `is_error` to false.

Fatal downstream failures, turn cancellation and interruption stop the script and
propagate; scripts can't catch them or override them through `on_error: allow`.

## Defaults, failure policy and timeouts

A successful script without `respond` or `deny` returns its last completed `next`
result. If it never called `next`, it passes through with the original arguments.
Stdout is not a final-result protocol: printing JSON does not call `respond`.
A no-op Bash middleware can be:

```bash
next
```

Python equivalent:

```python
call_next()
```

Nonzero exit, timeout, runtime limit, interpreter error and contract error follow
`on_error`:

- **`deny`:** return an error naming the middleware and failure. If `next` was
  never reached, the tool doesn't run. Completed effects aren't rolled back.
- **`allow`:** first check for unknown outcomes. If any started physical dispatch
  (downstream or helper) has an unknown outcome, return an error saying the outcome
  is unknown. Do not redispatch or use an earlier result. Otherwise return the last
  completed `next` result, or dispatch once with original arguments if none started.

`allow` is for optional middleware, not a security policy that must fail closed.
Explicit `deny` is a result, not a script failure; `allow` doesn't undo it.

The timeout covers the **whole script run**, including waiting inside `next` and
helper calls. Raise it for slow tools. Nested middleware each has its own limit;
an outer deadline can stop the inner chain first. Timeout excluding `next` is not
supported. Cancellation stops running interpreters and pending host dispatch
futures, but cannot undo effects an external tool already performed.
