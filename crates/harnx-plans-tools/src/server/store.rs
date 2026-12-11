use super::params::ReplaceInContent;
use harnx_core::cid_url::{CidUrl, PlanItem, SessionRef};
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use serde_json::Value;
use similar::{ChangeTag, TextDiff};

pub(crate) struct BodyEdit {
    pub replace: Option<String>,
    pub append: Option<String>,
    pub replace_in: Option<ReplaceInContent>,
}

pub(crate) fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub(crate) fn gen_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:08x}", (nanos & 0xffff_ffff) as u32)
}

pub(crate) fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

pub(crate) fn plan_item_id(url: &str) -> Option<String> {
    match CidUrl::parse(url).ok()? {
        CidUrl::Plan {
            item: PlanItem::Task(id) | PlanItem::Note(id),
            ..
        } => Some(id),
        _ => None,
    }
}

pub(crate) fn slugify(value: &str) -> Result<String, ErrorData> {
    let mut slug = String::new();
    let mut separator = false;
    for byte in value.trim().bytes().map(|byte| byte.to_ascii_lowercase()) {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() {
            slug.push(char::from(byte));
            separator = false;
        } else if !slug.is_empty() && !separator {
            slug.push('-');
            separator = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return Err(ErrorData::invalid_params(
            "plan name must contain at least one letter or digit",
            None,
        ));
    }
    Ok(slug)
}

pub(crate) fn validate_item_id(value: &str) -> Result<String, ErrorData> {
    let value = value.trim().to_ascii_lowercase();
    let valid = (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !valid {
        return Err(ErrorData::invalid_params(
            "item ID must match [a-z0-9-] and contain 1-64 characters",
            None,
        ));
    }
    Ok(value)
}

fn parse_url(raw: &str, expected: &str) -> Result<CidUrl, ErrorData> {
    CidUrl::parse(raw).map_err(|error| {
        ErrorData::invalid_params(
            format!("invalid {expected} URL '{raw}': {error}; expected {expected}"),
            None,
        )
    })
}

pub(crate) fn parse_plan_url(raw: &str) -> Result<CidUrl, ErrorData> {
    let url = parse_url(raw, "cid:plan:<agent>/<session-id>/<slug>")?;
    if matches!(
        url,
        CidUrl::Plan {
            item: PlanItem::Index,
            ..
        }
    ) {
        Ok(url)
    } else {
        Err(ErrorData::invalid_params(
            format!("expected plan URL cid:plan:<agent>/<session-id>/<slug>; got '{raw}'"),
            None,
        ))
    }
}

pub(crate) fn parse_task_url(plan: &CidUrl, raw: &str) -> Result<CidUrl, ErrorData> {
    parse_item_url(plan, raw, true)
}

pub(crate) fn parse_note_url(plan: &CidUrl, raw: &str) -> Result<CidUrl, ErrorData> {
    parse_item_url(plan, raw, false)
}

fn parse_item_url(plan: &CidUrl, raw: &str, task: bool) -> Result<CidUrl, ErrorData> {
    let expected = if task {
        "cid:plan:<agent>/<session-id>/<slug>/tasks/<task-id>"
    } else {
        "cid:plan:<agent>/<session-id>/<slug>/notes/<note-id>"
    };
    let url = parse_url(raw, expected)?;
    let valid_item = match &url {
        CidUrl::Plan { item, .. } if task => matches!(item, PlanItem::Task(_)),
        CidUrl::Plan { item, .. } => matches!(item, PlanItem::Note(_)),
        _ => false,
    };
    let belongs_to_plan =
        valid_item && plan.session() == url.session() && plan_slug(plan) == plan_slug(&url);
    if !belongs_to_plan {
        return Err(ErrorData::invalid_params(
            format!("expected {expected} belonging to {plan}; got '{raw}'"),
            None,
        ));
    }
    Ok(url)
}

pub(crate) fn plan_slug(url: &CidUrl) -> &str {
    match url {
        CidUrl::Plan { slug, .. } => slug,
        CidUrl::Media { .. } => "",
    }
}

pub(crate) fn item_url(plan: &CidUrl, item: PlanItem) -> CidUrl {
    CidUrl::Plan {
        session: plan.session().clone(),
        slug: plan_slug(plan).to_string(),
        item,
    }
}

pub(crate) fn session_from_tool(
    session: &harnx_toolset::SessionRef,
) -> Result<SessionRef, ErrorData> {
    SessionRef::new(session.agent.clone(), session.session_id.clone()).map_err(|error| {
        ErrorData::invalid_params(format!("invalid caller session: {error}"), None)
    })
}

pub(crate) fn validate_dependencies(values: Vec<String>) -> Result<Vec<String>, ErrorData> {
    values
        .into_iter()
        .map(|raw| {
            let url = parse_url(&raw, "cid:plan:<agent>/<session-id>/<slug>/tasks/<task-id>")?;
            if matches!(
                url,
                CidUrl::Plan {
                    item: PlanItem::Task(_),
                    ..
                }
            ) {
                Ok(url.to_string())
            } else {
                Err(ErrorData::invalid_params(
                    format!("task dependency must be a task URL; got '{raw}'"),
                    None,
                ))
            }
        })
        .collect()
}

pub(crate) fn apply_body_edit(current: &str, edit: BodyEdit) -> Result<String, ErrorData> {
    let count = [
        edit.replace.is_some(),
        edit.append.is_some(),
        edit.replace_in.is_some(),
    ]
    .into_iter()
    .filter(|provided| *provided)
    .count();
    if count > 1 {
        return Err(ErrorData::invalid_params(
            "provide at most one body edit",
            None,
        ));
    }
    if let Some(replacement) = edit.replace {
        return Ok(replacement);
    }
    if let Some(append) = edit.append {
        let separator = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        return Ok(format!("{current}{separator}{append}"));
    }
    if let Some(replace_in) = edit.replace_in {
        return apply_replace_in(current, &replace_in);
    }
    Ok(current.to_string())
}

fn apply_replace_in(body: &str, edit: &ReplaceInContent) -> Result<String, ErrorData> {
    if edit.old_text.is_empty() {
        return Err(ErrorData::invalid_params(
            "old_text must not be empty",
            None,
        ));
    }
    if !body.contains(&edit.old_text) {
        return Err(ErrorData::invalid_params(
            format!("old_text {:?} not found in body", edit.old_text),
            None,
        ));
    }
    if edit.replace_all == Some(true) {
        Ok(body.replace(&edit.old_text, &edit.new_text))
    } else {
        Ok(body.replacen(&edit.old_text, &edit.new_text, 1))
    }
}

/// Keep script data out of text: `CallToolResult::structured` echoes it there.
pub(crate) fn result_structured(value: Value) -> CallToolResult {
    let mut result = CallToolResult::success(Vec::new());
    result.structured_content = Some(value);
    result
}

/// Discovery bodies are literal first lines, not generated summaries.
pub(crate) fn body_preview(body: &str) -> String {
    let first = body
        .split_once('\n')
        .map_or(body, |(line, _)| line.strip_suffix('\r').unwrap_or(line));
    first.chars().take(200).collect()
}

pub(crate) fn result_page(
    items: Vec<Value>,
    next_cursor: Option<String>,
    structured_result: bool,
) -> Result<CallToolResult, ErrorData> {
    let value = serde_json::json!({"items": items, "next_cursor": next_cursor});
    if structured_result {
        Ok(result_structured(value))
    } else {
        result_json(value)
    }
}

fn result_json(value: Value) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(&value)
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
    result_text(text)
}

pub(crate) fn result_text(text: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        text.into(),
    )]))
}

