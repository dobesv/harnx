# harnx-fs-tools

`harnx-fs-tools` provides bounded filesystem operations to agents. It runs as a native toolset server and supports `--mcp-stdio` for MCP backward compatibility.

Access is denied when no allow inputs are configured. Read and write permissions are separate; write, exec, and rwx grants also permit reads. Filesystem tools don't execute programs, so exec grants act as read grants here.


### Automatic outlines on overflow

Model-facing reads default to `on_overflow: auto`. When ordinary output would be
truncated, recognizable structured text can become a bounded table of contents
with original-source IDs, line/byte ranges and exact arguments for selection or
further outline pages. Content that fits is unchanged. Use
`on_overflow: head_tail` to keep ordinary truncation, or `outline` to explicitly
prefer an outline and receive a fallback notice when it is unavailable.

Use `on_overflow: error` for complete selected content or an explicit tool error,
also in scripts and structural reads. Set an adequate `max_output_bytes`; strict
mode does not remove resource or transport limits. See [complete-or-error
semantics](../harnx-structure/README.md#explicit-complete-or-error-reads).
For strict image reads, the cap covers the serialized `CallToolResult`, including
execution-context observation and provenance when negotiated on native dispatch.
Strict ordinary text reads validate UTF-8 in selected positional rows, so malformed
bytes confined to excluded rows don't invalidate a clean window. Full reads and
all grep-dependent selections require valid UTF-8 throughout the source; grep
syntax is checked even for empty files. Binary-file and source-size guards still
apply before selection. Structural reads keep their whole-source requirements.

Explicit ranges, grep, head/tail controls, byte paging and structural selections
disable automatic discovery; combining them with `on_overflow: outline` is an
argument error. `max_output_bytes` alone still permits automatic discovery.
Scripts keep their existing text/JSON output contracts. Outlines use whole rows,
a shallow first page and the full serialized response budget, including notices
and retrieval instructions. Unsupported, malformed or larger-than-4-MiB sources
fall back. If even one row cannot fit, no outline is generated.

## Installation

```sh
cargo install --path crates/harnx-fs-tools
```

## CLI options

| Option | Description |
| :--- | :--- |
| `--allow-read <PATH>` | Allow reads under path. Repeatable. |
| `--allow-write <PATH>` | Allow reads and writes under path. Repeatable. |
| `--allow-exec <PATH>` | Allow reads under path. Repeatable. |
| `--allow-rwx <PATH>` | Allow reads and writes under path. Repeatable. |
| `--allow-common-default` | Allow common operating-system paths. |
| `--allow-dev-tools` | Allow development tool and cache paths. |
| `--allow-repo-work` | Allow detected project roots and current directory. |
| `--allow-all` | Allow all filesystem paths. |
| `--name <NAME>` | Override the registered toolset name. |
| `--mcp-http` | Serve MCP over Streamable HTTP at `/mcp`. |
| `--sandbox-transport` | Expose private `write_bytes` and `read_bytes` for the sandbox gateway; requires `--mcp-http`. Raise this server's HTTP request body limit to fit a 100 MiB base64 file, and keep RMCP's message traces out of its log and trace export. |
| `--host <ADDR>` | Bind address for HTTP mode (default: `0.0.0.0`). |
| `--port <N>` | Bind port for HTTP mode (default: `3003`). |
| `--mcp-stdio` | Run in stdio MCP backward-compatibility mode. |
| `--list-tools [--format text\|json]` | Print the tools this server publishes and exit without connecting to NATS. See [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools). |
| `--help`, `-h` | Show help. |

Path lists can also come from `HARNX_TOOLS_ALLOW_READ`, `HARNX_TOOLS_ALLOW_WRITE`, `HARNX_TOOLS_ALLOW_EXEC`, and `HARNX_TOOLS_ALLOW_RWX` environment variables. Separate paths with a colon on Unix or a semicolon on Windows. Batch toggles use the corresponding `HARNX_TOOLS_ALLOW_COMMON_DEFAULT`, `HARNX_TOOLS_ALLOW_DEV_TOOLS`, `HARNX_TOOLS_ALLOW_REPO_WORK`, and `HARNX_TOOLS_ALLOW_ALL` variables. Values `1`, `true`, `yes`, and `on` enable a batch.

## Tools

- `read`: Read file contents with pagination, grep filtering, and truncation, discover structure with `view: "outline"`, or read one section/definition with `select`. Lines are prefixed with their number (`1: text`); pass `line_numbers: false` to omit them.
- `write`: Create or overwrite a file. To copy attachment bytes (including binary), use `write_attachment`.
- `write_attachment`: Copy exact bytes from a `cid:media:` attachment, or rendered Markdown from a `cid:plan:` URL, to a file. Creates or overwrites destination without text decoding.
- `create_attachment`: Store the exact bytes of one file as an attachment of the calling session and return its `cid:` URL. See [Storing a file as an attachment](#storing-a-file-as-an-attachment).
- `edit`: Perform exact-text replacement.
- `insert`: Insert text at a line and column.
- `re_replace`: Replace text using regular expressions.
- `ls`: List directory contents.
- `grep`: Search file contents with a regex or discover relevant files with [ranked search](#ranked-content-search).
- `find`: Find files by glob pattern.
- `rollback_file`: Restore the files recorded in a harnx history snapshot into the working tree. `commit_id` is a snapshot id, in full or as a prefix of at least 7 hex digits. The first id on a summary line is the state before that change and the second is the state after it; the `commit` line of a full diff is the state after. Only the snapshot's recorded paths are restored, as uncommitted working-tree changes: paths absent from the snapshot are kept, and HEAD, refs and the index are not moved. A snapshot with an empty tree restores nothing. To undo one change, reverse-apply its diff instead (see below).

### Outlines and section/symbol reads

The parser and navigation rules live in [harnx-structure](../harnx-structure/README.md),
shared with [text attachment reads](../harnx-attachment-tools/README.md#structural-outlines-and-selected-source).

```text
fs_read(path="/repo/AGENTS.md", view="outline", max_depth=3)
fs_read(path="/repo/AGENTS.md", select="Verifying Changes")
fs_read(path="/repo/src/config.rs", view="outline")
fs_read(path="/repo/src/config.rs", select="Config::select_tools")
fs_read(path="/repo/config.json", view="outline", max_depth=3)
fs_read(path="/repo/config.json", select="/services/api")
fs_read(path="/repo/config.yaml", select="/0/services/api")
```

The same interface supports Markdown (`.md`, `.markdown`, `.mdown`), Rust (`.rs`),
TypeScript (`.ts`, `.mts`, `.cts`), TSX (`.tsx`), Python (`.py`, `.pyi`), JSON
(`.json`), NDJSON (`.ndjson`, `.jsonl`) and YAML (`.yaml`, `.yml`), with
case-insensitive extensions. Other files are detected from content (JSON, YAML,
Markdown, NDJSON or prose with line-start JSON, see
[format resolution](../harnx-structure/README.md#format-resolution)), or take a
`language` hint; when nothing is detected the call returns an explicit error
directing callers to ordinary content reads. Structural reads require UTF-8 text without NULs, at most 4 MiB.
Existing ordinary text/image reads keep their behavior and permissions.

Each outline row contains an ID, kind, qualified name, inclusive source line
range and compact signature. Script JSON adds `depth` and exact zero-based byte
ranges (`end_byte` exclusive). Labels/signatures are whitespace-normalized and
bounded; use IDs for names whose display was shortened. Bodies and docstrings
are excluded from signatures. These are syntactic definitions: there is no
compiler name resolution, macro expansion, import resolution or language server.

- Markdown includes ATX and Setext headings; fenced, indented-code, list and
  block-quote headings are excluded from the document hierarchy. Frontmatter
  isn't a section. A selected heading includes its entire subtree, ending before
  the next heading of equal or lower level, or at EOF. Text before the first
  heading needs an ordinary read. Inline heading markup remains in labels.
- Rust includes modules, structs/enums/unions, traits, impl blocks, functions,
  methods, type declarations and macro definitions. Inherent impls use the
  target type as their name; trait impls use `Type as Trait`. Paths use `::`.
- TypeScript/TSX includes interfaces/types, classes, methods, named functions,
  arrow/function-valued declarations/fields and `memo`/`forwardRef` components
  (including `React.` forms). Paths use `::`. Arbitrary higher-order wrappers,
  destructured names and anonymous default exports aren't resolved.
- Python includes classes, functions/methods and nested definitions. Paths use
  `.`. Selection includes decorators and original docstrings.
- JSON and YAML include containers, scalar-valued keys and sequence items.
  Signatures show names and value kinds, without scalar values or container
  bodies; containers add their count and size (`array[1000] 56.1 KiB`,
  `object{2} 20 B`). Paths use the exact JSON Pointer syntax described below.
- NDJSON records are `/N`; mixed text segments are `/N` with JSON children below.
- Markdown fenced code blocks are `code[N]` entries; parsed JSON/YAML/NDJSON fences add
  children such as `Report > code[1]#/items/0`.

#### JSON and YAML paths

Data selection accepts an outline ID or an exact JSON Pointer, with no suffix
or unique-name fallback. The empty string (`select=""`) selects the JSON root
value or the entire YAML stream. `/` selects an empty JSON object key; `/items/0`
selects the first array item. Escape `~` as `~0` and `/` as `~1` within keys:
the key `a/b` has path `/a~1b`. Keys are decoded before escaping, so JSON
`"a\u002fb"` has the same path as `"a/b"`. Paths are case-sensitive. These are
plain pointers, not URI fragments; `#` and percent decoding aren't supported.
Text outlines JSON-quote data paths to keep empty paths and control characters
unambiguous on one row. The structured `qualified` field contains the pointer
itself, without those display quotes.

A YAML stream is a virtual array of documents, even when it contains just one.
`/0` selects the first document including its `---`/`...` markers when present;
`/0/items/0` selects its first `items` sequence item. Stream, document and child
entries start at depths 1, 2 and 3. Empty documents and omitted values are null.
YAML scalar keys use decoded strings; other scalar keys use their source spelling
(e.g. `/0/1` for `1: one`). Complex, tagged and aliased mapping keys make the
outline explicitly partial and disable selection. Duplicate keys, including
quoted/escaped spellings of the same string, produce ambiguous paths. A path
through a duplicate ancestor is also ambiguous. Use the desired entry's ID.

JSON object members and YAML mapping entries select the key and its value;
JSON commas are excluded. Sequence items select the value and YAML's `-`
marker when present. Formatting, contained comments, anchors, tags and block
scalar text remain original source. YAML block selections also keep indentation,
trailing comments on their final line and line endings. Aliases and `<<` merge keys are
literal source nodes: their targets aren't expanded or fetched. These are
syntactic outlines, not YAML schema validation or resolved object graphs.

JSON must be strict: comments, multiple roots, invalid strings/numbers and
syntax errors make an outline partial and disable selection; `.jsonc` and
`.json5` aren't supported. The bundled JSON grammar's missing positive exponent
sign support is bridged with a byte-width-preserving parser-input substitution;
validation, hashes, ranges and returned source always use original bytes.
Data paths over 1024 UTF-8 bytes likewise make an outline partial rather than
allow selection through a shortened path. The existing source, entry, node,
cache and output budgets apply to both formats.
Start with a shallow `max_depth` and increase it when more detail is needed:
listing every leaf can cost more output than a compact JSON file. Depth limits
filter presentation; they don't bypass the full-index parsing/entry budgets.

#### Selection and limits

Code selections include associated adjacent documentation and attributes,
export/declaration wrappers when they own one binding, indentation and trailing
newlines. A declaration with multiple bindings selects the individual declarator.
Script results preserve source bytes unless line numbers were requested. Model
calls number lines by default and retain ordinary read sanitization of control
characters. IDs and byte continuations always refer to original source bytes.

For Markdown and code, `select` accepts a returned ID, a qualified path (a
qualified suffix is allowed), or a unique name. Duplicate names/paths return up to 20 candidates rather than
guessing; page the outline for the rest. IDs contain a 128-bit hash of content,
language and extraction version and an entry ordinal. They are validated against
the current file, including uncommitted edits; stale IDs require a new outline.
Names deliberately resolve against current content, so use IDs for snapshot
consistency, including when continuing a truncated selection.

For outlines, `offset` is a 1-based entry index **after** `max_depth` filtering
(Markdown heading levels, code definition nesting, or data hierarchy depth);
`limit` defaults to 200 and caps at 1000. `next_offset` continues the same view.
`omitted_entries` counts all indexed entries outside this page, including depth
exclusions and earlier pages. Increase `max_depth` to reveal depth exclusions.
For scripts the byte budget counts both rows and their structured entry data;
for model calls it counts the text rows. An entry that
cannot fit is refused instead of returning a broken ID. For selections, `offset`
and `limit` count lines relative to the selected source, with original absolute
line numbers in the result. The shared default line cap remains in force.
Truncation returns `next_byte_offset` and a note; repeat the same `select` ID with
`byte_offset` (omit `offset`) to continue exactly, even inside a long Unicode line.
`max_output_bytes` bounds text, including prefixes, and structural data is capped
at 120 KiB to leave room for metadata. Structural reads reject `grep`, `tail`,
`head_lines` and `tail_lines` instead of silently applying incompatible filters.

`parse_complete` reports whether the syntax/index walk completed; `complete`
also accounts for omitted output. Syntax errors or the node/entry budget
produce explicit partial outlines, and selections are refused until the syntax
index is complete. This flag does not promise that every language construct is
covered by the extraction adapters. Tree-sitter Markdown has documented parsing
inaccuracies: inspect original source for instruction retrieval and follow
required document routes. Outlines never replace applicable instructions.

The bounded in-process LRU holds up to 16 indexes / 8 MiB of index data, shared
by server clones. Keys hash working-tree bytes, language and extraction version;
file timestamps and Git HEAD are not cache keys. Every read reauthorizes the
path and reads/hashes current bytes. Parsing runs on a blocking worker with a
two-second parse budget and an extraction budget of 10,000 entries (code and
Markdown also stop at 200,000 syntax nodes; data trees are bounded only by the
time budget). Data past the entry budget stays complete: deeper levels and
later members of large containers lose their rows, container rows keep their
real counts and sizes, and JSON, NDJSON and mixed text resolve any JSON Pointer
from the source bytes, including paths with no outline row. Syntax traversal is
iterative, so deep expressions do not consume Rust call-stack space or hide subsequent definitions. `cache_hit` reports reuse on outline calls. No file
contents or indexes are persisted. Concurrent cold reads may parse independently.

The backend uses `tree-sitter` and six grammar crates, locked in `Cargo.lock`
and compiled into the binary. [Upstream tags](https://docs.rs/tree-sitter-tags/)
provide definitions but don't cover the required impl/component hierarchy and
selection boundaries, so adapters walk syntax nodes directly. The higher-level
[language pack](https://docs.tree-sitter-language-pack.xberg.io/concepts/download-model/)
offers structure extraction but uses first-use native parser downloads. Bundled
grammar crates avoid that provisioning/cache/runtime dependency. Markdown uses
only the [block grammar](https://docs.rs/tree-sitter-md/); see its
[documented limitations](https://github.com/tree-sitter-grammars/tree-sitter-markdown#goals).

### Retrieval evaluation

Run the local measurement harness from the repository root:

```sh
cargo run -p harnx-fs-tools --example outline_eval -- \
  AGENTS.md 'Verifying Changes' \
  docs/development/tool-servers.md 'MCP bridge result limits' \
  README.md Install \
  crates/harnx-fs-tools/src/server/handlers.rs 'FsServer::read_file_impl' \
  web/src/App.tsx App \
  scripts/check_changesets.py main
```

Sample from this implementation on Linux with Rust 1.100.0 (debug build,
2026-11-29, concurrent workspace checks running). Times include permission and
file reads, hashing, parsing/cache lookup and result construction. These are
single samples to make the tradeoff visible, not stable performance claims.
The harness calls the read handler directly; broker/bridge, execution-context
observation, UI and model overhead are excluded. Byte counts below measure script
stdout; JSON metadata and notes are additional.

| File / selection | Source bytes | Outline bytes | Selected bytes | Cold outline ms | Warm outline ms | Selection ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| AGENTS.md / Verifying Changes | 3,639 | 644 | 713 | 2.6 | 0.2 | 0.2 |
| tool-servers.md / MCP bridge result limits | 21,173 | 2,488 | 1,058 | 13.7 | 0.5 | 0.4 |
| README.md / Install | 17,725 | 3,706 | 6,135 | 11.8 | 0.6 | 0.5 |
| handlers.rs / read_file_impl | 42,672 | 7,650 | 2,037 | 16.8 | 1.2 | 0.7 |
| App.tsx / App | 51,480 | 7,209 | 4,254 | 19.2 | 1.2 | 0.8 |
| check_changesets.py / main | 10,109 | 2,525 | 502 | 4.6 | 0.4 | 0.2 |

Before the documentation split in #3111, the same harness measured the root
`AGENTS.md` at 187,797 bytes, with a 96-entry / 16,456-byte outline and a
5,394-byte Test sandbox selection (root source at `485b8863b`). The table above uses
the split documents on `430f3f9d5`. The current instruction kernel is small;
read it directly when loading mandatory instructions.

All six indexes reported complete syntax, cold misses and warm cache hits.
Each retrieval used two dependent tool calls (one outline page, one selection),
and each selected result was an original-source substring. The harness makes
one extra warm outline call to measure cache reuse. Regression tests additionally
check exact ranges, ambiguity, stale IDs after edits, Markdown examples,
attributes/decorators, malformed input, access denial, bounded pagination and
byte-perfect continuation. The role prompt audit preserves instruction preambles,
mandatory rules and scoped routing; no live-agent task or instruction-compliance
experiment was run. Provider usage and provider turns are unmeasured (`null` in
the harness). Outline byte reduction is not a measured token/billing reduction;
required section reads, tool schemas, model turn overhead, cache pricing and
already-injected instructions still count.

#### JSON/YAML retrieval samples

Linux / Rust 1.100.1 debug samples on 2026-11-30, with workspace verification
running concurrently. `--max-depth` filters discovery output; selection remains
an exact original-source substring. Every sample had a complete syntax index,
a cold cache miss and a warm hit.

| File / selection | Depth | Source bytes | Outline bytes | Selected bytes | Outline calls | Cold / warm / selection ms |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Synthetic 500-service JSON / `/services/service-250` | 3 | 687,413 | 52,221 | 1,369 | 3 | 56.3 / 11.6 / 8.0 |
| `oas3.json` / `/components/schemas` | 3 | 7,844 | 2,220 | 1,213 | 1 | 4.4 / 0.4 / 0.2 |
| `ci.yaml` / `/0/jobs/changes` | 4 | 7,760 | 2,191 | 1,663 | 1 | 3.8 / 0.5 / 0.3 |

Each selection took one call; the extra warm outline call is for measurement.
For comparison, exhaustive outlines of `oas3.json` and `ci.yaml` were 40,388 and
17,209 bytes respectively, larger than either source file. The 391,765-byte
model catalog (`crates/harnx/models.yaml`) reached the 10,000-entry index budget
when measured, and its outline was partial. It now indexes completely (about
0.1 s) with its first 10,000 entries, a note on the omitted rows, and selection
of every indexed path; YAML paths without a row need an indexed ancestor.
No model/provider requests or token/billing measurements were made.

Reproduce the synthetic input and the depth-limited measurements:

```sh
python3 - <<'PYGEN'
import json
from pathlib import Path
config = {"services": {
    f"service-{i}": {"enabled": True, "retries": 3,
                      "description": "configuration notes " * 64}
    for i in range(500)
}}
Path("/tmp/harnx-3122-large-config.json").write_text(json.dumps(config, indent=2) + "\n")
PYGEN
cargo run -p harnx-fs-tools --example outline_eval -- --max-depth 3 \
  /tmp/harnx-3122-large-config.json /services/service-250 \
  crates/harnx-openapi-tools/tests/fixtures/oas3.json /components/schemas
cargo run -p harnx-fs-tools --example outline_eval -- --max-depth 4 \
  .github/workflows/ci.yaml /0/jobs/changes
```

### Model directory and glob listings

Model `ls` and `find` responses fit within 131,072 bytes of compact serialized
`CallToolResult`, including audience annotations, summaries and final negotiated
execution-context metadata. Fitting responses keep their existing content.
Oversized responses keep the longest whole prefix of count-selected display
rows; they never cut a filename or pack later small rows around a large one.
A shorter summary can preserve all rows when only the original summary was too
large. Notices distinguish count-selected rows withheld for response size from
unscanned or uncollected matches whose total is unknown. A zero-row byte cut is
an explicit notice, not an empty-directory or no-matches result.

Shared MCP, native NATS, bespoke `FsServer` and direct model helpers use the same
row policy. Dispatch measures after capability filtering and real provenance
attestation. If required metadata plus the minimum truthful notice cannot fit,
delivery fails outside the normal result (`ErrorData` on MCP, recoverable
`ToolReply.result` error on NATS); it never removes valid provenance or returns
an oversized success. This exceptional failure does not change other tools'
strict-budget errors or script contracts.

Native `find` progress keeps the initial search-root location live, but publishes
discovered paths only from the delivered prefix. Its recorded final progress,
result and attestation timestamp survive cache hits and journal replay unchanged.
Discovery still uses the existing line-based parser: filenames containing a
newline, or starting with `[`, remain ambiguous. Byte fitting uses collected row
boundaries, not that parser; this change does not redefine filename display or
progress parsing.

### Ranked content search

Use `fs_grep` with `mode: "ranked"` to explore code, docs, and tests when
you have search terms but don't yet know the identifiers or paths. Omitting
`mode`, passing `null`, or choosing `"regex"` uses regular-expression search.

```text
fs_grep(mode="ranked", pattern="folder move cycle", max_results=5)
fs_grep(mode="ranked", pattern="broker reconnect", path="docs", include="*.md")
```

Ranked search reads the current filesystem. Pass a nonempty `pattern` of at
most 1 KiB containing up to 12 distinct whitespace-separated terms. Terms match
literal substrings, so `folder move cycle` can find `assertNoFolderMoveCycles`.
`ignore_case` defaults to `true` and uses ASCII case folding for ASCII queries
and Unicode lowercase for other queries. Pass `ignore_case: false` to require
the same case. `path` scopes the search to a directory or a single file, and
`include` filters directory searches by basename glob.

Ranked search favors files covering more terms and selects one representative
matching line per file. It defaults to five files and mixes results from code,
docs, and tests when available. `max_results` is capped at 100 files. When
`path` names a file, ranked search returns its best matching line. Use regex
mode to find multiple occurrences. `context_lines` adds nearby source, up to
20 lines per side. Model results show the group and, when available, an
enclosing symbol or heading alongside the real `path:line:text` rows.

The response is capped at 128 KiB and reports when matches or context were
omitted. If the scan reaches its entry, byte, or time budget, the tool returns
an error. Narrow `path` or `include` to search a smaller set of files.

### Output in `bash` scripts

This applies when the `bash` tool calls `harnx-fs-tools` natively, behind `harnx-mcp-bridge` with `--mcp-stdio`, or through the k8s sandbox gateway. A server built before the request travelled over MCP answers in the direct-call style, and the command then prints that text.

When a `bash` script calls these tools, they behave like the shell commands of the same name. Data goes to stdout, notes go to stderr as `fs_<tool>: <note>`, and the exit status says whether anything was found.

- `fs_read` prints the selected lines as they are in the file, with no line-number prefix unless you pass `--line-numbers`, and adds no final newline to a file that has none, so `fs_read --path f > copy` matches `f` byte for byte when `f` is valid UTF-8 text and no limit cuts the output. Invalid UTF-8 bytes are printed as U+FFFD, and a binary file is refused. A line cap or byte cap truncates the output and prints a note on stderr naming the `offset` to continue from, and a single line longer than the byte cap is cut with a note.
- `fs_ls` prints one entry name per line. `fs_find` prints one path per line, and `fs_grep` prints `path:line:text` rows; their paths start with the `--path` you gave, so they can be passed straight to `fs_read --path`. `fs_grep --path` accepts a file as well as a directory; for a file the printed path is the argument itself.
- `fs_write`, `fs_edit`, `fs_insert`, `fs_re_replace` and `fs_write_attachment` print their confirmation line on stdout and report the change on stderr, after any notes. `--diff` chooses how much, for the first four; `write_attachment` takes no `diff` and always reports a summary in a script (through the k8s sandbox it is served by the sandbox's `write_bytes`, which answers in model style, so the script prints the confirmation and the full diff on stdout there):
  - `none` takes no snapshot and prints nothing, so there is nothing to roll back to.
  - `summary` (the default in a script) prints one line: git's `--shortstat` text, then `git -C <repo> diff <before> <after>` with 12-digit snapshot ids, the command that shows the change.
  - `files` adds git's `--stat` line for the changed file.
  - `full` prints the whole diff (with a `commit <sha>` header).
  A file outside a git repository has no snapshot, so it reports nothing at any level. A direct call defaults to `summary` and appends the report as a second content block. Request `diff: "full"` to see the diff body. With `-o json` the confirmation is the `message` field and the report is `diff`. The two ids on a summary line are the snapshots before and after the change. To undo the change, add `--binary` to the line's command and pipe it into `git -C <repo> apply -R`: `git -C <repo> diff --binary <before> <after> | git -C <repo> apply -R`. That touches only the files the change touched and leaves the branch alone. `fs_rollback_file --commit-id` accepts an id of 7 or more hex digits and restores the paths that snapshot records into the working tree, leaving other files, the staged index and the branch alone; a snapshot with an empty tree records no paths and restores nothing.
- `fs_grep` exits 1 when nothing matched. Scripts run with `set -e`, so a bare no-match `fs_grep` ends the script: use it in `if` or `||`, or add `|| true`. It exits 2, with the reason on stderr, when the path it was given can't be read, is not a regular file or directory, is over the search size limit or is a binary file; unreadable, oversized or binary files found inside a searched directory are skipped without a report.
- `fs_find` and `fs_grep` limit the returned results to `max_results`, and `fs_ls` limits the listing to 500 entries. All three cap output at 128 KiB and report omitted results on stderr.

```bash
fs_find --pattern '*.rs' --path src | while read -r p; do fs_read --path "$p" | grep -n TODO | head -3; done
if fs_grep --pattern TODO --path src >/dev/null; then echo found; fi
```

With `-o json`, `fs_read` gives `text`, `notes`, `path`, `total_lines`, `start_line` and `end_line`. `fs_ls` gives `entries` and `notes`, and `fs_find` gives `paths` and `notes`. `fs_grep` gives `matches`, `notes` and `exit_code`. Each match row has `path`, `line` and `text`. Surrounding rows carry `context: true`.

`fs_grep --mode ranked --pattern 'folder move cycle'` prints the same
`path:line:text` rows on stdout, with selection and truncation notes on
stderr. `-o json` also includes `group` on ranked hits (`code`, `docs`, or
`tests`) and `symbol` when an enclosing symbol or heading is available. Both
modes exit 0 if they find a match, even with `--max-results 0`.

`fs_read --view outline` prints outline rows to stdout and metadata/continuation
notes to stderr. `-o json` adds `entries`, `language`, `snapshot`,
`parse_complete`, `complete`, `total_entries`, `omitted_entries`, `next_offset`
and `cache_hit`. `fs_read --select 'Guide > Setup'` prints selected source;
JSON adds `selected_id`, `complete` and `next_byte_offset` to ordinary read
fields. The same result mapping applies through the MCP bridge and sandbox
gateway. `help fs_read` lists the concise parameters and result fields.

### Storing a file as an attachment

`create_attachment(path, mime_type?)` stores a regular file of up to 100 MiB from
under a readable path. The session comes from the caller's identity, never from an
argument. The reply holds the `cid:` URL but none of the file's bytes, and scripts
get `message`, `url`, `mime_type` and `size`.

An explicit `mime_type` wins, except that a text type is refused for a file that
isn't UTF-8. Otherwise the extension suggests the type, and the bytes can correct it:

| Extension suggests | Bytes are UTF-8 | Bytes aren't UTF-8 |
| --- | --- | --- |
| a text type | that type | `application/octet-stream` |
| a binary type | `text/plain` | that type |
| nothing | `text/plain` | `application/octet-stream` |

This keeps a TypeScript `.ts` file from being stored as video, but it also stores
an all-ASCII binary with a binary extension, such as a text-only PDF, as
`text/plain`. Pass `mime_type` for those.

The tool needs the caller's session identity and a NATS connection, which it has when
the server runs as a native toolset server. In the MCP modes it's listed but returns an
error that starts "create_attachment needs the caller's session identity". With
`--sandbox-transport` it isn't offered. The Kubernetes sandbox gateway offers it
instead and reads the file through `read_bytes` ([see below](#sandbox-byte-transport)).

[Attaching command output](../../docs/agents/tools.md#attaching-command-output) has a
recipe for saving a command's output where this server can read it.
[Deployment](../../docs/deployment/tools.md#filesystem-and-shell-tools-use-sandbox-gateway)
lists the NATS permissions the tool needs.

### Attachment resolution

`write_attachment` requires an attachment resolver to fetch `cid:media:` and `cid:plan:` URLs:

- **NATS toolset mode**: When `harnx-fs-tools` runs as a native toolset server over NATS, a resolver is automatically configured from the hosting NATS JetStream connection.
- **MCP stdio and HTTP modes**: MCP modes run without NATS by default and have no resolver configured. Calling `write_attachment` in these modes returns a recoverable error: `"Attachment resolution unavailable: no resolver configured for this filesystem server."`
- **Sandbox pods**: In sandbox pods, the filesystem server runs in MCP HTTP mode without NATS access. The central gateway resolves the attachment over its own NATS connection and transfers the bytes to the pod via the private `write_bytes` tool (see below).

## Sandbox byte transport

Enable `--sandbox-transport` (or `HARNX_FS_SANDBOX_TRANSPORT=1`) only on the
filesystem server inside a sandbox pod, together with `--mcp-http`. Startup
rejects it in every other mode, including native NATS hosting and `--mcp-stdio`,
whether enabled by flag or environment variable. It adds two private tools that
only the gateway calls.

`write_bytes(path, data_base64)` writes an attachment the gateway has resolved.
Both arguments are required strings.
`data_base64` uses standard padded base64; the decoded file must be at most
100 MiB. Invalid or oversized input returns a recoverable error before
modifying the destination. Existing allowlist and history rules still apply.

`read_bytes(path)` returns a regular file of up to 100 MiB for the gateway to
store. The reply's `content` is empty and `structuredContent` is
`{"data_base64": "..."}`. It follows the same path rules as `create_attachment`,
and an error is an ordinary `isError` result. A 100 MiB read adds about 270 MiB to
the server's peak memory, and each concurrent read adds its own.

This mode raises only this server's MCP HTTP request body limit to 140,858,712
bytes ≈ 134.3 MiB (base64 of 100 MiB plus 1 MiB for the envelope). Other modes keep RMCP's
default limit. Both tools are absent from default tool lists and the public
builtin schemas. RMCP traces whole messages, so this mode leaves `rmcp` records out
of the log and the OTLP export at every level. Pods don't need NATS credentials or a NATS connection.

### Automatic overflow retrieval measurement

`cargo nextest run -p harnx-fs-tools -E 'test(/overflow::evaluation/)' --success-output immediate`
compares synthetic files with a target hidden in the middle, using a 4096-byte
initial budget. Both paths use two calls: automatic discovery plus selection,
or ordinary head/tail followed by expanding content enough to expose the target.
Counts include serialized model result envelopes and retrieval notices.

| Input | Original bytes | Outline + selected source | Head/tail + expanded content |
| --- | ---: | ---: | ---: |
| Minified JSON | 60,051 | about 1,500 | about 64,800 |
| Markdown report | 54,045 | about 1,400 | about 63,200 |

Exact counts vary with temporary path length. These are deterministic tool byte
measurements; they do not measure model accuracy, tokens, or end-to-end latency.
