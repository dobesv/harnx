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
