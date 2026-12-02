//! Shebang dispatch for the `bash` tool's `script` (#3197).
//!
//! Models often send a Python program that starts with
//! `#!/usr/bin/env python3`. Bash reads the shebang as a comment and then
//! fails on `import`, so the `bash` tool honours the first line the way a
//! kernel would: a Python interpreter runs the script as Python, `bash`/`sh`
//! or no shebang runs it as Bash, and anything else is refused before any of
//! it runs. Parsing mirrors BashKit's `shebang_interpreter`, which handles
//! files executed by path inside the script.

use anyhow::anyhow;
use harnx_core::tool::ToolError;

/// The interpreter a script's first line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Shebang {
    /// No shebang, or a bare `#!`.
    None,
    Bash,
    Python,
    /// Any other interpreter, by the name the error reports.
    Other(String),
}

/// Read the shebang on the first line. Only a `#!` at byte 0 counts. The
/// interpreter is the basename of the first word; for `env` it is the word
/// after an optional `-S`. Further interpreter arguments are ignored.
pub(super) fn interpreter(script: &str) -> Shebang {
    let Some(rest) = script.strip_prefix("#!") else {
        return Shebang::None;
    };
    let line = rest.lines().next().unwrap_or_default();
    let mut words = line.split_whitespace();
    let Some(first) = words.next() else {
        return Shebang::None;
    };
    let mut name = basename(first);
    if name == "env" {
        let mut next = words.next();
        if next == Some("-S") {
            next = words.next();
        }
        match next {
            Some(word) if !word.starts_with('-') => name = basename(word),
            // `env` with nothing to run, or with flags we don't parse.
            _ => return Shebang::Other(line.trim().to_string()),
        }
    }
    match name {
        "python3" | "python" => Shebang::Python,
        "bash" | "sh" => Shebang::Bash,
        other => Shebang::Other(other.to_string()),
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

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
        Shebang::Other(name) => Err(ToolError::Recoverable(anyhow!(
            "unsupported interpreter {name:?} in shebang; script mode runs bash/sh or python3/python"
        ))),
    }
}

#[cfg(test)]
mod tests;
