//! Retained-log selection makes overflow outlines actionable without rerunning commands.
use super::log_read::DEFAULT_LOG_LIMIT;
use super::{
    internal_error, invalid_params, tool_error, BashServer, CallToolResult, ContentBlock,
    ErrorData, ReadExecLogParams,
};
use harnx_core::safety::sanitize_output_text;
use harnx_structure::{
    navigation::{self, NavigationError, NavigationOptions},
    overflow, MAX_SOURCE_BYTES,
};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::Role;
use tokio::io::AsyncReadExt;

pub(super) fn requested(params: &ReadExecLogParams) -> bool {
    params.view.as_deref() == Some("outline") || params.select.is_some()
}

pub(super) fn validate(params: &ReadExecLogParams) -> Result<(), ErrorData> {
    if params
        .language
        .as_deref()
        .is_some_and(|name| overflow::named_format(name).is_none())
    {
        return Err(invalid_params("Unsupported language hint"));
    }
    super::overflow::policy(
        params.on_overflow,
        explicit_selection(params) || requested(params),
    )?;

    if params
        .view
        .as_deref()
        .is_some_and(|view| view != "content" && view != "outline")
    {
        return Err(invalid_params("view must be content or outline"));
    }
    if !requested(params) {
        if params.byte_offset.is_some() || params.max_depth.is_some() {
            return Err(invalid_params(
                "byte_offset requires select; max_depth requires view=outline",
            ));
        }
        return Ok(());
    }
    validate_selection(params)
}

fn explicit_selection(params: &ReadExecLogParams) -> bool {
    [
        params.offset.is_some(),
        params.limit.is_some(),
        params.tail.is_some(),
        params.grep.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
    ]
    .contains(&true)
}

fn validate_selection(params: &ReadExecLogParams) -> Result<(), ErrorData> {
    let filtered = [
        params.tail.is_some(),
        params.grep.is_some(),
        params.head_lines.is_some(),
        params.tail_lines.is_some(),
    ];
    if filtered.contains(&true) {
        return Err(invalid_params(
            "Structural log reads cannot combine tail, grep, head_lines or tail_lines",
        ));
    }
    if params.select.is_some()
        && (params.view.as_deref() == Some("outline") || params.max_depth.is_some())
    {
        return Err(invalid_params(
            "select cannot combine view=outline or max_depth",
        ));
    }
    if params.byte_offset.is_some() && (params.select.is_none() || params.offset.is_some()) {
        return Err(invalid_params(
            "byte_offset requires select and cannot combine offset",
        ));
    }
    Ok(())
}

impl BashServer {
    pub(super) async fn structural_log(
        &self,
        params: ReadExecLogParams,
        script: bool,
    ) -> Result<CallToolResult, ErrorData> {
        validate(&params)?;
        let path = self.open_log(&params).await?;
        let source = match read_bounded(&path).await {
            Ok(source) => source,
            Err(error) => return navigation_error(error),
        };
        let format = match params.language.as_deref() {
            Some(name) => overflow::named_format(name),
            None => overflow::detect(&source),
        };
        let Some(format) = format else {
            return tool_error("Cannot detect log format; supply language=markdown, rust, typescript, tsx, python, json, yaml, ndjson or mixed");
        };
        let index = match overflow::index(format, source.clone()).await {
            Ok(index) => index,
            Err(NavigationError::Internal(message)) => return Err(internal_error(message)),
            Err(NavigationError::Content(message) | NavigationError::InvalidOptions(message)) => {
                return tool_error(message)
            }
        };
        let mut page = match log_page(&source, &index, &params, script) {
            Ok(page) => page,
            Err(error) => return navigation_error(error),
        };
        page.fields["execution_id"] = params.execution_id.into();
        page.fields["stream"] = params.stream.into();
        render_page(page, script)
    }
}

