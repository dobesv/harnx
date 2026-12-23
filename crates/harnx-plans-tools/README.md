# harnx-plans-tools

`harnx-plans-tools` manages plans, tasks, and notes in NATS JetStream KV. Every plan is addressed by a canonical `cid:plan:` URL owned by the session that created it.

Documents remain human-readable markdown with YAML front matter. They are stored in the `harnx_plans` bucket under these keys:

- `plan/<owner>/<slug>/plan`
- `plan/<owner>/<slug>/tasks/<task-id>`
- `plan/<owner>/<slug>/notes/<note-id>`

## Run

```yaml
command: harnx-plans-tools
description: NATS-backed plan/task/note management
```

The native server reads standard `HARNX_NATS_*` connection variables. `--name <NAME>` overrides the registered toolset name. `--mcp-stdio` and `--mcp-http` use the shared toolset-server transport options. `--list-tools [--format text|json]` prints the tools the server publishes and exits without connecting to NATS; see [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools).

## URL parameters

`add_plan` takes a human name, slugifies it, and returns a URL such as:

```text
cid:plan:pantheon%2Fatlas/armDRA/nats-attachments
```

All other plan parameters require that full URL. Task get/update/delete operations require full task URLs. Note tools accept either a bare note ID or full note URL belonging to the supplied plan; `add_note.id` accepts both forms too:

```text
cid:plan:pantheon%2Fatlas/armDRA/nats-attachments/tasks/storage
cid:plan:pantheon%2Fatlas/armDRA/nats-attachments/notes/design
```

Task dependencies are task URLs. Bare plan names and bare task IDs are rejected. Note IDs use `[a-z0-9-]` and must contain 1–64 characters.

## Plan metadata

`add_plan` and `update_plan` store optional issue metadata in the plan's YAML front matter:

- `github_issue`: numeric GitHub issue number. Pair it with `github_owner_repo` (`owner/repo`) to identify the issue's repository. A repository isn't required by validation, so older records and callers that supply only an issue number still work.
- `external_task_url`: absolute `http://` or `https://` task URL for any issue tracker, including Jira, Linear, and GitHub. URLs must have a host; surrounding whitespace is trimmed. Invalid URLs and other schemes are rejected without fetching the URL.

Both fields can be set or changed on an existing plan, or stored when `update_plan` creates a missing plan owned by the caller. This is metadata only; tools don't sync with trackers or create GitHub issue relationships.

Omitted or `null` fields leave existing values unchanged. `github_issue: 0` and blank `external_task_url` values also count as omitted. `get_plan` and `list_plans` return `github_issue` and `external_task_url`, with `null` when unset.

Arguments appear in tool-call summaries and may be visible in commit bodies. Avoid storing URLs containing credentials or secrets.

Legacy stored `parent_issue` values load as `github_issue` and are written under the new name on the next update. Older callers can still send `parent_issue` as an alias, but it isn't advertised in tool schemas or returned in responses. Send only one of `github_issue` and `parent_issue`; providing both is rejected as a duplicate field. Documents without issue metadata still load unchanged.

## List pagination and scope

`list_plans`, `list_tasks`, and `list_notes` return a JSON object instead of an array:

```json
{"items": [], "next_cursor": null}
```

All three accept `limit` (default 20, clamped to 1..100) and an optional opaque
`cursor`. Pass the previous `next_cursor` as `cursor` with the same scope and
filters until `next_cursor` is null. Results are sorted by storage key, not by
creation time. Cursors are key-based, so deleting an earlier item doesn't shift
later pages. Listings aren't snapshots: concurrent inserts before the cursor
won't appear on subsequent pages.

`list_plans` defaults to the caller's session when session identity is available.
Use `owner` (a 64-character session key) to select another session, or
`all_sessions: true` to list every session. Without caller identity or an explicit
owner, it lists every session. Combining `owner` and `all_sessions: true` is an
error. Listing leaves session activity alone.

`list_tasks` and `list_notes` require a full plan URL and list only that plan's
children. `list_tasks` returns literal first-line body previews, capped at 200
Unicode scalar values. `list_notes` returns the first line of each note's
`summary` under the same cap, with a `null` `body`; a note without a summary gets
a body preview instead. The first LF or CRLF terminates
the preview and isn't included. Leading/trailing whitespace and an empty first
line are preserved; nothing is trimmed and no ellipsis is appended. Use
`get_note` or `get_task` with an item's full URL to read its complete body. Task
status (`filter`, default `open`, or `all` to disable) and `tag` filters apply
**within each key page**. This bounds document reads to `limit`,
but can return short or empty `items` with a non-null `next_cursor`. Keep paging
even after an empty page.

Only page document bodies are fetched, with at most 16 concurrent reads. Plan
counts come from live task/note keys, without reading their bodies. Key listing
still scans bucket-wide **headers only**: current slash-delimited KV keys occupy
one NATS subject token, so NATS's dot-token wildcards can't filter their prefixes.
Server-side prefix filtering requires a key migration or a separate index.
Deleted and purged keys are excluded; concurrent deletions can shorten a page.

## Tools

- Plans: `list_plans`, `add_plan`, `get_plan`, `update_plan`, `delete_plan`
- Tasks: `list_tasks`, `add_task`, `get_task`, `update_task`, `delete_task`
- Notes: `list_notes`, `add_note`, `get_note`, `update_note`, `delete_note`

