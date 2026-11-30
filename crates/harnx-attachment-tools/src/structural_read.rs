//! Structural navigation runs only after resolving the CID on every call.
//! The cache holds syntax metadata, never authorization or attachment bytes.
use crate::handlers::{AttachmentReadParams, AttachmentView};
use crate::script_result::{script_result, ResultStyle};
use anyhow::Result;
use harnx_blob_store::ResolvedBlob;
use harnx_core::safety::sanitize_output_text;
use harnx_structure::navigation::{self, NavigationError, NavigationOptions, NavigationPage};
use harnx_structure::{Format, IndexCache};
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
    let format =
        language(params.language.as_deref(), &blob.mime_type).map_err(NavigationError::Content)?;
    if blob.bytes.len() > harnx_structure::MAX_SOURCE_BYTES {
        return Err(NavigationError::Content(
            "Structural reads are limited to 4 MiB; use ordinary content reads".into(),
        ));
    }
    let source = String::from_utf8(blob.bytes)
        .ok()
        .filter(|source| !source.contains('\0'))
        .ok_or_else(|| {
            NavigationError::Content("Structural reads require UTF-8 text without NUL bytes".into())
        })?;
    let (source, index, hit) = tokio::task::spawn_blocking(move || {
        let key = harnx_structure::snapshot(format, &source);
        let cached = CACHE
            .lock()
            .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))?
            .get(&key);
        let (index, hit) = match cached {
            Some(index) => (index, true),
            None => {
                let index = Arc::new(
                    harnx_structure::parse(format, &source, key)
                        .map_err(NavigationError::Content)?,
                );
                CACHE
                    .lock()
                    .map_err(|_| NavigationError::Internal("structure cache poisoned".into()))?
                    .insert(index.clone());
                (index, false)
            }
        };
        Ok::<_, NavigationError>((source, index, hit))
    })
    .await
    .map_err(|e| NavigationError::Internal(format!("structural parser failed: {e}")))??;
    let options = NavigationOptions {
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

/// Validate combinations before any CID lookup, download or plan rendering.
pub(crate) fn validate_request(params: &AttachmentReadParams) -> Result<(), String> {
    if !params.is_structural() {
        return if params.language.is_some() || params.max_depth.is_some() {
            Err("language and max_depth require view=outline or select".into())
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

fn language(hint: Option<&str>, mime: &str) -> Result<Format, String> {
    let base = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if base.starts_with("image/")
        || (!base.starts_with("text/")
            && !matches!(
                base.as_str(),
                "application/json"
                    | "application/yaml"
                    | "application/x-yaml"
                    | "application/typescript"
                    | "application/x-python"
                    | "application/x-rust"
            ))
    {
        return Err(
            "Structural reads require a supported text attachment, not image or binary content"
                .into(),
        );
    }
    let name = if let Some(hint) = hint {
        hint
    } else {
        match base.as_str() {
        "text/markdown" | "text/x-markdown" => "markdown",
        "application/json" | "text/json" => "json",
        "application/yaml" | "application/x-yaml" | "text/yaml" | "text/x-yaml" => "yaml",
        "text/rust" | "text/x-rust" | "application/x-rust" => "rust",
        "text/typescript" | "application/typescript" | "text/x-typescript" => "typescript",
        "text/tsx" => "tsx",
        "text/x-python" | "text/python" | "application/x-python" => "python",
        _ => return Err("MIME metadata does not identify a supported language; pass language=markdown, rust, typescript, tsx, python, json or yaml. CID storage does not retain filenames.".into()),
    }
    };
    match name.to_ascii_lowercase().as_str() {
        "markdown" => Ok(Format::Markdown),
        "rust" => Ok(Format::Rust),
        "typescript" => Ok(Format::TypeScript),
        "tsx" => Ok(Format::Tsx),
        "python" => Ok(Format::Python),
        "json" => Ok(Format::Json),
        "yaml" => Ok(Format::Yaml),
        _ => Err(
            "Unsupported language; use markdown, rust, typescript, tsx, python, json or yaml"
                .into(),
        ),
    }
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
