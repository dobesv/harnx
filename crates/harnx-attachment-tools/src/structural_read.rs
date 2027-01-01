//! Structural navigation runs only after resolving the CID on every call.
//! The cache holds syntax metadata, never authorization or attachment bytes.
use crate::handlers::{AttachmentReadParams, AttachmentView};
use crate::script_result::{script_result, ResultStyle};
use anyhow::Result;
use harnx_blob_store::ResolvedBlob;
use harnx_core::safety::sanitize_output_text;
use harnx_structure::navigation::{self, NavigationError, NavigationOptions, NavigationPage};
use harnx_structure::{Format, FormatHint, IndexCache};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, Role};
use std::sync::{Arc, LazyLock, Mutex};

static CACHE: LazyLock<Mutex<IndexCache>> = LazyLock::new(|| Mutex::new(IndexCache::default()));

pub(crate) async fn read(
    blob: ResolvedBlob,
    params: &AttachmentReadParams,
    style: ResultStyle,
) -> Result<CallToolResult> {
    let result = navigate(blob, params, style).await;
    Ok(match result {
        Ok(page) if style == ResultStyle::Script => script_result(page.fields, page.summary),
        Ok(page) => model_result(page),
        Err(NavigationError::Internal(message)) => return Err(anyhow::anyhow!(message)),
        Err(NavigationError::InvalidOptions(message) | NavigationError::Content(message)) => {
            CallToolResult::error(vec![ContentBlock::text(sanitize_output_text(&message))])
        }
    })
}

async fn navigate(
    blob: ResolvedBlob,
    params: &AttachmentReadParams,
    style: ResultStyle,
) -> Result<NavigationPage, NavigationError> {
    let source = structural_source(blob.bytes, params.language.as_deref())?;
    let format = language(params.language.as_deref(), &blob.mime_type, &source)
        .map_err(NavigationError::Content)?;
    let (source, index, hit) = tokio::task::spawn_blocking(move || {
        let (index, hit) = cached_index(format, &source)?;
        Ok::<_, NavigationError>((source, index, hit))
    })
    .await
    .map_err(|e| NavigationError::Internal(format!("structural parser failed: {e}")))??;
    let options = NavigationOptions {
        on_overflow: params.on_overflow,
        source_name: params.url.clone(),
        offset: params.offset,
        limit: params.limit,
        max_depth: params.max_depth,
        max_output_bytes: params.max_output_bytes,
        byte_offset: params.byte_offset,
        line_numbers: Some(false),
    };
    let page = match params.select.as_deref() {
        Some(selector) => navigation::select(&source, &index, selector, &options),
        None => navigation::outline(&index, hit, &options, style == ResultStyle::Script),
    };
    let mut page = page?;
    page.fields["url"] = params.url.clone().into();
    page.fields["content_type"] = blob.mime_type.into();
    Ok(page)
}

/// Check the language hint and size, then decode the attachment as text.
fn structural_source(bytes: Vec<u8>, language: Option<&str>) -> Result<String, NavigationError> {
    if language.is_some_and(|name| harnx_structure::named_format(name).is_none()) {
        return Err(NavigationError::Content(
            "Unsupported language; use markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed".into(),
        ));
    }
    if bytes.len() > harnx_structure::MAX_SOURCE_BYTES {
        return Err(NavigationError::Content(
            "Structural reads are limited to 4 MiB; use ordinary content reads".into(),
        ));
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|source| !source.contains('\0'))
        .ok_or_else(|| {
            NavigationError::Content("Structural reads require UTF-8 text without NUL bytes".into())
        })
}

/// Look up the parsed index for `source`, parsing and caching it on a miss.
/// Returns whether the index came from the cache. Blocking.
fn cached_index(
    format: Format,
    source: &str,
) -> Result<(Arc<harnx_structure::Index>, bool), NavigationError> {
    let key = harnx_structure::snapshot(format, source);
    let cached = cache()?.get(&key);
    cached.map_or_else(
        || parse_into_cache(format, source, key).map(|index| (index, false)),
        |index| Ok((index, true)),
    )
}

