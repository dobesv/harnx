//! One-line tool-call labels, including a folded run's ` ×N` row.

use super::RenderToolCallArgs;
use crate::markdown_render::{render_markdown, ExtractedLink, MarkdownBlockData, RenderedEntry};
use ratatui::style::Style;
use ratatui::text::Line;

/// A folded run's template-only row: the one-line label followed by the
/// ` ×N` marker, so it reads like the unfolded row. Longer labels fall back
/// to the inline or header layouts, which also carry the marker.
pub(super) fn render_label_with_marker(
    args: &RenderToolCallArgs<'_>,
    markdown: &str,
    marker: &str,
    style: Style,
) -> Option<RenderedEntry> {
    let marker = super::super::fold_marker_span(marker);
    let available = usize::from(args.width).checked_sub(marker.width())?;
    let (mut line, links) = single_line_label(args, markdown, available, style)?;
    line.spans.push(marker);
    Some(entry_from_line(line, links, args.width))
}

/// Render `markdown` as exactly one line at `width`, or `None` when it
/// spans more.
pub(super) fn single_line_label(
    args: &RenderToolCallArgs<'_>,
    markdown: &str,
    width: usize,
    style: Style,
) -> Option<(Line<'static>, Vec<ExtractedLink>)> {
    if width == 0 || markdown.contains(['\r', '\n']) {
        return None;
    }
    let mut entry = render_markdown(markdown, style, width.try_into().ok()?, args.theme);
    let [MarkdownBlockData::Paragraph { lines, height: 1 }] = entry.blocks.as_mut_slice() else {
        return None;
    };
    let [line] = lines.as_mut_slice() else {
        return None;
    };
    Some((std::mem::take(line), std::mem::take(&mut entry.links)))
}

pub(super) fn entry_from_line(
    line: Line<'static>,
    links: Vec<ExtractedLink>,
    width: u16,
) -> RenderedEntry {
    let mut rendered = RenderedEntry::from_lines(vec![line], width);
    rendered.links = links;
    rendered
}
