# Agent tools and attachments

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Select tools, script mode, attachments, and session metadata tools.

## Tools

The `use_tools` field selects tools the agent can call directly. Tools are specified as a YAML list (a comma-separated string is also accepted for backward compatibility). Glob patterns are supported via the `globset` crate, including `*` wildcards and `{a,b}` brace expansion.

Model calls must use an exact name from the tool set declared for that completion.
Undeclared names, including provider aliases, return a recoverable tool error before
tool middleware or providers run. A completion that declared no tools permits no
model calls. HITL resume without a completion snapshot resolves the current input
agent's selection instead. Already-accepted results can still be replayed.

`bash_tools` selects script helpers independently and advertises the synthesized
`bash` tool when its helper set is non-empty. Custom script tools, middleware
helpers, and explicit operator calls keep their own tool permissions; removing a
tool from `use_tools` alone doesn't revoke those paths. Resource-level access
controls still apply.

### Syntax

| Pattern | Meaning |
|---|---|
| `tool_name` | Enable a single tool by name |
| `server_*` | Enable all tools from an MCP server (glob pattern) |
| `*` | Enable every available tool |
| `prefix_{a,b}` | Enable specific tools matching a brace expansion |
| `toolset_name` | Enable a named toolset (defined in global config) |

Tool names follow the pattern `{server}_{tool}`, where `server` is the server's registered name. Bundled configs are named to match, so `tool_servers/attachments.yaml` gives `attachments_attachment_read` and `attachments_attachment_create`.

When editing `use_tools` lists, match the list's indentation exactly: some agents use column 0, others use 2-space indent. Wrong indentation folds entries into the previous line's value; YAML still parses but tools silently disappear.

### Examples

```yaml
# Single tools
use_tools:
  - web_search
  - execute_command

# All tools from a server
use_tools:
  - fs_*
  - git_*

# Everything
use_tools:
  - "*"

# Mix of patterns
use_tools:
  - fs_*
  - web_search
  - my_toolset

# Specific tools via brace expansion
use_tools:
  - fs_{read_file,write_file,list_directory}
```

When tools are enabled, their declarations are injected into the system prompt as a numbered list appended after the prompt body.

### Shell Execution Tools

Agents configured with shell execution tools can run system commands and scripts. When an agent has the full shell execution trio (`bash_spawn`, `bash_wait`, `bash_terminate`), it should prefer `bash_spawn` with nested `wait` (e.g. `wait: { seconds: 30 }`, or `wait: {}` for the 240 second default) over `bash_exec` for builds, tests, linters, and general CLI operations:

```json
{
  "command": "cargo test --workspace",
  "wait": {
    "seconds": 30,
    "tail_lines": 50
  }
}
```

- **Wait expiry preserves the process**: If a command exceeds the wait duration, `bash_spawn` returns partial output and running status. Wait expiry does not stop or terminate the process. The agent can use `bash_wait` to continue waiting or `bash_terminate` to stop the process.
- **Wait length**: `wait.seconds` is 1 to 240 and defaults to 240; `wait: {forever: true}` waits until the process finishes, until a new message arrives for the agent (`stopped_by: "new_message"`), or until the agent's own run deadline is near (`stopped_by: "caller_deadline"`). `timeout_secs` on `bash_spawn` is the kill deadline for the process (1 to 86400, default 86400), not the wait length.
- **Quick commands with `bash_exec`**: `bash_exec` remains available for quick synchronous checks (such as `git status`, `date`, or ast-grep searches) where background process lifecycle tracking is unnecessary.
- **Scoped tool availability**: Agents without the full trio use only their granted tools (such as standalone `bash_exec` or specialized tools). Do not treat background management tools as universal requirements for all agents. Process termination is handled exclusively through `bash_terminate`.

### Script Mode Tools (`bash_tools`)

The `bash_tools` field enables script mode. Instead of invoking individual MCP tools across separate round trips, an agent can run multi-step scripts that chain tools and filter output locally.

