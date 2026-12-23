//! Per-query lexical ranking. Only matching documents retain a path and term counts.
use aho_corasick::AhoCorasick;
use harnx_core::safety::{truncate_line, GREP_MAX_LINE_LENGTH};
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::path::{Path, PathBuf};

mod selection;
pub(crate) use selection::select;
#[cfg(test)]
mod tests;

const MAX_TERMS: usize = 12;
const MAX_QUERY_BYTES: usize = 1024;

#[derive(Debug)]
pub(crate) struct Query {
    matcher: AhoCorasick,
    unicode: bool,
    ignore_case: bool,
}

pub(crate) struct Document {
    bytes: usize,
    candidate: Option<Box<Candidate>>,
}

#[cfg(test)]
impl Document {
    pub(crate) fn line(&self) -> Option<usize> {
        self.candidate.as_ref().map(|c| c.hit.line)
    }
}

struct Candidate {
    hit: Hit,
    counts: [u32; MAX_TERMS],
    boost: f64,
}

#[derive(Debug)]
pub(crate) struct Hit {
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) group: &'static str,
    pub(crate) fingerprint: u64,
}

pub(crate) struct Selection {
    pub(crate) hits: Vec<Hit>,
    pub(crate) total: usize,
}

pub(crate) fn fingerprint(content: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(content);
    hasher.finish()
}

impl Query {
    pub(crate) fn new(pattern: &str, ignore_case: bool) -> Result<Self, String> {
        if pattern.len() > MAX_QUERY_BYTES {
            return Err(format!("ranked pattern exceeds {MAX_QUERY_BYTES} bytes"));
        }
        let mut terms: Vec<_> = pattern
            .split_whitespace()
            .map(|s| {
                if ignore_case {
                    s.to_lowercase()
                } else {
                    s.to_owned()
                }
            })
            .collect();
        terms.sort_unstable();
        terms.dedup();
        if !(1..=MAX_TERMS).contains(&terms.len()) {
            return Err(format!(
                "ranked pattern requires 1 to {MAX_TERMS} distinct terms"
            ));
        }
        let matcher = AhoCorasick::builder()
            .ascii_case_insensitive(ignore_case)
            .build(&terms)
            .map_err(|e| format!("could not compile ranked pattern: {e}"))?;
        Ok(Self {
            matcher,
            unicode: !pattern.is_ascii(),
            ignore_case,
        })
    }

    // ASCII terms can match raw bytes even in malformed UTF-8. Unicode terms
    // use the same replacement characters as the text shown by grep.
    fn normalized<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        if !self.unicode || bytes.is_ascii() {
            return Cow::Borrowed(bytes);
        }
        let text = String::from_utf8_lossy(bytes);
        if self.ignore_case {
            return Cow::Owned(text.to_lowercase().into_bytes());
        }
        match text {
            Cow::Borrowed(_) => Cow::Borrowed(bytes),
            Cow::Owned(s) => Cow::Owned(s.into_bytes()),
        }
    }

    pub(crate) fn scan(&self, path: &Path, content: &[u8]) -> Document {
        let stats = self.count_terms(path, &self.normalized(content));
        let candidate = (stats.coverage > 0).then(|| {
            Box::new(Candidate {
                hit: Hit {
                    path: path.to_owned(),
                    line: stats.line,
                    group: group(path),
                    fingerprint: fingerprint(content),
                },
                counts: stats.counts,
                boost: self.boost(path, &stats),
            })
        });
        Document {
            bytes: content.len(),
            candidate,
        }
    }

    pub(crate) fn excerpt(&self, line: &str) -> String {
        if line.len() <= GREP_MAX_LINE_LENGTH {
            return line.to_owned();
        }
        let text = self.normalized(line.as_bytes());
        let Some(found) = self.matcher.find(text.as_ref()) else {
            return truncate_line(line, GREP_MAX_LINE_LENGTH);
        };
        let span = if matches!(text, Cow::Owned(_)) {
            original_span(line, found)
        } else {
            found.range()
        };
        if span.end <= GREP_MAX_LINE_LENGTH {
            return truncate_line(line, GREP_MAX_LINE_LENGTH);
        }
        let budget = GREP_MAX_LINE_LENGTH - "...".len();
        let left = budget.saturating_sub(span.len()) / 2;
        let start = span.start.saturating_sub(left).min(line.len() - budget);
        let start = line.ceil_char_boundary(start);
        format!("...{}", truncate_line(&line[start..], budget))
    }

    fn count_terms(&self, path: &Path, bytes: &[u8]) -> Stats {
        const SOURCE_EXTENSIONS: &[&str] = &[
            "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "rs", "py", "pyi", "go", "php",
            "c", "cpp", "h",
        ];
        let extension = path.extension().unwrap_or_default().to_string_lossy();
        let mut stats = Stats {
            source: SOURCE_EXTENSIONS
                .iter()
                .any(|ext| extension.eq_ignore_ascii_case(ext)),
            ..Stats::default()
        };
        let (mut line, mut mask, mut end) = (1, 0u16, 0);
        // Overlapping matches arrive in end-offset order, including nested terms.
        for m in self.matcher.find_overlapping_iter(bytes) {
            let gap = bytes[end..m.end()].iter().filter(|&&b| b == b'\n').count();
            end = m.end();
            if gap > 0 {
                line += gap;
                mask = 0;
            }
            let term = m.pattern().as_usize();
            stats.counts[term] += 1;
            let bit = 1 << term;
            if mask & bit == 0 {
                mask |= bit;
                stats.consider_line(bytes, m.start(), line, mask.count_ones());
            }
        }
        stats
    }

    fn boost(&self, path: &Path, stats: &Stats) -> f64 {
        const STEM_WEIGHT: f64 = 2.0;
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let stem = self.normalized(stem.as_bytes());
        let mask = self
            .matcher
            .find_overlapping_iter(stem.as_ref())
            .fold(0u16, |bits, m| bits | (1 << m.pattern().as_usize()));
        let n = self.matcher.patterns_len() as f64;
        let matched = stats.counts.iter().filter(|&&f| f > 0).count() as f64;
        (matched / n)
            * (1.0 + STEM_WEIGHT * f64::from(mask.count_ones()) / n)
            * (1.0 + f64::from(stats.coverage) / n)
    }
}

