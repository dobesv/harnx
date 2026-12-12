# Script tool result contracts

[Documentation](../README.md) · [Contributor guide](README.md)

Declare script schemas, structured output, and usage traces.

### What script mode reads from a tool

Inside a `bash` script every tool is a command (`crates/harnx-script`), and
three things a tool declares decide how well it works there.

- **Parameter types.** A scalar, or an array of scalars, becomes a plain
  flag, and so does its nullable form (`Option<T>`: `type: [T, "null"]`,
  `nullable: true`, or `anyOf` of one type and null). An array (or nullable
  array) of objects whose only declared properties are required strings `name`
  and `value` (`FlagKind::NameValue` in `crates/harnx-script/src/schema.rs`,
  ignoring `additionalProperties`) becomes a repeated `--flag NAME=value`
  option split at the first `=`, leaving duplicate-name checks to the tool,
  while `--json` and Python `tools.NAME(...)` keep the list-of-objects shape.
  Anything else, including a union of two non-null types, a `$ref` that
  survived inlining or a map, takes one quoted JSON argument, which models get
  wrong more often.
- **Audience annotations.** A command's text output is the result's text
  blocks minus those whose `annotations.audience` doesn't include
  `assistant`. Put the data a script should pipe in an assistant-audience or
  unannotated block, and the one-line summary for the person watching in a
  user-audience block. A tool that annotates its data `user` prints nothing
  in a script.
