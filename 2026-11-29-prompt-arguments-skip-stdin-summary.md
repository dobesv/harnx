# Don't read stdin when the prompt is given as arguments: work summary

Written at delivery from the session that did the work, issue #3121 and the branch's commits; no plan was written before the work.

## Goal

`harnx prompt "some text"` hung forever when stdin was a pipe or socket nobody closes, the normal case under an agent's shell tool, CI steps, systemd units, `ssh host harnx prompt ...` and editor integrations. `Cli::text` read a non-terminal stdin to EOF before checking whether prompt arguments were present, then threw the stdin text away. Nothing on screen said harnx was waiting, and the only workaround was `< /dev/null`.

## What was done

- `Cli::text` now checks prompt arguments first, from `harnx prompt ...` or a bare `harnx -- ...`. When any are present it returns them and never touches stdin.
- Without prompt arguments, a non-terminal stdin is still read to EOF, so `echo hi | harnx prompt` keeps working. The read lives in `crates/harnx/src/cli/stdin_prompt.rs`. A notifier thread waits on a channel for the first `read()` to return. If five seconds pass without one, it prints a single stderr line explaining what harnx is waiting for and how to avoid it.
- `test_utils::interrupt` gained `spawn_prompt_with_piped_stdin`, which shares a base command with the existing one-shot spawner.
- `docs/cli/usage.md`, the README input table and a changeset describe the rule.

## Verification

- Unit tests in `cli/stdin_prompt_tests.rs`: prompt arguments never call the stdin reader; stdin is trimmed, and blank stdin means no prompt; ready input gets no notice; silent input gets the notice and is still read; invalid UTF-8 is an error.
- End-to-end tests in `tests/it/stdin_prompt_e2e.rs` run the real binary against the mock OpenAI server. One holds stdin open with prompt arguments, the other pipes a prompt without arguments. Against the original `cli.rs`, the open-stdin test timed out at 30 s and the piped test passed. Both pass with the fix and passed 20 of 20 stress runs.
- Full required pipeline on the rebased branch: workspace build, fmt, Clippy with `-D warnings`, nextest over the affected packages (`harnx`, `harnx-a2a-server`, `harnx-runtime`: 4120 passed), rustqual (no new findings), changeset check.
- Independent review by Gemini (`gemini-4-hydrogen`) through Open Code Review: no findings on the three production files. OCR's defaults excluded the tests and docs.

## Decisions

- **Prompt arguments win and stdin stays unread, even when both are present.** The alternative was to combine piped data with argument text (`cat file | harnx prompt summarize`), which the issue called reasonable. The agent decided against it, because reading stdin whenever arguments are present brings back the hang for callers that leave stdin open. Today's behaviour already dropped the piped text, so nothing changes there, and the docs now point to `-f` for attaching data.
- **Without arguments, piped stdin is still read to EOF; there is no `-`/`--stdin` opt-in.** Decided by the agent, because the issue required that scripts piping a prompt with no arguments keep working.
- **The wait notice fires once, after 5 s, only if the first read hasn't returned.** A producer that has already sent data gets no notice even if it is slow to close. Decided by the agent. A short delay avoids noise for normal pipes, and keying on the first read avoids false alarms for slow producers.
- **The stdin reading moved out of `cli.rs` into `cli/stdin_prompt.rs`.** Decided by the agent after rustqual flagged `cli.rs` at 320 production lines against its 300-line module limit.

## Learnings

- `std::process::Command::output()` gives the child a null stdin, which reads as an immediate EOF. That is why none of the existing CLI tests caught the hang; reproducing it needs `Stdio::piped()` with the parent holding the write end open.
- `Cli::text` was compiled into both the `harnx` library and the `harnx` binary, so its unit tests run twice under nextest, once per target.
