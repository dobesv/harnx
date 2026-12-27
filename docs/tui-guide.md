# TUI & Dot-Commands Guide

Harnx has two runtime modes:

- **CLI mode** – non-interactive, one-shot. Invoked when you pass a prompt, a file (`-f`), or STDIN. Runs the request and exits.
- **TUI mode** – interactive chat UI (ratatui-based). Entered by running `harnx` with no prompt or input, or `harnx prompt --tui` to start with a prompt. Inside the TUI you type messages or `.`-prefixed **dot-commands**.

There is no readline-based REPL.

## TUI Features

- **Tab Autocompletion** for dot-commands:
  - `.<tab>` to complete command names.
  - `.info tool <tab>`, `.list tools <tab>`, `.call <tab>` (completes `tool` and `bash`), and `.call tool <tab>` to complete allowed tool names in the active session.
  - `.model <tab>` to complete chat models.
  - `.set <tab>` to complete config keys.
  - `.set key <tab>` to complete config values.
- **Multi-line input** via paste (bracketed-paste terminals) or `Shift+Enter` / `Ctrl+J` to insert a newline.
- **History:** `↑` / `↓` to navigate prior submissions.
- **Attachments:** `Ctrl+O` opens a file picker (`fzf --multi` by default) to attach files to the next message. Install `fzf` or set `HARNX_ATTACHMENT_PICKER` to another picker command that prints one selected file path per line. Paths are relative to the TUI's working directory; spaces are preserved. Picker cancellation leaves your draft intact.
  - Pending attachments appear above the input. Press `↑` from the first input line to select the last attachment, then use `↑` / `↓` to navigate. `↑` past the first attachment enters the transcript; `↓` past the last attachment or `Esc` returns to your draft.
  - Press `Enter` to preview the selected file (text, or metadata for binary files). Press `d` or `Delete` while selected or previewing to remove it, then `y` to confirm. `Enter`, `n`, or `Esc` cancels removal.
  - Sending the message includes the pending files. Pending attachments stay local to this client until sent. `.attach <path>`, `.detach`, and `.detach <name>` remain available.
  - **Pasted images** are attached when your terminal pastes them as file paths, as Orca does for a clipboard image. The paste must contain only absolute paths of existing PNG, JPEG, WebP or GIF files. Several paths at once also work; shell-quote any that contain spaces. Any other paste is treated as ordinary text.
  - **Large pastes** (more than 8 lines or more than 512 characters) are automatically saved as a text attachment instead of being inserted inline. Smaller multi-line pastes are inserted directly into the input.
- **Sub-agent monitoring:** Delegated child sessions appear as compact rows with
  running, done, or failed status, elapsed time, input/output/cached tokens, and
  tool-call count. Running rows use the normal animated spinner and advance the
  elapsed time locally between progress snapshots; terminal rows freeze at the
  completed duration. Focus a row with normal transcript `↑` / `↓` navigation
  and press `Enter` to open the child's complete transcript fullscreen.

### Selecting and copying text

Hold **Shift** while dragging with the mouse to select text, then use your
terminal's copy shortcut or context menu. This works in Kitty and the JetBrains
IDE terminal; other terminals may use a different modifier to override mouse
capture.

Harnx enables mouse capture for wheel scrolling, so ordinary clicks and drags
are sent to Harnx instead of selecting text in the terminal. Holding Shift lets
the terminal handle selection. To copy the entire last response, use `.copy`.

### Opening links

Web links (`http` and `https`) are clickable in terminals that support OSC 8
hyperlinks, including labelled ones that don't show their URL. Because Harnx
captures the mouse, some terminals open a link only with a modifier held:
`Shift`+click in Kitty and WezTerm, `Cmd`+click in iTerm2. tmux passes links
through from version 3.4, if its `terminal-features` option includes
`hyperlinks` for your terminal:

```tmux
set -as terminal-features ",*:hyperlinks"
```

