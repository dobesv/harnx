# Script bash tool takes env for passing text into a script: work summary

Written at delivery from the working session, issue #3103, and the branch's commits and diff; no plan was written before the work.

## Goal

Issue #3103: any text an inner tool needs had to be written inside the `bash` script, so a long or quote-heavy string (a delegation prompt for `session_send`, file content for `fs_write`, the two texts of an `fs_edit`) had to survive shell quoting. The issue asked for an `env` parameter on the script-mode `bash` tool so such text arrives as an ordinary JSON string and is used as `"$NAME"`. It is a precondition for moving the large sub-agent session tools out of `use_tools` and into `bash_tools`.

## What was done

- `harnx-script` gained `ScriptEnv`, a list of variables whose only constructor validates them, and `ScriptRequest.env`. `BashKitBackend` exports the variables through the BashKit builder before its own settings.
- The runtime's `bash` provider parses `env` (`[{name, value}]`, nullable), turns it into a `ScriptEnv`, and fails with a recoverable error before the script starts when a name or value is bad.
- The synthesized `bash` declaration declares `env` in a strict-mode-compatible shape and gained a call template: the script in a code block, then `env: NAME (N chars)` for each variable, never the value.
- The model-facing script guide gained a line on passing text through `env`. The guide was then trimmed by about a third (estimated 1,496 to 992 fixed tokens): the full builtin list became one sentence of notable commands, and standard Bash idioms and operator-facing limits were dropped.
- Docs (`docs/agents/tools.md`) and two changesets.

## Verification

- `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo nextest run` over the 19 packages `cargo xtask affected` selected, after rebasing onto `main`: all 7,283 passed. An earlier run before the rebase failed once on `bashkit_backend::tests::host::python_host_wait_observes_inclusive_deadline_and_cancellation`, a 2–3 s deadline test whose only change was an added `env: Default::default()` line; it passed 20/20 under `--stress-count=20` and in the later full run.
- The 17 added or changed tests: 20/20 under `--stress-count=20`.
- `cargo xtask quality` against the base: no findings added. `scripts/check_changesets.py`: OK.
- Independent review by Gemini (`gemini-4-hydrogen`) through Open Code Review over the 14 production files: no findings. It ran before the #3110 re-integration, whose edits were small and were not re-reviewed.
- After rebasing onto #3110: build, fmt, clippy clean; all 7,304 tests in the 19 affected packages passed; the quality gate added no findings and resolved one.
- New tests: `ScriptEnv` validation; values with quotes, backticks, `$`, newlines reach Bash, plain Python and the tool-prelude Python unchanged; the provider passes values to inner tool arguments and rejects bad env before running anything; the call template shows names and sizes; the env schema stays strict in `openai_strict`.

## Decisions

- **`env` is a list of `{name, value}` objects, nullable.** A map was the alternative; the issue chose the list for OpenAI strict mode and for consistency with #3100–#3102. Decided in the issue by the developer.
- **Reject names the shell or BashKit uses: `BASHKIT_*`, `BASH_*`, and a fixed list (`IFS`, `PATH`, `PWD`, `HOME`, `USER`, `RANDOM`…).** The issue left open whether `IFS` and `PATH` may be set. Decided by the agent: BashKit reads `BASHKIT_ALLOW_INPROCESS_SQLITE`, `BASHKIT_UNSAFE_LOGGING` and similar from this same environment, so allowing that prefix would let a model switch on interpreter features; the shell-managed names would change how the script runs or be overwritten.
- **Validation lives in a `ScriptEnv` type in `harnx-script`, not in the runtime provider.** Decided by the agent so every caller of the backend gets it, not only the `bash` tool.
- **Values containing NUL are rejected.** Decided by the agent; a shell variable can't hold one.
- **No Python-specific code.** The issue said embedded Python can't read environment variables; BashKit's `os.getenv` already reads exported variables, which tests now pin. Decided by the agent from that finding.
- **The call template replaces the YAML fallback for every `bash` call, not just calls with env.** Decided by the agent; the template shows the script as code plus the output options, following `bash_exec`'s template.
- **Reloaded TUI history keeps the YAML fallback.** Frontends never synthesize the `bash` declaration, so history rows don't get the template; this predates the change and was left out of scope by the agent.
- **The guide was trimmed by leaning on what a model already knows about Bash.** Asked for by the developer after the env line pushed the guide over its token cap; the cuts were chosen by the agent. The builtin list, added on purpose in #2621, is the largest cut; a missing command costs the model an exit 127. The test cap went from 1,500 to 1,100.
- **Waited for #3110 and re-integrated on top of it rather than opening the PR first.** Decided by the developer, since #3110 moved the script guide into system-prompt instructions and edited the same declaration. After the rebase the agent renamed the guide's "this tool's env" to "the bash tool's env parameter", pointed the `script` parameter's description at the code mode instructions instead of "this tool's description", corrected the agent docs on where the guide now lives, and moved the parameter schema into `bash_parameters()` to keep `synthesize_bash_declaration` under rustqual's function-length limit.
- **Out of scope:** flat scalar inputs for the session tools' object parameters (`--wait` and similar), whether the model learns user-supplied attachment CIDs, and mounting plan documents. Deferred by the agent.

## Learnings

- `bashkit::BashBuilder::env` sets exported variables, and BashKit's Python `os.getenv` reads exported variables only, not shell locals.
- BashKit takes feature switches (`BASHKIT_ALLOW_INPROCESS_SQLITE`, `BASHKIT_UNSAFE_LOGGING`) from the same environment map scripts see, so any caller-controlled environment has to block that prefix.
- Under MiniJinja's `Chainable` undefined behavior, `args.x is not none` is true for a missing `x`; use `is number` (or `is defined and ...`) for optional numeric arguments in call templates.
- The guide's fixed text was at 1,496 of a 1,500-token cap before this change, so any addition needed either cuts or a higher cap.
- The issue says an attachment path needs quoting because a CID contains colons; colons aren't special in Bash, so that reason is wrong, though quoting paths is still good practice.
