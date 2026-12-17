//! Keep session-wait labels inline with their status, kind and timer.

use super::{tool_kind_icon, tool_status_icon, tool_status_label, RenderToolCallArgs};
use crate::markdown_render::{render_markdown, RenderedEntry};
use crate::types::ToolCallBody;
use harnx_core::event::ToolKind;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

pub(super) fn render(args: &RenderToolCallArgs<'_>, style: Style) -> Option<RenderedEntry> {
    render_without_header(args, style).or_else(|| render_inline(args, style))
}

fn render_without_header(args: &RenderToolCallArgs<'_>, style: Style) -> Option<RenderedEntry> {
    // Preserve the existing template-only layout when there is no metadata.
    let has_metadata = args.title.is_some()
        || matches!(args.kind, Some(kind) if kind != ToolKind::Other)
        || !args.locations.is_empty()
        || args.is_running
        || args.timer.is_some();
    match (args.body, args.fold_marker) {
        (Some(ToolCallBody::Markdown(markdown)), None) if !has_metadata => {
            Some(render_markdown(markdown, style, args.width, args.theme))
        }
        (Some(ToolCallBody::Markdown(markdown)), Some(marker)) if !has_metadata => {
            label::render_label_with_marker(args, markdown, marker, style)
        }
        _ => None,
    }
}

fn render_inline(args: &RenderToolCallArgs<'_>, style: Style) -> Option<RenderedEntry> {
    // Native session_wait only observes: it emits no live Markdown updates.
    // Restrict this layout to its identifying label, keeping arbitrary tool
    // progress bodies attached to their normal tool-name header.
    if !is_wait_label(args) {
        return None;
    }
    let Some(ToolCallBody::Markdown(markdown)) = args.body else {
        return None;
    };
    let mut line = status_prefix(args, style);
    let trailing: Vec<Span<'static>> = std::iter::once(Span::styled(
        args.timer.unwrap_or_default().to_string(),
        style,
    ))
    .chain(args.fold_marker.map(super::fold_marker_span))
    .collect();
    let trailing_width: usize = trailing.iter().map(Span::width).sum();
    let available = usize::from(args.width).checked_sub(line.width() + trailing_width)?;
    let (body, links) = label::single_line_label(args, markdown, available, style)?;
    line.spans.extend(body.spans);
    line.spans.extend(trailing);
    Some(label::entry_from_line(line, links, args.width))
}

fn status_prefix(args: &RenderToolCallArgs<'_>, style: Style) -> Line<'static> {
    let (icon, color) = tool_status_icon(args.status, args.is_running, args.spinner_index);
    let mut line = Line::from(Span::styled(format!("{icon} "), Style::default().fg(color)));
    if let Some(kind) = args.kind.filter(|kind| *kind != ToolKind::Other) {
        line.spans.push(Span::styled(
            format!("{} ", tool_kind_icon(kind)),
            Style::default().fg(Color::Cyan),
        ));
    }
    if let Some(status) = args.status.filter(|_| args.is_running) {
        line.spans.push(Span::styled(
            format!("[{}] ", tool_status_label(status)),
            style,
        ));
    }
    line
}

fn is_wait_label(args: &RenderToolCallArgs<'_>) -> bool {
    let Some(ToolCallBody::Markdown(markdown)) = args.body else {
        return false;
    };
    let wait = harnx_toolset::SUBAGENT_SESSION_WAIT_TOOL;
    let is_wait = args.tool_name == wait || args.tool_name.ends_with(&format!("_{wait}"));
    is_wait
        && args.title.is_none()
        && args.locations.is_empty()
        && markdown.starts_with("@ ")
        && markdown.contains("] wait ")
}

mod label;

#[cfg(test)]
mod tests;
