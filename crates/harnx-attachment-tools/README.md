# harnx-attachment-tools

`harnx-attachment-tools` is a native toolset server for reading and storing NATS-backed media and plan documents using canonical `cid:` URLs.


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

Explicit ranges, grep, head/tail controls, byte paging and structural selections
disable automatic discovery; combining them with `on_overflow: outline` is an
argument error. `max_output_bytes` alone still permits automatic discovery.
Scripts keep their existing text/JSON output contracts. Outlines use whole rows,
a shallow first page and the full serialized response budget, including notices
and retrieval instructions. Unsupported, malformed or larger-than-4-MiB sources
fall back. If even one row cannot fit, no outline is generated.

## Run

```yaml
command: harnx-attachment-tools
description: NATS-backed attachment and media management
```

By default, the server runs in native NATS toolset mode and connects using standard `HARNX_NATS_*` environment variables or CLI options.

## CLI options

| Option | Description |
| :--- | :--- |
| `--nats-url <URL>` | NATS server URL (default: `$HARNX_NATS_URL` or `nats://127.0.0.1:4222`). |
| `--mcp-http [--mcp-http-listener <ADDR>]` | Serve MCP over Streamable HTTP at `/mcp`. |
| `--mcp-stdio` | Run in stdio MCP backward-compatibility mode. |
| `--list-tools [--format text\|json]` | Print the tools this server publishes and exit without connecting to NATS. See [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools). |
| `--name <NAME>` | Override the registered toolset name (default: `attachments`). |
| `--enable-tool <GLOB>` | Only publish tools matching the given glob pattern. |
| `--metrics-addr <ADDR>` | Serve Prometheus metrics at `http://ADDR/metrics`. |
| `--healthz-addr <ADDR>` | Serve readiness checks at `http://ADDR/healthz`. |
| `--help`, `-h` | Show help message. |

## Tools

### `attachment_read`

Reads an attachment or plan by its canonical `cid:` URL (`cid:media:` or `cid:plan:`).

- Image media returns image content blocks.
- Text media and plan documents return formatted text with line numbers and pagination.
- Non-displayable binary content returns an error directing users to dump to file or open in an external viewer.

Two paging modes are available:

**Line-based paging (default):**
- `url` (string, required): The canonical `cid:` URL to read.
- `offset` (integer, optional): Line number to start reading from (1-indexed).
- `limit` (integer, optional): Maximum number of lines to return from offset.
- `head_lines` (integer, optional): Return only the first N lines.
- `tail_lines` (integer, optional): Return only the last N lines.
- `max_output_bytes` (integer, optional): Maximum output size in bytes.
- `grep` (string, optional): Regex pattern to filter lines before truncation.

**Byte-based paging:**
- `url` (string, required): The canonical `cid:` URL to read.
- `byte_offset` (integer, optional): Zero-based byte position to start reading; defaults to 0 when only `byte_limit` is supplied. Must be a UTF-8 character boundary.
- `byte_limit` (integer, optional): Positive page size; defaults to 131,072 bytes (128 KiB) when only `byte_offset` is supplied.

Use byte paging for minified JSON or long single lines retained from oversized tool
results. For example, call `attachment_read` with the retained `url`,
`byte_offset: 0` and `byte_limit: 8192`. Follow `next_byte_offset` in the returned
text until absent. Pages are contiguous UTF-8 slices without line numbers. If a
page limit is too small for one character, the complete character is returned
(at most 4 bytes), so paging always advances.

Byte selectors cannot be combined with line/grep selectors. `max_output_bytes`
is normally a line-mode option, not a byte-page limit. With `on_overflow: error`,
it also checks byte-page text; specify `byte_limit` explicitly when selecting a
partial page (an implicit default page must not hide remaining bytes). A user-audience text block reports
bytes read, start/end offsets and total size, plus `next_byte_offset` when more
content remains or `end_of_content: true` at the end. These page-body limits
aren't serialized JSON result limits; formatting and escaping add overhead.

MIME types with parameters (e.g., `text/plain; charset=utf-8`) are normalized for dispatch while preserving the original MIME type in the resource link.

**Memory consideration:** Whole objects are downloaded into memory before paging
is applied. Byte paging bounds the returned text, not download or peak memory
usage. Stored text above 5 MiB can be read; the 5 MiB limit applies to
`attachment_create`, not reads.

### Structural outlines and selected source

For supported text, discover its structure before fetching a section or block:

```json
{"url":"cid:media:agent/abcDEF/<hash>","view":"outline"}
{"url":"cid:media:agent/abcDEF/<hash>","select":"/services/api"}
{"url":"cid:media:agent/abcDEF/<hash>","view":"outline","language":"rust"}
{"url":"cid:media:agent/abcDEF/<hash>","select":"Server::start","language":"rust"}
```