- **Structured results.** The `bash` tool's inner calls send the request
  capability `harnx:structured_result`
  (`InnerCallExecutorConfig::structured_results`), from Bash and from Python
  alike, and so does a custom script tool's Bash body; direct model calls, a
  script tool's Python body and a middleware's or hook's Python get the
  direct-call result instead. In the `bash` tool, Python gets the value
  `-o json` prints (the `structuredContent`, a plain object result as it is, or
  the command's text), so a tool with a shell form needs no extra work for
  Python. `with_tools` in
  `crates/harnx-runtime/src/script_tools/python_tools.rs` is how a Python
  context gets `tools`, and a context with no tools gets none; each context
  supplies a `PythonToolRunner`. A native tool that wants a shell form returns
  script-style fields when
  `ToolInvocationContext::wants_structured_result()`
  (`text` for a file, `paths` or `matches` for a search), declares with
  `ToolSpec::with_script_output` which field is stdout, stderr and the exit
  status, and leaves its direct-call output byte-identical. It bounds the
  result itself, and puts a note about cut-off data in the field the mapping
  names as `stderr`, never in the data. A note that says where to continue
  (`--offset K`, `start_index=K`) is computed from what was printed after
  every cap, not from the window the tool selected before the byte cap cut
  it: a script that follows K otherwise skips the dropped part. Paths it
  prints have to be usable as arguments to the next command. Scripts run with `set -e`, so a non-zero
  status for "nothing found" (`fs_grep` exits 1) ends a script that doesn't
  guard the call. `harnx-fs-tools` is the reference (`script_result.rs`,
  `script_search.rs`); `harnx-bash-tools` is the reference for a tool that
  behaves like a command (`server/script_result.rs`): its mapping sets
  `stderr_text` for the command's own stderr, printed as stored before the
  notes, and `exit_code` for its status (a value outside 0 to 255 is reported
  as 255). A tool with a shell form also declares its result fields with
  `ToolSpec::with_output_schema`; `help <tool>` lists them under
  `FIELDS (-o json)`, and a test in each tool crate
  (`script_result_fields_match_the_declared_schema`) checks that every key a
  real result emits is declared; it does not check types. A third-party MCP
  tool's `outputSchema` shows up the same way through both MCP routes
  (`harnx-mcp-bridge` and `harnx-mcp-remote`'s shared and native modes) as a summary of its
  top-level properties, built by `output_schema_summary`.

  A custom script tool declares the same two things in its definition
  (`output_schema`, `script_output`), and `with_script_tool_shapes` in
  `crates/harnx-runtime/src/tool.rs` adds them to the `bash` tool's shapes;
  a base tool's shape wins a name collision. A script tool cannot tell from
  its body who called it, so the provider shapes the result
  (`script_tool_provider/outcome.rs`): for a caller that asked for a
  structured result, an `output: json` value other than a string goes in
  `structuredContent` beside an empty `content`, and an `output: mcp`
  envelope keeps its `structuredContent`, which a direct call drops. The
  value an `output: json` body prints is therefore never read as an MCP
  envelope; a body opts into one with `output: mcp`.

  The mapping's `stderr_after` key names a string field printed on stderr
  exactly as stored, after the notes. It is for text meant for the person
  reading the report, which must not enter a pipe, such as a change report.
  The tools that report a history change (`bash_exec`, `bash_spawn`,
  `bash_wait`, `bash_status`, `fs_write`, `fs_edit`, `fs_insert`,
  `fs_re_replace`) take `diff` with a `DiffLevel` from `harnx-git-history`
  (`none`, `summary`, `files`, `full`) and put the text in a `diff` field mapped
  there. File mutations default to `summary` in both direct calls and scripts;
  bash tools default to `summary` in a script and `full` in a direct call.
  `harnx-bash-tools` (`server/diff_option.rs`) and `harnx-fs-tools`
  (`server/mutation_result.rs`) are the references. Command templates take no
  `diff` and follow the defaults. The two ids on a summary line are the
  snapshots before and after the change, and the line's command with `--binary`
  added, piped into `git -C <repo> apply -R`, undoes it.

  The request rides on the call context (`ToolCallOrigin::structured_result`,
  set only by the fork the `bash` tool's inner calls use), not on a
  task-local: a
  script middleware runs on harnx-script's worker thread, and its `call_next`
  dispatch would lose one. A middleware or hook that wraps a script's inner
  call sees the script-shaped result, so one that scans `content` text misses
  the data. Over MCP the capability travels in the request `_meta`
  (`"harnx:structured_result": true`), so a tool behind `harnx-mcp-bridge` or
  in the k8s sandbox gets its shell form; a server older than this answers in
  model style and the command prints that text. A bridged script-style result
  over the bridge's result limit becomes a bounded text preview without
  `structuredContent`, with the original retained as a session attachment when
  the call has a session.

  Custom script tools (`crates/harnx-runtime/src/script_tool_provider/{bounded.rs,visible_stdout.rs}`) and `session_meta_tool` bound results to `MAX_RESULT_BYTES` (131,072 serialized bytes) via `crate::retained_output::OversizedText` (`FitJob`):

    - `output: json` passes `is_error: false` to `bounded_envelope` so a top-level `isError` key in printed JSON data never becomes an MCP error; `output: mcp` keeps `mcp_is_error(value)`.
    - `output: mcp` strips top-level user-only blocks (`harnx_core::tool_audience::without_user_only_blocks`) and direct-call `structuredContent` before both oversized previews/retention and `partial_result.stdout` (`visible_stdout`). Unparseable or capture-truncated `output: mcp` stdout cannot be filtered, so it is never retained (`stdout_original` is omitted) and `unfiltered_stdout` replaces it with `STDOUT_UNFILTERED` if it wouldn't fit uncut.

Plans reads requested in structured mode return `structuredContent` with empty
`content`, without duplicating document/page JSON in text. Complete getter
bodies remain strings; a getter overflow preview is a distinct
`{status:"preview", preview, recovery}` object. `on_overflow: error` preserves
complete-or-error reads in scripts. Note/task defaults are 16 KiB; full-data
consumers need an explicit sufficient serialized-envelope budget. Lists always
return discovery summaries and fit whole-record page prefixes in non-error
modes. See [plans read budgets and migration](../../crates/harnx-plans-tools/README.md#read-budgets-and-overflow).

Plan mutations return line counts instead of document diffs. Their update
confirmations include the stored KV revision: `ToolRepeatGuard` keys executions
by tool name and arguments, then compares results. Repeating the same append
can change a document while producing identical counts, so the revision keeps
those successful updates distinct. See
`harnx-plans-tools/tests/it/mutation_output.rs` for coverage through the guard.

The `bash` tool's own result has two shapes, chosen by
`BashProviderConfig::full_payload`. A model round gets `status`, `exit_code`,
the truncation flags and the rendered report in `content`. An operator
command (`harnx call bash`, `.call bash`) also gets `stdout`, `stderr` and
`trace` as fields. Code that renders or inspects a model round's `bash` result
has to read `content`.

`content[0]` is always the text report. A successful run (status `ok`, exit
code 0) can add image blocks after it:
`{"type":"resource_link","uri":"cid:media:<cid>","mimeType":"image/<x>"}`,
one per inner-call image whose marker line appeared on the script's captured
stdout (`crates/harnx-runtime/src/bash_provider/images.rs`; user rules in
[harnx-script's README](../../crates/harnx-script/README.md#showing-images-to-the-model)).
`harnx-engine/src/media.rs` hydrates them like any tool-result image, so the
session log holds only the reference. Code that wants the report reads
`content[0].text` and must not assume `content` has one element; code that
counts or renders blocks should expect links. A failed run never has them,
and neither does an operator command (`full_payload`), which matches no
markers at all.
The candidates come from what each inner call returned to the script
(`InnerCallRun::image_candidates`, registered after `classify_output`), not
from everything the media pass rewrote. `InnerMedia::prepare` returns
in-memory `StoredBlock` provenance (never serialized) so `returned_images`
can distinguish blocks written by this run's `MediaStore` from look-alike
tool text, while pass-through markers use
`harnx_script::commands::{is_assistant_visible, media_block_marker}` to stay
aligned with command rendering. Pass-through `cid:media:` resolution runs
inside `BashOutcome::prepare`'s parent-abort `select!` race
(`discard_resolution` on abort), bounded-fetches through
`AttachmentFetcher::fetch_with_type` to verify stored MIME rather than link
claims (fetches and re-stores share one `LINK_RESOLUTION_TIMEOUT`, 30 s,
`timeout_at` deadline from the start of resolution, because the byte bound
doesn't stop a stalled stream; once it passes, the in-flight link and every
later link count as `Drops::deadline` with one aggregate `warn!`, and later
links are never fetched), dedupes against the data-URL SHA-256 digest
before limit checks, and
re-stores through `MediaStore::store` so raw-byte or cross-session CIDs
hydrate cleanly. The links' serialized size is taken off `max_output_bytes`
before the report is built, in every report mode. Interrupted-call replay
(`replay_tool_call`) stays text-only.

A script that runs to a non-zero `exit` comes back as status `error` with no
`error` text; status `ok` always means exit code 0. Only a failure of the run
itself (a resource limit, a timeout, a cancel, a fatal inner call) carries
`error` text (`crates/harnx-script/src/bashkit_backend/outcome.rs`).

`harnx info script-usage` (`crates/harnx-runtime/src/script_usage/`) reads
stored `bash` results back out of session logs. Status, exit code and
`failed_call` come from the payload, which sits under `partial_result` when the
script failed. The inner calls come from the `## inner call trace` section of
the rendered report, the only place a model round keeps them:
`script_usage/trace.rs` parses the lines `trace_lines` writes. Two tests in
`bash_provider/tests/report.rs` (`script_usage_parser_*`) render a report through the
provider and parse it back, so a change to the trace's line format fails there
until the parser follows. A worker that restarts mid-script stores
`status: "interrupted"` with no exit code (`replay_tool_call`), a status the
live path never produces.

### Complete-or-error output

Native filesystem, attachment and command/log reads, plus built-in Bash, accept
`on_overflow: error`. Explicit selection is allowed, but an unintended preview
or known capture loss is a tool failure, even for structured/script callers.
Choose an explicit sufficient byte budget; existing resource and transport caps
remain. Command output failure can follow side effects and preserves execution
status. Native command logs can be read by execution ID; built-in Bash has no
retained logs. See [measurement and recovery rules](../../crates/harnx-structure/README.md#explicit-complete-or-error-reads).
MCP bridges can apply separate overflow handling; these native guarantees do not
promise complete delivery through a bridge. Fixed-policy templates/JSONL do not
expose this option.
