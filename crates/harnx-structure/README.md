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

`OverflowOutline::prepare_hint` (and the older `prepare(source, known)`)
requires a complete useful index of the original UTF-8 source. The format comes
from `resolve_format`, described below. Scalars, empty documents, prose without
a JSON segment, incomplete parses and inputs over `MAX_SOURCE_BYTES` fall back
without an outline.


### Explicit complete-or-error reads

Use `on_overflow: "error"` with a sufficient `max_output_bytes` when a native
filesystem, attachment, command/log, or built-in Bash consumer must not process
a successful preview. Explicit error survives script and structural selection
resolution. Exact fits succeed; additional byte, line, entry, or known capture
loss fails through the tool's normal error channel. `auto`, `head_tail`, and
`outline` keep their existing behavior.

Completeness covers the intentionally selected window: grep, explicit paging,
head/tail, or a structural selection applies before checking its budget. An
omitted ordinary preview line limit does not silently discard lines in error
mode. Byte budgets and independent input/structural/transport limits still
apply; structural line and entry safety caps can require a smaller explicit
page. Outline depth is intentional selection, but an incomplete syntax index
cannot become a successful strict outline. Head/tail windows concatenate
nonoverlapping regions without adding markers, including explicit zero counts.

Ordinary text reads measure selected text (including requested line prefixes);
structural outlines count rows and, in scripts, encoded entry data under their
120 KiB safety cap. Native command reports and built-in Bash measure their full
serialized report, including metadata; image reads measure their serialized
response. Error diagnostics may exceed an impossibly small success budget.

Command output failure happens **after execution**, possibly after side effects.
Inspect preserved status and exit code before deciding what to do next. Native
Bash supplies an execution ID and `read_exec_log` recovery. Built-in Bash has no
retained logs: discarded capture fails unless a head-only selection is provably
present in complete captured lines. A running process is assessed against logs
available at read time, not its future output. Don't blindly rerun commands.

These guarantees cover native handlers. MCP bridges can independently replace
upstream responses with previews; end-to-end complete-or-error behavior through
such bridges is not guaranteed. Fixed-policy command templates and JSONL
protocols do not gain a mode option.
## Format resolution

`resolve_format(&FormatHint { language, mime, path }, source)` is the one
resolver used by overflow previews, `attachment_read`, `fs_read` and
`read_exec_log`, so an ID or path shown in a preview selects the same entry when
the original is read back. Precedence is an explicit `language` name, then a
specific MIME type (`mime_format`), then a known file extension, then
`detect(source)`. Generic `text/plain` and unknown extensions are not evidence.
Detection is conservative and runs in this order:

1. strict JSON (a container, not a scalar);
2. YAML with an explicit document marker and multiple top-level mappings;
3. Markdown with multiple headings;
4. NDJSON: at least two non-blank lines, each a complete JSON object or array
   (declared NDJSON also accepts scalar records);
5. mixed: prose with at least one JSON object or array that starts at the
   beginning of a line. `[INFO] x` and other bracketed log prefixes stay text.

`Ok(None)` means nothing identified a structure; an unknown `language` is an
error. MIME types `application/x-ndjson`, `application/ndjson`,
`application/jsonl` and `application/x-jsonlines` map to `ndjson`; `.ndjson` and `.jsonl` paths do too.
`Format::mime_type()` gives the MIME type to store an original under.

## Outline rows and paths

- JSON/YAML containers show counts and source size: `"items": array[1000] 56.1 KiB`,
  `"meta": object{2} 20 B`. Scalars show their kind (`"a": number`). Sizes use
  `human_size` (`812 B`, `56.1 KiB`, `4.0 MiB`). Wide or deep data keeps every
  shallower entry and notes that deeper entries were left out; those stay
  selectable through their parent.
- NDJSON has a `stream` root (`NDJSON records[N] <size>`); record `N` is `/N`,
  nested values use JSON Pointer below it (`/3/tags/0`).
- Mixed text has a root, then `/N` segments in source order: `text` for prose
  runs and a data kind for each JSON value, whose children continue the JSON
  Pointer (`/1/target`).
- Markdown fenced code blocks are `code` entries named `code[N]`, numbered from
  1 in document order and nested under their enclosing section
  (`Report > code[1]`). A `json`, `yaml`, `ndjson` or `jsonl` fence
  that parses gets data children whose path is the section path, the fence name,
  `#` and a JSON Pointer: `Report > Results > code[2]#/items/0`. Both IDs and
  these paths work with `select` and return the original bytes.

Changing extraction or ranges bumps the version prefix in IDs (now `v3`), so
IDs from an older index are rejected even when the bytes are unchanged.

## Bounded previews

`overflow::preview(source, &hint, budget, recover: Option<&Recovery>) -> String`
is pure (no storage or I/O) and never returns more than `budget` bytes. With a
`Recovery { tool, args }` it tries a structural outline (IDs, paths and `select`
instructions for `tool`), then a head/tail preview naming the omitted byte range.
Without one, the original was not retained: JSON gets a top-level summary (root
kind, top-level keys or array length, sizes, no IDs) and other text a head/tail
preview marked as not retained. It can parse for up to about two seconds, so
call it from blocking context in async code.

```rust
use harnx_structure::{overflow::{preview, Recovery}, FormatHint};
let args = serde_json::json!({"url": "cid:media:agent/abc/123"});
let hint = FormatHint { mime: Some("application/json"), ..Default::default() };
let text = preview(source, &hint, 8 * 1024, Some(&Recovery { tool: "attachment_read", args: &args }));
assert!(text.len() <= 8 * 1024);
```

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