Direct list calls return one pretty-printed JSON block. The getters return
pretty-printed JSON plus Markdown cross-links (`[title](url)`) and MCP
`ContentBlock::resource_link` entries for the plan index and affected item, with
MIME `text/markdown; charset=utf-8`. Mutation responses return a confirmation, the
document URL and line counts (added and removed), without repeating document content. Add and update responses
include the same resource links as getters. Use the matching getter to re-read a
document. Update confirmations also include the stored document revision.

Inside the `bash` tool, `plans_get_*` print the document as JSON without extra
link blocks, and `plans_list_*` print a page as `{items, next_cursor}` JSON. Both
`-o text` and `-o json` print the same JSON as the default mode. Pipe the result
to `jq`, or use `help plans_list_plans` (or `help` for the corresponding
command) to see the top-level page fields. Plan list items are summaries with
`task_count` and `note_count`, not the body and child IDs returned by
`plans_get_plan`. Python calls such as `tools.plans_list_plans()` return a dict.
Use `next_cursor` as `cursor` to read the next page.

## Read budgets and overflow

All six `get_*` and `list_*` tools accept `max_output_bytes`, `head_lines`,
`tail_lines` and `on_overflow`. Budgets count the **complete compact serialized
response envelope**, including JSON escaping, metadata, links and cursors, after
choosing text or structured presentation. Defaults:

| Tools | Serialized envelope bytes |
| --- | ---: |
| `get_note`, `get_task` | 16,384 |
| `get_plan`, `list_plans`, `list_tasks`, `list_notes` | 131,072 |

`max_output_bytes` must be positive; zero isn't unlimited. A positive override
replaces the presentation default, not native NATS/broker/journal safeguards.
A budget too small even for a minimal preview returns a concise tool error;
error diagnostics can exceed an impossibly small success budget.

Getters apply line controls to `body` only. Counts are nonnegative; an explicit
zero selects no lines on that side. With neither control set, the whole body is
selected. With either set, omitted sides select no lines. Head and tail windows
are concatenated in original order without duplicating overlap. LF-delimited
lines keep their original terminators, including CRLF, and whitespace; no
markers are inserted into selected bodies. Other document fields are unchanged.

Getter overflow modes:

- `auto` (default): return the selected document if it fits; otherwise prefer a
  useful bounded outline, falling back to a head/tail preview.
- `head_tail`: use a head/tail preview on overflow.
- `outline`: prefer an outline with explicit fallback. Conflicts with non-null
  `head_lines` or `tail_lines`, including zero.
- `error`: return the complete selected document or fail with `isError: true`.
  Never substitutes a successful preview, including in scripts.

Scripts resolve all non-error modes to `head_tail`; explicit line selection
also disables automatic outline discovery. Preview generation uses only the
selected in-memory document, never a reload of the unselected body. Preview
outline rows describe the selected body; they aren't attachment navigation IDs.

Structured/script getters return either the existing document object (whose
`body` stays a string, even for JSON bodies) or this distinct overflow object:

```json
{"status":"preview","preview":"bounded outline or head/tail text","recovery":"getter retry with original IDs, sufficient budget and on_overflow=error"}
```

Structured callers receive data in `structuredContent` with an empty `content`
array, not a second full serialization in text. Text callers keep JSON and
resource links for complete reads, or a clearly marked Markdown preview and
recovery. Clients requesting structured results must read `structuredContent`,
not rely on its old duplicate text block.

Lists reject non-null line controls: records aren't text lines. In `auto`,
`head_tail` and `outline`, overflow uses **whole-record prefix pagination**, not
text cuts or outlines. Follow `next_cursor` even when a count-selected page was
originally terminal. No withheld records means the original scan cursor is
preserved, including short or empty filtered task pages. If a record plus its
continuation can't fit, the tool fails with advice to increase the budget or
reduce `limit`; it doesn't return an empty nonadvancing page. In `error`, the
ordinary count/filter-selected page fits intact or fails, never silently shrinks.

For complete machine reads, choose a sufficient explicit budget and `error`.
For example, inside Bash (substitute an existing plan URL and note ID):

```sh
plans_get_note --plan "$PLAN_URL" --note-id "$NOTE_ID" \
  --max-output-bytes 262144 --on-overflow error | jq -r '.body'
```

To read part of a long document, use `attachment_read` with the same `cid:plan:`
URL: `view=outline` lists the sections, `select` returns one by outline ID or
heading, and `grep` filters lines. The getters have no search or section
parameters.

When native transport can't carry the result, increasing a presentation budget
doesn't create unlimited inline retrieval or lossless paging. `attachment_read`
on a plan/item URL offers navigation through rendered Markdown, not the getter's
exact JSON envelope. MCP bridges can independently preview an upstream success;
this complete-or-error guarantee covers the native plans route, not delivery
through a bridge. See [bridge limits](../../docs/development/tool-servers.md#mcp-bridge-result-limits).

**Migration:** task lists now preview bodies, note previews stop at the first
line without ellipses, and note/task getters default to 16 KiB. Full-data
consumers must use getters with explicit budgets plus `error` and reject tagged
previews. Release these controls together with the corresponding Pantheon
full-data consumer migration; older consumers can hit the smaller defaults and
complete-read consumers send flags older plans servers reject. Mutation schemas and compact
write confirmations are unchanged.

Writes use revision compare-and-set and retry conflicts up to five times. Writes touch owner session activity so active plans follow session retention instead of a separate filesystem cleanup policy. Reads don't, so a session whose plans are only read still expires.
