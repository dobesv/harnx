//! Session-bound navigation over the same physically bounded history windows.
use crate::nats_worker::session_read::{LoadedWindow, ReadMode, ReadOptions, ResolvedRead};
use harnx_core::session::SessionLogEntry;
use serde::Deserialize;
use serde_json::{json, Map, Value};

mod chronology;
mod identity;
mod source;
use identity::{
    canonical_projection, history_entry_id, selected_index, selection_arguments,
    validate_history_pointer,
};

pub(super) fn properties() -> Map<String, Value> {
    json!({
        "view":{"type":"string","enum":["content","outline"],"description":"content (default) keeps ordinary history reads. outline returns bounded chronological entry rows, including compaction boundaries. Add view=outline to an archived result's index_min/call_id arguments. With select and content_pointer, outlines only that explicit source."},
        "select":{"type":"string","description":"Session-bound h1 entry ID from a history outline. Reads exactly this projected entry and rejects changed content or call_id. Keep the same call_id used for discovery. Cannot combine index ranges, filters or entry_index."},
        "content_pointer":{"type":"string","description":"Exact JSON Pointer in the selected entry AFTER call_id projection, e.g. /content or /results/0/output/content/0/text. Strings are original text; other values are explicitly serialized JSON. No tool envelope is automatically unwrapped. Requires select."},
        "section":{"type":"string","description":"Section/symbol ID, qualified name or JSON Pointer within content_pointer. Obtain IDs with view=outline, select and content_pointer. byte_offset then addresses bytes within this selected section. Requires select and content_pointer; omit view=outline."},
        "language":{"type":"string","description":"Embedded source format hint: markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed. Without a hint, JSON values stay JSON and text detection is conservative. Requires select and content_pointer."},
        "offset":{"type":"integer","minimum":1,"description":"One-based structural outline row offset. Requires view=outline, select and content_pointer. Follow continuation with the same max_depth."},
        "max_depth":{"type":"integer","minimum":1,"description":"Maximum embedded outline depth, default 3. Requires view=outline, select and content_pointer. Follow expansion to discover deeper entries."}
    }).as_object().cloned().unwrap_or_default()
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HistoryNavigation {
    view: Option<String>,
    select: Option<String>,
    content_pointer: Option<String>,
    section: Option<String>,
    language: Option<String>,
    offset: Option<usize>,
    max_depth: Option<usize>,
    byte_offset: Option<usize>,
    #[serde(skip)]
    limit: Option<usize>,
}

impl HistoryNavigation {
    pub(super) fn extract(arguments: &mut Map<String, Value>) -> Result<Option<Self>, String> {
        let mut fields = Map::new();
        for key in [
            "view",
            "select",
            "content_pointer",
            "section",
            "language",
            "offset",
            "max_depth",
        ] {
            if let Some(value) = arguments.remove(key) {
                fields.insert(key.into(), value);
            }
        }
        let mut navigation: Self = serde_json::from_value(Value::Object(fields))
            .map_err(|e| format!("invalid navigation arguments: {e}"))?;
        if !matches!(
            navigation.view.as_deref(),
            None | Some("content" | "outline")
        ) {
            return Err("view must be content or outline".into());
        }
        if navigation.select.is_some() {
            navigation.byte_offset = arguments
                .remove("byte_offset")
                .filter(|v| !v.is_null())
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("invalid byte_offset: {e}"))?;
        }
        let active = navigation.view.as_deref() == Some("outline") || navigation.select.is_some();
        if active {
            navigation.limit = arguments
                .get("limit")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("invalid limit: {e}"))?;
        }
        if !active && navigation.has_source_options() {
            return Err("content_pointer, section, language, offset and max_depth require outline navigation or select".into());
        }
        Ok(active.then_some(navigation))
    }

    fn has_source_options(&self) -> bool {
        self.content_pointer.is_some()
            || self.section.is_some()
            || self.language.is_some()
            || self.offset.is_some()
            || self.max_depth.is_some()
    }

    pub(super) fn configure(&self, options: &mut ReadOptions, jaq: bool) -> Result<(), String> {
        if jaq || options.head_lines.is_some() || options.tail_lines.is_some() {
            return Err("history navigation cannot combine jaq or head_lines/tail_lines; use ordinary content reads for those controls".into());
        }
        self.validate_source_options()?;
        if let Some(id) = &self.select {
            if has_selection_filters(options) {
                return Err("select identifies one entry and cannot combine entry_index, index ranges or filters".into());
            }
            options.entry_index = Some(selected_index(id)?);
            options.byte_offset = Some(0);
        } else if options.entry_index.is_some() && options.byte_offset.is_none() {
            options.byte_offset = Some(0);
        } else if options.byte_offset.is_some() {
            return Err("outline byte_offset requires select; ordinary entry_index + byte_offset reads remain available without view=outline".into());
        }
        Ok(())
    }

    fn validate_source_options(&self) -> Result<(), String> {
        self.validate_projection()?;
        self.validate_paging()?;
        if let Some(pointer) = &self.content_pointer {
            validate_history_pointer(pointer)?;
        }
        if self.limit.is_some_and(|limit| {
            !(1..=crate::nats_worker::session_read::MAX_READ_LIMIT as usize).contains(&limit)
        }) {
            return Err("limit must be between 1 and 500".into());
        }
        if self.offset == Some(0) || self.max_depth == Some(0) {
            return Err("offset and max_depth must be positive".into());
        }
        if self
            .language
            .as_deref()
            .is_some_and(|s| harnx_structure::overflow::named_format(s).is_none())
        {
            return Err(
                "unsupported language; use markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed"
                    .into(),
            );
        }
        Ok(())
    }

    fn validate_projection(&self) -> Result<(), String> {
        if self.has_source_options() && self.select.is_none() {
            return Err(
                "embedded navigation requires the session-bound select ID from a history outline"
                    .into(),
            );
        }
        if self.content_pointer.is_none()
            && (self.section.is_some()
                || self.language.is_some()
                || self.offset.is_some()
                || self.max_depth.is_some())
        {
            return Err("section, language, offset and max_depth require content_pointer".into());
        }
        if self.section.is_some() && self.is_outline() {
            return Err("section cannot combine view=outline".into());
        }
        Ok(())
    }

    fn validate_paging(&self) -> Result<(), String> {
        if (self.offset.is_some() || self.max_depth.is_some()) && !self.is_outline() {
            return Err("offset and max_depth require an embedded outline".into());
        }
        if self.is_outline() && self.byte_offset.is_some() {
            return Err("byte_offset requires content selection, not view=outline".into());
        }
        Ok(())
    }

    fn is_outline(&self) -> bool {
        self.view.as_deref() == Some("outline")
    }

    pub(super) async fn page(
        &self,
        window: LoadedWindow,
        read: &ResolvedRead,
        session: &str,
        call_id: Option<&str>,
        structured: bool,
    ) -> Result<Value, String> {
        let context = NavigationContext {
            session,
            call_id,
            budget: read.max_output_bytes,
            structured,
        };
        match (window, &read.mode) {
            (
                LoadedWindow::Sequential {
                    entries,
                    capped,
                    scanned_through,
                },
                ReadMode::Sequential(sequence),
            ) => chronology::page(&entries, capped, scanned_through, sequence, &context),
            (
                LoadedWindow::Continuation { entries },
                ReadMode::Continuation { entry_index, .. },
            ) => {
                let entry = entries
                    .iter()
                    .find(|(i, _)| i == entry_index)
                    .map(|(_, entry)| entry)
                    .ok_or_else(|| {
                        format!("entry {entry_index} is not present in this session log")
                    })?;
                let id = history_entry_id(*entry_index, entry, &context)?;
                if self.select.as_ref().is_some_and(|selected| selected != &id) {
                    return Err("Stale or foreign history ID: session, entry, call_id projection or navigation version changed; request a new outline".into());
                }
                if self.is_outline() && self.content_pointer.is_none() {
                    return chronology::one(*entry_index, entry, &context);
                }
                self.source_page(*entry_index, entry, &id, &context).await
            }
            _ => Err("history navigation window does not match request".into()),
        }
    }
}

fn has_selection_filters(options: &ReadOptions) -> bool {
    options.entry_index.is_some()
        || options.byte_offset.is_some()
        || options.index_min.is_some()
        || options.index_max.is_some()
        || options.types.is_some()
        || options.tool_name.is_some()
        || options.text_regex.is_some()
}

struct NavigationContext<'a> {
    session: &'a str,
    call_id: Option<&'a str>,
    budget: usize,
    structured: bool,
}

impl NavigationContext<'_> {
    fn fits(&self, value: &Value) -> bool {
        crate::tool::session_json_output(value.clone(), self.structured)
            .value
            .to_string()
            .len()
            <= self.budget
    }

    fn require_fit(&self, value: Value) -> Result<Value, String> {
        if self.fits(&value) {
            Ok(value)
        } else {
            Err("history navigation metadata or one outline row exceeds max_output_bytes; increase the budget".into())
        }
    }
}

#[cfg(test)]
mod tests;