Links also get a `→` row of their own below the message or tool result, or at
the end of a `cid:` document, which works from the keyboard in any terminal (see
the next section). The row shows the whole URL, up to 65,535 lines, and wraps it
without adding spaces, so terminals that detect URLs in plain text can find it
too. URLs over 2,083 bytes (as given or encoded) don't get a hyperlink, but
their `→` row still opens them from the keyboard.

While a message is still arriving, a plain URL becomes clickable once whitespace
follows it, and a reference link (`[text][ref]`) once the message is complete.
File paths, `cid:` URLs and other non-web links aren't clickable. Open a
`cid:` URL with `Enter` on its `→` row.

Harnx adds no hyperlinks in tool approval dialogs, because a link's text could
hide where it goes. Your terminal may still detect a URL shown there and make it
clickable.

### Transcript and sub-agent navigation

When the input is blank, `↑` enters transcript navigation. Press `Esc` in the
composer to unfocus the input and enter transcript navigation even with an
in-progress draft (after dismissing completions or clearing inline selection);
`Esc` again (or `↓` past the last item) returns to the input with your draft
intact. Use `PgUp`/`PgDn` (or `g`/`G`, `Home`/`End`) to scroll in transcript
navigation. Navigable rows
include user and assistant messages, tool calls, compaction markers,
sub-agent sessions, and markdown links. Press `Enter` on a focused sub-agent
row to open it in the fullscreen transcript surface. On a compaction marker,
`Enter` opens the archived history view (pre-compaction messages). On a markdown link,
`Enter` opens the URL in your default browser (`http`/`https`). Plan and text
`cid:` URLs open in a fullscreen document viewer, except HTML attachments:
HTML is written unchanged to a temporary `.html` file and opened in the system
default application for `.html` files (which may be an editor rather than a
browser, depending on OS file associations). Harnx adds no wrapper or execution
restrictions, so in a browser the file keeps its own JavaScript and policies
under normal browser rules for local files. Opening HTML from a plan leaves its
document selection and navigation history unchanged. Image and binary attachments
open in their system application.

While a row is focused, these action keys apply to it (`Shift+↑` / `Shift+↓`
extends the selection to a range of rows):

- `e` — edit the selected user message in your editor. Only user messages can
  be edited, one at a time.
- `d` or `Delete` — delete the selection (asks for confirmation first). A tool
  call and its tool results are deleted together.
- `r` — rewind the session to the selected item (asks for confirmation
  first): everything after that entry is dropped. For a multi-row selection,
  the rewind target is the earliest selected row, so later selected rows are
  dropped too. Rewinding to a tool round keeps the whole round — calls and
  results.
- `c` — copy the focused row to the clipboard.
- `i` — insert the focused row's text into the input composer.

When an action cannot apply to the selection (for example, `e` on an assistant
message), a notice appears in the footer instead of nothing happening.

### Reading while a confirmation is pending

While a middleware confirmation tray is open, the transcript stays readable:
press `Esc` (or `↑` from an empty note) to browse the transcript and linked
documents with the usual navigation keys. Your typed note and composer draft
are preserved and restored when you come back. Browsing is read-only while a
request is pending — editing, deleting, rewinding, inserting into the composer,
opening surfaces, and switching sessions are refused with a footer notice, and
`Ctrl+D` answers nothing while reading (press `Esc` to return to the tray
instead). `Ctrl+C` keeps its usual interruption behavior.

`Enter` in a read view opens items, documents, and links; it never approves the
pending request. When a request arrives while you are already reading, the open
view keeps focus and the tray shows only a one-line pending hint at the bottom.
Answering a child from an open child view (`a`) instead shows the tray at the
bottom of the screen with the child view above it; `Esc` resumes that view.

When you return to the tray from reading — including after a transcript refresh
closes the last view — decisions stay refused until two seconds pass without
any keypress or paste, so a held `Enter` cannot cross from reading into an
approval. The tray footer counts that window down. If a refresh removes the row
you were browsing, an open document, archive, or child view stays up; only when
no view survives does the tray return.

