//! Content-addressed syntactic navigation shared by filesystem and attachment operations.
//! Grammar versions are locked at build time; nothing is downloaded at read time.

mod cache;
mod code;
mod data;
mod data_pointer;
mod data_resolve;
#[cfg(test)]
mod data_resolve_tests;
mod data_shape;
mod data_syntax;
#[cfg(test)]
mod data_tests;
mod data_values;
mod data_walk;
#[cfg(test)]
mod format_tests;
mod json_scan;
mod markdown;
mod mixed;
mod resolve;
mod segments;
mod size;
#[cfg(test)]
mod tests;

pub use cache::IndexCache;
pub use data_pointer::validate_json_pointer;
pub use resolve::{detect, mime_format, named_format, resolve_format, FormatHint};
use serde::Serialize;
use sha2::{Digest, Sha256};
pub use size::human_size;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tree_sitter::{Language, Node, ParseOptions, Parser, Tree};

pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_NODES: usize = 200_000;
const MAX_LABEL_BYTES: usize = 240;
const MAX_QUALIFIED_BYTES: usize = 1024;
// Bump when extraction rules change. Dependency versions are pinned in Cargo.lock;
// the cache is in-process and cannot survive a binary/grammar upgrade.
// v3: data rows carry counts/sizes, Markdown fences become `code` entries,
// NDJSON and mixed prose/JSON formats exist, and wide data is depth-limited.
const INDEX_VERSION: &str = "v3";
// This crate's own tests check what an index holds, not how fast it is built,
// and a loaded machine can need more than 2 seconds for the larger sources.
const PARSE_BUDGET: Duration = Duration::from_secs(if cfg!(test) { 120 } else { 2 });
static PARSE_BUDGET_MILLIS: AtomicU64 = AtomicU64::new(PARSE_BUDGET.as_millis() as u64);
const ID_HASH_HEX: usize = 32;
const ID_PREFIX_BYTES: usize = INDEX_VERSION.len() + 1 + ID_HASH_HEX;

/// When a parse that starts now has to stop.
pub(crate) fn parse_deadline() -> Instant {
    Instant::now() + Duration::from_millis(PARSE_BUDGET_MILLIS.load(Ordering::Relaxed))
}

/// Change the parse time budget for the whole process. The budget is wall-clock
/// time, so on a loaded machine a test that indexes megabytes can run out of it.
/// Production code keeps the default.
// qual:test_helper — only tests change the budget.
#[doc(hidden)]
pub fn set_parse_budget_for_tests(budget: Duration) {
    let millis = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX);
    PARSE_BUDGET_MILLIS.store(millis, Ordering::Relaxed);
}

/// A structural source format. Data formats (`Json`, `Yaml`, `Ndjson`, `Mixed`)
/// are addressed with JSON Pointers; the others with qualified names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Markdown,
    Rust,
    TypeScript,
    Tsx,
    Python,
    /// Exactly one strict JSON value.
    Json,
    /// A YAML document stream; `/N` selects document N.
    Yaml,
    /// Whitespace-separated JSON values, normally one per line; `/N` selects record N.
    Ndjson,
    /// Prose with JSON values starting on their own lines; `/N` selects segment N
    /// (`text` or a JSON value), and JSON segments have JSON Pointer children.
    Mixed,
}

