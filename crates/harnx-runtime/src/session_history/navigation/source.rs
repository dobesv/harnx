//! Explicit projection into an entry; never guess which envelope text is a document.
use super::{
    canonical_projection, json, selection_arguments, HistoryNavigation, NavigationContext,
    SessionLogEntry, Value,
};
use harnx_structure::{
    navigation::{self, NavigationError, NavigationOptions},
    Format, Index, IndexCache,
};
use std::sync::{Arc, LazyLock, Mutex};

static CACHE: LazyLock<Mutex<IndexCache>> = LazyLock::new(|| Mutex::new(IndexCache::default()));

struct HistorySource {
    text: String,
    encoding: &'static str,
}

impl HistorySource {
    fn project(entry: &SessionLogEntry, pointer: Option<&str>) -> Result<Self, String> {
        let entry = canonical_projection(entry)?;
        let Some(pointer) = pointer else {
            return Ok(Self {
                text: serde_yaml::to_string(&entry).map_err(|e| e.to_string())?,
                encoding: "entry_yaml",
            });
        };
        let selected = entry.pointer(pointer).ok_or_else(|| "content_pointer does not identify a value in the projected entry; use an exact JSON Pointer".to_string())?;
        match selected {
            Value::String(text) => Ok(Self {
                text: text.clone(),
                encoding: "original_text",
            }),
            other => Ok(Self {
                text: other.to_string(),
                encoding: "serialized_json",
            }),
        }
    }

    fn format(&self, hint: Option<&str>) -> Result<Format, String> {
        hint.and_then(harnx_structure::overflow::named_format)
            .or_else(|| (self.encoding == "serialized_json").then_some(Format::Json))
            .or_else(|| harnx_structure::overflow::detect(&self.text))
            .ok_or_else(|| "Cannot detect a supported document in content_pointer; provide language or read its ordinary content".into())
    }
}

impl HistoryNavigation {
    pub(super) async fn source_page(
        &self,
        index: u64,
        entry: &SessionLogEntry,
        id: &str,
        context: &NavigationContext<'_>,
    ) -> Result<Value, String> {
        let source = HistorySource::project(entry, self.content_pointer.as_deref())?;
        let mut base = json!({"entry_index":index,"entry_id":id,"content_pointer":self.content_pointer,"encoding":source.encoding});
        if let Some(call_id) = context.call_id {
            base["call_id"] = call_id.into();
        }
        let mut args = selection_arguments(id, context.call_id);
        // The caller's own budget, never the clamped one: the next read gets
        // its own headroom clamp.
        if let Some(supplied) = context.limits.supplied {
            args["max_output_bytes"] = supplied.into();
        }
        if let Some(pointer) = &self.content_pointer {
            args["content_pointer"] = pointer.clone().into();
        }
        let original = SelectedHistoryText {
            source: &source.text,
            start: self.byte_offset.unwrap_or(0),
            origin: 0,
        };
        if !self.is_outline() && self.section.is_none() {
            return original.fit(base, args, context);
        }
        let format = source.format(self.language.as_deref())?;
        let parsed = parse(format, source.text.clone()).await?;
        base["language"] = format.name().into();
        args["language"] = format.name().into();
        if self.is_outline() {
            return self.outline_page(&parsed, base, args, context);
        }
        let selected = self.matching_section(&parsed)?;
        args["section"] = selected.id.clone().into();
        base["section_id"] = selected.id.clone().into();
        base["source_end_byte"] = selected.end_byte.into();
        let text = source
            .text
            .get(selected.start_byte..selected.end_byte)
            .ok_or("selected section has invalid source ranges")?;
        SelectedHistoryText {
            source: text,
            origin: selected.start_byte,
            ..original
        }
        .fit(base, args, context)
    }

    fn matching_section<'a>(&self, index: &'a Index) -> Result<&'a harnx_structure::Entry, String> {
        let selector = self.section.as_deref().ok_or("section is required")?;
        if !index.complete {
            return Err(
                "Section selection requires a complete syntax index; use an ordinary content read"
                    .into(),
            );
        }
        let matches = index.matches(selector)?;
        match matches.as_slice() {
            [] => Err("No section matches; request an embedded outline to discover IDs".into()),
            [entry] => Ok(entry),
            _ => Err(
                "Ambiguous section; select an ID or qualified path from an embedded outline".into(),
            ),
        }
    }

    fn outline_page(
        &self,
        index: &Index,
        base: Value,
        mut args: Value,
        context: &NavigationContext<'_>,
    ) -> Result<Value, String> {
        args["view"] = "outline".into();
        if let Some(limit) = self.limit {
            args["limit"] = limit.into();
        }
        let depth = self
            .max_depth
            .unwrap_or(harnx_structure::overflow::PREVIEW_DEPTH);
        args["max_depth"] = depth.into();
        let mut limit = self
            .limit
            .unwrap_or(crate::nats_worker::session_read::DEFAULT_READ_LIMIT as usize);
        while limit > 0 {
            let mut outline = navigation::outline(
                index,
                false,
                &NavigationOptions {
                    offset: self.offset,
                    limit: Some(limit),
                    max_depth: Some(depth),
                    max_output_bytes: Some(context.budget),
                    ..Default::default()
                },
                true,
            )
            .map_err(|error| outline_error(error, context))?;
            // Cache accounting is private to this adapter, not navigation data.
            if let Some(fields) = outline.fields.as_object_mut() {
                fields.shift_remove("cache_hit");
            }
            let mut page = base.clone();
            page["view"] = "outline".into();
            let mut next = args.clone();
            next["offset"] = outline.fields["next_offset"].clone();
            page["continuation"] = if next["offset"].is_null() {
                Value::Null
            } else {
                next
            };
            if let Some(expansion) = expansion(index, depth, &args) {
                page["expansion"] = expansion;
            }
            page["outline"] = outline.fields;
            if context.fits(&page) {
                return Ok(page);
            }
            limit /= 2;
        }
        Err(context.too_small("One structural outline row with provenance"))
    }
}

