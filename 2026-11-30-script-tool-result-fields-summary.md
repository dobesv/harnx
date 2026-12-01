# Script tools declare their result fields: work summary

Written at delivery from the conversation, the branch's commits and diff, and issue #3066; no plan was written before the work.

## Goal

Issue #3066: a custom script tool could not say what its result contains. Native tools declare a result schema (`ToolSpec::with_output_schema`) and a shell form (`ToolSpec::with_script_output`), so inside a `bash` script `help <tool>` lists their fields and their commands print a chosen field, send notes to stderr and set an exit status. A script tool had neither, so a model calling it from a script had to guess its keys. The issue also listed two rough edges of `output: json`: Python in the `bash` tool got an array or a scalar as JSON text, and an object with a `content` array or a `structuredContent` key was silently read as an MCP envelope.

## What was done

- `ScriptToolDefinition` (`crates/harnx-core/src/script_tool.rs`) gained `output_schema` (a JSON Schema object, declared only) and `script_output` (the native `harnx_toolset::ScriptOutput` mapping). Both require `output: json` or the new `output: mcp`. The runtime loader compiles `output_schema` to reject an invalid schema.
- `output: mcp`: the body prints an MCP tool result, a `content` array and an optional `structuredContent` object. A direct call drops `structuredContent`, so the model reads only `content`; a script caller gets both. Any other shape is a recoverable tool error.
- The script-tool provider now knows whether its caller asked for a structured result (`ToolCallOrigin::structured_result`). For such a caller an `output: json` value other than a string is returned as `{"content": [], "structuredContent": value}`, so the command layer applies the mapping and Python in the `bash` tool gets arrays and numbers as values. Direct calls are unchanged.
- `with_script_tool_shapes` in `crates/harnx-runtime/src/tool.rs` adds the round's script tools' schema and mapping to the `bash` tool's command specs; a base tool's shape wins a collision.
- Docs (`docs/script-tools.md`, `docs/development/script-tools.md`), a changeset, and a note in `docs/development/quality.md`.

## Verification

- `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`: clean apart from manifest warnings already on main.
- `cargo nextest run` over the `cargo xtask affected` selection: 9586 passed.
- The 8 new tests (definition parsing, outcome shaping, and three integration tests through the real round context with the `bash` tool) passed `--stress-count=20`.
- `cargo xtask quality`: no new findings. `python3 scripts/check_changesets.py`: OK.
- Both new examples in `docs/script-tools.md` were run in a temporary test and print what the docs say.
- An independent review with Gemini (`gemini-4-hydrogen` through Open Code Review) of the 7 changed source files reported no findings.

## Decisions

- **An MCP envelope is opt-in through a new `output: mcp` mode; under `output: json` every printed value is plain data.** Alternatives considered: treat any object with a `content` array as an envelope, always treat output as data with no envelope, or reject envelope-shaped objects. The developer first picked envelope support, then asked that a script returning a content array declare it explicitly, which led to `output: mcp`. Reason: an inferred envelope silently changes what a body's output means; MCP's own `outputSchema` describes `structuredContent`, so `output_schema` means the same thing in both modes.
- **The provider shapes the result for script callers instead of changing `python_value` in harnx-script.** The agent decided. Changing `python_value` would change Python results for every native tool that returns a bare value; wrapping only script-tool results in `structuredContent` fixes arrays and scalars and lets the existing mapping code apply unchanged.
- **A JSON string result stays bare for script callers.** The agent decided. Wrapping it would make the command print `"abc"` with quotes where it printed `abc` before.
- **`script_output` is strict at load although `ScriptOutput` tolerates unknown keys.** The agent decided. Tool servers may be newer than the worker reading their mapping, so the shared type stays tolerant; a local definition should fail on a misspelled key instead of quietly printing the whole object.
- **`output_schema` is compiled at load but results are never validated against it.** The agent decided, following the issue's "declare only" scope; compiling catches a schema `help` would describe wrongly.
- **`python_script` moved from `provider.rs` to `python.rs`.** The agent decided, to keep `provider.rs` under rustqual's 300-line module limit; the function wraps a Python body, which `python.rs` already handles.

## Learnings

- A tool's whole output value reaches the model (for example the Bedrock client sends `tool_result.output` as one `json` block), so returning an envelope with both `content` and `structuredContent` from a direct call would have shown the model both. That is why a direct `output: mcp` call drops `structuredContent`.
- The command layer's output mapping (`harnx_script::commands::mapping::apply`) applies only when a result has an object `structuredContent`; a plain object result is printed whole and never mapped.
- rustqual's `srp_module` limit leaves comments out of its count, so deleting comments does not clear it; recorded in `docs/development/quality.md`.
- `cargo xtask affected` and `cargo xtask quality` create git worktrees and must run outside Claude Code's sandbox.