impl Format {
    pub fn for_path(path: &Path) -> Result<Self, String> {
        match path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "md" | "markdown" | "mdown" => Ok(Self::Markdown),
            "rs" => Ok(Self::Rust),
            "ts" | "mts" | "cts" => Ok(Self::TypeScript),
            "tsx" => Ok(Self::Tsx),
            "py" | "pyi" => Ok(Self::Python),
            "json" => Ok(Self::Json),
            "yaml" | "yml" => Ok(Self::Yaml),
            "ndjson" | "jsonl" => Ok(Self::Ndjson),
            _ => Err("Structural reads support Markdown, Rust, TypeScript/TSX, Python, JSON, NDJSON and YAML extensions; pass language (for example mixed) or use an ordinary content read for this file.".into()),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Python => "python",
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Ndjson => "ndjson",
            Self::Mixed => "mixed",
        }
    }

    /// MIME type to store a retained original under, so that [`resolve_format`]
    /// maps it back to this format. `Mixed` is plain text that detection resolves.
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown",
            Self::Rust => "text/x-rust",
            Self::TypeScript => "text/typescript",
            Self::Tsx => "text/tsx",
            Self::Python => "text/x-python",
            Self::Json => "application/json",
            Self::Yaml => "application/yaml",
            Self::Ndjson => "application/x-ndjson",
            Self::Mixed => "text/plain",
        }
    }

    fn language(self) -> Language {
        match self {
            Self::Markdown => tree_sitter_md::LANGUAGE.into(),
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Json | Self::Ndjson | Self::Mixed => tree_sitter_json::LANGUAGE.into(),
            Self::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        }
    }

    pub fn is_data(self) -> bool {
        matches!(self, Self::Json | Self::Yaml | Self::Ndjson | Self::Mixed)
    }

    /// Formats whose values use strict JSON syntax and key decoding.
    pub(crate) fn is_json_syntax(self) -> bool {
        matches!(self, Self::Json | Self::Ndjson)
    }
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub qualified: String,
    pub kind: &'static str,
    pub signature: String,
    pub depth: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Debug)]
pub struct Index {
    pub format: Format,
    pub snapshot: String,
    pub entries: Vec<Entry>,
    pub complete: bool,
    pub notes: Vec<String>,
    /// The time budget ran out, so parsing the same source again may find more.
    timed_out: bool,
    line_starts: Vec<usize>,
}

pub fn snapshot(format: Format, source: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(INDEX_VERSION);
    digest.update(format.name());
    digest.update(source);
    let hex: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{INDEX_VERSION}-{hex}")
}

pub fn parse(format: Format, source: &str, snapshot: String) -> Result<Index, String> {
    if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
        return Err(
            "Structural parsing requires at most 4 MiB UTF-8 text without NUL bytes".into(),
        );
    }
    if snapshot != self::snapshot(format, source) {
        return Err("Structural snapshot does not match source, format or index version".into());
    }
    let deadline = parse_deadline();
    let mut index = Index::new(format, snapshot, source);
    if format == Format::Mixed {
        mixed::extract_mixed(source, &mut index, deadline);
    } else {
        let tree = parse_tree(format, source, deadline)
            .ok_or("Structural parsing exceeded its time budget; use an ordinary content read")?;
        index.complete = !tree.root_node().has_error();
        if !index.complete {
            index.notes.push("Incomplete syntax: outline is partial; selection is disabled. Use an ordinary content read.".into());
        }
        if format.is_data() {
            data::extract(tree.root_node(), source, &mut index, MAX_ENTRIES, deadline);
        } else {
            extract(tree.root_node(), source, &mut index, deadline);
        }
        if format == Format::Markdown {
            markdown::finish_sections(source, &mut index.entries);
        }
    }
    index.timed_out = Instant::now() > deadline;
    // Line offsets are needed only while extracting ranges, not in the cache.
    index.line_starts = Vec::new();
    Ok(index)
}

/// Parse with the format's grammar, sharing the caller's deadline. `None` means
/// the time budget ran out.
pub(crate) fn parse_tree(format: Format, source: &str, deadline: Instant) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&format.language()).ok()?;
    let parser_source = data_syntax::parser_source(format, source);
    let mut progress = |_: &tree_sitter::ParseState| {
        if Instant::now() > deadline {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut |offset, _| &parser_source[offset..],
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    )
}