pub(crate) const PLAN_MARKDOWN_MIME: &str = "text/markdown; charset=utf-8";

#[derive(Clone)]
pub(crate) struct ResponseResource {
    url: String,
    name: &'static str,
    label: String,
}

impl ResponseResource {
    pub(crate) fn new(url: &CidUrl, name: &'static str, label: impl Into<String>) -> Self {
        Self {
            url: url.to_string(),
            name,
            label: label.into(),
        }
    }
}

pub(crate) fn item_resources(
    plan: &CidUrl,
    item: &CidUrl,
    name: &'static str,
    item_label: &str,
) -> Vec<ResponseResource> {
    vec![
        ResponseResource::new(plan, "plan", "Plan Index"),
        ResponseResource::new(item, name, item_label),
    ]
}

pub(crate) fn result_document(
    value: Value,
    resources: Vec<ResponseResource>,
    structured_result: bool,
) -> Result<CallToolResult, ErrorData> {
    if structured_result {
        Ok(result_structured(value))
    } else {
        result_json_with_resources(value, resources)
    }
}

fn result_json_with_resources(
    value: Value,
    resources: Vec<ResponseResource>,
) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(&value)
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
    result_text_with_resources(text, resources)
}

pub(crate) fn result_text_with_resources(
    text: String,
    resources: Vec<ResponseResource>,
) -> Result<CallToolResult, ErrorData> {
    let mut content = vec![ContentBlock::text(text)];
    if !resources.is_empty() {
        let links = resources
            .iter()
            .map(|resource| format!("[{}]({})", markdown_label(&resource.label), resource.url))
            .collect::<Vec<_>>()
            .join(" · ");
        content.push(ContentBlock::text(links));
    }
    content.extend(resources.into_iter().map(|resource| {
        ContentBlock::resource_link(
            rmcp::model::Resource::new(resource.url, resource.name)
                .with_mime_type(PLAN_MARKDOWN_MIME),
        )
    }));
    Ok(CallToolResult::success(content))
}