fn parse_into_cache(
    format: Format,
    source: &str,
    key: String,
) -> Result<Arc<harnx_structure::Index>, NavigationError> {
    let index =
        Arc::new(harnx_structure::parse(format, source, key).map_err(NavigationError::Content)?);
    cache()?.insert(index.clone());
    Ok(index)
}

fn cache() -> Result<std::sync::MutexGuard<'static, IndexCache>, NavigationError> {
    CACHE
        .lock()
        .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))
}

/// Validate combinations before any CID lookup, download or plan rendering.
pub(crate) fn validate_request(params: &AttachmentReadParams) -> Result<(), String> {
    if !params.is_structural() {
        return if params.max_depth.is_some() {
            Err("max_depth requires view=outline or select".into())
        } else {
            Ok(())
        };
    }
    if [
        params.offset,
        params.limit,
        params.max_depth,
        params.max_output_bytes,
    ]
    .contains(&Some(0))
    {
        return Err("offset, limit, max_depth and max_output_bytes must be positive".into());
    }
    validate_selection(params)
}

fn validate_selection(params: &AttachmentReadParams) -> Result<(), String> {
    if [
        params.grep.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
        params.byte_limit.is_some(),
    ]
    .contains(&true)
    {
        return Err("Structural reads cannot combine grep, head_lines, tail_lines or byte_limit; use offset/limit and max_output_bytes".into());
    }
    if params.select.is_some()
        && (params.view == Some(AttachmentView::Outline) || params.max_depth.is_some())
    {
        return Err("select cannot combine view=outline or max_depth".into());
    }
    if params.byte_offset.is_some() && (params.select.is_none() || params.offset.is_some()) {
        return Err("Structural byte_offset requires select and cannot combine offset; it is relative to selected source".into());
    }
    Ok(())
}

/// Same resolver as overflow previews ([`harnx_structure::resolve_format`]):
/// `language` wins, then a specific MIME type, then content detection. So an
/// outline ID or path shown in a preview resolves when read back here.
fn language(hint: Option<&str>, mime: &str, source: &str) -> Result<Format, String> {
    let base = crate::handlers::normalize_mime_base(mime);
    if !harnx_core::text_mime::is_text_mime_type(&base)
        && harnx_structure::mime_format(&base).is_none()
    {
        return Err(
            "Structural reads require a supported text attachment, not image or binary content"
                .into(),
        );
    }
    let hint = FormatHint {
        language: hint,
        mime: Some(mime),
        path: None,
    };
    harnx_structure::resolve_format(&hint, source)?.ok_or_else(|| "Content and MIME metadata do not identify a supported structure; pass language=markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed. CID storage does not retain filenames.".into())
}

fn model_result(page: NavigationPage) -> CallToolResult {
    let mut text = page.fields["text"].as_str().unwrap_or_default().to_string();
    if let Some(notes) = page.fields["notes"].as_array() {
        for note in notes.iter().filter_map(serde_json::Value::as_str) {
            text.push_str(&format!("\n[{note}]"));
        }
    }
    CallToolResult::success(vec![
        ContentBlock::text(sanitize_output_text(&text)).with_audience(vec![Role::Assistant]),
        ContentBlock::text(sanitize_output_text(&page.summary)).with_audience(vec![Role::User]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn poisoned_index_cache_propagates_internal_failure() {
        // Nextest isolates this deliberate poisoning to this test's process.
        let _ = std::panic::catch_unwind(|| {
            let _guard = CACHE.lock().unwrap();
            panic!("poison cache for failure-path coverage");
        });
        let blob = ResolvedBlob {
            mime_type: "text/markdown".into(),
            bytes: b"# Heading\ntext\n".to_vec(),
            etag: None,
            immutable: true,
        };
        let params = serde_json::from_value(json!({"url":"test", "view":"outline"})).unwrap();
        let error = read(blob, &params, ResultStyle::Model).await.unwrap_err();
        assert!(error.to_string().contains("structure cache poisoned"));
    }
}