When `bash_tools` is configured and resolves to a non-empty set of tools, Harnx synthesizes a single `bash` tool declaration for the model. Its parameters mirror `bash_exec` (`script` instead of `command`, plus `timeout_secs`, `head_lines`, `tail_lines`, `max_output_bytes`; no `working_dir`), and `env` takes a list of `{name, value}` pairs exported into the script before it runs. `env` is how a model passes long or quote-heavy text, such as a delegation prompt or file content, to a script: the script uses it as `"$NAME"` and Python as `os.getenv("NAME")`, with no shell escaping. A name must be a shell variable name and must not be one the shell or BashKit uses (`PATH`, `IFS`, `HOME`, `BASH_*`, `BASHKIT_*` and similar); a bad or repeated name is a tool error before the script runs. The call row in the transcript shows each variable's name and size, not its value. Its guide is generated from the agent's resolved tool catalog and appended to the system prompt once, as [shared tool instructions](#shared-tool-instructions); the tool's own description is one line pointing there. The guide documents the shell dialect and notable commands, embedded Monty Python, tool synopses, how to pass text in, a worked pipeline, and runtime execution limits. It leaves out what a model already knows about Bash, such as the full builtin list and quoting idioms.

#### Configuration and Semantics

- **Selector syntax**: Uses the same list, comma-separated string, glob, brace expansion, and toolset syntax as `use_tools`.
- **Independent tool sets**: `bash_tools` is independent of `use_tools`. A tool can be exposed directly in `use_tools`, inside `bash_tools`, or in both.
- **Excluded tools**: Control-flow tools (`switch_agent`, `*_session_handoff`, `ask_user`, `harnx_agent_session_compact`) and `bash` itself cannot be placed inside `bash_tools`; they remain at the direct conversation boundary.
- **Script tools**: [Script tools](../script-tools.md) are selectable in `bash_tools` like any other tool; a script-mode script then calls them as commands. They still cannot call `bash` or each other.
- **Reserved name and migration**: While `bash_tools` resolves to tools, the bare name `bash` belongs to script mode. If a tool server registers a native bare `bash` tool, it is replaced while script mode is active. Qualified names like `<server>_bash` continue to work normally.
- **No glob shadowing**: `use_tools` wildcard globs like `*` or `bash*` never match or synthesize the script-mode `bash` tool.
- **Session override**: `.set bash_tools <selectors>` updates the active session's record; tool selection overlays that record on the active agent, so the change takes effect immediately but stays scoped to the session — switching sessions (the TUI picker keeps the agent) does not carry the override into other sessions. `.set bash_tools null` disables script mode for the session; unlike `use_tools`, the clear persists as an empty selector list rather than an unset override, so a restarted worker keeps script mode off instead of falling back to the agent file's `bash_tools`.
- **Mixed-version deployments**: Agent frontmatter is parsed leniently, so older worker binaries silently ignore a frontmatter `bash_tools` field and the agent runs without script mode. Persisted session overrides are different: session metadata uses strict field checking (`deny_unknown_fields`), so an older worker cannot load a session carrying a `bash_tools` override. Upgrade all cluster workers before relying on `bash_tools` overrides (or before setting them), not just to enable script mode.

```yaml
# Expose fs tools to script mode
bash_tools:
  - fs_*
```

#### Execution Environment

- **In-process shell**: Scripts run in an in-process BashKit subshell with an isolated virtual filesystem. Working directory is `/tmp`. Scripts have no host filesystem access and no network access. Files a script writes are discarded when it exits, and the next call starts empty; when a script finishes normally, the report's `discarded_files` header lists the first five left behind (`discarded_files_omitted` counts the rest); very large trees aren't listed, so a missing header doesn't prove nothing was left. Write anything you need later to the host with a tool such as `fs_write`, or print it.
- **Embedded Python (`python` / `python3`)**: Scripts can invoke embedded Python using `python` or `python3` (`-c`, a virtual script file, or stdin/heredoc). A first-line shebang naming `python` or `python3` (directly or through `env`) also runs the script as Python; `bash`/`sh` or no shebang runs as Bash, and other interpreters are refused before the script runs. It runs Monty Python, an in-process interpreter subset, not CPython.
  - **Environment and filesystem**: Code runs within the virtual filesystem (`/tmp` and read-only `/attachments`). It has no access to the host filesystem, host network, or host environment variables; `os.getenv` reads the variables the `bash` call's `env` sets.
  - **Tools**: Python calls the script's tools as functions on `tools`, such as `tools.fs_read(path="x")`, through the same allowlisted inner-call path as Bash. A call returns the value the tool's command prints with `-o json` when the result has structured fields or is a plain object, otherwise the command's text. A tool failure raises `RuntimeError`, and a wrong tool name or argument raises `AttributeError` or `TypeError` before the tool runs. See [script tools](../script-tools.md#python). There is no other bridge to the host: no subprocesses or network requests.
  - **Language subset**: Simple classes work, but inheritance, metaclasses and third-party packages are not supported. The `re` module is bundled in the VM.
  - **Resource limits**: Python is constrained only by cooperative VM limits, not hard OS-level process or memory isolation. Each invocation has a default 64 MiB ceiling for heap allocations and collected print buffers, plus the script's remaining wall-clock time (the default run timeout is 86,400 seconds). Exceeding memory within VM-tracked allocations yields exit 1 with a `MemoryError` diagnostic on stderr rather than a typed limit hit. While bytecode loops respond to cancellation, native operations and unpolled result exports do not stop cleanly and can block or crash the worker.
  - **Known crash risks and host impact**: The VM's memory limit is enforced through a metering allocator that `harnx` and `harnx-worker` install as their global allocator; without it `python3` refuses to run. Under BashKit 0.21.1 the memory-exhaustion crashes found against 0.20.2 (`json.dumps` with a huge `indent`, a deeply shared list graph, `re.split` over a huge string, `str`/`bytes` `join` and `split`) end in a `MemoryError` or an ordinary result. One crash remains: very long left-associative expression chains (`1+1+...` with 100,000 terms, `x.x.x...`, `f()()...`, `a[0][0]...`) overflow the stack during parsing, before execution limits apply, and abort the whole worker host process. Python cannot be disabled separately in this version. Use script mode with Python only where a crashed worker is acceptable. For untrusted prompts, leave `bash_tools` unset so the script-mode `bash` tool is not exposed.
- **Attachments**: `/attachments` is a read-only mount of session media. Read a file at `/attachments/<full-media-cid>` (for example `/attachments/cid:media:<agent>/<session>/<sha256>`); bytes are fetched on first read and cached for the rest of the run. Files over 10 MB fail rather than truncate, listings are empty, and writes fail with a read-only error. `test -f` and other metadata probes answer from object metadata alone — they never download or consume the cache. If the cache is full, subsequent reads fail fast before downloading any content. Images, audio and embedded resources returned by inner tools are stored as attachments before the script sees them, so commands print `[attachment: <cid> (<mime>, <size>)] path=/attachments/<cid>` in place of the inline image, audio or resource blocks. Data URIs embedded inside ordinary text are left as they are. If an upload fails after retries, the inner call fails as a tool error with the inline media discarded; scripts running `set +e` continue. When an inner-call image's `[attachment: ...]` marker line reaches stdout of a successful `bash` run (status `ok`, exit `0`), the model is shown that image; redirect or capture output to keep it off stdout (see [Showing images to the model](../../crates/harnx-script/README.md#showing-images-to-the-model)).
- **Attachment access**: Reading from `/attachments` doesn't go through the `attachment_read` tool, so it isn't limited by `use_tools`/`bash_tools` and doesn't run tool middleware. A script can read any media CID it names that the worker's broker credentials can read, which is the same rule `attachment_read` applies. If an agent must not read attachments, don't give it script mode.
- **Error handling**: `set -e` is enabled by default: the script stops when a command fails, following POSIX `set -e` rules — failures of non-final pipeline members, commands guarded with `&&`/`||` or `if`, and background jobs don't stop the run. Scripts can use `set +e` to handle non-zero exit codes.
- **Command mappings**: Each inner tool becomes a command with the same name. Tool parameters map to kebab-case long options (e.g. `--file-path`, `--max-output-bytes`). Scalar values accept `--flag value` or `--flag=value`; booleans accept `--flag` / `--no-flag`; repeated arrays accept multiple flags; a list of `{name, value}` string objects takes one repeated flag per entry, split at the first `=` (`bash_exec --env NAME=value`, `fetch_fetch_markdown --headers Name=value`), and a value without `=` or an empty name is a usage error. Optional parameters declared nullable (`type: ["string", "null"]`, `nullable: true`, or `anyOf` of one type and null) take plain values like other optional parameters, and a nullable array of scalars repeats its flag; passing `null` for them requires `--json`. Complex or nested objects, and values with two or more non-null types, take JSON literals or `--json '<json>'` (or `--json -` for stdin).
- **Discovery**: Scripts can run `tools [pattern]` to list available commands and their synopses, `help <tool>` for full parameter documentation, or `<tool> --help`.
- **Ranked content search** uses `fs_grep --mode ranked --pattern 'folder move cycle'` to find representative matching lines across code, docs, and tests. It returns up to five files by default and keeps the `path:line:text` stdout format. The same mode is available as `mode: "ranked"` in a direct tool call. See [ranked search arguments and output](../../crates/harnx-fs-tools/README.md#ranked-content-search).
- **Shell-style output for file tools**: `fs_read` prints file text like `cat`, `fs_ls` one entry per line like `ls -1`, `fs_find` one path per line like `find`, and `fs_grep` `path:line:text` rows like `grep -n`. Data goes to stdout, notes about cut-off results go to stderr as `fs_read: <note>`, and the exit status follows the tool: `fs_grep` exits 1 when nothing matched (a bare call then ends the script under the default `set -e`; use `if`, `||` or `|| true`) and 2 on an error, including a `--path` that can't be read, is over the search size limit or is a binary file. The paths `fs_find` and `fs_grep` print start with the `--path` you gave, so they can be passed to `fs_read --path`. `fs_read` adds no line-number prefixes in a script unless you pass `--line-numbers` (a direct model call numbers lines by default). `fs_read` adds no final newline to a file that has none (unless a line or byte cap cuts the output, which a note on stderr reports), and `fs_grep --path` may name a file. The shell form applies to native tool servers and to tools reached through `harnx-mcp-bridge` or the sandbox gateway; a server older than this feature answers in the direct-call style and the command prints that text. `-o json` prints the tool's fields instead, and `help <tool>` shows an OUTPUT section. Example: `fs_find --pattern '*.rs' --path src | while read -r p; do fs_read --path "$p" | grep -n TODO | head -3; done`. A tool opts in with `ToolSpec::with_script_output`; see the [harnx-script README](../../crates/harnx-script/README.md#shell-style-tool-output).
- **Shell-style output for commands and fetches**: `bash_exec` and command templates print the command's stdout and stderr on the matching streams and exit with its status like `bash -c`: 124 when the command's own `timeout_secs` fires, 125 for any error from `bash_exec`, a template, `bash_spawn`, `bash_wait` or `bash_status` (a command that could not start, an unknown execution id, a bridged result over the bridge's limit; `bash_read_exec_log` errors exit 1), 130 when a new message stopped it, 128 plus the signal number when a signal ended it. Under `set -e` a failing command ends the script unless it is used in `if` or followed by `||` or `|| true`. Output over `max_output_bytes` keeps whole lines from the start and a stderr note names `bash_read_exec_log` and the `--offset` to continue from, and a read of a long log ends with the `--offset` that continues it; `head_lines` and `tail_lines` are ignored in a script. `bash_spawn`, `bash_wait` and `bash_status` report a finished command the same way and a running one as a line of status JSON. `bash_read_exec_log` prints plain lines (`--line-numbers` adds numbers). The fetch tools print the page text, with notes about cut-off output and the `start_index` that continues it on stderr, and a fetched image becomes an `[attachment: ...]` line with a readable `/attachments/<cid>` path; failures exit 1. Details: [bash tools](../../crates/harnx-bash-tools/README.md#output-in-bash-scripts), [fetch tools](../../crates/harnx-fetch-tools/README.md#output-in-bash-scripts).
- **Output formatting**: Without a shell form, commands default to JSON when the tool produces structured content, or plain text otherwise. Passing `-o json` or `-o text` overrides this per command; `-o text` prints a mapped tool's `stdout` field, or the JSON again when the mapping has no `stdout` field, as with plans documents and list pages. Text output leaves out content blocks whose `annotations.audience` is an array that doesn't include `assistant`, such as one-line summaries meant for the person watching. An error message applies the same filter but falls back to all of its text when nothing else is left. `-o json` on a result without `structuredContent` still prints every block.
- **Exit codes**:
  - `0`: Success (rendered output on stdout).
  - `1`: Tool error (message on stderr; partial results on stdout if available).
  - `2`: Usage error (flag or schema mismatch on stderr; command is not dispatched).
  - `126`: The command exists but may not run: approval or user input required (`needs approval: <tool>; call it directly instead of from bash`, or `needs user input: ...`; tools requiring a person fail fast rather than hanging the script, and a tool the model can't call directly says so instead of suggesting it), blocked by policy, middleware, or hook (`blocked: <reason>`), or rejected (`rejected: <reason>`).
  - `127`: Unknown command (with did-you-mean suggestions).
- **Middleware and concurrency**: Inner tool calls pass through configured tool middleware. Parallel jobs (`&` and pipelines) are supported up to a concurrency cap of 8 simultaneous inner calls per script.
- **Trace and persistence**: The `bash` result carries the script's output once, inside the rendered report (`content`); the separate `stdout`, `stderr` and `trace` fields appear only in `harnx call bash --json`. The report includes a compact inner-call trace whose argument summaries show only keys and value shapes (type and length), so the generated trace, live progress, and `failed_call` summaries don't repeat values a script piped in from content the model hasn't seen. Usage errors and tool error messages on stderr can still quote the values they reject. A run with more than 10 inner calls groups its `## inner call trace` by tool and status, one line each with the call count, outcome, output bytes and elapsed time, and then names the first failing call in full (`first failure: <call>`) when one failed. Runs with 10 or fewer calls list each call on its own line. Inner calls get no session-log rows of their own; the transcript records only the outer `bash` call. The NATS invocation journal still records each inner call's full request for retry and recovery.
- **Worker interruption**: If a worker restarts while a script runs, the invocation is reported as interrupted and never automatically re-run, avoiding duplicate side effects.

### Skills

A skill is a folder with a `SKILL.md` file: instructions for one kind of task, plus the tools they need. List it in an agent's `skills` to give that agent both, so several agents can share one set of instructions.

Skills live in `<config-dir>/skills/<name>/SKILL.md`, or in `skills/<name>/SKILL.md` inside a [package](../packages.md):

```markdown
---
name: release
description: Cut and publish a release
use_tools:
  - github_list_releases
  - bash_exec
---
Check the latest release before choosing a version number.
```

```yaml
# In the agent's front matter
skills:
  - name: release
```

The text after the front matter follows the agent's rendered prompt. With several skills, the texts keep the order of the list. Skill text isn't a template, so `{{ x }}` reaches the model unchanged. Each entry can also say `load: always`, which is the default and the only value supported so far.

#### `SKILL.md` format

| Field | Required | Description |
|---|---|---|
| `name` | yes | Must match the folder name. Lowercase letters, digits and single hyphens, at most 64 characters. |
| `description` | no | What the skill is for. |
| `use_tools` | no | Tools the skill needs, in the same syntax as an agent's `use_tools`. |

Other fields are ignored. That includes `allowed-tools`: it grants no tools and skips no confirmations. The instructions can be at most 256 KiB.

> **Don't write `---` inside a front matter value.** The front matter ends at the first `---`, even in the middle of a value such as `description: Build --- then deploy`. What follows becomes part of the instructions, usually without an error.

#### Skill names

An agent in a package finds a bare name in its own package. Use `package/name` for a skill in another package and `/name` for one in the config directory.

A session fails to start, with an error naming the agent and the skill, when a listed skill is missing or invalid, has an unsupported `load` value, or is listed twice. The CLI and TUI preview the prompt without applying `patches`, so when reading skills fails there, they log a warning and leave all skills out of the preview instead of failing. Problems in skills the agent doesn't list have no effect on it.

#### Skill tools

The agent gets the tools in a skill's `use_tools` in addition to its own, and tool servers that only a skill needs start with the session. The agent's `use_tools` doesn't change, so `.set use_tools` replaces the agent's own tools and leaves the skill's in place. [Tool confirmations](../tool-confirmation-guide.md#confirm-tools-that-skills-use) apply to skill tools as to any other.

When a skill and the agent are in different packages, each selector first looks for tools in the skill's package. If none match, it's used as written, as if it were in the agent's own `use_tools`. Selectors of skills in the config directory are always used as written. A selector that matches no tool adds nothing and logs a warning.

To give a skill only to some callers, remove it from `skills` in the agent's [`patches`](patches.md#example-role-based-tool-tailoring). Older workers ignore `skills`, so upgrade them before adding the field.

### Shared Tool Instructions

Native tool servers may implement `Toolset::instructions_template()` to register
one Jinja template. Harnx appends its rendered instructions to the agent's system
prompt when at least one of that server's tools is selected, including tools
available only through `bash_tools`. No agent prompt include is required.

Templates receive only these reserved tool lists. Agent/session variables,
caller principals and ambient environment values are not exposed:

| Variable | Contents |
| --- | --- |
| `tools` | Selected model-facing tools, with full canonical descriptions and schemas |
| `server_tools` | Selected tools belonging to this instruction owner, including Bash commands |
| `bash_tools` | Commands available through the synthesized Bash code mode tool |

For example, a server can conditionally explain an operation only when selected:

```jinja
{% for tool in server_tools %}
{% if tool.name is endingwith '_search' %}
Use {{ tool.name }} to find records before requesting their details.
{% endif %}
{% endfor %}
```

Each server contributes once per request in server-identity order; equal text
from different servers is not deduplicated. Invalid templates fail request
preparation with the server identity in the error. Templates are rendered afresh
for the selected tools, including after tool selection changes and model retries.
The rendered instructions count toward request and compaction budgets.

Subagent session tools are a built-in exception: all target-agent registrations
share one delegation template, which includes only guidance for selected session
operations. Their model definitions use concise descriptions and omit schema
description annotations; full help and schema constraints remain available to
CLI inspection, script help and MCP export. Target execution allowances stay in
the individual model descriptions. Bash code mode also contributes its language
and command guide through this mechanism.

Server templates travel in native registrations as `instructions_template`.
The native MCP adapter preserves them in initialization `_meta` under
`harnx:instructions_template`, which `harnx-mcp-bridge` carries back into native
registrations. This extension does not reinterpret ordinary MCP `instructions`
as Jinja. Server renaming and enable-tool filtering preserve the template.

### Attachment Tools

The `harnx-attachment-tools` server provides tools for reading and storing NATS-backed media and plan documents:

- **`attachment_read(url, ...)`**: Read an attachment or rendered plan by its `cid:` URL (`cid:media:` or `cid:plan:`).
  - Returns image blocks for images, truncated text or structural outlines for text media and rendered plans, and errors for unsupported binary formats.
  - Parameters:
    - `url` (string, required): The canonical `cid:` URL to read (`cid:media:` or `cid:plan:`).
    - `view` (string, optional): `"content"` (default) or `"outline"` (structural outline of supported text).
    - `select` (string, optional): Outline ID, section/symbol path, or JSON Pointer. YAML paths start with `/0` for the first document; Markdown fence data uses `<fence path>#<JSON Pointer>` (for example `Report > code[1]#/items/0`). Returns original source; cannot combine with `view: "outline"` or `max_depth`.
    - `language` (string, optional): Parser hint (`markdown`, `rust`, `typescript`, `tsx`, `python`, `json`, `yaml`, `ndjson`, `mixed`) for structural reads or automatic overflow when MIME metadata is insufficient (`mixed` is prose with JSON values starting on their own lines). Repeat on `select` and continuation calls.
    - `max_depth` (integer, optional, minimum 1): Maximum nesting depth of outline entries.
    - `on_overflow` (string, optional): `"auto"` (default: discovers a bounded outline when useful), `"head_tail"` (ordinary truncation), `"outline"` (prefers an outline with explicit fallback), or `"error"` (fail instead of truncating or returning a preview, including in scripts, structural reads, and byte paging without an explicit `byte_limit`). Explicit selections disable `auto`; `outline` conflicts with them.
    - `offset` (integer, optional, minimum 1): Line number to start reading from (1-indexed), or 1-indexed outline row when `view: "outline"`; relative to selected source with `select`.
    - `limit` (integer, optional): Maximum number of lines to return from `offset` (or outline rows).
    - `head_lines` (integer, optional): Return only the first N lines.
    - `tail_lines` (integer, optional): Return only the last N lines.
    - `max_output_bytes` (integer, optional): Maximum output size in bytes (capped at 120 KiB for structural reads).
    - `grep` (string, optional): Regex pattern to filter lines before truncation.
    - `byte_offset` (integer, optional, minimum 0): Zero-based byte offset (UTF-8 boundary) for ordinary reads, or relative to selected source with `select`. Cannot combine with line/grep selectors, or with `offset` when `select` is set.
    - `byte_limit` (integer, optional, minimum 1): Maximum bytes to return from `byte_offset` (defaults to 131,072 bytes / 128 KiB when `byte_offset` is provided without `byte_limit`). Rejected on structural reads (`view: "outline"` or `select`).
  - **Structural outlines and retained tool results**:
    - When `harnx-mcp-bridge`, `harnx-mcp-remote`, `harnx-openapi-tools`, `harnx-fetch-tools`, `harnx-exa-tools`, script tools, or session metadata truncate an oversized result in a session, they store the full original as a session attachment (`cid:media:...`) and return a bounded preview with its `cid:` URL (oversized `plans` `get_*` reads point at the existing `cid:plan:...` URL). Stored originals use a MIME type matching their content (`application/json`, `application/x-ndjson`, `application/yaml`, `text/markdown`, or `text/plain` for mixed or plain text).
    - Inspect retained originals with `attachment_read`:
      - Pass `select` with an outline ID or path from the preview (for example `/items/17`, `/0/services/api`, or `Report > code[1]#/items/0`). For JSON, NDJSON and mixed text, `select` also resolves any JSON Pointer even past the 10,000-entry outline budget.
      - Pass `view: "outline"` (with `offset`, `limit`, `max_depth`, or `language`) to expand or page the structural table of contents.
      - Pass `grep`, `offset`/`limit` (line ranges), or `byte_offset`/`byte_limit` (byte ranges) to page any text attachment. Pass `language: "ndjson"` or `language: "mixed"` if an older `text/plain` attachment needs a hint.
      - Binary originals stored under `shape: raw` (`application/octet-stream`) cannot be displayed by `attachment_read`; read `/attachments/<cid>` from a `bash_tools` script instead.
    - Outline rows show JSON and YAML container counts and sizes (`"items": array[1000] 56.1 KiB`, `"meta": object{2} 20 B`), Markdown fenced code blocks (`code[1]`, `code[2]`, …) under their enclosing section with parsed `json`/`yaml`/`ndjson` fence children (`<fence path>#<JSON Pointer>`), NDJSON streams (`NDJSON records[N] <size>`, `/N` records), and `mixed` segments (`/N` in source order: `text` for prose runs and data kinds for line-start JSON values).
    - **Known limitations**: JSON starting mid-line after prose and unfenced JSON inside a Markdown document are not segmented. YAML past the 10,000-entry outline budget only selects indexed rows. With `on_overflow: "auto"` and in wrapper previews, inputs over 4 MiB or taking more than 2 seconds to parse fall back to head/tail truncation. An explicit `view: "outline"` instead fails on those inputs, and returns a partial outline with `select` disabled for code/Markdown over 200,000 syntax nodes.
  - In a `bash` script (`bash_tools`), the command prints the text on stdout and paging or cut-off notices on stderr, with no truncation markers in the data. Byte mode reports `next_byte_offset` and `end_of_content` as fields (see [the crate README](../../crates/harnx-attachment-tools/README.md#output-in-bash-scripts)); line mode names the `offset` that continues in a stderr note, and a cap-cut note without `Use offset=` means the byte cap stopped inside a two-sided head/tail cut — no single continuation line exists, and that is not proof the content ended. An invalid `grep` pattern leaves the text unfiltered with a stderr note (or fails the read under `on_overflow: "error"`). Behind the MCP bridge, a full default 128 KiB page exceeds the bridge's result limit and comes back as a bounded preview naming a retained original: pass a smaller `--byte-limit` or `--max-output-bytes` to get clean pages.
- **`attachment_create(content, mime_type, encoding?)`**: Create a text or binary attachment in NATS Object Storage (`harnx_attachments`) owned by the invoking session.
  - Returns the canonical `cid:media:` URL for the stored attachment. The handler accepts up to 5 MiB decoded, but the complete JSON request must fit NATS `max_payload` (default 1 MiB). Base64 expands bytes by about 4/3, so the default broker permits less than 768 KiB of binary content after request/header overhead; script mode also reserves 1 KiB for the envelope. Requests are not chunked. Larger attachments require a higher broker limit.
  - Text MIME types require UTF-8 decoded bytes, even with base64 encoding or a different charset parameter. Use `application/octet-stream` to retain arbitrary bytes unchanged; `attachment_read` cannot display that binary type.
  - Parameters:
    - `content` (string, required): Text or strict standard base64, depending on `encoding`.
    - `mime_type` (string, required): MIME type of the decoded content. Non-text types require `encoding: "base64"`.
    - `encoding` (string, optional): `utf-8` (default, text MIME types only) or `base64` (any MIME type).
  - Requires caller session identity; returns an error when invoked without session context. The runtime supplies identity, not an extra command flag.
  - When selected in `bash_tools`, the generated `bash` description shows the matching agent-visible command:
    ```bash
    attachments_attachment_create --mime-type image/png --encoding base64 --content "$(base64 -w0 /tmp/x.png)"
    ```
    `/tmp/x.png` must already exist in the script VFS. Server/package prefixes follow the tool's actual declaration; schemas without compatible `encoding` support don't advertise this idiom.

The filesystem server's `create_attachment(path, mime_type?)` stores a file on disk instead, see [Attaching a file](#attaching-a-file).

> **Note**: Agents list these tools in `use_tools` as `attachments_attachment_read` and `attachments_attachment_create`. The prefix (`attachments`) is the server's registered name, which by convention matches `tool_servers/attachments.yaml`.

### Session Metadata Tools

Two built-in tools let an agent see and record what its own session is working on. Harnx answers them itself, so they need no tool server, but an agent only gets them by listing them in `use_tools` (or by selecting everything with `*`):

```yaml
use_tools:
  - harnx_read_session_meta
  - harnx_write_session_meta
```

- **`harnx_read_session_meta()`** returns the session ID, agent, title and creation time, the session's properties, and `observed_repositories`: the repositories and branches the session's tool calls have worked in.
- **`harnx_write_session_meta(set, clear, add_labels, remove_labels)`** changes properties and returns the same view afterwards. `clear` runs first, then `set`, then `remove_labels`, then `add_labels`.

Either tool's result is limited to 131072 serialized bytes, like a script tool's. A larger view is stored as a session attachment and replaced by a successful text preview with its `cid:` URL, which `attachment_read` reads back exactly. Without attachment storage, or if storing fails, the preview says the original was not retained.

Each property holds a value and an `inherit` flag. A sub-agent session started from this one copies the properties marked `inherit`, so a delegated child knows the issue and branch it is working on. Harnx knows these properties:

| Property | Value | Copied to sub-agent sessions |
|---|---|---|
| `user_id` | The user the session acts for. Read-only for agents. | by default |
| `user_principals` | Caller principals snapshot (`user_id`, `users`, `groups`, `roles`). Read-only for agents. | by default |
| `github_owner_repo` | GitHub repository as `owner/repo` | by default |
| `git_branch` | Git branch | by default |
| `github_issue` | Issue number in `github_owner_repo` | by default |
| `github_pull_request` | Pull request number in `github_owner_repo` | by default |
| `external_task_url` | http(s) URL of the task in another tracker, such as Jira or Linear | by default |
| `working_directory` | Directory the session works in | by default |
| `web_session_url` | http(s) URL that opens the session in the Web UI. harnx-serve or a worker fills it in when configured with `serve_public_url`; see [Session properties](../nats/storage.md#session-properties). | never |
| `labels` | List of labels | on request |

Any other name that starts with a lowercase letter and uses only lowercase letters, digits, `_`, `-` and `.` is a custom property holding text, copied only on request. A session keeps at most 32 custom properties and 50 labels.

Harnx also stores internal experiment assignment state under `_experiment` inside `dev.harnx.session_properties`. It is read-only for agents and callers, appears in `harnx_read_session_meta` (`properties._experiment`), leaves any custom `properties.experiment` text separate, and does not count against the 32-custom-property limit on upgraded writers (see [Agent A/B experiments](experiments.md#rollout-mixed-version-quota-caveat-and-recovery) for the mixed-version quota caveat).

```json
{
  "set": [
    {"name": "github_owner_repo", "value": "dobesv/harnx"},
    {"name": "github_issue", "value": 2296},
    {"name": "customer", "value": "acme", "inherit": true}
  ],
  "add_labels": ["in-progress"]
}
```

A blank value, `0` for a number, or an empty list removes a property. When `inherit` is omitted an existing property keeps its flag and a new one takes the default above; asking to copy `web_session_url` is an error. Writing a property only records it: it doesn't check out a branch, change directory or contact GitHub.

### Session Compaction Tool

`harnx_agent_session_compact` lets an agent compact its own context when it reaches a natural break, instead of waiting for the hard `compress_threshold`. Like the session metadata tools, Harnx answers it itself and an agent gets it only by listing it in `use_tools` (or `*`). It needs `harnx_agent_session_history_read` too, since that's how the agent reads its notes back if a reload loses the kept round:

```yaml
compact_notice_tokens: 180000
use_tools:
  - harnx_agent_session_compact
  - harnx_agent_session_history_read
```

- **`harnx_agent_session_compact(notes, mode)`**: `notes` (required, at most 32,000 characters) is what the agent needs to continue: the goal, decisions, files and the next step. `mode` is `notes` (the default, also when omitted or `null`) or `summarize`. In `notes` mode the notes replace the summary of the dropped history; in `summarize` the compaction agent summarizes that history first and the notes follow it.

A successful call doesn't compact anything yet. It returns a result saying compaction is scheduled before the next request, and the runtime compacts once, right before that request. The compaction always keeps the compact call's own round verbatim, so the notes stay in context. Anything else it keeps depends on the compaction agent's keep plan: recent turns that fit `compaction_keep_recent_turns` and `compaction_keep_recent_tokens`, and usually the latest user prompt. With `compaction_keep_recent_turns: 0`, or a latest prompt too large to keep, that prompt is archived too, so put anything from it the agent still needs in the notes. The rest of the history before the call is archived (dropped from context but kept in the session log), so the context may still hold some of the work the notes describe. The compaction summary names the call ID so `harnx_agent_session_history_read` with `call_id` finds the notes after a reload. If that compaction fails (for example, the summarizer errors in `summarize` mode), Harnx reports a warning and the turn continues with the uncompacted history; it doesn't retry.

The call is refused with an error result, and nothing is scheduled, when:

- there's no session, or the session is already compacting;
- `notes` is empty or over the cap, or `mode` isn't `notes` or `summarize`;
- the call shares its tool round with other calls (it must be the only call in its round), or isn't part of the round being executed now;
- the context is under half of `compact_notice_tokens`, or of the effective hard threshold when `compact_notice_tokens` is unset;
- compaction would free nothing, or less than 20% of the current request (in `notes` mode, replacing an earlier compaction summary with the short pointer counts as freed);
- a tool middleware changed `notes` or `mode` before the call reached the tool, since the session keeps the call as the model sent it;
- the agent's `use_tools` doesn't select `harnx_agent_session_compact` itself (a model that guesses the name still can't compact);
- `harnx_agent_session_history_read` isn't enabled for the agent.

When a single preflight finds both an agent request and the hard threshold exceeded, the agent's request runs and the threshold compaction doesn't run as well. The tool isn't available inside `bash` script mode.

## Creating attachments

`attachment_create` stores content in the NATS object store and returns a `cid:` URL. By default, `encoding` is `"utf-8"`, preserving the text-only MIME type restriction. Set `encoding` to `"base64"` to create binary attachments with any MIME type; `content` must then be strict standard base64. Text MIME types require UTF-8 decoded bytes; charset parameters do not change how `attachment_read` decodes text. Non-UTF-8 files can be stored as `application/octet-stream`, but that binary type cannot be displayed by `attachment_read`.

The 5 MiB decoded limit is a handler ceiling, not the effective transport limit. The complete JSON tool request must fit the broker's NATS `max_payload` (default 1 MiB). Base64 occupies `4 * ceil(decoded_bytes / 3)` bytes, leaving less than 768 KiB of binary capacity after request/header overhead with the default broker; script mode also reserves 1 KiB for the envelope. Exact capacity depends on the serialized request. Requests are not chunked or offloaded before dispatch. A 5 MiB binary attachment needs 6,990,508 base64 bytes plus overhead, so requires a higher broker limit (for example, 8 MiB). Script mode preflights request size and returns a recoverable error before dispatch; other NATS calls can fail at publish time. Invalid base64 and unsupported encoding values return clear tool errors.

### Attaching a file

`fs_create_attachment(path, mime_type?)` stores the exact bytes of one local file for the calling session and returns its `cid:` URL. Use it for a file that already exists, for binary files and for anything too large for `attachment_create`: the bytes never pass through the conversation or a tool request. The bundled agents that have both `fs_read` and `attachments_attachment_create` have it.

```text
fs_create_attachment(path="/repo/mockup.html")
fs_create_attachment(path="/repo/dump.bin", mime_type="application/octet-stream")
```

Limits:

- The path must be a regular file of at most 100 MiB that the filesystem server may read.
- Without `mime_type`, the type comes from the file extension, corrected by whether the bytes are valid UTF-8. A binary format whose bytes all happen to be ASCII is therefore stored as `text/plain`, whatever its extension, so pass `mime_type` for such a file.
- `attachment_read` can't display every stored type. Files such as archives and PDFs are stored intact, and `fs_write_attachment` copies them back to disk. An SVG image is shown as its XML source, not as a picture.
- The tool needs a filesystem server connected to NATS. The Kubernetes sandbox gateway doesn't offer it yet.

### Attaching command output

`max_output_bytes` and the other output limits only shorten what a tool returns. They don't create an attachment. To keep a command's output, write it to a file that the filesystem server can read, then attach that file. Run this with a host shell tool such as `bash_exec`, with your command in place of `cmd`. Files written by the in-process `bash` script tool never reach the host.

```bash
set -o pipefail
mkdir -p ~/.cache/harnx-attachment-staging
d=$(mktemp -d ~/.cache/harnx-attachment-staging/XXXXXXXX) || exit
cmd | tee "$d/stdout.txt"; rc=$?
echo "$d/stdout.txt (exit $rc)"
exit "$rc"
```

`tee` still shows the output. With `pipefail` and the final `exit`, the call reports the command's own exit status. Add `2>&1` before the pipe to include stderr. Pass the printed path to `fs_create_attachment`, then delete the directory the recipe created. Nothing else cleans it up, and command output may hold secrets.

The recipe uses `~/.cache` because the bundled bash server can write there and the bundled filesystem server can read it (`--allow-dev-tools`). With your own allowlists, use any directory both servers can reach. The filesystem server can't read the bash server's temporary logs by default.

If `~/.cache` doesn't exist, the recipe fails at `mkdir` on a sandboxed bash server: the sandbox skips paths that are missing when a command starts, and your home directory itself isn't writable. Run `mkdir -p ~/.cache` once in your own shell. The next command picks it up without a restart.