In the `cid:` document viewer, `Tab`/`↓` selects the next link and
`Shift+Tab`/`↑` selects the previous link. Press `Enter` to follow the selected
link. `Backspace` or `Esc` returns to the previous document, then closes the
viewer at the start of its history. Use `PgUp`/`PgDn`, `Home`/`End`, or
`g`/`G` to scroll. Documents render as formatted Markdown: adjacent blocks
(headings, paragraphs, lists, code, quotes, tables) are separated by one blank
row and nested lists keep their indentation. When the viewport allows, the
document is inset with two blank columns on each side and one blank row below
the top border, with the scrollbar at the far right, outside those margins;
on tiny terminals the margins shrink so at least one content column and row
remain. The `→` rows at the end use the full width, scrollbar column included, so
that nothing gets between the parts of a long URL.

Inside a child transcript:

- `↑` / `↓` moves between navigable rows and keeps the focused row visible.
- `Enter` opens full details for a regular row or drills into a focused nested
  sub-agent session.
- `PgUp` / `PgDn` or mouse-wheel scrolling moves through the displayed child.
- `Esc` returns to the parent transcript one level at a time.

Inside an archived history view:

- `↑` / `↓` moves between navigable rows and keeps the focused row visible.
- `Enter` opens an earlier archive only when focused on a compaction marker; it
  does nothing on other rows.
- `PgUp` / `PgDn` or mouse-wheel scrolling moves through the displayed history.
- `Esc` returns to the previous archive level.

Child activity is monitored separately from the root turn, so it does not
change the root input, busy indicator, or streaming message. Completed child
views remain available while the same root session is selected; switching the
root agent/session closes all child monitors and clears those views.
Each delegation has its own row and progress counters, so prompting an existing
child session again does not overwrite the earlier invocation's summary.

### Agent and session pickers

When `harnx` starts without an active agent or you run `.agent`, the agent
picker opens immediately with the agent list. While the filter query is empty,
a **Resume session:** section fills in above **Or pick an agent** with up to
five recent sessions matching the current directory (for local agents) or the
current repository and branch. Each suggestion starts with the name of a
selectable assistant, including its cluster suffix when shown in the agent
list. Press Enter to switch to that agent and session in one step. Typing
filters the agents and hides suggestions until you clear the query.

Both pickers show the session ID and title together, with the repository and
branch on a second line when available. The arrow keys move one session at a
time. An ellipsis marks text that exceeds the terminal width.

Both the resume section and the `.session` picker prefix matching sessions with
`◆` (alongside `●` for unread sessions). Only sessions with recorded
[tool execution context](nats/tool-context.md) from running a bash or
filesystem tool can match; sessions without recorded context remain available
in `.session`.

## Dot-Commands

### `.model` - change the current LLM

```
openai:gpt-6.2-sol  922000 /   128000  |       2 /     10    👁 ⚒
|                   |            |             |       |     |  └─ support function callings
|                   |            |             |       |     └─ support vision
|                   |            |             |       └─ output price ($/1M)
|                   |            |             └─ input price ($/1M)
|                   |            |
|                   |            └─ max output tokens
|                   └─ max input tokens
└─ model id
```

### `.prompt` - set a temporary agent using a prompt

`.prompt` creates a temporary agent from an inline prompt without persisting it to a file.

### `.session` - session management

```
.session                 Open the session picker
.session <agent> <id>    Switch to an explicitly identified agent session
.empty session           Clear session messages
.compact session         Compact session messages using configured compaction agent (local and NATS-backed sessions)
.info session <agent> <id> [--format text|yaml|json] Show session metadata in overlay
.dump session <agent> <id> [--format text|yaml|json] Show session transcript dump in overlay
.edit message <n>        Edit a session log entry by sequence number
.edit message <n>-<m>    Edit a range of session log entries
```

Sessions persist automatically in NATS, so there is no command to save one.

Use `.compact session` to summarize earlier messages and reduce transcript size. On NATS-backed sessions, it delegates compaction to the leased worker and updates the view once committed.

### `.agent` - agent management

