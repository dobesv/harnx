# harnx-structure

Shared Tree-sitter indexes and bounded original-source navigation for filesystem
and attachment tools. This crate owns language adapters, content/version-bound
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
