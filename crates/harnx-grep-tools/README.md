# harnx-grep-tools

Native Rust toolset server exposing a single `grep_query` tool that searches GitHub code via the grep.app API.

This replaces the external `grep-mcp` (uvx) package for GitHub issue #1268, providing a 1:1 behavior port of [galprz/grep-mcp](https://github.com/galprz/grep-mcp). Used by Pytheas, Sisyphus, and Zosimus to find real-world usage examples of APIs and patterns in public repos.

## Install

From the repo root:

```bash
cargo install --path crates/harnx-grep-tools
```

The resulting binary is `harnx-grep-tools`, which runs in native toolset mode by default. No external runtime (Python, uvx) needed.

Pass `--name <NAME>` to override the registered toolset name. For Streamable HTTP MCP mode, pass `--mcp-http`. `--host` defaults to `0.0.0.0`; `--port` defaults to `3004` and serves MCP at `/mcp`. `--list-tools [--format text|json]` prints the tools the server publishes and exits without connecting to NATS; see [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools).

## Tool

### `grep_query`

Search GitHub code via grep.app.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `query` | Yes | Search query string. Max 1000 characters. |
| `language` | No | Filter by programming language. Max 50 characters. |
| `repo` | No | Filter by repository in `owner/repo` format. Must contain exactly one `/`. Max 100 characters. |
| `path` | No | Filter by file path. Max 200 characters. |

## Native configuration

Run the server directly from a `tool_servers/grep.yaml` configuration:

```yaml
command: harnx-grep-tools
args: []
```

Expected output shape (formatted as 2-space-indented JSON):

```json
{
  "query": "FastAPI",
  "summary": {
    "total_results": 12345,
    "results_shown": 10,
    "repositories_found": 42,
    "top_languages": [
      { "language": "Python", "count": 500 }
    ],
    "top_repositories": [
      { "repository": "owner/repo", "count": 100 }
    ]
  },
  "results_by_repository": [
    {
      "repository": "owner/repo",
      "matches_count": 5,
      "files": [
        {
          "file_path": "src/main.py",
          "branch": "main",
          "total_matches": 3,
          "line_numbers": [10, 25, 42],
          "language": "python",
          "code_snippet": "..."
        }
      ]
    }
  ]
}
```

**Note:** grep.app is currently behind a Vercel bot-challenge that returns HTTP 429 to some automated/datacenter clients. Depending on your network environment, a live query may return:

```text
❌ Error: Rate limit exceeded. Please wait before making another request.
```

This is expected behavior — the server correctly surfaces the rate limit. The tool behavior is correct; it's grep.app rate-limiting requests from certain environments.

## Output in `bash` scripts

Inside the `bash` tool, a script's inner call asks for the structured result,
and `grep_query` returns the whole report as one JSON document in
`structuredContent`: the default call, `-o text` and `-o json` all print it as
one compact JSON line, so it pipes into `jq`. A direct model call keeps the
2-space pretty-printed text above, byte for byte. Python calls such as
`tools.grep_grep_query(query="FastAPI")` return the document as a dict (the
runtime prefixes the `grep` server name onto the raw `grep_query` tool).
Errors keep their text form and exit status in every format.

A result is limited to 131072 bytes, measured as compact serialized JSON. The
report keeps at most 10 hits with short snippets, so only unusually long
repository names or paths reach that limit. A larger report comes back as a
successful text result with the start and end of the pretty-printed report and
a notice suggesting a narrower query (`repo`, `path` or `language` filters, or a
more specific pattern). Nothing is stored, so the omitted middle can't be read
back. Reports within the limit are unchanged.

The document has two shapes: hits carry `results_by_repository`, and a
no-results (404) response carries `summary.message` and an empty `results`
array. `harnx:script_output` and `harnx:output_schema` in the tool listing
declare the union of both, so `help grep_grep_query` shows an `OUTPUT` section
and a `FIELDS (-o json)` list covering both.
