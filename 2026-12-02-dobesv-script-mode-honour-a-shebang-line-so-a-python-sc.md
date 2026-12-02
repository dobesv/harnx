# Script mode: honour a shebang line so a Python script runs as Python

## Summary

Script-mode `bash` tool detects a first-line shebang: `python`/`python3` runs the script as Python (embedded Monty, `tools` available), `bash`/`sh` or none runs as Bash, and other interpreters fail before running.

The script-mode `bash` tool previously ran its `script` argument as Bash no matter what the first line said. Models often send Python programs starting with `#!/usr/bin/env python3`; Bash treated the shebang as a comment, ran `import` as a command, and failed with exit 127 (`no such command 'import'; run 'tools' to list`). In 360 sampled Pantheon sessions, 16 of 92 failed scripts were this pattern, and no shebang script ever succeeded.

This change makes the `bash` tool honour a shebang on the script's first line, the way a kernel does for an executable file: Python interpreters run the whole script as Python in the embedded interpreter, with `tools` available; `bash`/`sh` or no shebang run as Bash as before; any other interpreter fails up front with a clear recoverable error.

## Issue

https://github.com/dobesv/harnx/issues/3197 (found while sampling sessions for #2830).

## Context

### Goals and Non-Goals

Goals:

- **R1** — If the script's first line is a shebang naming `python3` or `python`, either directly (`#!/usr/bin/python3`, `#!/usr/bin/python`) or through `env` (`#!/usr/bin/env python3`, `#!/usr/bin/env -S python3 -u`), the whole script runs as Python in the embedded interpreter. Behaviour matches running the same body via `python3 <<'PY' ... PY`: `tools.NAME(...)` works when the provider has tools, variables from the tool's `env` parameter are visible through `os.getenv`, and the run filesystem, `/tmp` cwd, `/attachments` mounts, limits, and timeout are unchanged.
- **R2** — A shebang naming `bash` or `sh` (`#!/bin/bash`, `#!/bin/bash -e`, `#!/usr/bin/env bash`), or no shebang at all, runs as Bash as before.
- **R3** — A shebang naming any other interpreter (`node`, `perl`, `ruby`, `python3.11`, ...) fails before any part of the script runs, with a recoverable tool error naming the offending interpreter and the supported ones (`bash`, `sh`, `python3`, `python`).
- **R4** — Python traceback line numbers match the line numbers of the script as sent (line 1 being the shebang), both when the provider has tools (prelude present) and when it has none.
- **R5** — The `bash` tool's description (system-prompt text and the `script` parameter text) states that a `#!/usr/bin/env python3` first line runs the script as Python, within the existing token budget (`fixed_tokens < 1100`).

Non-goals:

- Sniffing Python without a shebang (e.g. a first line of `import ...`).
- Changing `BashKitBackend::execute` or other backend callers (custom script tools, script middleware, event hooks).
- Files executed by path inside the script filesystem (`./step.py`, `/tmp/run.sh`), which BashKit already dispatches by shebang.
- A `harnx validate` warning for custom script tool bodies whose shebang disagrees with their declared language (deferred to follow-up).
- Forwarding interpreter arguments to the interpreter, config knobs, or supporting `node`/`perl`/`ruby`.

### Architecture & Design

- **Dispatch site:** Shebang detection runs only in `BashProvider::run_script` (`crates/harnx-runtime/src/bash_provider.rs`) via `shebang::dispatch` (`crates/harnx-runtime/src/bash_provider/shebang.rs`), before `ScriptEnv` validation or `ScriptRequest` creation.
- **Parser rules:** Detects `#!` only at byte 0 (supports CRLF line endings). Extracts the first word after `#!` (taking its basename), and if it is `env`, skips an optional `-S` and takes the basename of the next word. `python`/`python3` → `Python`; `bash`/`sh` → `Bash`; empty/whitespace-only `#!` → `None`; anything else (including `env` with no interpreter or unsupported flags like `#!/usr/bin/env -i python3`) → `Other`.
- **Line-number preservation:** BashKit 0.21.1's `python` builtin joins `"{prelude}\n{code}"` when a `tools` prelude is present, and strips a leading `#!` line only when `code.starts_with("#!")` (which only happens when there is no prelude). To keep traceback line numbers aligned with the script as sent in both tools and no-tools cases, the leading `#!` on line 1 is rewritten to `#` before wrapping with `script_tool_provider::python::python_script`.
- **Unsupported interpreters:** Return `ToolError::Recoverable` naming the Debug-quoted interpreter (escaping control characters) and listing `bash`, `sh`, `python3`, `python`.
- **Known limitation:** Registered inner tool commands shadow builtins in `build_shell`, so an inner tool literally named `python3` would shadow Monty in the generated `python3 <<'HARNX_PYTHON_<uuid>'` heredoc (same parity as `python3 <<'PY'` and custom `python:` script tools). Documented next to dispatch and in `crates/harnx-script/README.md`.

## Tasks

- [x] **T1: Shebang detection and dispatch in script-mode `bash` tool** (`completed`)
  - Added `crates/harnx-runtime/src/bash_provider/shebang.rs` and unit tests (`shebang/tests.rs`).
  - Wired `shebang::dispatch` in `BashProvider::run_script` (`crates/harnx-runtime/src/bash_provider.rs`).
  - Raised `script_tool_provider::python::python_script` visibility to `pub(crate)`.
  - Added provider integration tests in `crates/harnx-runtime/src/bash_provider/tests/shebang.rs` (including with-tools, without-tools via `build_harness_with`, `env`, traceback line numbers, and zero-execution guard for unsupported interpreters).
  - Added `.changeset/script-mode-python-shebang.md` (`harnx: minor`).

- [x] **T2: Describe the shebang behaviour in the `bash` tool description** (`completed`)
  - Updated `PYTHON_BASE` in `crates/harnx-script/src/description.rs` and the insta snapshot `harnx_script__description__tests__bash_description.snap`.
  - Updated the `script` parameter description in `crates/harnx-runtime/src/config/bash_declaration.rs` and added `script_parameter_mentions_the_python_shebang`.

## Decisions and learnings

- **BashKit `#!` stripping asymmetry:** Verified against `bashkit-0.21.1/src/builtins/python.rs` that BashKit strips `#!` only when no prelude is prepended. Rewriting `#!` → `#` on line 1 preserves exact line numbers in both tools and no-tools configurations (verified by mutation testing: removing the rewrite caused the no-tools traceback to report line 3 instead of line 4).
- **Test harness nuance:** `bash_provider/tests.rs::harness` supplies `inner_declarations()`, which enables the Python `tools` prelude even with `FakeProvider`. Testing the no-prelude path requires `build_harness_with` with empty declarations.
- **Review follow-ups addressed:** Unsupported interpreter names are formatted with Debug quoting (preventing raw terminal control characters like ESC `\x1b` in errors, with regression test coverage). Updated `docs/agents/tools.md` and `crates/harnx-script/README.md` with shebang dispatch and gotcha notes.
- **Verification:** `cargo nextest run -p harnx-script` (240 passed, token estimate `1013 fixed tokens + 96 synopsis tokens < 1100`), `cargo nextest run -p harnx-runtime` shebang/declaration tests, `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo xtask quality --base origin/main`, and `python3 scripts/check_changesets.py` all passed.
- **Deferred follow-ups:**
  1. `harnx validate` warning for custom script tool bodies whose shebang disagrees with their declared language.
  2. BashKit by-path quirks: unknown interpreter in a file run by path falls back to Bash, and `-u` is rejected by the python builtin.
