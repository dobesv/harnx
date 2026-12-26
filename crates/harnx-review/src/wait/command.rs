// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command line that runs `wait` again.

use super::WaitArgs;
use crate::{policy::RENDER_FILE_BYTES, reviews::RETENTION_SECONDS};
use anyhow::Context;
use std::path::{absolute, Path};

/// The arguments that run `wait` for `args`, starting with the program, and the same as one POSIX
/// shell command line (each argument single-quoted unless it is plain). The store directory is
/// absolute, so the command works from any directory. The timeout is left out, so the command
/// waits for the default time.
///
/// Fails if a path isn't UTF-8, since the command would then name a different one.
pub fn try_command_line(exe: &Path, args: &WaitArgs) -> anyhow::Result<(Vec<String>, String)> {
    let (exe, store_dir) = checked_paths(exe, &args.store_dir)?;
    let changed = |value: u64, default: u64| (value != default).then(|| value.to_string());
    let options = [
        ("--store-dir", Some(store_dir)),
        ("--url-base", Some(args.url_base.to_string())),
        ("--repo-id", args.repo_id.map(|id| id.to_string())),
        ("--head-sha", args.head_sha.clone()),
        ("--plan-url", args.plan_url.clone()),
        ("--since", args.since.clone()),
        (
            "--retention-seconds",
            changed(args.retention_seconds, RETENTION_SECONDS),
        ),
        (
            "--max-file-bytes",
            changed(args.max_file_bytes as u64, RENDER_FILE_BYTES as u64),
        ),
    ];
    let mut vector = vec![exe, "wait".to_owned()];
    for (flag, value) in options {
        if let Some(value) = value {
            vector.extend([flag.to_owned(), value]);
        }
    }
    let words: Vec<_> = vector.iter().map(|arg| quoted(arg)).collect();
    let line = words.join(" ");
    Ok((vector, line))
}

/// The program and the absolute store directory as a command line names them. Fails if either
/// isn't UTF-8.
pub(crate) fn checked_paths(exe: &Path, store_dir: &Path) -> anyhow::Result<(String, String)> {
    let exe = exe
        .to_str()
        .with_context(|| format!("the program's path {} is not UTF-8", exe.display()))?;
    let dir = absolute(store_dir).context("--store-dir can't be made absolute")?;
    let dir = dir
        .to_str()
        .with_context(|| format!("--store-dir {} is not UTF-8", dir.display()))?;
    Ok((exe.to_owned(), dir.to_owned()))
}

/// `arg` as one shell word. Everything outside a safe set is quoted, including what only some
/// shells expand, such as braces and `!`.
fn quoted(arg: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if !arg.is_empty() && arg.chars().all(plain) {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::path::PathBuf;

    const EXE: &str = "/opt/harnx/harnx-review";

    /// `name` in a directory that is absolute on this platform, spelled as the command line has it.
    fn host_path(name: &str) -> PathBuf {
        absolute(std::env::temp_dir().join(name)).unwrap()
    }

    fn commit_args(extra: &[&str]) -> WaitArgs {
        let head = "a".repeat(40);
        let store = host_path("it's a dir");
        let base = [
            "wait",
            "--store-dir",
            store.to_str().unwrap(),
            "--url-base",
            "http://127.0.0.1:4000/",
            "--repo-id",
            "42",
            "--head-sha",
            &head,
        ];
        WaitArgs::try_parse_from(base.iter().chain(extra)).unwrap()
    }

    fn in_dir(store_dir: &Path) -> WaitArgs {
        WaitArgs {
            store_dir: store_dir.into(),
            ..commit_args(&[])
        }
    }

    fn plan_args() -> WaitArgs {
        let args = [
            "wait",
            "--store-dir=replaced",
            "--url-base=http://127.0.0.1:4000/",
            "--plan-url=cid:plan:files/0123/ship it",
        ];
        WaitArgs {
            store_dir: host_path("store"),
            ..WaitArgs::try_parse_from(args).unwrap()
        }
    }

    #[test]
    fn the_command_line_quotes_what_a_shell_would_split() {
        let (vector, line) = try_command_line(Path::new(EXE), &commit_args(&[])).unwrap();
        let store = host_path("it's a dir").to_str().unwrap().to_owned();
        let quoted_store = store.replace('\'', r"'\''");
        assert!(line.contains(&format!(" '{quoted_store}' ")), "{line}");
        assert!(vector.contains(&store), "{vector:?}");
        assert!(line.starts_with(&format!("{EXE} wait ")), "{line}");
        assert_eq!(shell_words::split(&line).unwrap(), vector);
        for name in ["{a,b}", "!x"] {
            let dir = host_path(name);
            let (_, line) = try_command_line(Path::new(EXE), &in_dir(&dir)).unwrap();
            assert!(line.contains(&format!(" '{}' ", dir.display())), "{line}");
        }
        assert_eq!(quoted(""), "''");
        assert_eq!(quoted("aZ09_-./:=@%+,"), "aZ09_-./:=@%+,");
    }

    #[test]
    fn a_relative_store_directory_is_made_absolute() {
        let args = in_dir(Path::new("-store"));
        let (vector, _) = try_command_line(Path::new(EXE), &args).unwrap();
        let parsed = WaitArgs::try_parse_from(&vector[1..]).unwrap();
        let expected = std::env::current_dir().unwrap().join("-store");
        assert_eq!(parsed.store_dir, expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf_8_is_an_error() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let bad = Path::new(OsStr::from_bytes(b"/tmp/\xff"));
        let error = try_command_line(bad, &commit_args(&[]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("not UTF-8"), "{error}");
        let error = try_command_line(Path::new(EXE), &in_dir(bad)).unwrap_err();
        assert!(error.to_string().contains("--store-dir"), "{error}");
    }

    #[test]
    fn defaults_are_left_out() {
        let optional = [
            "--timeout-seconds",
            "--retention-seconds",
            "--max-file-bytes",
        ];
        let present = |args: &WaitArgs| {
            let (vector, _) = try_command_line(Path::new(EXE), args).unwrap();
            optional.map(|flag| vector.iter().any(|arg| arg == flag))
        };
        assert_eq!(present(&commit_args(&[])), [false; 3]);
        let changed = commit_args(&[
            "--timeout-seconds=5",
            "--retention-seconds=60",
            "--max-file-bytes=100",
        ]);
        assert_eq!(present(&changed), [false, true, true]);
    }

    #[test]
    fn the_arguments_parse_back() {
        let changed = commit_args(&[
            "--since=0123456789abcdef0123456789abcdef",
            "--timeout-seconds=5",
            "--retention-seconds=60",
            "--max-file-bytes=100",
        ]);
        for args in [commit_args(&[]), changed, plan_args()] {
            let (vector, _) = try_command_line(Path::new(EXE), &args).unwrap();
            assert_eq!(vector[..2], [EXE, "wait"]);
            let mut parsed = WaitArgs::try_parse_from(&vector[1..]).unwrap();
            parsed.timeout_seconds = args.timeout_seconds;
            assert_eq!(format!("{parsed:?}"), format!("{args:?}"));
        }
    }
}
