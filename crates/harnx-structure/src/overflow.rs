//! Optional overflow presentation. Storage and result-envelope construction stay
//! with the caller, which supplies a real recovery route and the whole budget.
use crate::navigation::{self, NavigationError, NavigationOptions, NavigationPage, OUTPUT_CAP};
use crate::{Format, Index, IndexCache, MAX_SOURCE_BYTES};
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock, Mutex};

static CACHE: LazyLock<Mutex<IndexCache>> = LazyLock::new(|| Mutex::new(IndexCache::default()));
pub const PREVIEW_DEPTH: usize = 3;
const PREVIEW_ENTRIES: usize = 32;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OverflowMode {
    #[default]
    Auto,
    HeadTail,
    Outline,
}

impl OverflowMode {
    /// Explicit selections win over automatic discovery. An explicit outline
    /// policy conflicting with them is an error, before a command or read runs.
    pub fn resolve(requested: Option<Self>, selected: bool, script: bool) -> Result<Self, String> {
        if requested == Some(Self::Outline) && selected {
            return Err(
                "on_overflow=outline cannot combine explicit selections or head/tail controls"
                    .into(),
            );
        }
        if script || selected {
            return Ok(Self::HeadTail);
        }
        Ok(requested.unwrap_or_default())
    }
}

pub fn schema() -> Value {
    json!({"type":"string", "enum":["auto", "head_tail", "outline"],
        "description":"Model-facing overflow policy: auto (default) discovers a bounded outline when useful; head_tail keeps ordinary truncation; outline prefers an outline with explicit fallback. Explicit selections disable auto; outline conflicts with them. Script text is unchanged."})
}

mod limits;
pub use limits::{exceeds, read_exceeds};

/// An explicit preference still answers when discovery cannot fit. Below the
/// smallest envelope, preserve the caller's minimal protocol result.
pub fn fallback<T: Serialize>(budget: usize, build: impl Fn(&str) -> T) -> T {
    const MESSAGES: [&str; 3] = [
        "Outline unavailable: unsupported, mixed, incomplete or oversized input, no retained original, or insufficient budget. Use on_overflow=head_tail or explicit source paging.",
        "Outline unavailable; use on_overflow=head_tail or source paging.",
        "",
    ];
    for message in MESSAGES {
        let result = build(message);
        if serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= budget) {
            return result;
        }
    }
    build("")
}

/// Keep diagnostics visible beside an outline without spending its source budget.
pub fn diagnostic_tail(source: &str) -> String {
    const DIAGNOSTIC_LINES: usize = 20;
    const DIAGNOSTIC_BYTES: usize = 768;
    truncate_output(
        source,
        &TruncateOpts {
            head_lines: 0,
            tail_lines: DIAGNOSTIC_LINES,
            max_output_bytes: DIAGNOSTIC_BYTES,
            ..Default::default()
        },
    )
}

mod detection;
pub use detection::detect;

pub fn mime_format(mime: &str) -> Option<Format> {
    match mime.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "text/markdown" | "text/x-markdown" => Some(Format::Markdown),
        "application/json" | "text/json" => Some(Format::Json),
        "application/yaml" | "application/x-yaml" | "text/yaml" | "text/x-yaml" => {
            Some(Format::Yaml)
        }
        "text/rust" | "text/x-rust" | "application/x-rust" => Some(Format::Rust),
        "text/typescript" | "application/typescript" | "text/x-typescript" => {
            Some(Format::TypeScript)
        }
        "text/tsx" => Some(Format::Tsx),
        "text/x-python" | "text/python" | "application/x-python" => Some(Format::Python),
        _ => None,
    }
}

pub fn named_format(name: &str) -> Option<Format> {
    match name.to_ascii_lowercase().as_str() {
        "markdown" => Some(Format::Markdown),
        "rust" => Some(Format::Rust),
        "typescript" => Some(Format::TypeScript),
        "tsx" => Some(Format::Tsx),
        "python" => Some(Format::Python),
        "json" => Some(Format::Json),
        "yaml" => Some(Format::Yaml),
        _ => None,
    }
}

/// Parsing runs off the async worker. Every caller still resolves/authorizes
/// the original bytes on every call; this cache contains syntax metadata only.
pub async fn index(format: Format, source: String) -> Result<Arc<Index>, NavigationError> {
    if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
        return Err(NavigationError::Content(
            "Structural input exceeds 4 MiB or contains NUL bytes".into(),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let snapshot = crate::snapshot(format, &source);
        let cached = CACHE
            .lock()
            .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))?
            .get(&snapshot);
        if let Some(index) = cached {
            return Ok(index);
        }
        let index =
            Arc::new(crate::parse(format, &source, snapshot).map_err(NavigationError::Content)?);
        CACHE
            .lock()
            .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))?
            .insert(index.clone());
        Ok(index)
    })
    .await
    .map_err(|e| NavigationError::Internal(format!("structural parser failed: {e}")))?
}

/// An overflow candidate keeps no original bytes. The source must already have
/// a recoverable file/CID/log location before the caller shows a preview.
pub struct OverflowOutline {
    pub index: Arc<Index>,
}

