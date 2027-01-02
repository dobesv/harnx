# Script Tools Guide

Script tools are user-defined, agent-facing tools implemented as in-process
BashKit Bash or Monty Python scripts. They allow you to wrap, filter,
transform, or compose existing native, MCP, and tool-server tools while
leaving the original tools accessible.

Unlike command templates in `harnx-bash-tools` (which run as sandboxed host
subprocesses and cannot invoke other tools), script tools run inside the worker
process and can call allowlisted tools directly. Unlike lifecycle event hooks
and tool middleware (which intercept session events or wrap tool dispatches),
script tools are purpose-built tools exposed directly to the model.

A complete shipped example — BashKit and Monty Python wrappers over a
`harnx-openapi-tools` Jira server — lives in
[`example_config/jira-openapi/`](../example_config/jira-openapi/README.md).

## Configuration

Script tools can be defined in two locations:

1. **Global configuration (`config.yaml`)**: under the top-level `script_tools:`
   key as a list of tool definitions.
2. **Packages (`packages/<pkg>/script_tools/*.yaml`)**: as individual YAML files,
   one definition per file. Only flat `*.yaml` files are loaded; subdirectories
   and other extensions (such as `.yml`) are ignored. The `name:` field declared
   inside the file identifies the tool; the filename stem is not used as a name
   or prefix.

Both definition methods can be used together.

### Definition fields

