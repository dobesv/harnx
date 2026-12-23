//! Which interpreter a script's first line asks for.
//!
//! Running a script and inferring its tools both start here, so they agree on
//! its language. Parsing mirrors BashKit's `shebang_interpreter`, which
//! handles files executed by path inside the script.

/// The interpreter a script's first line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shebang {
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
pub fn interpreter(script: &str) -> Shebang {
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

/// The error for a [`Shebang::Other`] script, which script mode never runs.
pub fn unsupported_interpreter(name: &str) -> String {
    format!(
        "unsupported interpreter {name:?} in shebang; script mode runs bash/sh or python3/python"
    )
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests;
