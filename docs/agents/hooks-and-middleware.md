# Agent hooks and middleware

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Add lifecycle hooks or tool confirmation middleware.

## Tool middleware and confirmation

Add `middleware:` in agent front matter to wrap matching tool calls with BashKit
Bash or Monty Python. Global and tool-server/package middleware runs before agent
middleware. Scripts run inside the worker, including unmanaged/cloud deployments.
Package `script:` paths resolve from the package directory; inline `bash:` needs
no separate file.

Daedalus uses this shipped policy before handing a plan to Atlas:

```yaml
middleware:
- name: confirm-atlas-handoff
  match: '^atlas_session_handoff$'
  bash: |
    if confirm --id handoff 'Hand off this plan to Atlas for execution?'; then
      next --id dispatch
    else
      deny 'Atlas handoff denied by the user.'
    fi
```

An unanswered `confirm` durably suspends the call, not a live interpreter. TUI,
serve/web, A2A and ACP can answer; ACP permissions have no note field. Accepted
responses rerun only that call's chain from the start. Completed siblings aren't
repeated, and handoffs activate only after the whole round finishes. `answer KEY`
reads runtime-accepted responses, never model arguments. Explicit step keys keep
identity stable across changed traversal order; each `next` is still fresh. Use
`save`/`saved` before a post-tool confirm to restore the earlier result instead of
running the tool twice. See the [tested save/restore example](../middleware/confirmation.md#keep-a-downstream-result-without-running-the-tool-twice).

Inner model-script calls pass through middleware but can't suspend. A confirm
there fails with `needs approval` and exit 126, and the script's error tells the
model to call the protected tool directly if it can. Operator root calls auto-approve confirms under
scoped operator consent, while denial and rewriting remain enforced. Middleware's
allowlisted helper calls bypass the chain to prevent recursion.

A worker crash during an unfinished dispatch can return **interrupted, outcome
unknown** rather than repeat effects. Check external state before retrying.
Cluster deployment requires **T2.1 readers before T2.2 durable writers**, a
checkpoint store reachable by every resuming worker, and no rollback below T2.1
after any T2.2 worker has run. Drain in-flight middleware turns when upgrading
Phase 1 or T2.1 workers to T2.2. The [Middleware Guide](../middleware/deployment.md#cluster-rollout-and-rollback)
explains those compatibility boundaries and recovery rules; the
[Tool Confirmation Guide](../tool-confirmation-guide.md) covers each frontend.

## Hooks

Lifecycle event hooks (`SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`) run short Bash or Python scripts inside the worker process. They're configured under the `hooks` front-matter field. For a complete reference, see [Hooks Guide](../hooks-guide.md).

<a id="configuration-1"></a>

### Configuration

```yaml
hooks:
  max_resume: 3
  Stop:
    - name: keep-going
      bash: resume "finish the checklist first"
  UserPromptSubmit:
    - name: approve
      script: hooks/approve.py
      on_error: deny
```

### Hook Fields

| Field | Type | Required | Default | Description |
|---|---|---|---|---|
| `name` | `string` | yes | — | Entry name; a later entry with the same name replaces an earlier one |
| `bash` | `string` | one of `bash`/`python`/`script` | — | Inline Bash script |
| `python` | `string` | one of `bash`/`python`/`script` | — | Inline Python script |
| `script` | `path` | one of `bash`/`python`/`script` | — | Script file, resolved relative to the agent file |
| `tools` | `list` | no | none | Tool selectors the script may call |
| `timeout` | `duration` | no | `30s` | Wall-clock limit per run |
| `on_error` | `allow`/`deny` | no | `allow` | `allow` shows a warning and continues on a script error; `deny` fails the event and isn't valid for `Stop`/`StopFailure` |
| `fetch` | `list` | no | none | Exact HTTP(S) hosts the script may request |
| `enabled` | `boolean` | no | `true` | `false` marks a disable entry that removes an earlier same-name hook |

### Top-level Hook Settings

| Field | Type | Description |
|---|---|---|
| `max_resume` | `integer` | Maximum number of resume iterations |

### Merge Behavior

Agent hooks resolve on top of global and tool-server/package hooks, per event:

- An agent entry with the same `name` as an earlier entry replaces it in place
- An entry with `enabled: false` removes the earlier entry with that name
- `max_resume`: agent value overrides global if set; otherwise the global value is used
