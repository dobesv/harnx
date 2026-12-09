use super::*;

fn parsed(first_line: &str) -> Shebang {
    interpreter(&format!("{first_line}\necho body\n"))
}

#[test]
fn python_interpreters_direct_or_through_env() {
    for line in [
        "#!/usr/bin/env python3",
        "#!/usr/bin/python3",
        "#!/usr/bin/python",
        "#!/usr/bin/env python",
        "#!/usr/bin/env -S python3 -u",
        "#! /usr/bin/env python3",
        "#!/usr/bin/env python3\r",
    ] {
        assert_eq!(parsed(line), Shebang::Python, "{line:?}");
    }
}

#[test]
fn shell_interpreters_with_or_without_arguments() {
    for line in [
        "#!/bin/bash",
        "#!/bin/bash -e",
        "#!/usr/bin/env bash",
        "#!/bin/sh",
    ] {
        assert_eq!(parsed(line), Shebang::Bash, "{line:?}");
    }
}

#[test]
fn no_shebang_a_late_shebang_and_a_bare_shebang_are_none() {
    assert_eq!(interpreter("echo hi\n"), Shebang::None);
    assert_eq!(interpreter(""), Shebang::None);
    assert_eq!(interpreter("\n#!/usr/bin/env python3\n"), Shebang::None);
    assert_eq!(interpreter(" #!/usr/bin/env python3\n"), Shebang::None);
    assert_eq!(interpreter("#!\necho hi\n"), Shebang::None);
    assert_eq!(interpreter("#!   \necho hi\n"), Shebang::None);
    assert_eq!(interpreter("# comment\n"), Shebang::None);
}

#[test]
fn other_interpreters_are_named() {
    for (line, name) in [
        ("#!/usr/bin/env node", "node"),
        ("#!/usr/bin/perl", "perl"),
        ("#!/usr/bin/env python3.11", "python3.11"),
        ("#!/usr/bin/env -S ruby -w", "ruby"),
        ("#!/usr/bin/env", "/usr/bin/env"),
        ("#!/usr/bin/env -i python3", "/usr/bin/env -i python3"),
    ] {
        assert_eq!(parsed(line), Shebang::Other(name.to_string()), "{line:?}");
    }
}

#[test]
fn dispatch_leaves_bash_unchanged() {
    for script in ["echo hi", "#!/bin/bash -e\necho hi\n", "#!\necho hi"] {
        match dispatch(script.to_string()) {
            Ok(out) => assert_eq!(out, script),
            Err(_) => panic!("bash script refused: {script:?}"),
        }
    }
}

#[test]
fn dispatch_wraps_python_with_the_shebang_kept_as_a_comment() {
    let Ok(out) = dispatch("#!/usr/bin/env python3\nprint(1)".to_string()) else {
        panic!("python script refused");
    };
    let mut lines = out.lines();
    let open = lines.next().unwrap();
    let delimiter = open
        .strip_prefix("python3 <<'")
        .and_then(|rest| rest.strip_suffix('\''))
        .expect("heredoc opener");
    assert!(delimiter.starts_with("HARNX_PYTHON_"), "{open}");
    assert_eq!(lines.next(), Some("#/usr/bin/env python3"));
    assert_eq!(lines.next(), Some("print(1)"));
    assert_eq!(lines.next(), Some(delimiter));
    assert_eq!(lines.next(), None);
}

#[test]
fn dispatch_refuses_other_interpreters_with_the_supported_list() {
    let Err(ToolError::Recoverable(error)) = dispatch("#!/usr/bin/env node\necho ran".into())
    else {
        panic!("node script was not refused as recoverable");
    };
    assert_eq!(
        error.to_string(),
        "unsupported interpreter \"node\" in shebang; script mode runs bash/sh or python3/python"
    );
}

#[test]
fn unsupported_interpreter_control_characters_are_escaped_in_error() {
    let Err(ToolError::Recoverable(error)) = dispatch("#!/usr/bin/env node\x1b\necho ran".into())
    else {
        panic!("control-character interpreter was not refused as recoverable");
    };
    let message = error.to_string();
    assert!(
        !message.contains('\x1b'),
        "raw control character in error: {message:?}"
    );
    assert!(
        message.contains(r#""node\u{1b}""#),
        "escaped interpreter missing from error: {message:?}"
    );
}