fn render_page(
    page: navigation::NavigationPage,
    script: bool,
) -> Result<CallToolResult, ErrorData> {
    if script {
        return Ok(super::script_pending::structured(page.fields, page.summary));
    }
    let mut text = page.fields["text"].as_str().unwrap_or_default().to_string();
    for note in page.fields["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
    {
        text.push_str(&format!("\n[{note}]"));
    }
    Ok(CallToolResult::success(vec![
        ContentBlock::text(sanitize_output_text(&text)).with_audience(vec![Role::Assistant]),
        ContentBlock::text(page.summary).with_audience(vec![Role::User]),
    ]))
}

fn log_page(
    source: &str,
    index: &harnx_structure::Index,
    params: &ReadExecLogParams,
    script: bool,
) -> Result<navigation::NavigationPage, NavigationError> {
    let options = NavigationOptions {
        on_overflow: params.on_overflow,
        source_name: format!("{}/{}", params.execution_id, params.stream),
        offset: params.offset,
        limit: params.limit,
        max_depth: params.max_depth,
        byte_offset: params.byte_offset,
        max_output_bytes: params.max_output_bytes,
        line_numbers: Some(params.line_numbers.unwrap_or(!script)),
    };
    match params.select.as_deref() {
        Some(selector) => navigation::select(source, index, selector, &options),
        None => navigation::outline(index, false, &options, script),
    }
}

async fn read_bounded(path: &std::path::Path) -> Result<String, NavigationError> {
    let read_error = |error| NavigationError::Internal(format!("read log: {error}"));
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(read_error)?
        .take((MAX_SOURCE_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.map_err(read_error)?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(NavigationError::Content(
            "Structural log reads are limited to 4 MiB; use ordinary log paging".into(),
        ));
    }
    match String::from_utf8(bytes) {
        Ok(source) if !source.contains('\0') => Ok(source),
        _ => Err(NavigationError::Content(
            "Structural logs require UTF-8 text without NUL bytes".into(),
        )),
    }
}

fn navigation_error(error: NavigationError) -> Result<CallToolResult, ErrorData> {
    match error {
        NavigationError::Internal(message) => Err(internal_error(message)),
        NavigationError::InvalidOptions(message) => Err(invalid_params(message)),
        NavigationError::Content(message) => tool_error(message),
    }
}

pub(super) async fn overflow_read(
    source: &str,
    params: &ReadExecLogParams,
) -> Result<Option<CallToolResult>, ErrorData> {
    let mode = super::overflow::policy(params.on_overflow, explicit_selection(params))?;
    if matches!(
        mode,
        overflow::OverflowMode::HeadTail | overflow::OverflowMode::Error
    ) {
        return Ok(None);
    }
    let opts = super::BashServer::truncate_opts_from(None, None, params.max_output_bytes);
    if source.lines().take(DEFAULT_LOG_LIMIT + 1).count() <= DEFAULT_LOG_LIMIT
        && !overflow::read_exceeds(source, &opts, params.line_numbers.unwrap_or(true))
    {
        return Ok(None);
    }
    let known = params.language.as_deref().and_then(overflow::named_format);
    if let Some(outline) = overflow::OverflowOutline::prepare(source, known).await {
        let common = serde_json::json!({"execution_id":params.execution_id,"stream":params.stream,"language":outline.index.format.name()});
        let fitted = outline.fit(opts.max_output_bytes, |page| {
            CallToolResult::success(vec![
                ContentBlock::text(overflow::text(page, "this read_exec_log tool", &common))
                    .with_audience(vec![Role::Assistant]),
                ContentBlock::text(
                    "Read a bounded table of contents of the retained execution log",
                )
                .with_audience(vec![Role::User]),
            ])
        });
        if fitted.is_some() {
            return Ok(fitted);
        }
    }
    Ok(unavailable_read(params, mode))
}

fn unavailable_read(
    params: &ReadExecLogParams,
    mode: overflow::OverflowMode,
) -> Option<CallToolResult> {
    if mode != overflow::OverflowMode::Outline {
        return None;
    }
    let opts = super::BashServer::truncate_opts_from(None, None, params.max_output_bytes);
    Some(overflow::fallback(opts.max_output_bytes, |notice| {
        CallToolResult::success(vec![ContentBlock::text(notice)])
    }))
}
