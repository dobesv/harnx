//! Variables a caller exports into a script's environment before it runs.
//!
//! This is how text reaches a script without shell quoting: the value is
//! never parsed as script source, so `"$NAME"` expands to it byte for byte.

use std::collections::HashSet;

/// Validated variables for one run. The only constructor is [`ScriptEnv::new`],
/// so the backend never receives a name the shell or BashKit gives a meaning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptEnv(Vec<(String, String)>);

impl ScriptEnv {
    /// Check every name and value; the first problem is the error message.
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Result<Self, String> {
        let mut seen = HashSet::new();
        let mut vars = Vec::new();
        for (name, value) in entries {
            check_name(&name)?;
            if value.contains('\0') {
                return Err(format!("env {name}: the value contains a NUL character"));
            }
            if !seen.insert(name.clone()) {
                return Err(format!("env {name} is set more than once"));
            }
            vars.push((name, value));
        }
        Ok(Self(vars))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

/// Variables the shell sets, reads or maintains itself. Setting one would change
/// how the script runs (`IFS`, `PATH`, `PWD`) or be overwritten by the shell.
const SHELL_NAMES: &[&str] = &[
    "BASHOPTS",
    "BASHPID",
    "EUID",
    "FUNCNAME",
    "HOME",
    "HOSTNAME",
    "IFS",
    "LINENO",
    "OLDPWD",
    "OPTARG",
    "OPTIND",
    "PATH",
    "PIPESTATUS",
    "PPID",
    "PS4",
    "PWD",
    "RANDOM",
    "SECONDS",
    "SHELLOPTS",
    "SHLVL",
    "UID",
    "USER",
];

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric());
    if !identifier {
        return Err(format!(
            "env name {name:?} is not a shell variable name: use letters, digits and _, not starting with a digit"
        ));
    }
    // BashKit reads `BASHKIT_*` from this same environment to switch on
    // interpreter features (in-process SQLite, unsafe logging), so a caller
    // must never be able to set one.
    if name.starts_with("BASHKIT_") || name.starts_with("BASH_") || SHELL_NAMES.contains(&name) {
        return Err(format!(
            "env name {name} is reserved for the shell; choose another name"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ScriptEnv;

    fn env(entries: &[(&str, &str)]) -> Result<ScriptEnv, String> {
        ScriptEnv::new(
            entries
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string())),
        )
    }

    #[test]
    fn accepts_identifiers_and_any_text() {
        let vars = env(&[
            ("PROMPT", "a \"b\" $c `d`\n'e'"),
            ("_x1", ""),
            ("lower", "v"),
        ])
        .expect("valid env");
        let names: Vec<_> = vars.iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["PROMPT", "_x1", "lower"]);
    }

    #[test]
    fn rejects_names_that_are_not_identifiers() {
        for name in ["", "1A", "A-B", "A B", "A=B", "É"] {
            let error = env(&[(name, "v")]).unwrap_err();
            assert!(
                error.contains("not a shell variable name"),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn rejects_reserved_names() {
        for name in [
            "IFS",
            "PATH",
            "PWD",
            "HOME",
            "BASH_ENV",
            "BASHKIT_ALLOW_INPROCESS_SQLITE",
            "BASHKIT_ALLOW_INPROCESS_PYTHON",
        ] {
            let error = env(&[(name, "1")]).unwrap_err();
            assert!(error.contains("reserved"), "{name}: {error}");
        }
    }

    #[test]
    fn rejects_repeated_names_and_nul_values() {
        assert!(env(&[("A", "1"), ("A", "2")])
            .unwrap_err()
            .contains("more than once"));
        assert!(env(&[("A", "x\0y")]).unwrap_err().contains("NUL"));
    }
}
