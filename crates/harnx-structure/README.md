# harnx-structure

Shared Tree-sitter indexes and bounded original-source navigation for filesystem,
attachment and execution-log tools. This crate owns language adapters, content-bound
IDs, ambiguity checks, the bounded index cache, outline pagination and selected
source continuation. It has no storage, session authorization or MCP transport.
The existing extraction version remains unchanged when moving code here.

Callers resolve and authorize their source on every request, bound it to
`MAX_SOURCE_BYTES` (4 MiB), and reject invalid UTF-8 or NUL bytes before parsing.
An `Index` must always be used with the exact source and format whose `snapshot`
it carries. Caches retain only indexes, never source bytes or access decisions;
a hit cannot replace storage/authorization checks. Mutable rendered plans must
be resolved again before deriving the snapshot.

`navigation::outline` and `navigation::select` return fields plus a summary,
independent of the native/model/script/MCP result envelope. Adapters attach their
source identifier (`path` or `url`), preserve clean script text, and sanitize
model-visible output. Selected `byte_offset` is relative to the selected source;
ordinary attachment byte paging has a separate absolute offset contract. Changing
extraction/ranges requires incrementing `INDEX_VERSION` so old IDs are rejected.

See the [filesystem tool](../harnx-fs-tools/README.md) and
[attachment tool](../harnx-attachment-tools/README.md#structural-outlines-and-selected-source)
for selectors, language detection, output fields, bounds and continuations.

## Automatic overflow presentation

`overflow::OverflowMode` resolves the caller's original optional arguments before
any defaults erase their presence. An explicit selection (including head/tail=0)
disables `auto`; combining it with `outline` is an argument error. Script callers
keep ordinary content. `max_output_bytes` alone is a budget, not a selection.

`OverflowOutline::prepare` requires a complete useful index of the original
UTF-8 source. Known extensions, MIME types and language hints take precedence.
Otherwise detection accepts JSON, Markdown with multiple headings, or YAML with
an explicit document marker and multiple top-level mappings. Plain logs and
scalar YAML are not guessed. Parser/source limits still apply; malformed, mixed,
unsupported, incomplete or oversized inputs fall back without an outline.

`fit` measures the caller's **entire serialized envelope**, including escaped
labels, status, diagnostics and retrieval instructions, reducing a shallow
first page to at most 32 whole entries (depth three, or the shallowest heading
level when a Markdown document starts deeper). It never truncates generated outline
text. Notes disclose omitted/depth-hidden entries; continuation keeps the same
depth and IDs select the original snapshot. If no complete entry fits, callers
use ordinary truncation or a short explicit fallback notice. Very small budgets
retain the existing protocol-envelope/truncation-marker minimum.
Explicit command fallbacks also measure headers, errors and trace metadata. If
those details alone exceed the budget, return a compact status/exit summary with
an omission notice and capture-limit truth instead of an arbitrarily large report.
Native commands keep the execution-log recovery route in that summary.

Only advertise a preview after its original has an authorized recovery route.
Files and attachments already have one; Bash execution logs now support outline
and selected-source reads. In-process Bash retains completely captured successful
streams through its existing session-bound `MediaStore`, with a read-only VFS
attachment path as the guaranteed recovery route. No storage, capture limits or
command execution is repeated to expand an outline. Command templates and JSONL
protocols keep their existing controls and output; they do not advertise overflow
policies without a guaranteed recovery tool.

A syntactically valid document is not proof that command capture finished. Native
Bash previews require a completed, non-interrupted stream; running and killed
commands keep ordinary output. Lossy/capture-cut streams never advertise exact
original bytes. When both streams qualify, reserve a real minimum discovery page
for each before expanding either, and keep stderr diagnostics and failed-command
stdout diagnostic values visible. Regression
coverage lives in the Bash tools' `server/tests/overflow/` and runtime's
`bash_provider/overflow/tests.rs`.

Retention is part of the cancellable tool call: an abort while indexing or storing
previews must still return a fatal cancelled result with partial output. Recovery
arguments are JSON escaped before display sanitization; literal replacement and
C1 control characters in file names must round-trip to the exact original path.
