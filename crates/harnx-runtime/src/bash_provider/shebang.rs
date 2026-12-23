//! Shebang dispatch for the `bash` tool's `script` (#3197).
//!
//! Models often send a Python program that starts with
//! `#!/usr/bin/env python3`. Bash reads the shebang as a comment and then
//! fails on `import`, so the `bash` tool honours the first line the way a
//! kernel would: a Python interpreter runs the script as Python, `bash`/`sh`
//! or no shebang runs it as Bash, and anything else is refused before any of
//! it runs. `harnx_script::shebang` reads the line.

use anyhow::anyhow;
use harnx_core::tool::ToolError;
use harnx_script::shebang::{interpreter, unsupported_interpreter, Shebang};

/// The script the backend should run: unchanged for Bash, wrapped in the
/// `python3` heredoc for a Python shebang, or a recoverable error naming an
/// unsupported interpreter, returned before anything runs.
pub(super) fn dispatch(script: String) -> Result<String, ToolError> {
    match interpreter(&script) {
        Shebang::None | Shebang::Bash => Ok(script),
        // `#!` becomes `#` so line 1 stays a comment in place: BashKit's
        // python strips a leading `#!` line only when no `tools` prelude is
        // prepended, which would shift traceback line numbers by one in the
        // no-tools case. As a plain comment the line counts in both cases.
        //
        // Known limitation, accepted for parity with `python3 <<'PY'` and
        // custom `python:` script tools: tool commands are registered after
        // the Python builtin and may override it, so an inner tool literally
        // named `python3` would receive this heredoc instead of Monty.
        Shebang::Python => Ok(crate::script_tool_provider::python::python_script(
            &format!("#{}", &script[2..]),
        )),
        Shebang::Other(name) => Err(ToolError::Recoverable(anyhow!(unsupported_interpreter(
            &name
        )))),
    }
}

#[cfg(test)]
mod tests;
