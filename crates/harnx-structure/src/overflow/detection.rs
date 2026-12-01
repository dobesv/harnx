use crate::Format;

/// Conservative content detection when extension/MIME/language is unavailable.
/// In particular, a successful YAML scalar parse is not evidence of YAML.
pub fn detect(source: &str) -> Option<Format> {
    let text = source.trim_start();
    if text.starts_with(['{', '[']) {
        return Some(Format::Json);
    }
    if frontmatter_markdown(text) {
        return Some(Format::Markdown);
    }
    if text.starts_with("---\n") || text.starts_with("---\r\n") {
        let mappings = text
            .lines()
            .filter(|line| {
                !line.starts_with(char::is_whitespace) && line.split_once(": ").is_some()
            })
            .take(2)
            .count();
        if mappings >= 2 {
            return Some(Format::Yaml);
        }
    }
    if text.lines().next().is_some_and(is_heading)
        && text.lines().filter(|line| is_heading(line)).take(2).count() >= 2
    {
        return Some(Format::Markdown);
    }
    None
}

fn frontmatter_markdown(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return false;
    }
    if !lines.by_ref().any(|line| line == "---") {
        return false;
    }
    if lines.clone().any(|line| {
        line == "---" || (!line.starts_with(char::is_whitespace) && line.contains(": "))
    }) {
        return false;
    }
    lines
        .find(|line| !line.trim().is_empty())
        .is_some_and(is_heading)
        && lines.any(is_heading)
}

fn is_heading(line: &str) -> bool {
    const MAX_ATX_DEPTH: usize = 6;
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    (1..=MAX_ATX_DEPTH).contains(&hashes)
        && line
            .as_bytes()
            .get(hashes)
            .is_some_and(|byte| b" \t".contains(byte))
}
