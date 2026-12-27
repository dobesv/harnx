# CLI usage and server startup

[Documentation](../README.md) · [Command-Line Guide](../command-line-guide.md)

Run prompts, use files and shell integration, start servers, and inspect agents.

## Usage

```
Usage: harnx [OPTIONS] [COMMAND]

Commands:
  prompt   Run a non-interactive prompt
  info     Inspect harnx state
  dump     Dump resources
  open     Open resources in the system application
  delete   Delete resources
  list     List resources
  call     Call tools directly
  interact Inspect or answer a session's pending interactions
  surface  Inspect a session's published surfaces or act on one
  compact  Compact session logs to reduce history size
  help     Print this message or the help of the given subcommand(s)

Options:
      --timeout-secs <SECONDS>  Maximum one-shot invocation duration in seconds (0 or unset means no limit)
      --token-budget <TOKENS>   Maximum budgeted tokens for one-shot invocation (0 or unset means unlimited)
  -h, --help                    Print help
  -V, --version                 Print version
```

## Examples

```
harnx                                          # Enter the interactive TUI
harnx prompt Tell a joke                       # Generate response
harnx -- Tell a joke                           # Same, using an explicit separator

harnx-serve                                    # Run server (standalone binary)
harnx-serve --addr 0.0.0.0:8080                # Run server with addr

harnx-mcp-bridge --list-tools -- my-server      # Inspect external MCP tools (standalone binary)
harnx-mcp-bridge --call-tool query --tool-args '{"q": "test"}' -- my-server

harnx -m openai:gpt-6.2-sol                    # Select LLM

harnx -s                                       # Begin a temp session
harnx -s session1                              # Use session 'session1'
harnx -a agent1                                # Use agent 'agent1'
harnx --rag rag1                               # Use RAG 'rag1'

harnx info agent agent1                        # View agent info
harnx info session agent1 session1             # View session metadata
harnx dump session agent1 session1             # Dump session transcript
harnx dump session agent1 session1 --follow    # Follow transcript live
harnx dump session agent1 session1 --check-loop-detection  # Show where loop protection would step in
harnx dump attachment cid:media:...            # Dump attachment text to stdout
harnx dump attachment cid:media:... --output file.bin  # Dump attachment to file
harnx open attachment cid:media:...            # Open attachment in default viewer
harnx list sessions                            # List sessions
harnx compact session agent1 session1          # Compact session log
harnx interact list agent1 session1             # Show pending interactions as text
harnx interact answer agent1 session1 --id <id> --action deploy --data choice=prod --note "go"  # Answer one
harnx surface list agent1 session1              # Show published surfaces as text
harnx surface act agent1 session1 --id <id> --action deploy --data choice=prod --note "go"  # Act on one
harnx delete session session1 --agent myagent --cluster local  # Delete session
harnx list tools                               # List all available tools
harnx list tools "fs_*"                        # List tools matching selector pattern
harnx list tools --json                        # List all tools as JSON array
harnx info tool fs_read                        # View tool metadata and input schema
harnx info tool fs_read --json                 # View tool declaration as JSON
harnx call tool fs_read '{"path": "file.txt"}' # Call tool directly with JSON arguments
harnx call tool fs_read '{"path": "file.txt"}' --json  # Return full tool result as JSON
harnx -a agent1 call tool fs_read '{"path": "file.txt"}' # Call tool using agent allowlist
harnx call bash 'fs_read --path file.txt | grep error' # Run BashKit script with inferred tools
harnx call bash --tools 'fs_{read,write}' 'fs_read --path in.txt > out.txt' # Explicit tool selection
harnx -a agent1 call bash --tools fs_find 'fs_find --pattern "*.rs"' # Additive tool selection on named agent
harnx call bash --tools '' 'echo "pure shell"'  # Run script without starting tool servers
harnx --info                                   # View system info
harnx --rag rag1 --info                        # View RAG info

harnx --macro macro1                           # Execute macro 'macro1'
harnx --macro macro2 -- arg1 arg2              # Execute macro 'macro2' with args

output=$(harnx prompt --final-only -- "$input") # Return only the final response
harnx prompt --timeout-secs 30 --token-budget 100000 -- "Summarize system logs"
cat prompt.txt | harnx prompt                    # Read the prompt from stdin

harnx prompt -f a.png -f b.png diff images     # Use files

harnx prompt --tui -a agent1 -- Fix the bug    # Open the TUI and send this first
```

