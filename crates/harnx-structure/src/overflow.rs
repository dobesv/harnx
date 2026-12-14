//! Optional overflow presentation. Storage and result-envelope construction stay
//! with the caller, which supplies a real recovery route and the whole budget.
use crate::navigation::{self, NavigationError, NavigationOptions, NavigationPage, OUTPUT_CAP};
use crate::{resolve_format, Format, FormatHint, Index, IndexCache, MAX_SOURCE_BYTES};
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
    Error,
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
        // Completeness is a contract, not a presentation preference.
        if requested == Some(Self::Error) {
            return Ok(Self::Error);
        }
        if script || selected {
            return Ok(Self::HeadTail);
        }
        Ok(requested.unwrap_or_default())
    }
}

pub fn schema() -> Value {
    json!({"type":"string", "enum":["auto", "head_tail", "outline", "error"],
        "description":"Overflow policy: auto (default) discovers a bounded outline when useful; head_tail keeps ordinary truncation; outline prefers an outline with explicit fallback; error fails instead of truncating the requested selection, including in scripts. Explicit selections disable auto; outline conflicts with them. Executed commands may fail output delivery after side effects; inspect status before rerunning."})
}

mod limits;
pub use limits::{exceeds, read_exceeds};

/// Diagnostic for an unsuccessful complete-or-error read. Error envelopes are
/// not constrained by an impossibly small requested success budget.
pub fn error_message(requested: Option<usize>, effective: usize, reason: &str) -> String {
    format!("Output overflow (on_overflow=error): {reason}. Requested max_output_bytes={}, effective budget={effective} bytes. Increase max_output_bytes or request a smaller explicit selection; no successful preview was returned.", requested.map_or_else(|| "default".into(), |n| n.to_string()))
}

/// Apply an intentional line window without inserting truncation markers.
/// Omitted sides select zero only when the other side was explicitly supplied.
pub fn line_window(source: &str, head: Option<usize>, tail: Option<usize>) -> String {
    if head.is_none() && tail.is_none() {
        return source.into();
    }
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    let head = head.unwrap_or(0).min(lines.len());
    let tail_start = lines.len().saturating_sub(tail.unwrap_or(0)).max(head);
    lines[..head]
        .iter()
        .chain(&lines[tail_start..])
        .copied()
        .collect()
}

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

pub use crate::resolve::{detect, mime_format, named_format};

/// Parsing runs off the async worker. Every caller still resolves/authorizes
/// the original bytes on every call; this cache contains syntax metadata only.
pub async fn index(format: Format, source: String) -> Result<Arc<Index>, NavigationError> {
    check_source(&source)?;
    tokio::task::spawn_blocking(move || cached_parse(format, &source))
        .await
        .map_err(|e| NavigationError::Internal(format!("structural parser failed: {e}")))?
}

/// Synchronous form of [`index`] for callers already off the async worker.
/// Parsing is bounded by the index's own time budget (about 2 seconds).
pub fn index_blocking(format: Format, source: &str) -> Result<Arc<Index>, NavigationError> {
    check_source(source)?;
    cached_parse(format, source)
}

fn check_source(source: &str) -> Result<(), NavigationError> {
    if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
        return Err(NavigationError::Content(
            "Structural input exceeds 4 MiB or contains NUL bytes".into(),
        ));
    }
    Ok(())
}

fn cached_parse(format: Format, source: &str) -> Result<Arc<Index>, NavigationError> {
    let snapshot = crate::snapshot(format, source);
    let cached = cache()?.get(&snapshot);
    cached.map_or_else(|| parse_into_cache(format, source, snapshot), Ok)
}

fn parse_into_cache(
    format: Format,
    source: &str,
    snapshot: String,
) -> Result<Arc<Index>, NavigationError> {
    let index = Arc::new(crate::parse(format, source, snapshot).map_err(NavigationError::Content)?);
    cache()?.insert(index.clone());
    Ok(index)
}

fn cache() -> Result<std::sync::MutexGuard<'static, IndexCache>, NavigationError> {
    CACHE
        .lock()
        .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))
}

/// An overflow candidate keeps no original bytes. The source must already have
/// a recoverable file/CID/log location before the caller shows a preview.
pub struct OverflowOutline {
    pub index: Arc<Index>,
}

impl OverflowOutline {
    /// Outline `source` when a known format (or, with `None`, content detection)
    /// gives a complete, useful index. Same as [`Self::prepare_hint`] with only a
    /// language.
    pub async fn prepare(source: &str, known: Option<Format>) -> Option<Self> {
        let hint = FormatHint {
            language: known.map(Format::name),
            ..Default::default()
        };
        Self::prepare_hint(source, &hint).await
    }

    /// Resolve the format with [`resolve_format`] (the same resolver structural
    /// reads use), then index off the async worker.
    pub async fn prepare_hint(source: &str, hint: &FormatHint<'_>) -> Option<Self> {
        let format = Self::format(source, hint)?;
        Self::useful(index(format, source.to_owned()).await.ok()?)
    }

    /// Blocking form of [`Self::prepare_hint`].
    pub fn prepare_blocking(source: &str, hint: &FormatHint<'_>) -> Option<Self> {
        let format = Self::format(source, hint)?;
        Self::useful(index_blocking(format, source).ok()?)
    }

    fn format(source: &str, hint: &FormatHint<'_>) -> Option<Format> {
        if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
            return None;
        }
        resolve_format(hint, source).ok().flatten()
    }

    fn useful(index: Arc<Index>) -> Option<Self> {
        // Scalars, empty documents, malformed logs and prose without any JSON
        // segment offer no useful navigation.
        let useful = match index.format {
            Format::Mixed => index
                .entries
                .iter()
                .any(|entry| entry.depth == 2 && entry.kind != "text"),
            format if format.is_data() => index.entries.len() > 1,
            _ => !index.entries.is_empty(),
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

mod preview;
pub use preview::{preview, Recovery};

#[cfg(test)]
mod tests;