| Field | Type | Description |
| :--- | :--- | :--- |
| `name` | string | Required. Tool name (1–64 characters from `[A-Za-z0-9_-]`). Must be unique across all sources. |
| `description` | string | Required. Human-readable description exposed in the tool declaration. |
| `parameters` | object | Required. Raw JSON Schema for call arguments. Must declare top-level `type: object`. |
| `tools` | list | Optional list of tool selectors (literal names, globs, or toolsets) the script may call. Defaults to `[]`. |
| `bash` | string | Inline BashKit script source. Mutually exclusive with `python`. |
| `python` | string | Inline Monty Python script source. Mutually exclusive with `bash`. |
| `timeout` | duration | Optional per-run execution timeout (e.g. `300s`, `5m`, `1m 30s`). Defaults to `300s` (5 minutes). |
| `output` | string | Optional output format: `text` (default), `json` or `mcp`. See [Output modes](#output-modes-and-error-handling). |
| `output_schema` | object | Optional JSON Schema of the result's fields, listed by `help <tool>` in a `bash` script. Requires `output: json` or `output: mcp`. See [Describing the result for scripts](#describing-the-result-for-scripts). |
| `script_output` | object | Optional mapping that makes the tool's `bash` command print a field on stdout and use another as its exit status. Requires `output: json` or `output: mcp`. |
| `call_template` | string | Optional [MiniJinja](https://docs.rs/minijinja) template for the one-line display of a call, rendered with `args` (the call arguments). See [Call and result templates](#call-and-result-templates). |
| `result_template` | string | Optional MiniJinja template for the display of a result, rendered with `result` (the tool result). See [Call and result templates](#call-and-result-templates). |

Configuration loading is strict (`deny_unknown_fields`): unknown fields, declaring
both `bash` and `python`, omitting both, or a `call_template` or `result_template`
that doesn't compile will fail configuration loading.
Definitions are read at startup: adding or changing them takes effect after a
config reload or restart.

### Example: global and package definitions

Global definition in `config.yaml`:

```yaml
script_tools:
  - name: fs_preview
    description: Read a file and return its text contents.
    parameters:
      type: object
      properties:
        path:
          type: string
          description: File path
      required: [path]
      additionalProperties: false
    tools: [fs_read]
    bash: |
      path=$(tool_input | jq -r .path)
      fs_read --path "$path"
```

Package definition in `packages/my-pkg/script_tools/fs_digest.yaml`:

```yaml
name: fs_digest
description: Read a file and return a preview of its contents.
parameters:
  type: object
  properties:
    path:
      type: string
      description: Absolute path to the file
  required: [path]
  additionalProperties: false
tools: [fs_read]
output: text
timeout: 60s
python: |
  args = tool_input()
  result = tools.fs_read(path=args["path"])
  # The result is the tool's rendered text, not the file verbatim: an empty
  # file reports "empty file", and long reads may carry pagination or
  # truncation notices. Never count it as file lines.
  text = result["content"][0]["text"]
  print(text)
```

## Model exposure and selection

Script tools appear in the tool catalog alongside native and MCP tools.

### Agent selection via `use_tools`

An agent selects script tools using standard `use_tools` selectors in its
Markdown front matter:

- **Literal name**: `use_tools: [gh_issue_brief]`
- **Glob pattern**: `use_tools: ["gh_*", "fs_digest"]`
- **Toolset reference**: if a toolset in `config.yaml` includes the script tool
  name, selecting the toolset exposes the script tool.

When selected, the model sees the script tool's declared name, description,
and parameter schema.

### Script mode via `bash_tools`

When an agent has access to the built-in `bash` tool, script tools can be listed
in `bash_tools`:

```yaml
use_tools: [bash]
bash_tools: [gh_issue_brief]
```

Inside a `bash` script, the script tool is available as a shell command:

```bash
gh_issue_brief --number 2813
```

The execution graph flows `bash -> script tool -> base tools`. Script tools
cannot call `bash` or each other.

Original tools remain callable directly. Adding a wrapper like `gh_issue_brief`
does not replace or disable `bash_gh_issue_view` unless you omit the underlying
tool from `use_tools`.

## Script inputs

Arguments passed by the model are validated against the tool's JSON Schema
before the script runs. Validated arguments are available via host helpers:

- **Bash (`tool_input`)**: Built-in command that prints the validated arguments
  as a JSON string to stdout. It takes no arguments (passing arguments exits 2).
  Parse the JSON with `jq`:
  ```bash
  number=$(tool_input | jq -r .number)
  ```
- **Python (`tool_input()`)**: Host function that returns the validated
  arguments as a Python dictionary. It takes no arguments:
  ```python
  args = tool_input()
  number = args["number"]
  ```

## Calling allowlisted tools

A script tool can only invoke tools matching its `tools:` allowlist.

### Bash bodies

In Bash bodies, each allowlisted tool is available as a shell command with the
same CLI flags, output and exit codes as in the `bash` tool's script mode:

- Parameters map to `--kebab-case` flags (e.g. `--number 2813`). Nullable
  scalars use the same flags, and scalar arrays (including nullable scalar
  arrays) repeat the flag for each value. A list of `{name, value}` string
  objects repeats the flag as `NAME=value`, split at the first `=`
  (`fetch_fetch_markdown --headers Accept=text/html --headers X-Token=abc`,
  `bash_exec --env FOO=bar`); a `NAME=value` flag with an empty name (`=value`)
  or no `=` is a usage error (exit 2).
  Passing `null` requires `--json`.
  Objects, nested arrays, and values with multiple non-null types take JSON via
  `--json '<json>'` or `--json -` on stdin.
- A tool that declares a shell form prints like the command it resembles, the
  same as in a `bash` tool script: `fs_read` prints the file's text like `cat`,
  `fs_ls` and `fs_find` print one name or path per line, and `fs_grep` prints
  `path:line:text` rows. Data goes to stdout and notes go to stderr. `-o json`
  prints the tool's fields instead. See
  [Output in `bash` scripts](../crates/harnx-fs-tools/README.md#output-in-bash-scripts)
  for the file tools in detail, and the same section of the
  [bash tools](../crates/harnx-bash-tools/README.md#output-in-bash-scripts),
  [fetch tools](../crates/harnx-fetch-tools/README.md#output-in-bash-scripts) and
  [attachment tools](../crates/harnx-attachment-tools/README.md#output-in-bash-scripts)
  READMEs for `bash_exec`, the fetchers, and `attachment_read`/`attachment_create`.
  Bash bodies get these shell forms too.
- A tool without a shell form prints JSON from `structuredContent` when present,
  or text otherwise. Use `-o json` or `-o text` to override: `-o text` prints a
  mapped tool's `stdout` field, or the JSON again when the mapping has no
  `stdout` field (for example, the plans getters and list tools). Text output
  omits content blocks not addressed to the assistant.
- Commands exit `0` on success; `1` on a tool error; `2` on a usage or flag
  error, or when a tool reports its own error status; `126` when the call needs
  a person (see [Human approval and inner calls](#human-approval-and-inner-calls)),
  is blocked (`blocked: <reason>`) or is rejected (`rejected: <reason>`), such as when the run's call
  budget is exhausted; and `127` if the tool is unknown or not allowlisted. On
  exit `1`, any `partial_result` is rendered to stdout with the same output
  format as a successful result.
- `fs_grep` exits `1` when nothing matches.
- `bash_exec` and plain command templates exit with the command's own status,
  so `1` there is the command's and not a tool error: 128 plus the signal
  number for a signal, `124` for the command's own timeout, `130` when a new
  message stopped it, and `125` for a tool error such as a command that could
  not start. `bash_spawn`, `bash_wait` and `bash_status` report a finished
  command the same way. See
  [Output in `bash` scripts](../crates/harnx-bash-tools/README.md#output-in-bash-scripts).
- A tool that changes files reports the change at the level of its `diff`
  option: `none` takes no snapshot and prints nothing (and leaves nothing to
  roll back to), `summary` prints one line, `files` adds git's `--stat` lines
  for up to 50 files, and `full` prints the diff. A script defaults to
  `summary`. Direct file-tool calls also default to `summary`; direct bash-tool
  calls default to `full`. The report goes to stderr
  after the tool's notes, so it never enters a pipe. A summary line is git's
  shortstat and the command that shows the change, with the first 12 digits of
  the snapshot ids. The first id is the snapshot before the change and the
  second is the snapshot just after it:
  `1 file changed, 1 insertion(+), 1 deletion(-): git -C /work/repo diff eb58d8a2f19a 3fd6fdcc1dcb`.
  To undo that change, add `--binary` to the line's command and pipe it into
  `git -C <repo> apply -R`:
  `git -C /work/repo diff --binary eb58d8a2f19a 3fd6fdcc1dcb | git -C /work/repo apply -R`.
  That touches only the files the change touched and leaves the branch alone.
  `fs_write`, `fs_edit`, `fs_insert` and `fs_re_replace` print a one-line
  confirmation on stdout. `rollback_file` accepts a snapshot id in full or as a
  prefix of at least 7 hex digits. It restores the paths that snapshot
  records into the working tree and leaves everything else — other files,
  staged changes, the branch and the index — alone, so it restores a recorded
  state rather than undoing one change; for that, reverse-apply the diff as
  above. A snapshot with an empty tree records no paths and restores nothing.
  Command templates take no `diff` option and follow the defaults.

Under BashKit's default `set -e`, a non-zero exit from an inner tool will halt
the script unless handled with `set +e` or conditional checks (`if`, `||`). For
`fs_grep` that means using it in `if`, with `||`, or adding `|| true`, since a
search with no match is not a failure of the script.

### Python bodies

In a Python body, each allowlisted tool is a function on `tools`, named as its
Bash command is: `tools.fs_read(path="file.txt")`. The call returns the tool's
direct-call result, the same value a model calling the tool gets, so a text
result is read as `result["content"][0]["text"]`. A tool error raises
`RuntimeError` with the message `<tool> failed: ...`; so do a middleware denial
and an exhausted call budget. A call that needs approval or user input raises
`<tool> failed: needs approval; <hint>` or `<tool> failed: needs user input;
<hint>` (see [Human approval and inner calls](#human-approval-and-inner-calls)).
A body can catch these:

```python
try:
    data = tools.probe_run(value="test")
except RuntimeError as err:
    print("inner call failed: " + str(err))
```

Uncaught exceptions stop the script and produce a tool error result. The next
section describes the call syntax, which is the same in every Python context.

## Python

Python in a script calls tools as functions on the `tools` object: in the `bash`
tool, in a script tool's `python:` body, and in [middleware and hook
scripts](middleware/call-boundaries.md#calling-tools-from-python). A script with no tools
has no `tools`.

```python
text = tools.fs_read(path="README.md")                 # keywords
hits = tools.fs_grep("TODO", path="src")               # required ones may be positional
tools.copy_range(**{"from": 1, "to": 5})               # a name Python can't spell (a made-up tool)
result = getattr(tools, "odd-name")(value=1)           # a tool whose name isn't an identifier
result = getattr(tools, name)(**args)                  # a tool chosen at run time
```

What a call returns depends on the context. In the `bash` tool, each call above
returns the tool's structured JSON as a Python value, or text as a string for a
tool with no structured result. In a script tool's Python body, middleware or a
hook, each returns the tool's direct-call result, a dict with a `content` list.

- **Names.** Keyword names are the tool's schema property names as written
  (`max_results=`, not the Bash flag `--max-results`). Required properties may
  also be positional, in the order the schema lists its properties. A property
  whose name Python cannot spell, such as the keyword `from` or a name with a
  dash, is passed as `**{"from": 1}`. A keyword with value `None` for an optional
  property is dropped, as an omitted flag is, unless the property's schema
  accepts null, in which case the tool gets the null. `help <tool>` in the
  `bash` tool shows the call as its `PYTHON` line.
- **Argument mistakes.** A keyword the schema doesn't list is a `TypeError`,
  unless the schema allows additional properties (`additionalProperties: true`
  or a schema), in which case it is passed through. A missing required property
  is a `TypeError` too, and so is a value of the wrong type or one outside the
  property's `enum`. A wrong tool name is an `AttributeError`. Both are raised
  before the tool is called, in every context, and a script can catch them like
  any exception it raises. The rest of a schema (`minimum`, `pattern`, a
  union's branches and the like) is not checked here: the tool gets the value,
  and what it refuses is a tool error, not a `TypeError`.
- **`call_tool` is gone.** A script that still calls it fails with `NameError`.
  `call_tool("x", {"a": 1})` becomes `tools.x(a=1)`.

### In the `bash` tool

For a structured result, a call returns what the tool's Bash command prints
with `-o json` as a Python value. For example,
`tools.harnx_agent_session_history_read()` returns a dict holding one bounded
page of the session's log: the matching entries under `events` (the `jaq`
output instead, when one is given), with `truncated`, `next_index` and
`omitted_ranges` saying what the page left out and where to continue.
`tools.harnx_read_session_meta()` and
`tools.harnx_write_session_meta(...)` return dicts. Run `help <tool>` to see
the declared fields under `FIELDS (-o json)`.

A result that is a plain object with no `content` list, as some native tools
return, comes back as that object. Otherwise the call returns the text the
command prints, as a string that keeps its final newline. A non-zero
`exit_code` in a dict, such as a search that matched nothing, does not raise.
A cut-off result says so in the dict's `notes`; nothing is printed for it,
because this Python has no separate stderr (`print(..., file=sys.stderr)` goes
to stdout).

A tool failure raises `RuntimeError` whose message starts with the tool's name:
`fs_read: <the tool's message>`. A call that needs approval raises `RuntimeError`
with `fs_write: needs approval; call fs_write directly, outside the script`, and
one that needs user input says `needs user input` instead. A blocked call raises
`<tool>: blocked: <reason>` and a rejected one `<tool>: <reason>`. A fatal
outcome, such as a cancellation or a resource limit, ends the run and cannot be
caught. Calls run one at a time and count against the same call limit as Bash
tool commands.

A traceback shows the script's own line numbers. One limit: under `python3 -c`, a
frame from code run with `exec` or `eval` shares the name `<string>` with the
script, so its line number may be reported wrongly. A heredoc or a script file is
exact.

## Session history navigation

`harnx_agent_session_history_read` reads only the agent's active session, including
entries from before compaction. Ordinary reads retain their existing filters,
`jaq`, head/tail previews, `omitted_ranges` and canonical-YAML byte continuation.

Every read, whatever its view, fits `max_output_bytes`, which defaults to 32 KiB
for this tool (`<agent>_session_load` keeps 128 KiB). The budget covers the
whole response: the text block plus, when a script calls the tool,
`structuredContent`. For ordinary and outline reads the text block is the page
as JSON and `structuredContent` is the same page; for `view: "body"` the text
block is plain text and `structuredContent` holds the fields listed under
[Reading one result's text](#reading-one-results-text). Near the session's
compaction threshold the budget is also held to 25% of the room left before
compaction, but never below 4 KiB. An ordinary or outline read held that way
carries `budget: {requested, applied, reason: "context_headroom"}` in its page;
a `view: "body"` read says so in its header note, and gives scripts the same
`budget` field in `structuredContent`. Continuations that are complete argument
objects (`select` navigation and every `view: "body"` continuation) repeat the
`max_output_bytes` you passed, so the next read gets its own limit; the legacy
`{entry_index, byte_offset}` continuation carries no budget, so pass yours
again. When even the smallest page doesn't fit a held budget, raising
`max_output_bytes` won't help; the error says how to narrow the read.

For discovery, add `view: "outline"` to an archived result's existing
`index_min` and `call_id` arguments. The bounded `events` rows contain durable
entry indexes, session-bound `id`s, roles, short literal labels, tool/call IDs,
content-pointer suggestions and explicit compaction/turn-end boundaries. Bodies
are omitted. Large metadata lists or tight budgets can omit row details; the ID
still reads the entry. `next_index` resumes chronological discovery via
`index_min`. Filters scan at most one physical window (1,000 records or 8 MiB),
and an empty filtered page can still have a `next_index`. Pin `index_max` to a
known archived boundary to exclude later appends.

Use the returned history ID as `select` to retrieve that entry. Keep the same
`call_id`: its projection happens before discovery and source addressing. IDs
bind the session, durable entry index, projected bytes and navigation version.
Appending entries leaves earlier IDs usable; replacing or purging an entry,
switching sessions, or changing its call projection cannot silently select a
different entry. Compaction/edit/rewind records remain visible as durable events;
this tool does not reconstruct an alternative transcript or edit the log.

To inspect embedded content, supply `content_pointer`, an exact JSON Pointer
inside the selected entry after projection. For example:

```json
{"view":"outline","index_min":120,"call_id":"call-abc","max_output_bytes":8192}
```

After finding the result entry's ID:

```json
{"select":"<history id>","call_id":"call-abc","content_pointer":"/results/0/output/content/0/text","view":"outline","language":"json","max_output_bytes":8192}
```

Then retrieve a block with a structural ID or data path:

```json
{"select":"<history id>","call_id":"call-abc","content_pointer":"/results/0/output/content/0/text","section":"/target","language":"json","max_output_bytes":8192}
```

A string field is original, unescaped UTF-8 text. Navigation canonicalizes map
keys to make unordered log records deterministic. Other JSON values have the
explicit `serialized_json` encoding: their sorted-key JSON serialization is
navigable, not their original YAML log formatting. A selected whole entry uses
`entry_yaml` over that same canonical projection, distinct from legacy YAML
continuation bytes. Message text is commonly `/content`; a
projected tool result is `/results/0/output`. Text blocks within envelopes require
their own pointer. No envelope is automatically stripped or interpreted as the
document it might contain. JSON Pointer escapes (`~0`, `~1`) apply to field names.

Embedded outlines reuse file/attachment syntax navigation for Markdown, Rust,
TypeScript/TSX, Python, JSON and YAML, with the same 4 MiB parser limit. Text
detection is conservative; use `language` when needed. Partial syntax is labeled
and cannot be selected. Ambiguous section names require a qualified name or ID.
Unsupported text can still be read by omitting `view: "outline"` and `section`.
The `outline` object holds whole structural rows; follow its outer `continuation`
or `expansion` arguments for more rows or greater depth. `offset` is a one-based
outline-row cursor, and `max_depth` defaults to three.

Content responses include provenance, `encoding`, `total_bytes`, `byte_offset`
and complete continuation arguments. With `select`, byte offsets are relative to
the selected entry, explicit field, or section, as applicable. They are distinct
from legacy `entry_index` + `byte_offset`, which addresses canonical entry YAML
(after `call_id` projection). Follow the returned arguments, rather than mixing
these byte spaces. Selected text is unnumbered and retains its exact formatting.

Navigation fits the entire serialized model/script envelope, including escaped
text, metadata and recovery arguments, to `max_output_bytes` (1,024–307,200).
If no complete row or source character fits, it reports an error: raise
`max_output_bytes`, or, when the headroom clamp set the limit, narrow the read
with a lower `limit` or `max_depth`, a narrower `content_pointer` or section, or
`view: "body"` with `grep`. Navigation cannot combine `jaq` or head/tail
controls; ordinary history reads continue to support them. Scripts receive the page directly as a
dictionary, with chronological `events` at its root; model calls receive its JSON
text. Outline reads preserve the compaction repetition guard: recover a relevant
block rather than bulk reading every archived result again.

### Reading one result's text

`view: "body"` with `call_id` returns that tool result's text as numbered lines
instead of log YAML. Use it to search a large earlier result rather than paging
through it:

```json
{"call_id":"call-abc","view":"body","grep":"ERROR|panicked","context":2}
```

`grep` is a regex matched against each line; matches show as `n: text`,
context lines as `n- text`, and `--` separates blocks. `offset` and `limit`
page by line (and bound the lines `grep` searches). `byte_offset` and
`byte_limit` page by byte instead, and can't combine with `offset`, `limit`,
`grep` or `context`. When line paging meets a line too long for one page, it
continues by byte offset; `grep` instead shows a window of a long matching
line. Every page ends with a note; when there is more, it gives the complete
arguments of the next page, which a script also gets as `next` (null at the
end). Send those arguments back unchanged: a continuation can carry
`open_round`, which lets a result logged without a call id (older sessions)
still be paired with its call after a scan moved past the call.

Scripts get the fields directly. Every found page has `status`, `call_id`,
`tool`, `entry_index`, `total_lines`, `total_bytes`, `mode`, `truncated` and
`next`; the rest depend on `mode`:

- `lines`: `rows` (`n`, `kind`, `text`).
- `grep`: `rows`, plus `breaks_before`, `matches` and `context_truncated`.
- `bytes`: `text` (the byte slice), `byte_offset`, `byte_end` and
  `start_line`, with `rows` empty.

A result past the first scanned window comes back as
`{status: "scanning", next}`: call again with `next` until it's found.

## Output modes and error handling

A script's stdout determines its tool result. The `output` field configures how
stdout is parsed:

### `output: text` (default)

- The script's stdout becomes the result's text content block.
- Non-empty stderr with an exit code of `0` is preserved in the `stderr` field
  of the result payload; it does not fail the tool call.
- If stdout exceeds the 1 MiB stream capture cap, the output is marked with
  `stdout_truncated: true` and labelled as cut at the script output cap. The
  tool call still succeeds. Output that large is always over the result limit,
  so it is retained and previewed as described in
  [Oversized results](#oversized-results); the retained original holds only
  the captured bytes.

### `output: json`

- The script's stdout must contain exactly one valid JSON value.
- Empty output, multiple JSON values, non-JSON output, or output truncated by
  the 1 MiB cap cause the tool call to fail with a recoverable error. A
  truncated stream fails even when the retained stdout begins with a complete
  JSON value: the cap cut the stream, so that value is not the output.
- On success, the parsed value is the result, whatever keys it has: an object
  with a `content` or `structuredContent` key is still plain data. A model
  gets the value as it is. In a `bash` script the tool's command prints it as
  JSON (a string prints as text), applies the tool's `script_output`
  mapping, and Python gets it as a value: a dict, a list or a number.

### `output: mcp`

- The script's stdout is one MCP tool result: an object with a `content`
  array and, optionally, a `structuredContent` object. Anything else fails the
  call with a recoverable error, and so does any output `json` rejects.
- A model gets the result without `structuredContent`, so it reads only the
  `content` blocks. In a `bash` script the tool's command and Python read
  `structuredContent`, the same way they read a native tool's structured
  result; without one they get the text of `content`.
- Use it to give the model a short summary while scripts get the fields:

  ```bash
  tool_input | jq '{
    content: [{type: "text", text: "\(.items | length) items"}],
    structuredContent: {items: .items}
  }'
  ```

### Oversized results

A script tool's result is limited to 131072 bytes, measured as the serialized
tool output: stdout plus `stderr`, the other result fields and JSON escaping.
Smaller results are returned unchanged. Past the limit:

- Stderr is trimmed first (to 32 KiB, then a short tail, then a note that it
  was omitted). If the result then fits, stdout is returned whole.
- Otherwise the complete stdout is stored as a session attachment and the
  result becomes a preview: a notice with the size, MIME type and `cid:` URL,
  then an outline (JSON, NDJSON, YAML, Markdown or mixed prose/JSON) or a
  head/tail excerpt.
  Read the original with `attachment_read`: `select` with an outline ID or
  path from the preview, `view=outline`, `grep`, or line and byte ranges. JSON
  and MCP output is stored as `application/json`; text is stored under the
  format it is detected as, or `text/plain`. `output: json` stores stdout as
  printed. `output: mcp` stores the result as the model would see it: without
  `structuredContent` (unless a script made the call) and without content
  blocks addressed only to the user, since the model can read the attachment.
  When removing user-only blocks makes an `output: mcp` result fit the limit,
  the filtered result is returned directly with no retention or overflow notice.
- For `output: json` and `output: mcp` the preview is text content only, with
  no `structuredContent`, so a calling script never reads the preview as data.
  An MCP result's `isError: true` is kept; an `isError` key in `output: json`
  data is just data.
- Without attachment storage (no session), or when storing fails, the preview
  says `original not retained`. A successful run stays a success either way.

Failures stay failures, and their message and `partial_result` are cut to fit
the same limit: stderr first, then stdout, then trace rows (counted in
`trace_dropped`). For `output: json`, unparseable stdout is retained when the
error exceeds the limit; stdout cut by the capture cap is also retained. When
retained, the message names its `cid:` URL (`partial_result.stdout_original`).
Capture-capped stdout is labelled partial: it is not the complete output, and
`partial_result.stdout_original_partial` is `true`.

`output: mcp` stdout in a failure is shown and stored only as the model would
see it: when it parses, `partial_result.stdout` and the stored copy leave out
`structuredContent` (unless a script made the call) and content blocks
addressed only to the user. Stdout that doesn't parse, including any the
capture cap cut, can't be filtered: it is never stored, and
`partial_result.stdout` shows it only when it is short enough to show whole.

## Describing the result for scripts

A script tool with `output: json` or `output: mcp` can declare its result the
way native tools do, so that a `bash` script calling it doesn't have to guess.

- `output_schema` is a JSON Schema of what a script reads: the printed value
  for `output: json`, `structuredContent` for `output: mcp`. `help <tool>`
  lists its top-level properties under `FIELDS (-o json)`. Results are not
  checked against it.
- `script_output` gives the tool a shell form. Its keys name fields of that
  same value: `stdout` is the field the command prints (a string as it is, an
  array one item per line, with `row` formatting object items such as
  `"{path}:{line}"`), `stderr_text`, `stderr` and `stderr_after` are printed
  on stderr, `exit_code` is the command's exit status, and `summary` is one
  line for `help`. Without a mapping the command prints the value as JSON.
  `-o json` always prints the whole value.

```yaml
name: split_words
description: Split text into words.
parameters:
  type: object
  properties:
    text: {type: string}
  required: [text]
output: json
output_schema:
  type: object
  properties:
    words:
      type: array
      items: {type: string}
      description: The words, in order.
    count:
      type: integer
script_output:
  stdout: words
  summary: one word per line
bash: |
  tool_input | jq '(.text | split(" ")) as $words | {words: $words, count: ($words | length)}'
```

In a `bash` script, `split_words --text "a b"` prints `a` and `b` on separate
lines, and `split_words --text "a b" -o json | jq .count` prints `2`.

### Failures and error results

When a script fails (non-zero exit code in Bash, uncaught exception in Python,
or timeout), the engine returns a standard error result (`{"is_error": true, "error": ...}`).

The error payload includes:
- The failure status (`exited with code N`, `timed out after Ns`,
  `stopped unexpectedly`, or `cancelled`).
- Bounded stderr from the script run.
- A `partial_result` object containing `status`, `exit_code`, bounded `stdout`,
  bounded `stderr`, the `stdout_truncated`/`stderr_truncated` flags,
  `limit_hit`, any underlying `error` message, and the run's inner-call
  diagnostics: a `trace` of retained inner calls (one row per call with its
  status, bytes and duration), `trace_dropped` when the trace retention cap
  discarded rows, and `failed_call` naming the first failed inner call.

## Call and result templates

By default a script tool call shows up in the CLI, the TUI and `harnx-serve`
clients as the bare tool name or a dump of its arguments. `call_template` and
`result_template` replace that with a line you write, the same way MCP tools do
through `_meta`. `harnx-serve` sends the rendered call as the `tool_summary`
event and uses the rendered result as the tool result's display text.

```yaml
script_tools:
  - name: jira_issue_search
    description: Search Jira issues with JQL.
    parameters:
      type: object
      properties:
        jql: {type: string}
      required: [jql]
    output: json
    call_template: 'Searched Jira: {{ args.jql }}'
    result_template: >-
      {{ result.error if result.is_error else result.issues | length ~ ' issues' }}
    bash: |
      # Print {"issues": [...]} for the query in .jql.
      tool_input | jq '{issues: []}'
```

For `{"jql": "project = X"}` the call renders as `Searched Jira: project = X`.
A result of `{"issues": [{"key": "X-1"}, {"key": "X-2"}]}` renders as `2 issues`,
and a failed run renders its `error` message.

- The call template sees `args`, the call arguments. The result template sees
  `result`, the tool result as the model gets it. A `raw()` function that
  returns the unrendered fallback text is also available.
- The tool name is not in the template context, so write the wording yourself:
  `Searched Jira: ...`, not just `{{ args.jql }}`.
- A template that doesn't compile fails configuration loading with the tool
  name and the key, for example
  `script tool 'jira_issue_search': call_template: syntax error: ...`. `harnx
  validate` reports it too. Undefined variables are not a compile error:
  a missing key renders as an empty string, and a lookup through a missing
  value stays empty instead of failing.
- A template that fails while rendering is logged and the display falls back to
  the raw arguments or result.

### What `result` contains

The shape depends on `output`:

| Case | `result` |
| :--- | :--- |
| `output: text` | `{status: "ok", exit_code, limit_hit, content: [{type: "text", text}]}`, plus `stderr` when stderr is non-empty and `stdout_truncated: true` when the output cap cut stdout. The script's stdout is `result.content[0].text`. |
| `output: json` | The parsed JSON value the script printed, as it is: an object, array, string or number. Over the result limit, a preview: `{content: [{type: "text", text}]}`. |
| `output: mcp` | The object the script printed, without `structuredContent`: `{content: [...]}`. Over the result limit, a preview in `content[0].text`, keeping `isError`. |
| Failure (any mode) | `{is_error: true, error: "<message>", partial_result: {...}}`. The message names the failure and carries bounded stderr; `partial_result` holds `status`, `exit_code`, `stdout`, `stderr`, `limit_hit` and the inner-call trace. |

A failed run has none of the success fields, so a success template that reads
`result.content[0].text` or `result.issues` renders an empty string for it. Add
a `| default(...)` for the fields you read, or branch on `result.is_error`:

```yaml
result_template: '{{ result.error | default(result.content[0].text) | default("") }}'
```

```yaml
# output: text
result_template: >-
  {{ result.error if result.is_error else
     (result.content[0].text | default("") | truncate(80)) }}
```

## Schema validation

Each script tool definition requires a `parameters` JSON Schema:

- **Top-level `type: object`**: The root schema must declare `type: object`. A
  missing or non-object top-level type fails configuration loading.
- **Pre-execution validation**: Arguments are validated using `jsonschema`
  before the script runs. Invalid arguments return a recoverable error result
  naming the violation and instance path without executing the script.
- **No `default` argument injection**: JSON Schema `default` properties are
  preserved in the schema for model guidance, but they are not injected into
  call arguments when omitted by the caller.
- **No remote schema references**: External `$ref` resolution over HTTP or the
  host filesystem is disabled at schema compilation. Local schema definitions
  (e.g. `"$ref": "#/$defs/my_def"`) work normally.
- **Dialect and `format`**: Validation uses the `jsonschema` crate's default
  options. A schema without `$schema` is treated as Draft 2020-12, where
  `format` is annotation-only; `format` is asserted only when the schema
  declares Draft 4, 6, or 7. Declare the dialect explicitly if you rely on
  `format` assertions.
- **Timing and cost**: Argument validation runs before the script starts and
  before the per-run timeout begins counting; it has no separate size or
  depth budget beyond the schema itself.

## Allowlist, exclusions, and collisions

### Excluded tools

Script tools cannot call:
1. `bash`
2. Control tools: `switch_agent`, `ask_user`, and all `*_session_handoff` tools.
3. Other script tools (including recursive calls to themselves).

These restrictions are enforced at two levels:
- **Config load**: A literal selector in `tools:` naming an excluded tool or a
  script tool fails configuration loading.
- **Runtime dispatch**: Wildcards and globs (such as `probe_*` or `*`) silently
  skip excluded tools and script tools.

### Name rules and reserved names

- Tool names must contain 1 to 64 ASCII characters from `[A-Za-z0-9_-]`.
- Reserved names are rejected at config load: `bash`, `switch_agent`,
  `ask_user`, any pattern matching `*_session_handoff`, and built-in session/meta
  tools (`session_history`, etc.).
- Names must be unique across global configuration and all package definitions.
  A duplicate name fails configuration loading and reports both source locations.

### Base-tool name collisions

If a script tool shares a name with an existing base tool (a built-in tool,
native NATS toolset tool, or discovered MCP tool):
- The original base tool takes precedence and remains callable.
- The script tool is disabled (it is not advertised in tool declarations and
  cannot be dispatched).
- A warning is logged once naming the colliding script tool and its location.
- Collision checks re-evaluate whenever tool declarations refresh (such as
  after NATS tool server registration).

## Human approval and inner calls

Script tools interact with tool confirmation and middleware as follows:

- **Top-level approval**: A script tool can be confirmed or intercepted by
  middleware using its own declared name (e.g. `match: '^gh_issue_brief$'`).
- **Inner-call approval**: Inner calls made from inside a script cannot prompt
  for interactive human-in-the-loop (HITL) approval, so a call that needs a
  person fails immediately. A confirmation, from a middleware `confirm` or from
  the tool itself, counts as needing approval. A form or a link, from a
  middleware `interact` or from the tool, counts as needing user input:
  - In Bash, the command exits `126` with stderr
    `needs approval: <tool>; call it directly instead of from bash` or
    `needs user input: <tool>; call it directly instead of from bash`.
  - In Python, the call raises a `RuntimeError`. In the `bash` tool the message
    is `<tool>: needs approval; call <tool> directly, outside the script` (or
    `needs user input`); in a script tool's body it starts `<tool> failed: `.
  - When the model can't call the tool directly, because only scripts are
    allowed to use it, the advice in both languages is instead
    `a script can't ask for it, and <tool> isn't one of your direct tools`.
- **Agent middleware**: Configured tool middleware applies to inner calls. A
  middleware denial causes the inner command to exit non-zero (Bash) or raise
  `RuntimeError` (Python).

## Resource bounds and limits

Script tools execute within the in-process BashKit / Monty virtual environment
under the following limits:

- **Timeout**: Bounded by `timeout` (default `300s`). Timeouts are whole
  seconds: sub-second values are truncated, and anything below one second
  runs with a 1-second limit. When the timeout expires, the script
  terminates, pending inner calls are cancelled, and the tool returns an
  error.
- **Cancellation**: If the session or turn is cancelled (e.g. via abort signal
  or Ctrl+C), the script terminates and pending inner calls are cancelled.
  Native interpreter operations observe cancellation at their next boundary,
  not instantly; the BashKit parser, memory, job, and VFS limits retain their
  defaults (see `crates/harnx-script/README.md`).
- **Output caps**: Captured stdout and stderr are capped at 1 MiB each. The
  tool result is limited to 131072 serialized bytes; see
  [Oversized results](#oversized-results).
- **Command limit**: Bash scripts can execute at most 10,000 commands per run.
- **Concurrency cap**: At most 8 inner tool calls can execute in parallel.
- **Call budget**: A script can execute at most 1,000 inner tool calls per run.
  Calls beyond this budget are rejected.
- **Nesting multiplies budgets**: The budget, concurrency cap, and timeout
  are per script-tool run, and `bash` calling script tools composes them. One
  `bash` call is itself limited to 1,000 inner calls, but each script tool it
  invokes opens a fresh run: at most 8 of those script tools run concurrently
  (the `bash` run's own cap), each with 8 inner-call slots and a 1,000-call
  budget of its own. In the worst case a single `bash` call can therefore
  drive up to 1,000,000 leaf tool calls with up to 64 in flight at once
  (8 script tools × 8 inner calls), each bounded by its own `timeout`.
- **Virtual filesystem**: Scripts operate in an ephemeral in-process virtual
  filesystem with no direct host filesystem, subprocess, or network access.

## Where script tools run

Script tool bodies need an evaluation context. Lifecycle event hooks, operator
`.call` commands, non-Bash tool-reservation calls, and orphan repair have no
script evaluation slot, so they neither advertise nor dispatch script tools.
Operator and reserved `bash` commands install a slot and can use selected script
tools. In contexts without a slot, selectors that would match a script tool
resolve to nothing instead of failing at call time. This does not restrict what
a *running* script tool may call; it only limits where script tools themselves
can be invoked from.

## Managed tool server startup

When an agent selects a script tool (via `use_tools`, `bash_tools` or the
`use_tools` of one of its [skills](agents/tools.md#skill-tools)), Harnx
inspects the script tool's `tools:` selectors and automatically starts any
locally managed tool servers required by those inner tools on session
activation.

You do not need to list the wrapped inner tools in the agent's or skill's
`use_tools` to trigger server startup. If a script tool is not selected by the
active agent or its skills, its inner tool servers are not started.

The startup closure covers only the selections in the agent's `use_tools` and
`bash_tools` and in its skills' `use_tools`. Script tools reached through some
other path — middleware `tools:` selectors, for example — do not trigger managed
startup; add such tools to `use_tools` or `bash_tools` as well if their inner
servers need starting.