```
.agent                   Switch to an agent
.info agent [<name>]     Show rendered agent in overlay
.edit agent              Edit agent .md file
.save agent [name]       Save current agent to file
.starter                 Use a conversation starter
```

### `.rag` - chat with documents

```
.rag                     Initialize or access RAG
.edit rag-docs           Add or remove documents from an existing RAG
.rebuild rag             Rebuild RAG for document changes
.sources rag             Show citation sources used in last query
.info rag                Show RAG info (in transcript)
.exit rag                Leave RAG
```

### `.macro` - execute a macro

```
.macro test-function-calling
.macro within-agent todo list all my todos
```

### `.file` - read files and use them as input

```
Usage: .file <file|dir|url|%%|cmd>... [-- <text>...]

.file data.txt
.file %% -- translate last reply to english
.file `git diff` -- generate git commit message
.file config.yaml -- convert to toml
.file screenshot.png -- design a web app based on the image
.file https://ibb.co/a.png https://ibb.co/b.png -- what is the difference?
.file https://github.com/dobesv/harnx/blob/main/README.md -- what are the features of Harnx?
```

### `.continue` - continue previous response

This command is often used to resume generation that was interrupted due to the response exceeding the length limit.

### `.regenerate` - regenerate the response

If the response is interrupted or unsatisfactory, you can regenerate it with `.regenerate`.

### `.copy` - copy last response

### `.set` - adjust runtime settings

```
.set <tab>
.set max_output_tokens 4096
.set temperature 1.2
.set top_p 0.8
.set dry_run true
.set stream false
.set save true
.set function_calling true
.set use_tools <tab>
.set bash_tools <tab>
.set compress_threshold 1000
.set rag_reranker_model <tab>
.set rag_top_k 4
.set highlight true
.set title My Custom Session Title
```

