# harnx-exa-tools

Native Rust toolset server exposing Exa web search and URL content extraction. It replaces the external TypeScript `exa-mcp-server` process used for GitHub issue #1269.

Only the two tools enabled by default in `exa-mcp-server` are included:

- `web_search_exa`
- `web_fetch_exa`

Harnx prefixes these with toolset name `exa`, producing `exa_web_search_exa` and `exa_web_fetch_exa` for agents.

## Install

From repository root:

```bash
cargo install --path crates/harnx-exa-tools
```

Set an Exa API key before calling either tool:

```bash
export EXA_API_KEY="your-key"
```

Server starts and lists tools without a key. Calls without a key return guidance to set `EXA_API_KEY` in `~/.local/share/harnx/.env`.

## Run

Pass `--name <NAME>` to override the registered toolset name. `--list-tools [--format text|json]` prints the tools the server publishes and exits without connecting to NATS; see [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools). Native toolset mode is default:

```bash
harnx-exa-tools
```

Streamable HTTP MCP mode serves `/mcp` on port 3005 by default:

```bash
harnx-exa-tools --mcp-http --host 127.0.0.1 --port 3005
```

Stdio MCP mode:

```bash
harnx-exa-tools --mcp-stdio
```

## Tools

### `web_search_exa`

Search Exa with natural-language query. Add `category:company`, `category:publication`, `category:news`, `category:personal site`, or `category:people` inside query to focus results.

| Parameter | Required | Default | Description |
| --- | --- | --- | --- |
| `query` | Yes | | Natural-language search query. |
| `numResults` | No | `10` | Number of results. |

### `web_fetch_exa`

Extract readable text from one or more URLs.

| Parameter | Required | Default | Description |
| --- | --- | --- | --- |
| `urls` | Yes | | Array of URLs. A single URL or JSON-stringified URL array is also accepted for upstream compatibility. |
| `maxCharacters` | No | `3000` | Maximum extracted characters per URL. Minimum `1`. |

## Result limits and original attachments

Both tools apply the standard output policy to the complete result, including
all documents and JSON escaping. Upstream `numResults` and `maxCharacters` do
not bound the total response. Fitting results stay unchanged. By default,
oversized replies become previews within 131,072 bytes (128 KiB) of compact
serialized JSON, including notices and attachment links.

In native NATS mode, a trusted invoking session and available storage allow
omitted originals to be retained as session attachments. Use `attachment_read`
with the returned `cid:media:` URL to read the complete original text. Previews
use structural outlines where supported, head/tail otherwise. Without session
identity or storage (including MCP stdio/HTTP), with retention disabled, or on
storage failure, bounded successful replies explicitly say `original not
retained`. Upstream errors keep their existing behavior.

Configure the shared flags on the server command:

```bash
harnx-exa-tools --max-result-bytes 65536 \
  --tool-result-policy 'web_fetch_exa=max_bytes:32768,shape:text'
```

- `--max-result-bytes <N>`: serialized result cap, at least 1024; default 131072.
  Keep it below the broker's `max_payload`.
- `--result-shape <auto|json|ndjson|markdown|text|raw>`: preview format (`auto`
  by default); `raw` returns only a notice/link when oversized.
- `--no-retain-result`: don't store originals.
- `--no-result-outline`: use head/tail instead of structural outlines.
- `--tool-result-policy <GLOB=KEY:VALUE,...>`: repeatable overrides for raw tool
  names (`web_search_exa`, `web_fetch_exa`); keys `max_bytes`, `shape`, `retain`,
  `outline`. First matching override wins.

See [output policy configuration](../../docs/configuration/tool-servers.md#bounding-large-results-output-policy-flags).
