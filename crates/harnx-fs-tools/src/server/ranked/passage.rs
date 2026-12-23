use super::{Search, MAX_CONTEXT};
use crate::server::{ranking::Hit, truncate_line, GREP_MAX_LINE_LENGTH};
use crate::structure::{self, Format};

const SYNTAX_BYTES: usize = 256 * 1024;
const MAX_SYMBOL_BYTES: usize = 200;

fn symbol(hit: &Hit, bytes: &[u8]) -> Option<String> {
    let format = Format::for_path(&hit.path).ok()?;
    if format.is_data() || bytes.len() > SYNTAX_BYTES {
        return None;
    }
    let source = std::str::from_utf8(bytes).ok()?;
    let index = structure::parse(format, source, structure::snapshot(format, source)).ok()?;
    if !index.complete {
        return None;
    }
    let entry = index
        .entries
        .iter()
        .filter(|e| e.start_line <= hit.line && hit.line <= e.end_line)
        .max_by_key(|e| e.depth)?;
    Some(truncate_line(&entry.qualified, MAX_SYMBOL_BYTES).replace(['\n', '\r'], " "))
}

pub(super) struct Passage {
    pub(super) path: String,
    pub(super) group: &'static str,
    pub(super) symbol: Option<String>,
    pub(super) line: usize,
    pub(super) text: String,
    pub(super) context: Vec<(usize, String)>,
}

impl Search {
    pub(super) fn passage(&self, hit: Hit, bytes: &[u8], path: String, syntax: bool) -> Passage {
        let radius = self.params.context_lines.unwrap_or(0).min(MAX_CONTEXT);
        let mut passage = Passage {
            path,
            group: hit.group,
            line: hit.line,
            text: String::new(),
            context: Vec::new(),
            symbol: if syntax { symbol(&hit, bytes) } else { None },
        };
        let start = hit.line.saturating_sub(radius + 1);
        let source = String::from_utf8_lossy(bytes);
        for (i, line) in source
            .lines()
            .enumerate()
            .take(hit.line + radius)
            .skip(start)
        {
            if i + 1 == hit.line {
                passage.text = self.query.excerpt(line);
            } else {
                passage
                    .context
                    .push((i + 1, truncate_line(line, GREP_MAX_LINE_LENGTH)));
            }
        }
        passage
    }
}