Free-form command-line text must be introduced by the `prompt` subcommand or
an explicit `--` separator. This keeps prompts such as `info` and `session`
distinct from CLI subcommands. Use `prompt` as the canonical syntax for piped
stdin and file-only input as well. Bare stdin and file-only forms remain
supported for compatibility.

Harnx reads stdin only when no prompt text is given. Prompt arguments leave
stdin unread, so a caller that keeps stdin open, such as an agent's shell tool,
a CI step or `ssh`, doesn't block. It also means `cat data.txt | harnx prompt
explain` sends just `explain`; attach data with `-f` instead. When harnx does
read the prompt from stdin and nothing arrives within five seconds, it says on
stderr what it is waiting for.

`harnx prompt --tui` opens the TUI, sends the prompt as the first message and
stays open. Add `--draft` to leave the text in the composer instead. With an
agent and no `-s`, it starts a new session. If you must pick an agent first, the
text waits in the composer. It is always sent as a message, even if it starts
with `.`. `--tui` doesn't read a prompt from stdin and can't be combined with
`--file`.

A program that starts the TUI can add `--session-file PATH` to learn which
session is open. harnx keeps `{"agent": "agent1", "session_id": "abc123"}` in that
file and replaces it when you switch sessions. `harnx prompt --tui -a agent1 -s
abc123` then opens the same session. The file doesn't exist until a session is
open, keeps the last one while none is, and has a null `agent` for a session
without a named agent.

For a normal one-shot prompt, Harnx writes the root agent and session heading
to stderr after creating the session. Delegations also write a start line, a
running status line every 10 seconds, and an immediate done or failed line.
Each status identifies the child agent/session and reports elapsed time,
input/output/cached tokens, and tool calls; concurrent children are tracked
independently. A tool call that runs past 10 seconds likewise gets a
`⋯ <tool> still running (<elapsed>)` line every 10 seconds.

When stderr is an interactive terminal, a new status line for the same child
or tool call overwrites the previous one if nothing else was printed in
between, so a long wait shows one updating line. A line asking for input
(`[sub-agent] awaiting ...`) and a final `done`, `failed` or `cancelled` line
stay on screen. Output piped
or redirected to a file, and output on Windows, keeps one line per update; set
`TERM=dumb` to get that on a terminal too.

`--final-only` suppresses the root heading, delegation status, and all other
startup/progress output. On success, stdout contains only the final response,
which makes the mode safe for command substitution and pipelines.

Ctrl+C during a one-shot prompt appends an interrupt to the session log and
exits as soon as the broker acknowledges that append. The CLI does not wait for
the worker to stop its tools or wind the turn up; the worker does that on its
own, and tying the exit to it would make a dead worker hang the terminal. A
one-line summary on stderr says whether there was a turn to stop, and an append
that fails is reported as an error rather than a silent exit. A `--timeout-secs`
expiry interrupts the same way but keeps its own [exit contract](run-limits.md#limit-exhaustion-behavior).

## Shell Integration

Simply type `alt+e` to let `harnx` provide intelligent completions directly in your terminal.

Harnx offers shell integration scripts for bash, zsh, PowerShell, fish, and nushell. You can find them on GitHub at [https://github.com/dobesv/harnx/tree/main/scripts/shell-integration](https://github.com/dobesv/harnx/tree/main/scripts/shell-integration).

## Shell Autocompletion

The shell autocompletion suggests commands, options, and filenames as you type, enabling you to type less, work faster, and avoid typos.

Harnx offers shell completion scripts for bash, zsh, PowerShell, fish, and nushell. You can find them on GitHub at [https://github.com/dobesv/harnx/tree/main/scripts/completions](https://github.com/dobesv/harnx/tree/main/scripts/completions).

## Use Files & URLs

The `-f/--file` flag can be used to send files to LLMs.

```
# Use local file
harnx prompt -f data.txt
# Use image file
harnx prompt -f image.png ocr
# Use multiple files
harnx prompt -f file1 -f file2 explain
# Use local dirs
harnx prompt -f dir/ summarize
# Use remote URLs
harnx prompt -f https://example.com/page summarize
```

## Run Server

Use standalone `harnx-serve` binary for HTTP server mode.

```sh
harnx-serve --addr 127.0.0.1:8000
Web UI:                http://127.0.0.1:8000/
Embeddings API (POST): http://127.0.0.1:8000/v1/embeddings
Rerank API (POST):     http://127.0.0.1:8000/v1/rerank
```

Open the Web UI URL in a browser (requires the web-ui assets — installed by
`cargo xtask install`, or pass `--web-assets <dir>`). The flag also reads
`HARNX_WEB_ASSETS` if unset; the harnx container image sets this env var
automatically. See [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)
for containerized deployments. The API lines below it are
POST-only endpoints for programmatic use. When binding to a wildcard host (e.g.
`0.0.0.0`), the printed URL uses loopback (`127.0.0.1`) so it's directly clickable.

Common flags:

```sh
harnx-serve --addr 0.0.0.0:8000
harnx-serve --public-url https://harnx.example.com
harnx-serve --public-url https://harnx.example.com --attachment-base https://harnx-files.example/ --attachment-addr 0.0.0.0:8001 --attachment-secret-file /run/secrets/attachment
harnx-serve --model claude:claude-sonnet-5-6
harnx-serve --dry-run
harnx-serve --agent-variable env production --agent-variable debug true
```

- `--public-url <URL>` (`HARNX_SERVE_PUBLIC_URL` / `serve_public_url`): Names the address a browser uses to reach the Web UI. `harnx-serve` records each session's Web UI address from it, and infers the address from request headers when it is unset. Required when `--attachment-base` is set.
- `--attachment-base <URL>` (`HARNX_SERVE_ATTACHMENT_BASE` / `serve_attachment_base`): Root origin (`https://.../` or loopback `http://.../`) of a second listener that serves non-allowlisted `/v1/cid` previews (such as `text/html`, `image/svg+xml`, `application/pdf`, and `application/octet-stream`) off the main origin. Requires `--public-url` (with a different hostname) and a signing secret. When set, startup also prints `Attachments:           <url>/` after `Web UI:`.
- `--attachment-addr <ADDRESS>` (`HARNX_SERVE_ATTACHMENT_ADDR` / `serve_attachment_addr`): Socket address the attachment listener binds to (default `127.0.0.1:8001`). Requires `--attachment-base`.
- `--attachment-secret-file <PATH>`: File holding the shared signing secret (at least 32 bytes after trimming, UTF-8, max 4 KiB). Overrides `HARNX_SERVE_ATTACHMENT_SECRET_FILE`; `HARNX_SERVE_ATTACHMENT_SECRET` sets the secret directly instead of a file (setting both is an error). See [Deploying harnx-serve](../deployment/serve.md#separate-attachment-origin) for cookie-isolation, ingress, and rollout requirements.

## Inspect Agents

Use `harnx info agent` to inspect rendered agent configuration.

Session IDs are local to an agent and case-sensitive. Different agents can each
use `review-12345`. Always supply the agent when addressing a session, including
`harnx --agent alpha --session review-12345 prompt "Continue the review"`,
`harnx delete session review-12345 --agent alpha --cluster local`, and the TUI
command `.info session alpha review-12345`. No agent is inferred for these commands.
For remote session inspection, use an explicit selector such as
`harnx info session alpha@prod review-12345`.

### `harnx info agent <name>`

Prints the fully-rendered agent configuration to stdout. This includes:
- YAML front-matter with package patches applied and `use_tools` shown faithfully: toolsets expand, and explicit tool names stay verbatim even when no local declaration exists (tool-server tools such as `bash_exec` or `fs_*` are declared by workers at runtime). Glob selectors (including `*`) stay in the list, followed by the tool names they match locally.
- The system prompt with all variables and templates (MiniJinja) interpolated.