`.set title <text>` sets a title for the current session. The text may contain
spaces. Setting a title manually freezes automatic title regeneration for the
rest of the session. See the [Configuration Guide](configuration/behavior.md#session-titles)
for automatic title generation (`title_agent`, `title_update_threshold`).

### `.edit` - modify config/agent/rag-docs/messages

```
.edit config             Modify configuration file
.edit agent              Edit agent .md file
.edit rag-docs           Add or remove documents from an existing RAG
.edit message <n>        Edit a session log entry by sequence number
.edit message <n>-<m>    Edit a range of session log entries
```

### `.delete` - delete agents/sessions/RAGs

### `.info` - display system/session/agent/RAG info

The `.info agent`, `.info session`, and `.dump session` commands display detailed information in a fullscreen scrollable overlay. Press `Esc` to close, and use arrow keys or `PgUp`/`PgDn` to scroll.

- **`.info agent [<name>]`**: Shows the fully-rendered agent configuration (patches applied, prompt interpolated, and tools expanded). Tool selectors are shown verbatim — toolsets expand, and glob selectors (including `*`) stay in the list alongside the tool names they match locally, because tool-server tools are only enumerated by workers at runtime.
  - If `<name>` is omitted, it defaults to the active agent.
  - **Note:** This replaces the old raw source view. To view the raw agent file, use `cat ~/.config/harnx/agents/<name>.md`.
- **`.info session <agent> <id> [--format text|yaml|json]`**: Shows session metadata in an overlay (model, token usage, variables, etc.).
  - Both arguments are required, even when a session is active. Use `agent@cluster` for a remote agent.
  - Does **not** include the transcript or system prompt, and does **not** launch MCP servers.
  - Defaults to `text` format. Accepts `--format yaml` or `--format json`.
- **`.dump session <agent> <id> [--format text|yaml|json]`**: Shows the full session transcript dump in an overlay.
  - Both arguments are required, even when a session is active.
  - Defaults to `text` (human-readable formatting). Supports `--format yaml` and `--format json` (JSONL).
  - For compacted sessions, text output shows marker → kept messages → later activity. Archived
    history is not shown inline.
- **`.info`**, **`.info rag`**: These commands continue to append information directly to the chat transcript.
- **`.info tool <name>`**: Formats the metadata and parameter schema for an allowed tool and appends it to the chat transcript.

### `.call` / `.info tool` / `.info tools` / `.list tools` - inspect and call tools

Inspect available tools and execute tools directly without triggering an LLM inference turn:

```text
.info tool <name>              Inspect metadata and schema for an allowed tool
.info tools                    List allowed tools in the active session (alias of `.list tools`)
.list tools [pattern]          List allowed tools in the active session
.call tool <name> <args-json>  Invoke an allowed tool directly with JSON arguments
.call bash <script>            Run a BashKit script on the session's tool selection
```

- **Active session scoping**: These commands operate against the active session's allowed tools (reflecting the active agent's allowlist, package, and toolsets), rather than a global wildcard inventory. If no session is active, or if a tool is not permitted in the current session, the command reports an error.
- **`.info tool <name>`**: Formats the tool description, runtime metadata, and input parameter schema as readable text and appends it to the chat transcript.
- **`.info tools`**: Alias of `.list tools`. Lists the allowed tools of the active session — including tool-server tools such as bash/fs tools, which only the worker can see. Without an active session the command reports an error.
- **`.list tools [pattern]`**: Lists allowed tools matching the optional glob pattern (e.g. `.list tools fs_*` or `.list tools`). Appends the formatted list to the chat transcript.
- **`.call tool <name> <args-json>`**: Invokes the tool with `<args-json>`. Unlike CLI execution, `<args-json>` inside the TUI is parsed as the raw remainder following the tool name, preserving interior spaces, quotes, and newlines without shell escaping.
- **`.call bash <script>`**: Runs an ad-hoc BashKit script against the active session's tool selection without triggering an LLM inference turn.
  - **Raw remainder parsing**: Consumes the entire line after `.call bash ` as the raw script, preserving quotes, spaces, and newlines without shell escaping. No stdin, file, or multiline input flags.
  - **Session tool selection**: Operates against the union of the active session's configured `use_tools` ($U$) and `bash_tools` ($B$), admitting `Resolve(U ∪ B)`. The TUI does not accept `--tools` flags and does not perform static inference. Disabling tool use in the session request or worker configuration means the worker admits no inner tools regardless of `use_tools` or `bash_tools`; pure shell still runs.
  - **Inner tool parameters**: Inner tools are schema-derived and require named `--<param>` options (such as `fs_read --path <file>`). Schema parameters have no single-dash short aliases (`-p`). Inner commands accept `-o json` or `-o text` to control output rendering. Positional tool arguments are not supported.
  - **Scoped operator consent**: Inner tool calls run under operator consent; middleware `confirm` prompts inside scripts fail closed because interactive confirmation cannot be answered inside a script. Middleware `deny` decisions block the command with the reason on stderr; no JSON result is returned to the script. Excluded control tools (`bash`, `switch_agent`, `ask_user`, `*_session_handoff`) cannot be invoked. Delegated child sessions retain their normal confirmation and interaction policies.
  - **Output**: Script results and diagnostics append to the chat transcript as system items. If the script fails or exits with a nonzero status, the transcript displays the failure and script exit code.
  - **Worker version**: `.call bash` executes on the active session's worker. A worker built before Bash support rejects the command with a clean error instead of executing it, so upgrade and restart workers together with the frontend when deploying this feature.
- **Background execution and cancellation**: Tool commands execute as asynchronous background tasks. The input composer remains responsive during execution, and pressing `Ctrl+C` cancels in-flight execution cleanly without modifying the durable session transcript.
- **Output**: Tool results and diagnostics are appended to the chat transcript as system items. The call does not initiate an LLM model turn or record assistant messages.
- **Scoped consent**: Direct invocation runs with root operator consent. When tool middleware requests confirmation (`confirm`), the root operator call auto-approves under operator origin. Middleware `deny` decisions, argument transformations, and input validations are strictly enforced. Nested tool calls initiated by delegated child agents do not inherit root consent and present the standard confirmation modal.

### `.exit` - exit the current scope

```text
.exit rag                Leave RAG
.exit                    Exit the interactive session
```

### `.help` - show help guide
