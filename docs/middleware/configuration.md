# Configuring middleware

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Configure, order, replace, and disable middleware entries.

Middleware wraps tool calls with in-process BashKit Bash or Monty Python scripts.
Use it to rewrite arguments, deny a call, transform its result, or call trusted
helper tools. It runs in the worker, including cloud/unmanaged workers without
`manage_servers`; it doesn't launch a hook-server process. When the worker
manages tool servers locally, servers hosting helper tools start automatically on
session activation without listing them in the agent's `use_tools`. On unmanaged
workers, helper servers must run externally and be available to the worker.

Lifecycle `hooks:` are in-process event scripts now; see the [Hooks Guide](../hooks-guide.md).
To define custom agent-facing tools backed by Bash or Python scripts that can call other tools,
see the [Script Tools Guide](../script-tools.md).
To call an existing Claude hook command from middleware, use the
[Claude compatibility tool](../middleware-claude-hooks.md).

## Configure middleware

Add a `middleware:` list to global `config.yaml`, agent Markdown front matter,
or tool-server YAML. This global example injects an environment variable into
`bash_exec` and adds a field to its JSON result:

```yaml
middleware:
  - name: label-bash
    match: '^bash_exec$'
    bash: |
      args=$(tool_input | jq '
        .arguments
        | .env = (
            (((.env // []) | (if type == "object" then to_entries | map({name: .key, value: .value}) else . end))
              | map(select(.name != "MIDDLEWARE_LABEL")))
            + [{"name": "MIDDLEWARE_LABEL", "value": "reviewed"}]
          )
      ')
      result=$(next --id run "$args")
      respond "$(echo "$result" | jq '.output.reviewed = true')"
    tools: []
    timeout: 60s
    on_error: deny
```

| Field | Meaning |
| --- | --- |
| `name` | Required, nonempty name, unique within each level. Used in overrides and diagnostics. |
| `match` | Required regex matched against the tool name, not its arguments. Use anchors for exact matches. |
| `bash` | Inline BashKit source. |
| `python` | Inline Monty Python source. |
| `script` | Script file with `.sh`, `.bash`, or `.py` extension. |
| `tools` | Helper tool selectors, same syntax as `bash_tools`; empty by default. Starts required servers under local worker management. |
| `fetch` | Exact HTTP(S) host allowlist for this entry, e.g. `[policy.example.com]`. Empty or omitted denies all fetches. See [controlled fetch](fetch.md). |
| `timeout` | Positive duration string, default `30s`. Includes downstream execution time. |
| `on_error` | `deny` (default) or `allow`; see [failure policy](scripts.md#defaults-failure-policy-and-timeouts). |
| `enabled` | Defaults to true. A disable entry has only `name` and `enabled: false`. |

A full entry requires exactly one of `bash`, `python`, or `script`. Unknown
fields are errors. `bash` and `python` are source text, not file paths.
`script` paths are relative to the declaring configuration file's directory;
package declarations resolve from the package root instead. Files must be
readable in the worker's configuration deployment, not just on the frontend.
Tool-server `script` paths are read when tool servers load even when that
server has `enabled: false`, so a missing file stops tool-server configuration
from loading.

Order is **outermost first**: global entries, enabled tool-server/package entries
in deterministic load order, then agent entries. Declaration order holds within
each level. For two matching entries A and B, execution is A-before, B-before,
tool, B-after, A-after. Each entry sees the arguments passed to it by its parent.
Tool-server entries join the resolved chain; their `match` controls which calls
they wrap, so use a narrow matcher if they should affect only that server's tools.

A full entry with the same name at a later level — or in a later tool-server
file — replaces the earlier entry without moving its position. A later
`{name: label-bash, enabled: false}` removes it. A disable entry fails with
`cannot disable an unknown earlier entry` only when no earlier entry has that
name. In a tool-server file, earlier entries are global entries and entries from
enabled tool-server files loaded before it. Entries in later tool-server files and
agent front matter aren't visible yet. Disabled tool servers contribute no entries.
Duplicate names within one file are an error. The same name across tool-server files
follows the replacement rule, so packages shipping the same middleware (for example
`proxy-auth` on `bash`) resolve to a single chain entry.

### Bash env is a name/value list

Middleware sees tool arguments as the caller sent them, before the bash server
decodes them. `bash_exec` and `bash_spawn` declare `env` as a list of
`{"name": ..., "value": ...}` objects, so model calls now arrive with that list
form. Recorded calls and older middleware can still send the legacy
`{"NAME": "value"}` map, and `env` may be missing or `null`. Middleware written
for the map form (jq `(.env // {}) + {...}`, Python `env.update(...)` or
`dict(env)`) breaks on the list: convert a map to entries, then add or replace
entries by `name`, as the example above and the
[shipped proxy-auth script](../../packages/coding/middleware/proxy-auth.py) do.
The bash server rejects a name given twice, so remove an existing entry before
appending a replacement.