/// The navigation error for an outline page. The budget may be the
/// headroom clamp, which the caller can't raise, so one row too large for
/// it gets the clamp-aware advice.
fn outline_error(error: NavigationError, context: &NavigationContext<'_>) -> String {
    match error {
        NavigationError::Content(message) if message == navigation::OUTLINE_ENTRY_TOO_LARGE => {
            context.too_small("One structural outline row with provenance")
        }
        error => navigation_error(error),
    }
}

/// The arguments that show the next depth below `depth`, if any entry is
/// deeper.
fn expansion(index: &Index, depth: usize, args: &Value) -> Option<Value> {
    let next_depth = index
        .entries
        .iter()
        .filter(|e| e.depth > depth)
        .map(|e| e.depth)
        .min()?;
    let mut expansion = args.clone();
    expansion["max_depth"] = next_depth.into();
    Some(expansion)
}

async fn parse(format: Format, source: String) -> Result<Arc<Index>, String> {
    if source.len() > harnx_structure::MAX_SOURCE_BYTES {
        return Err("Embedded outlines are limited to 4 MiB; use content paging".into());
    }
    tokio::task::spawn_blocking(move || {
        let key = harnx_structure::snapshot(format, &source);
        if let Some(index) = CACHE
            .lock()
            .map_err(|_| "history outline cache unavailable")?
            .get(&key)
        {
            return Ok(index);
        }
        let index = Arc::new(harnx_structure::parse(format, &source, key)?);
        CACHE
            .lock()
            .map_err(|_| "history outline cache unavailable")?
            .insert(index.clone());
        Ok(index)
    })
    .await
    .map_err(|e| format!("history outline indexing failed: {e}"))?
}

fn navigation_error(error: NavigationError) -> String {
    match error {
        NavigationError::InvalidOptions(s)
        | NavigationError::Content(s)
        | NavigationError::Internal(s) => s,
    }
}

struct SelectedHistoryText<'a> {
    source: &'a str,
    start: usize,
    origin: usize,
}

impl SelectedHistoryText<'_> {
    // Fit the real model/script envelope, including escaped JSON and all provenance.
    fn fit(
        &self,
        base: Value,
        args: Value,
        context: &NavigationContext<'_>,
    ) -> Result<Value, String> {
        let Self { source, start, .. } = *self;
        if start > source.len() || !source.is_char_boundary(start) {
            return Err("byte_offset must be a UTF-8 boundary within the selected content".into());
        }
        let mut low = 0;
        let mut high = (source.len() - start).min(context.budget);
        // Completing the source removes continuation metadata, so that last
        // candidate can fit even when a shorter, incomplete candidate cannot.
        if let Some(complete) = self.complete_content_page(&base, &args, context) {
            return Ok(complete);
        }
        let mut best = None;
        while low <= high {
            let mid = low + (high - low) / 2;
            let mut end = start + mid;
            while !source.is_char_boundary(end) {
                end -= 1;
            }
            let page = self.content_page(&source[start..end], base.clone(), args.clone());
            if context.fits(&page) {
                best = Some(page);
                low = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                high = mid - 1;
            }
        }
        let page = best.ok_or_else(|| context.too_small("history navigation metadata"))?;
        if page["text"] == "" && start < source.len() {
            return Err(context.too_small("No selected content"));
        }
        Ok(page)
    }

    fn complete_content_page(
        &self,
        base: &Value,
        args: &Value,
        context: &NavigationContext<'_>,
    ) -> Option<Value> {
        let complete = (self.source.len() - self.start <= context.budget)
            .then(|| self.content_page(&self.source[self.start..], base.clone(), args.clone()))?;
        context.fits(&complete).then_some(complete)
    }

    fn content_page(&self, text: &str, mut base: Value, mut args: Value) -> Value {
        let next = self.start + text.len();
        let total = self.source.len();
        base["view"] = "content".into();
        base["text"] = text.into();
        base["byte_offset"] = self.start.into();
        base["total_bytes"] = total.into();
        base["source_start_byte"] = self.origin.into();
        base["complete"] = (next == total).into();
        base["next_byte_offset"] = if next < total {
            json!(next)
        } else {
            Value::Null
        };
        args["byte_offset"] = next.into();
        base["continuation"] = if next < total { args } else { Value::Null };
        base
    }
}