// Lowercasing can expand or shrink UTF-8. Map the normalized match back
// to whole source characters only when clipping a long Unicode line.
fn original_span(line: &str, found: aho_corasick::Match) -> std::ops::Range<usize> {
    let (mut start, mut offset) = (0, 0);
    for (i, ch) in line.char_indices() {
        if offset <= found.start() {
            start = i;
        }
        offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if offset >= found.end() {
            return start..i + ch.len_utf8();
        }
    }
    start..line.len()
}

#[derive(Default)]
struct Stats {
    counts: [u32; MAX_TERMS],
    line: usize,
    coverage: u32,
    source: bool,
    kind: LineKind,
}

impl Stats {
    fn consider_line(&mut self, bytes: &[u8], offset: usize, line: usize, coverage: u32) {
        if coverage < self.coverage
            || (coverage == self.coverage && self.kind == LineKind::Function)
        {
            return;
        }
        let kind = if self.source {
            line_kind(bytes, offset)
        } else {
            LineKind::Ordinary
        };
        if (coverage, kind) > (self.coverage, self.kind) {
            self.line = line;
            self.coverage = coverage;
            self.kind = kind;
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum LineKind {
    Import,
    #[default]
    Ordinary,
    Function,
}

// Break coverage ties without parsing every candidate or changing file scores.
fn line_kind(bytes: &[u8], offset: usize) -> LineKind {
    let start = bytes[..offset]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let line = bytes[start..]
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or_default();
    let keyword = line.split(|&b| b == b' ' || b == b'\t').find(|word| {
        !matches!(
            *word,
            b"" | b"export" | b"default" | b"pub" | b"pub(crate)" | b"async"
        )
    });
    match keyword {
        Some(b"function" | b"fn" | b"def" | b"func") => LineKind::Function,
        Some(b"use" | b"import" | b"from" | b"#include") => LineKind::Import,
        _ => LineKind::Ordinary,
    }
}

fn group(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(name.rsplit('.').next(), Some("md" | "mdx" | "rst" | "adoc")) {
        return "docs";
    }
    let test_dir = path.ancestors().filter_map(Path::file_name).any(|part| {
        matches!(
            part.to_ascii_lowercase().to_str(),
            Some("tests" | "testing" | "test" | "__tests__" | "fixtures")
        )
    });
    let test_file = name.starts_with("test_")
        || name.split('.').any(|s| {
            matches!(
                s,
                "test" | "tests" | "spec" | "stories" | "unittest" | "inttest" | "e2etest"
            ) || s.ends_with("_test")
                || s.ends_with("_tests")
        });
    if test_dir || test_file {
        "tests"
    } else {
        "code"
    }
}