fn markdown_label(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

pub(crate) struct ChangeResult {
    pub message: String,
    pub summary: String,
}

impl ChangeResult {
    fn into_text(self) -> String {
        if self.summary.is_empty() {
            self.message
        } else {
            format!("{}\n\n{}", self.message, self.summary)
        }
    }
}

pub(crate) fn result_with_change(input: ChangeResult) -> Result<CallToolResult, ErrorData> {
    result_text(input.into_text())
}

pub(crate) fn result_with_change_and_resources(
    input: ChangeResult,
    resources: Vec<ResponseResource>,
) -> Result<CallToolResult, ErrorData> {
    result_text_with_resources(input.into_text(), resources)
}

pub(crate) struct DocumentChange<'a> {
    pub before: &'a str,
    pub after: &'a str,
    pub path: &'a str,
}

pub(crate) fn change_summary(input: DocumentChange<'_>) -> String {
    let DocumentChange {
        before,
        after,
        path,
    } = input;
    if before == after {
        return String::new();
    }
    let changes = TextDiff::from_lines(before, after);
    let mut added = 0;
    let mut removed = 0;
    for change in changes.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    format!("{path}: {added} lines added, {removed} lines removed")
}

pub(crate) fn map_internal(error: anyhow::Error) -> ErrorData {
    ErrorData::internal_error(error.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_count_changed_lines_without_echoing_content() {
        for (before, after, expected) in [
            ("", "", ""),
            ("same", "same", ""),
            ("", "new\n文🙂", "doc: 2 lines added, 0 lines removed"),
            ("old\ntext\n", "", "doc: 0 lines added, 2 lines removed"),
            (
                "keep\nold\nend\n",
                "keep\nnew\nend\n",
                "doc: 1 lines added, 1 lines removed",
            ),
            ("line", "line\n", "doc: 1 lines added, 1 lines removed"),
        ] {
            assert_eq!(
                change_summary(DocumentChange {
                    before,
                    after,
                    path: "doc"
                }),
                expected
            );
        }
        let before = "unchanged\n".repeat(10_000);
        let after = format!("{before}new\n");
        assert_eq!(
            change_summary(DocumentChange {
                before: &before,
                after: &after,
                path: "doc"
            }),
            "doc: 1 lines added, 0 lines removed"
        );
    }
}
