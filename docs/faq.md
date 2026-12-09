# FAQ

## How to log or debug?

Set the `HARNX_LOG_LEVEL` environment variable to `debug`:

```sh
HARNX_LOG_LEVEL=debug harnx
```

Then check `~/.local/state/harnx/harnx.log` (or `$XDG_STATE_HOME/harnx/harnx.log`;
override the whole path with `HARNX_LOG_PATH`). The worker and every tool
server it starts write there too, so one file covers the whole session.

For machine-readable output, set `HARNX_LOG_FORMAT=json` — one JSON object per
line. See [environment variables](environment-variables.md#logging-envs) for the
full set.

## How to enable web search?

There are two ways to enable web search:

### 1. Models with built-in web search

Some models have built-in web search capabilities (e.g., Perplexity, OpenRouter online models). Enable this via a model patch in your config.

### 2. Web search tool use

Use the `web_search` tool to give your LLM web search capabilities through tool use.

## Why does my MCP server say its API key is missing (even though it's in `.env`)?

If an `npx`-based MCP server reports a missing or empty API key even though you set it in `~/.local/share/harnx/.env`, the cause is often the **sandbox**. When `npx`/`node` is wrapped by a [harnx sandbox](sandbox-run.md), the server launches with a scrubbed environment, so the key never reaches it. The bundled Exa server is native and reads `EXA_API_KEY` directly, so this does not apply to the default `exa.yaml` config.

Forward the specific variable through the sandbox from the external server's config:

```yaml
env:
  HARNX_BASH_ENV_PASSTHROUGH: API_KEY
```

Two related gotchas:

- **`env:` values are not `$VAR`-expanded.** `API_KEY: "$API_KEY"` sends the literal string `$API_KEY`, not its value — use `HARNX_BASH_ENV_PASSTHROUGH` (above) to forward the real value instead.
- **The error text tells you which problem you have.** "API key must be provided" means an *empty* value reached the server (stripped, or never set); "Invalid API key" means a *wrong* value reached it (e.g. the un-expanded literal `$API_KEY`).

## Why do sub-agents fail with "missing credentials" only in the web UI (`harnx-serve`)?

If credentials work in the TUI but fail in the web UI, the `harnx-serve` process likely lacks the necessary environment variables or cannot resolve your `.env` file. See the [environment and credential file settings](environment-variables.md) for a detailed fix.

## Why compress sessions?

The Chat API is stateless, so the full conversation history is sent with every request. This means history grows rapidly, causing two problems:

1. **Increased latency and cost.** Larger payloads take longer to process and consume more tokens.
2. **May exceed LLM capacity.** Models have a maximum context window. Long conversations can hit that limit.

Harnx addresses this with automatic session compression. By default, Harnx compresses history at 150,000 tokens, or at 90% of the model's input-token limit when that is lower. The `compress_threshold` setting changes the configured threshold, but it is still capped at 90% of a known model limit. An agent can set its own `compress_threshold` in its front matter, and a session override (`.set compress_threshold`) wins over both.

The summary is the only place what the agent read survives a compression, so the summarizer is given the text of each tool result the model saw, up to 32,000 characters each, rather than the one-line summary a tool writes for the person watching. With only that line, a summary can say a file was read but not what it says, and the agent reads it again after every compression.

Compression normally runs at the end of a turn. During a tool-heavy turn, Harnx also checks the next request size after every completed tool round. It uses the latest response's input and output token counts, including cached input, and estimates only newly added tool results and messages. The default remains 150,000 tokens, so compaction happens earlier than with the former word-based estimate. The context usage shown in session status uses this count too, including after a reload.

When no usable provider count is available, or the selected model changes, Harnx estimates the request from its UTF-8 byte length, including the system prompt, tool definitions, thinking, 1,500 tokens per image, and a 10% margin. If the request size exceeds the threshold, Harnx compresses before sending the next request and continues the same turn. If this best-effort compression fails, Harnx reports the failure and sends the next request with the original history, unless the turn was interrupted or its deadline expired. Submitting a new prompt doesn't trigger this preflight check. Set `compress_threshold` to `0` to disable threshold-based compression.

If a provider rejects a request because it exceeds the context window, Harnx forces compression and retries that request once, even when threshold-based compression is disabled. This also applies to a turn's first request, but only after that request has failed. Newly submitted input stays verbatim and isn't appended again. If the retry fails, the error says compaction was tried. If there's no older content to compress without losing the new prompt, recovery stops with an error instead of summarizing that prompt away.

An agent can also compact itself at a natural break instead of waiting for the threshold. Give it `compact_notice_tokens` and the `harnx_agent_session_compact` and `harnx_agent_session_history_read` tools: the runtime then reminds it as the context grows, and the agent calls the compact tool with resumption notes. Compaction runs before its next request and keeps the call and its notes verbatim. See [Session Compaction Tool](agents/tools.md#session-compaction-tool).

## Why don't LLMs call tools even though they support tool use?

Several things can prevent tool calls from working:

1. **The LLM may only support non-streaming tool use.** Some models can't handle tool calls in streaming mode. Try using `-S` or `.set stream false` to disable streaming.

2. **Missing `functions.json`.** The tool definitions file may not exist. Rebuild your tools in the `llm-functions` directory.

3. **Input not related to available tools.** The LLM won't call tools if your prompt doesn't relate to any of the registered tool functions.

## Why do sub-agent prompts run words together?

A delegation prompt sometimes arrives with spaces missing, as in "reproducedOOMat2GBwith6–8KBanswers". The model wrote it that way. harnx keeps the text of tool-call arguments as the provider sent it, and for OpenAI and Codex models it logs a warning in `harnx.log` if the streamed arguments ever differ from the complete copy the API sends when the call finishes.

Two things make this easy to misread:

- **The status line shows the agent's configured model**, not a fallback that answered instead. `harnx.log` has an `llm_request` line for every attempt, naming the client and model (`gen_ai.system`, `gen_ai.request.model`), followed by `otel.status_code="ERROR"` when the attempt failed. Lines from different sessions interleave; the number after the log level is the worker's process id.
- **Models copy the style of their own earlier messages.** Once a few squashed prompts are in the history, the next one tends to come out the same way or worse. Compacting the session (`.compact session` in the TUI, or `harnx compact session <agent> <session>`) replaces that history with a summary, which usually clears it.

## What is an agent?

An agent is a Markdown file that combines a system prompt with model configuration, tools, variables, documents, and more. Agents are stored at `<harnx-config-dir>/agents/<name>.md` and use YAML front-matter for configuration.

A simple agent might only have a system prompt. A more advanced agent can include:

- **Model and parameter overrides** (model, temperature, top_p)
- **MCP tools** for function calling
- **Variables** for dynamic prompt templates
- **Conversation starters** for guided interactions
- **Documents** for RAG (retrieval-augmented generation)

See the [Agent Guide](agent-guide.md) for full details.

## How do `fs` and `bash` tool servers control directory access?

`harnx-fs-tools` and `harnx-bash-tools` use one shared allowlist model. With no allow inputs, both deny filesystem access.

- Use `--allow-read`, `--allow-write`, `--allow-exec`, or `--allow-rwx` for explicit paths. Filesystem tools enforce read and write permissions separately.
- Use `--allow-common-default`, `--allow-dev-tools`, or `--allow-repo-work` for opt-in path batches. `--allow-all` requests full filesystem access.
- `--allow-repo-work` includes detected project paths and session working directory. It replaces implicit working-directory access.
- Write and execute grants imply read. The `$HOME` guard prevents `$HOME` and its ancestors from becoming writable or executable.

See [Bash toolset server](bash-mcp-server.md) for batch contents and [Allowlist migration](migration-allowlist.md) for existing configs.
