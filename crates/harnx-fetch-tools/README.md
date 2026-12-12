# harnx-fetch-tools

Native Rust toolset server for fetching HTTP resources. It replaces `mcp-fetch-server` and exposes the same six tool names under toolset name `fetch`:

- `fetch_html`
- `fetch_markdown`
- `fetch_txt`
- `fetch_json`
- `fetch_readable`
- `fetch_youtube_transcript`

## Run

```bash
cargo install --path crates/harnx-fetch-tools
harnx-fetch-tools
```

Pass `--name <NAME>` to override the registered toolset name. `--list-tools [--format text|json]` prints the tools the server publishes and exits without connecting to NATS; see [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools). MCP HTTP mode listens on port 3006 by default:

```bash
harnx-fetch-tools --mcp-http --host 127.0.0.1 --port 3006
```

Private, loopback, link-local, multicast, and other special-purpose IP addresses are blocked by default. Protection applies to URL literals, all DNS answers, and every redirect. Environment proxies are disabled while protection is active. Use `--allow-private-ip` only in a trusted network; it also permits each tool's `proxy` argument.

## Image responses

Use any of the five page fetchers to fetch PNG, JPEG, GIF (including animated GIF), or WebP images up to 5 MiB. They return an MCP image block and a text summary with the final URL, detected format, and byte count. Text truncation parameters do not apply to images. `fetch_youtube_transcript` returns text only.

For `image/*` responses, the file signature determines the format. An unsupported signature returns an error (including for SVG and AVIF). A response without a `Content-Type`, or with `application/octet-stream`, is also checked for a supported image signature. Other content types keep their usual text handling.

## Output in `bash` scripts

In a `bash` tool script, all six fetch tools print the page text on stdout, so `fetch_markdown --url "$u" | grep -n TODO` works as it would with `curl`. Direct model calls use the presentation rules below; script output is unchanged.

- Notes go to stderr as `<tool>: <note>`: how many characters remain after the printed text and the `start_index` that continues exactly where it stopped (counted after the byte cap, so it follows what the script received, whether `max_length` or the byte cap cut it), the byte cap that cut the text (`max_output_bytes`, default 131072, whole lines from the start), and for `fetch_json` a warning that a cut preview is not valid JSON. `head_lines` and `tail_lines` are ignored in a script, with a note saying so (`fetch_markdown: tail_lines is ignored in a script; pipe to tail`).
- A non-2xx status, a blocked address and the other failures are errors: nothing on stdout, the message on stderr, exit 1.
- A fetched image becomes a line `[attachment: <cid> (<mime>, <size>)] path=/attachments/<cid>`, and the bytes are readable at that path. If that line reaches the script's stdout and the script exits 0, the model is shown the image; redirect or capture the output to keep it out (see [Showing images to the model](../harnx-script/README.md#showing-images-to-the-model)).
- `-o json` prints `text`, `notes`, `url`, `final_url` and `content_type`.

## Parameters

Every tool accepts `url`, `headers`, `proxy`, `max_length`, `start_index`, `head_lines`, `tail_lines`, and `max_output_bytes`. `fetch_youtube_transcript` also accepts `lang` (default `en`).

`headers` is a list of `{name, value}` string entries (both required, no other keys), which lets OpenAI strict mode send the tools strict:

```json
{"url": "https://example.com/api", "headers": [{"name": "Accept", "value": "application/json"}, {"name": "X-Api-Key", "value": "secret"}]}
```

Names are unique ignoring case; a repeated name, an invalid header name or an invalid value is a recoverable tool error. Omitting `headers`, `null` and `[]` all send no extra headers. The older `{"Accept": "application/json"}` map is still accepted on input but is not in the published schema.

When a call passes any of `max_length`, `start_index`, `head_lines`, `tail_lines` or `max_output_bytes` (including explicit defaults such as `start_index: 0`), it selects an excerpt before the output policy bounds the complete response. `max_length` (default 131072 characters) and `start_index` count source characters and run first. Display sanitization then removes replacement characters and controls other than newline, carriage return and tab. Smart truncation keeps 250 head lines and 750 tail lines by default within a 131072-byte excerpt budget, with per-line clipping off. Set `max_length` to `0` to disable the character limit, not the line/byte limits. A caller `max_output_bytes: 0` normalizes to `1`; tiny limits may leave no useful excerpt.

`max_output_bytes` bounds the excerpt under these legacy selection rules, not the complete serialized response. The operator's `--max-result-bytes` independently bounds the response including JSON escaping, notices and recovery links. Notice text never counts as source characters. Responses are capped at 10 MiB before transformation and requests have a 30-second deadline.

## Oversized results

An unwindowed direct call gets the whole transformed text (complete pretty-printed JSON for `fetch_json`) when it fits the output policy, 131072 serialized bytes by default. Fitting uncut calls don't access attachment storage. Oversized results get a bounded preview and still succeed.

A windowed call that omits source content gets the selected excerpt plus an explicit selection notice, even when that excerpt fits. Selection alone does not mean the result exceeded the operator's byte cap. When necessary, the presenter further bounds the selected excerpt and notices together. For JSON, a selected preview need not be valid JSON.

With a trusted invoking session and working NATS storage, omitted content is retained as the **complete transformed source**, before sanitization or selection: JSON is pretty-printed JSON, not raw HTTP bytes. The notice gives its `cid:media:` URL. Read the original with `attachment_read` (`view=outline`, `select=/items/12`, `grep`, line ranges or `byte_offset`/`byte_limit`). A derived window uses plain head/tail presentation, never structural IDs or attachment byte offsets computed from that window. Any omission ranges in it are explicitly excerpt-local; the attachment link separately names the full source.

Over MCP stdio/HTTP, without a trusted session, with retention disabled, or on storage failure, the bounded successful result says the original was not retained. A `start_index` continuation is included only when the entire contiguous source selection was delivered and trailing content remains. It uses the original character endpoint even when sanitization removed characters. Line/byte or policy fitting can destroy that boundary; those results describe omissions without inventing a continuation. EOF and out-of-range starts do not claim trailing content.

`--result-shape raw` leaves fitting uncut text unchanged, but returns only notices/recovery when selection or overflow omits content. If even a recovery notice/link cannot fit the policy cap, a fixed notice says whether the original was retained and that its reference could not fit; it does not promise a link. Image and `bash` script results are unchanged.

| Flag | Meaning |
|---|---|
| `--max-result-bytes <BYTES>` | Serialized result cap, at least `1024` (default `131072`). Keep it under the broker's `max_payload` |
| `--result-shape <SHAPE>` | `auto` (default), `json`, `ndjson`, `markdown`, `text` or `raw` |
| `--no-retain-result` | Don't store the full text as an attachment |
| `--no-result-outline` | Head/tail previews instead of structural outlines |
| `--tool-result-policy <GLOB=KEY:VALUE,...>` | Per-tool override; the glob matches tool names such as `fetch_json`. Keys `max_bytes`, `shape`, `retain`, `outline`. Repeatable; the first match wins |

```sh
harnx-fetch-tools --max-result-bytes 65536 \
  --tool-result-policy 'fetch_json=shape:json' \
  --tool-result-policy 'fetch_html=retain:false'
```

Outlines index up to 10,000 entries. Larger JSON, NDJSON and mixed text (for example a 2 MB array of 24,000 small records) still get an outline: container rows keep their full counts and sizes (`"items": array[24000] 3.2 MiB` for the pretty-printed original), and only the first members get rows of their own. Every JSON Pointer still selects from the retained original, including records and fields with no row, such as `/items/23456/name`. YAML past the budget selects only indexed entries.