// qual:allow(iosp) — Iterative syntax traversal dispatches language adapters while tracking lexical parents.
fn extract(root: Node<'_>, source: &str, index: &mut Index, deadline: Instant) {
    let mut cursor = root.walk();
    let mut ancestors = Vec::new();
    let mut visited = 0;
    loop {
        visited += 1;
        if visited > MAX_NODES || index.entries.len() >= MAX_ENTRIES {
            index.complete = false;
            index.notes.push("Index budget reached: outline is partial; selection is disabled. Narrow the file with ordinary reads.".into());
            break;
        }
        let node = cursor.node();
        let parent = ancestors.last().copied().flatten();
        let added = if index.format == Format::Markdown {
            markdown::heading(node, source, index)
                .or_else(|| markdown::fence(node, source, index, deadline))
        } else {
            code::definition(node, source, parent, index)
        };
        if cursor.goto_first_child() {
            ancestors.push(added.or(parent));
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
            ancestors.pop();
        }
    }
}

pub(crate) fn node_text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

pub(crate) fn compact(text: &str) -> String {
    let mut result = String::new();
    for word in text.split_whitespace() {
        if !result.is_empty() {
            result.push(' ');
        }
        // Signatures and labels never expose an unbounded body/docstring.
        for ch in word.chars() {
            if result.len() + ch.len_utf8() > MAX_LABEL_BYTES {
                result.push('…');
                return result;
            }
            result.push(ch);
        }
    }
    result
}

pub(crate) fn line_at(index: &Index, byte: usize) -> usize {
    index.line_starts.partition_point(|&start| start <= byte)
}

impl Index {
    pub(crate) fn new(format: Format, snapshot: String, source: &str) -> Self {
        Self {
            format,
            snapshot,
            entries: Vec::new(),
            complete: true,
            notes: Vec::new(),
            timed_out: false,
            line_starts: std::iter::once(0)
                .chain(source.match_indices('\n').map(|(i, _)| i + 1))
                .collect(),
        }
    }

    pub(crate) fn push(&mut self, mut entry: Entry) -> usize {
        let ordinal = self.entries.len();
        // 128 bits bind IDs to content and extraction version without repeating
        // the full 256-bit cache key in every outline row.
        entry.id = format!("{}:{}", &self.snapshot[..ID_PREFIX_BYTES], ordinal + 1);
        if entry.qualified.len() > MAX_QUALIFIED_BYTES {
            let mut end = MAX_QUALIFIED_BYTES;
            while !entry.qualified.is_char_boundary(end) {
                end -= 1;
            }
            entry.qualified.truncate(end);
            entry.qualified.push('…');
        }
        self.entries.push(entry);
        ordinal
    }

    pub fn matches(&self, selector: &str) -> Result<Vec<&Entry>, String> {
        if let Some(snapshot) = id_snapshot(selector) {
            if self.snapshot.get(..ID_PREFIX_BYTES) != Some(snapshot) {
                return Err("Stale outline ID: file content or index version changed; request a new outline".into());
            }
            return Ok(self.entries.iter().filter(|e| e.id == selector).collect());
        }
        if self.format.is_data() {
            return data_pointer::matches(self, selector);
        }
        if self.format == Format::Markdown {
            return Ok(markdown::matches(self, selector));
        }
        let separator = match self.format {
            Format::Python => ".",
            _ => "::",
        };
        if selector.contains(separator) {
            let suffix = format!("{separator}{selector}");
            return Ok(self
                .entries
                .iter()
                .filter(|e| e.qualified == selector || e.qualified.ends_with(&suffix))
                .collect());
        }
        Ok(self.entries.iter().filter(|e| e.name == selector).collect())
    }
}

fn id_snapshot(selector: &str) -> Option<&str> {
    let (prefix, ordinal) = selector.split_once(':')?;
    let (version, hash) = prefix.strip_prefix('v')?.split_once('-')?;
    let version_is_number = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
    let ordinal_is_number = !ordinal.is_empty() && ordinal.bytes().all(|b| b.is_ascii_digit());
    let hash_is_valid = hash.len() == ID_HASH_HEX && hash.bytes().all(|b| b.is_ascii_hexdigit());
    (version_is_number && ordinal_is_number && hash_is_valid).then_some(prefix)
}

pub mod navigation;

pub mod overflow;