impl OverflowOutline {
    pub async fn prepare(source: &str, known: Option<Format>) -> Option<Self> {
        if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
            return None;
        }
        let format = known.or_else(|| detect(source))?;
        let index = index(format, source.to_owned()).await.ok()?;
        // Scalars, empty documents and malformed/mixed logs offer no useful navigation.
        let useful = if format.is_data() {
            index.entries.len() > 1
        } else {
            !index.entries.is_empty()
        };
        (index.complete && useful).then_some(Self { index })
    }

    /// The first discovery depth must include at least one real entry, including
    /// Markdown documents whose shallowest heading is level four or deeper.
    pub fn page(&self, limit: usize) -> Option<NavigationPage> {
        let depth = self
            .index
            .entries
            .iter()
            .map(|entry| entry.depth)
            .min()?
            .max(PREVIEW_DEPTH);
        let mut page = navigation::outline(
            &self.index,
            false,
            &NavigationOptions {
                max_depth: Some(depth),
                limit: Some(limit),
                ..Default::default()
            },
            false,
        )
        .ok()?;
        if page.fields["entries"].as_array()?.is_empty() {
            return None;
        }
        page.fields["outline_depth"] = depth.into();
        page.fields["next_depth"] = self
            .index
            .entries
            .iter()
            .map(|entry| entry.depth)
            .filter(|entry_depth| *entry_depth > depth)
            .min()
            .into();
        Some(page)
    }

    /// Fit complete rows plus recovery/notes and the caller's complete serialized
    /// envelope. No generated outline is ever truncated as arbitrary text.
    pub fn fit<T: Serialize>(
        &self,
        budget: usize,
        build: impl Fn(&NavigationPage) -> T,
    ) -> Option<T> {
        let budget = budget.min(OUTPUT_CAP);
        let evaluate = |limit| {
            let page = self.page(limit)?;
            let value = build(&page);
            let size = serde_json::to_vec(&value).ok()?.len();
            Some((value, size))
        };
        let (first, size) = evaluate(PREVIEW_ENTRIES)?;
        if size <= budget {
            return Some(first);
        }
        let (mut low, mut high) = (1, PREVIEW_ENTRIES - 1);
        let mut fitted = None;
        while low <= high {
            let limit = low + (high - low) / 2;
            let (value, size) = evaluate(limit)?;
            if size <= budget {
                fitted = Some(value);
                low = limit + 1;
            } else {
                high = limit - 1;
            }
        }
        fitted
    }
}

/// A usable discovery page, including the exact arguments that retrieve source
/// and continue discovery. Source identifiers are JSON-escaped, never shell code.
pub fn text(page: &NavigationPage, tool: &str, common: &Value) -> String {
    let mut select = common.clone();
    select["select"] = "<entry ID>".into();
    let mut next = common.clone();
    next["view"] = "outline".into();
    let depth = page.fields["outline_depth"]
        .as_u64()
        .unwrap_or(PREVIEW_DEPTH as u64);
    if !page.fields["next_offset"].is_null() {
        next["max_depth"] = depth.into();
        next["offset"] = page.fields["next_offset"].clone();
    } else if page.fields["omitted_entries"].as_u64().unwrap_or(0) > 0 {
        next["max_depth"] = page.fields["next_depth"]
            .as_u64()
            .unwrap_or(depth + 1)
            .into();
    }
    let mut text = format!("Content exceeded the output limit; here is a {} table of contents (byte ends are exclusive).\n", page.fields["language"].as_str().unwrap_or("text"));
    for entry in page.fields["entries"].as_array().into_iter().flatten() {
        let path = recovery_json(&entry["qualified"]);
        text.push_str(&format!(
            "{} {} {} [lines {}:{}; bytes {}:{}] {}\n",
            entry["id"].as_str().unwrap_or_default(),
            entry["kind"].as_str().unwrap_or_default(),
            path,
            entry["start_line"],
            entry["end_line"],
            entry["start_byte"],
            entry["end_byte"],
            entry["signature"].as_str().unwrap_or_default()
        ));
    }
    for note in page.fields["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        text.push_str(&format!("\n[{note}]"));
    }
    text.push_str(&format!(
        "\nRead original source with {tool} {}.",
        recovery_json(&select)
    ));
    if page.fields["omitted_entries"].as_u64().unwrap_or(0) > 0 {
        text.push_str(&format!(
            "\nContinue or expand the outline with {tool} {}.",
            recovery_json(&next)
        ));
    }
    sanitize_output_text(&text)
}

/// JSON arguments must survive output sanitization without changing their values.
fn recovery_json(value: &Value) -> String {
    use std::fmt::Write;
    let mut escaped = String::new();
    for ch in value.to_string().chars() {
        if ch == '\u{fffd}' || ch.is_control() {
            // JSON serialization already escapes C0 controls. The remaining
            // sanitizer-sensitive characters are all in the BMP.
            let _ = write!(escaped, "\\u{:04x}", ch as u32);
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

#[cfg(test)]
mod tests;
