//! Front-matter lines naming the files a script left in its in-memory
//! filesystem. They are discarded when the run ends, and agents otherwise
//! expect to read them back in a later script (#3193).

use std::fmt::Write as _;

/// Paths listed before the rest are summarised as a count.
const SHOWN_PATHS: usize = 5;

/// Longest path shown whole, in characters. Longer ones keep their start
/// and end around `…`, so five legal 4 KiB names can't crowd the rest of a
/// small report out.
const MAX_PATH_CHARS: usize = 120;

/// `discarded_files: [...]` plus `discarded_files_omitted: N` when more than
/// [`SHOWN_PATHS`] were left; empty when there are none. Each path is a
/// double-quoted, escaped YAML string on one line, so a script-chosen name
/// can't start a block scalar or close the enclosing Markdown fence.
pub(super) fn discarded_files_yaml(paths: &[String]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = paths
        .iter()
        .take(SHOWN_PATHS)
        .map(|path| yaml_quoted_path(&shorten(path)))
        .collect();
    let mut yaml = format!("discarded_files: [{}]\n", shown.join(", "));
    let omitted = paths.len().saturating_sub(SHOWN_PATHS);
    if omitted > 0 {
        let _ = writeln!(yaml, "discarded_files_omitted: {omitted}");
    }
    yaml
}

fn shorten(path: &str) -> String {
    let count = path.chars().count();
    if count <= MAX_PATH_CHARS {
        return path.to_owned();
    }
    let keep = (MAX_PATH_CHARS - 1) / 2;
    let head: String = path.chars().take(keep).collect();
    let tail: String = path.chars().skip(count - keep).collect();
    format!("{head}…{tail}")
}

fn yaml_quoted_path(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for ch in path.chars() {
        if ch == '"' || ch == '\\' {
            quoted.push('\\');
            quoted.push(ch);
        } else if ch.is_control()
            || matches!(
                ch,
                '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
            )
        {
            // Line breaks and characters YAML rejects unescaped become
            // `\uXXXX`; all of them are in the Basic Multilingual Plane.
            let _ = write!(quoted, "\\u{:04x}", u32::from(ch));
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn no_files_render_nothing() {
        assert_eq!(discarded_files_yaml(&[]), "");
    }

    #[test]
    fn up_to_five_paths_render_without_a_count() {
        assert_eq!(
            discarded_files_yaml(&paths(&["/tmp/a", "/tmp/d/b"])),
            "discarded_files: [\"/tmp/a\", \"/tmp/d/b\"]\n"
        );
    }

    #[test]
    fn more_than_five_paths_render_the_first_five_and_a_count() {
        let all: Vec<String> = (1..=17).map(|n| format!("/tmp/{n:02}")).collect();
        assert_eq!(
            discarded_files_yaml(&all),
            "discarded_files: [\"/tmp/01\", \"/tmp/02\", \"/tmp/03\", \"/tmp/04\", \"/tmp/05\"]\n\
             discarded_files_omitted: 12\n"
        );
    }

    #[test]
    fn awkward_names_stay_on_one_line_and_parse_back() {
        let names = paths(&[
            "/tmp/a\"b",
            "/tmp/back\\slash",
            "/tmp/new\nline```",
            "/tmp/esc\u{1b}[31m\u{2028}x\u{fffe}\u{ffff}",
            "/tmp/ünï",
        ]);
        let yaml = discarded_files_yaml(&names);
        assert_eq!(yaml.lines().count(), 1, "{yaml}");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let listed: Vec<String> =
            serde_yaml::from_value(parsed["discarded_files"].clone()).unwrap();
        assert_eq!(listed, names);
    }

    #[test]
    fn long_paths_keep_both_ends_on_one_line() {
        let long = format!("/tmp/{}\"\n{}/end", "a".repeat(3000), "b".repeat(3000));
        let yaml = discarded_files_yaml(&[long]);
        assert_eq!(yaml.lines().count(), 1, "{yaml}");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let shown = parsed["discarded_files"][0].as_str().unwrap();
        assert_eq!(shown.chars().count(), MAX_PATH_CHARS - 1);
        assert!(shown.starts_with("/tmp/aaa"), "{shown}");
        assert!(shown.ends_with("bbb/end"), "{shown}");
        assert!(shown.contains('…'), "{shown}");
    }
}
