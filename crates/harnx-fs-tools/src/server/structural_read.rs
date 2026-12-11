use super::{internal_error, invalid_params, tool_error, FsServer, ReadFileParams, ReadView};
use crate::script_result::ResultStyle;
use crate::structure::{self, Format, Index};
use harnx_core::safety::sanitize_output_text;
use harnx_structure::navigation::{self, NavigationError, NavigationOptions};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData, Role};
use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

impl ReadFileParams {
    pub(super) fn is_structural(&self) -> bool {
        self.view == Some(ReadView::Outline) || self.select.is_some()
    }
}

impl FsServer {
    pub(super) async fn structural_read(
        &self,
        path: &Path,
        bytes: Vec<u8>,
        params: &ReadFileParams,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        validate_options(params)?;
        if bytes.len() > structure::MAX_SOURCE_BYTES {
            return tool_error("Structural reads are limited to 4 MiB files. Use ordinary content reads or search.");
        }
        if params
            .language
            .as_deref()
            .is_some_and(|name| harnx_structure::named_format(name).is_none())
        {
            return tool_error("Unsupported language hint");
        }
        let source = match String::from_utf8(bytes) {
            Ok(source) if !source.contains('\0') => source,
            _ => return tool_error("Structural reads require UTF-8 text without NUL bytes. Use an ordinary content read."),
        };
        // Shared with overflow previews: language, then extension, then content.
        let hint = harnx_structure::FormatHint {
            language: params.language.as_deref(),
            mime: None,
            path: Some(path),
        };
        let format = match harnx_structure::resolve_format(&hint, &source) {
            Ok(Some(format)) => format,
            Ok(None) => match Format::for_path(path) {
                Ok(format) => format,
                Err(message) => return tool_error(message),
            },
            Err(message) => return tool_error(message),
        };
        let (source, index, hit) = self.structural_index(format, source).await?;
        let options = NavigationOptions {
            on_overflow: params.on_overflow,
            source_name: params.path.clone(),
            offset: params.offset,
            limit: params.limit,
            max_depth: params.max_depth,
            max_output_bytes: params.max_output_bytes,
            byte_offset: params.byte_offset,
            line_numbers: params.line_numbers,
        };
        let page = if let Some(selector) = &params.select {
            navigation::select(&source, &index, selector, &options)
        } else {
            navigation::outline(&index, hit, &options, style == ResultStyle::Script)
        };
        match page {
            Ok(mut page) => {
                page.fields["path"] = params.path.clone().into();
                Ok(result(page.fields, page.summary, style))
            }
            Err(NavigationError::InvalidOptions(message)) => Err(invalid_params(message)),
            Err(NavigationError::Content(message)) => tool_error(message),
            Err(NavigationError::Internal(message)) => Err(internal_error(message)),
        }
    }

    async fn structural_index(
        &self,
        format: Format,
        source: String,
    ) -> Result<(String, Arc<Index>, bool), ErrorData> {
        let cache = self.structure_cache.clone();
        tokio::task::spawn_blocking(move || {
            let snapshot = structure::snapshot(format, &source);
            let cached = cache
                .lock()
                .map_err(|_| internal_error("structure cache poisoned"))?
                .get(&snapshot);
            if let Some(index) = cached {
                return Ok((source, index, true));
            }
            let index =
                Arc::new(structure::parse(format, &source, snapshot).map_err(internal_error)?);
            cache
                .lock()
                .map_err(|_| internal_error("structure cache poisoned"))?
                .insert(index.clone());
            Ok((source, index, false))
        })
        .await
        .map_err(|e| internal_error(format!("structural parser failed: {e}")))?
    }
}

fn validate_options(params: &ReadFileParams) -> Result<(), ErrorData> {
    let filtered = [
        params.grep.is_some(),
        params.tail.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
    ];
    if filtered.contains(&true) {
        return Err(invalid_params("Structural reads cannot combine grep, tail, head_lines or tail_lines; use offset/limit"));
    }
    validate_selection_options(params)?;
    let positive = [
        params.offset,
        params.limit,
        params.max_depth,
        params.max_output_bytes,
    ];
    if positive.contains(&Some(0)) {
        return Err(invalid_params(
            "offset, limit, max_depth and max_output_bytes must be positive",
        ));
    }
    Ok(())
}

fn validate_selection_options(params: &ReadFileParams) -> Result<(), ErrorData> {
    if params.select.is_some()
        && (params.view == Some(ReadView::Outline) || params.max_depth.is_some())
    {
        return Err(invalid_params(
            "select cannot combine view=outline or max_depth",
        ));
    }
    if params.select.is_none() && params.byte_offset.is_some() {
        return Err(invalid_params("byte_offset requires select"));
    }
    if params.byte_offset.is_some() && params.offset.is_some() {
        return Err(invalid_params("Use either byte_offset or offset, not both"));
    }
    Ok(())
}

fn result(fields: Value, summary: String, style: ResultStyle) -> CallToolResult {
    if style == ResultStyle::Script {
        return crate::script_result::script_result(fields, summary);
    }
    let mut text = fields["text"].as_str().unwrap_or_default().to_string();
    if let Some(notes) = fields["notes"].as_array() {
        for note in notes.iter().filter_map(Value::as_str) {
            let _ = write!(text, "\n[{note}]");
        }
    }
    CallToolResult::success(vec![
        ContentBlock::text(sanitize_output_text(&text)).with_audience(vec![Role::Assistant]),
        ContentBlock::text(sanitize_output_text(&summary)).with_audience(vec![Role::User]),
    ])
}
