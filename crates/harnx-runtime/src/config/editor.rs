//! Chooses the external editor used for messages and configuration files.

use anyhow::{bail, Result};

const HOW_TO_SET: &str =
    "Set `editor` in config.yaml, or the $VISUAL or $EDITOR environment variable.";

/// Commands to try on `os` (a `std::env::consts::OS` value) when the user
/// hasn't chosen an editor.
///
/// Debian-based systems point `editor` at the system-wide choice, and
/// `sensible-editor` also honours the one the user made with `select-editor`,
/// so both come before any specific editor.
fn fallback_editors(os: &str) -> &'static [&'static str] {
    match os {
        "windows" => &["notepad"],
        "macos" => &["nano"],
        _ => &["sensible-editor", "editor", "nano"],
    }
}

/// Resolve the editor command. An editor the user chose is never replaced by a
/// fallback: when it can't be found, the error names it and where it came from.
pub(super) fn resolve_editor(
    configured: Option<&str>,
    os: &str,
    env: impl Fn(&str) -> Option<String>,
    is_installed: impl Fn(&str) -> bool,
) -> Result<String> {
    let chosen = [
        ("the `editor` setting", configured.map(str::to_string)),
        ("$VISUAL", env("VISUAL")),
        ("$EDITOR", env("EDITOR")),
    ]
    .into_iter()
    .find_map(|(source, value)| Some((source, value.filter(|v| !v.trim().is_empty())?)));

    if let Some((source, editor)) = chosen {
        if !is_installed(&editor) {
            bail!("Editor `{editor}` from {source} was not found. {HOW_TO_SET}");
        }
        return Ok(editor);
    }

    let fallbacks = fallback_editors(os);
    match fallbacks.iter().find(|editor| is_installed(editor)) {
        Some(editor) => Ok(editor.to_string()),
        None => bail!(
            "No editor found (tried {}). {HOW_TO_SET}",
            fallbacks.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(
        configured: Option<&str>,
        os: &str,
        env: &[(&str, &str)],
        installed: &[&str],
    ) -> Result<String> {
        resolve_editor(
            configured,
            os,
            |name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            },
            |editor| installed.contains(&editor),
        )
    }

    const ALL: &[&str] = &[
        "configured",
        "visual",
        "from-env",
        "sensible-editor",
        "editor",
        "nano",
        "notepad",
    ];

    #[test]
    fn user_choice_wins_in_order() {
        let env = [("VISUAL", "visual"), ("EDITOR", "from-env")];
        assert_eq!(
            resolve(Some("configured"), "linux", &env, ALL).unwrap(),
            "configured"
        );
        assert_eq!(resolve(None, "linux", &env, ALL).unwrap(), "visual");
        assert_eq!(resolve(None, "linux", &env[1..], ALL).unwrap(), "from-env");
    }

    #[test]
    fn blank_choice_counts_as_unset() {
        let env = [("VISUAL", ""), ("EDITOR", "from-env")];
        assert_eq!(resolve(Some(" "), "linux", &env, ALL).unwrap(), "from-env");
    }

    #[test]
    fn linux_prefers_system_editor_commands_over_nano() {
        let resolve = |installed| resolve(None, "linux", &[], installed).unwrap();
        assert_eq!(resolve(ALL), "sensible-editor");
        assert_eq!(resolve(&["nano", "editor"]), "editor");
        assert_eq!(resolve(&["nano"]), "nano");
    }

    #[test]
    fn macos_and_windows_use_their_own_fallback() {
        assert_eq!(resolve(None, "macos", &[], ALL).unwrap(), "nano");
        assert_eq!(resolve(None, "windows", &[], ALL).unwrap(), "notepad");
    }

    #[test]
    fn missing_chosen_editor_is_an_error_not_a_fallback() {
        let err = resolve(None, "linux", &[("VISUAL", "gone")], ALL)
            .unwrap_err()
            .to_string();
        assert!(err.contains("`gone`"), "{err}");
        assert!(err.contains("$VISUAL"), "{err}");
    }

    #[test]
    fn error_names_the_ways_to_set_an_editor() {
        let err = resolve(None, "linux", &[], &[]).unwrap_err().to_string();
        for token in ["config.yaml", "$VISUAL", "$EDITOR"] {
            assert!(err.contains(token), "{err}");
        }
    }
}