The same parser and navigation engine as [filesystem structural reads](../harnx-fs-tools/README.md)
supports Markdown, Rust, TypeScript, TSX, Python, JSON, YAML, NDJSON
(`application/x-ndjson`) and mixed prose with line-start JSON. MIME parameters
and case are normalized. Markdown/JSON/YAML/NDJSON and common source MIME types
identify the grammar; for `text/plain` the content is detected with the same
resolver overflow previews use (see [format resolution](../harnx-structure/README.md#format-resolution)),
or pass `language`. CID storage currently has no filename
metadata, so filename-based detection is unavailable. The hint overrides text MIME
detection and must be repeated for selection and continuation. Images and binary
MIME types cannot be structurally read, even with a hint. Ordinary image/binary
read behavior is unchanged. Rendered plans, tasks and notes use their resolved
Markdown; each request re-renders mutable documents before checking IDs.

- `view: "outline"` returns IDs, qualified paths, kinds, signatures, and absolute
  line/byte ranges. Markdown entries include heading subtrees and fenced code
  blocks (`code[1]`, `code[2]`, …), with parsed `json`, `yaml`/`yml`, and
  `ndjson`/`jsonl` fence children addressable as `<fence path>#<JSON Pointer>`
  (for example `Report > code[1]#/items/0`). JSON and YAML containers show counts
  and sizes (`"items": array[1000] 56.1 KiB`, `"meta": object{2} 20 B`). NDJSON
  uses a `stream` root (`NDJSON records[N] <size>`) with `/N` records, and
  `mixed` lists `/N` segments in source order (`text` for prose runs and data
  kinds for line-start JSON values). `offset`/`limit` page rows (1-based);
  `max_depth` hides deeper entries. Follow `next_offset` with the same depth and
  language. An outline is syntactic, not a summary.
- `select` accepts an outline ID or the existing section/symbol path syntax.
  JSON uses exact JSON Pointers (`/a~1b` for key `a/b`, `~0` for `~`); YAML
  always prefixes a document index (`/0/services/api`). Ambiguous paths return
  candidates; use an ID to distinguish them. Selection returns original source
  without line numbers, preserving formatting, comments and YAML anchors.
- With `select`, `offset`/`limit` are lines relative to the selected source.
  A cut page provides `next_byte_offset`: repeat `select` (prefer `selected_id`)
  and `language`, and pass that value as `byte_offset`, omitting `offset`.
  **This byte offset is relative to the selected block.** Without `select`,
  ordinary byte paging continues to use absolute attachment offsets.
- Structural reads reject `grep`, `head_lines`, `tail_lines`, and `byte_limit`;
  use `max_output_bytes` instead. Selection also rejects `view: "outline"`
  and `max_depth`. Offsets/limits/depth/byte budgets must be positive, except
  `byte_offset` starts at zero. An invalid UTF-8 boundary is an error.
- Input is bounded to 4 MiB UTF-8 without NUL bytes, checked during blob
  resolution. Parsing retains the two-second and 10,000-entry budgets (code and
  Markdown also stop at 200,000 syntax nodes). Past the entry budget, data
  outlines stay complete with fewer rows, keeping real container counts and
  sizes; JSON, NDJSON and mixed text still select any JSON Pointer (for example
  `/4799/name` in a 4,800-record array) from the source bytes, whereas YAML past
  10,000 entries only selects indexed rows. Incomplete syntax, inputs over 4 MiB,
  or parses taking more than two seconds yield an explicitly partial outline (and
  disable selection), or fall back to head/tail under `on_overflow: auto` (or
  the fallback notice under `on_overflow: outline`). Mid-line JSON after prose
  (such as `Result: {...}`) and unfenced JSON inside a Markdown document are not
  segmented. Unsupported formats need ordinary content reads.
  Output is capped at 120 KiB before envelope overhead. Outlines account for
  encoded row/entry bytes in script mode; selected source is capped as text.
  MCP bridge serialized-result limits still apply; reduce the byte budget if needed.
- IDs bind to actual resolved bytes, grammar and extraction version. A changed
  rendered plan rejects old IDs. The bounded in-process index cache holds no
  content or access decisions: every call resolves the CID again, so a cache
  hit cannot return a deleted or inaccessible attachment.

Scripts get clean `text` on stdout and `notes` on stderr. Structured outline
results add `language`, `snapshot`, `parse_complete`, `complete`, `entries`,
`total_entries`, `omitted_entries`, `next_offset`, and `cache_hit`. Selected
results add `total_lines`, `start_line`, `end_line`, `selected_id`, `complete`,
and `next_byte_offset`. Both include `url` and `content_type`. Direct model
and MCP calls without the structured-result capability get assistant text and
a separate user summary, matching ordinary attachment reads.

### `attachment_create`

Creates a text or binary attachment in NATS Object Storage owned by the caller's session.
To attach a file on disk, use `create_attachment` in
[harnx-fs-tools](../harnx-fs-tools/README.md#storing-a-file-as-an-attachment), which takes a path.

- Returns the canonical `cid:media:<agent>/<session-id>/<hash>` URL for the stored attachment.
- Default `utf-8` encoding accepts only text MIME types (`text/*`, any type ending in `+json` or `+xml`, and the `application/` types listed in `harnx_core::text_mime`, such as JSON, YAML, XML, JavaScript and TypeScript). `attachment_read` displays the same types.
- `base64` encoding accepts strict standard base64 and any MIME type. Stored bytes are decoded before hashing. Text MIME types still require UTF-8 decoded content because `attachment_read` decodes text as UTF-8, regardless of charset parameters. To retain non-UTF-8 bytes unchanged, use a binary MIME type such as `application/octet-stream` (not displayable by `attachment_read`).
- The handler limits decoded payloads to 5 MiB. Oversized encoded input is rejected before decoding; the decoded-size check still handles the final base64 quantum.
- The complete JSON tool request must also fit NATS `max_payload` (default 1 MiB). Base64 occupies `4 * ceil(decoded_bytes / 3)` bytes, so the default broker permits less than 768 KiB of binary content after request/header overhead; script mode also reserves 1 KiB for the envelope. Exact capacity depends on the serialized request. Requests are not chunked. A 5 MiB binary attachment needs 6,990,508 base64 bytes plus overhead, so requires a higher broker limit (for example, 8 MiB).
- Requires caller session identity; returns an error when invoked without session context. Session identity is supplied by the runtime, not a tool argument.

Parameters:
- `content` (string, required): Text or base64-encoded bytes to store.
- `mime_type` (string, required): MIME type of the decoded content.
- `encoding` (string, optional): `utf-8` (default) or `base64`.

When this tool is in an agent's `bash_tools`, its generated `bash` description includes:

```bash
attachments_attachment_create --mime-type image/png --encoding base64 --content "$(base64 -w0 /tmp/x.png)"
```

`/tmp/x.png` must already exist in the script VFS. The command uses the agent-visible tool name; custom server names or cross-package tools can have different prefixes.

## Output in bash scripts

When an agent selects this toolset's tools in `bash_tools`, the inner calls ask
for structured results and the commands behave like file tools:

- `attachments_attachment_read` prints the selected text on stdout byte for
  byte, without truncation markers or paging notices. What was cut off is a
  note on stderr, and `-o json` (or Python's `tools.attachments_attachment_read(...)`)
  returns the fields:
  - Byte mode: `text`, `notes`, `url`, `content_type`, `byte_offset`,
    `next_byte_offset` (the offset to pass next; `null` at the end),
    `end_of_content`, `total_bytes`. The stderr note names the next
    `byte_offset` while content remains.
  - Line mode: `text`, `notes`, `url`, `content_type`. The byte cap keeps
    whole lines from the start and the note names the `offset` that
    continues; `head_lines`/`tail_lines` are honored as explicit caps and
    drop the middle with an "N lines left out" note instead of the model
    mode's silent 250/750-line window. `grep` matches the line without its
    LF/CRLF terminator and reports how many lines it left out; an invalid
    pattern leaves the text unfiltered with a stderr note saying so. A
    cap-cut note without `Use offset=` means the byte cap stopped inside a
    two-sided head/tail cut, whose kept blocks are disjoint, so no single
    continuation line exists — not that the content ended. Grep and
    window-omission notes never carry a cursor. `limit` truncates without
    a note, since the caller chose it.
  - A single line longer than `max_output_bytes` is cut at a character
    boundary, and the note names the `offset` that skips past it.
- Images still return image blocks (the script layer externalizes them to
  `/attachments/<cid>`), and non-displayable binary content is still a tool
  error that exits 1.
- `attachments_attachment_create` prints its confirmation line
  (`Created attachment: <cid>`, newline-terminated) on stdout; `-o json` and
  Python return `message`, `url` and `mime_type`, so a script never parses
  the line for the URL.

**MCP bridge limit**: the bridge counts the serialized envelope, not just the
page text, against its `--max-result-bytes` (default 128 KiB). A full default
128 KiB page from `attachment_read` is therefore over the limit (#2984): the
bridge returns a bounded preview that names a retained original (or says it was
not retained) instead of the page. Scripts behind a bridge that want clean
pages pass a smaller `--byte-limit` or `--max-output-bytes`, or the operator
raises the bridge's limit. Direct NATS tool servers have no such cap.

## NATS Object Store usage

Attachments are stored in the `harnx_attachments` JetStream Object Store bucket under keys named:

```text
media/<owner>/<hash>
```

- `<owner>` is `session_key(agent, sid)` (64-character lowercase hex digest of the owning session identity).
- `<hash>` is a 64-character lowercase SHA-256 digest. `attachment_create` hashes
  the decoded content bytes; bridge offloads and worker media caches hash the complete
  MIME-bearing data URI. Treat returned CIDs as opaque references rather than
  deriving them from downloaded bytes.

Writes through this server touch the owning session's activity timestamp (`SessionActivity.last_activity_at`), debounced to at most once per hour, which resets the session retention clock. Reads don't, so media whose session is only read expires with it.
