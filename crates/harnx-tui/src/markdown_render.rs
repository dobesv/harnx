use std::ops::Range;
use std::sync::LazyLock;

use crate::hyperlink::web_link_style;
use pulldown_cmark::{
    CodeBlockKind, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd, TextMergeWithOffset,
};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Cell, Paragraph, Row, Table, Widget, Wrap},
    Frame,
};
use ratatui_widget_scrolling::ScrollState;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color as SyntectColor, FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use textwrap::{core::Word, WordSeparator, WordSplitter};
use unicode_width::UnicodeWidthStr;

/// Comes from <https://github.com/sharkdp/bat/raw/5e77ca37e89c873e4490b42ff556370dc5c6ba4f/assets/syntaxes.bin>
const SYNTAXES: &[u8] = include_bytes!("../../harnx-render/assets/syntaxes.bin");

static SYNTAX_SET: LazyLock<Option<SyntaxSet>> =
    LazyLock::new(|| syntect::dumps::from_uncompressed_data::<SyntaxSet>(SYNTAXES).ok());

/// Language name mappings for syntax detection (e.g., "csharp" -> "C#")
static LANG_MAPS: LazyLock<std::collections::HashMap<String, String>> = LazyLock::new(|| {
    let mut m = std::collections::HashMap::new();
    m.insert("csharp".into(), "C#".into());
    m.insert("php".into(), "PHP Source".into());
    m
});

#[derive(Clone, Debug)]
pub enum MarkdownBlockData {
    Paragraph {
        lines: Vec<Line<'static>>,
        height: u16,
    },
    Table {
        header: Option<Vec<Cell<'static>>>,
        header_height: u16,
        rows: Vec<Vec<Cell<'static>>>,
        row_heights: Vec<u16>,
        col_widths: Vec<u16>,
        height: u16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedLink {
    pub text: String,
    pub url: String,
}

#[derive(Clone, Debug, Default)]
pub struct RenderedEntry {
    pub blocks: Vec<MarkdownBlockData>,
    pub total_height: u16,
    pub links: Vec<ExtractedLink>,
}

/// The entry with the focus, if any, and whether to scroll to it: the last two
/// arguments of [`ScrollState::lay_out`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EntryFocus {
    pub item: Option<usize>,
    pub show: bool,
}

/// Draws `entries` below each other in `area`, scrolled by `scroll`.
pub(crate) fn render_entries(
    frame: &mut Frame<'_>,
    area: Rect,
    scroll: &mut ScrollState,
    entries: &[RenderedEntry],
    focus: EntryFocus,
) {
    let height = |entry: &RenderedEntry| usize::from(entry.total_height);
    let heights = entries.iter().map(height).collect();
    scroll.lay_out(area, heights, focus.item, focus.show);
    scroll.render(frame, area, entries, |entry| (height(entry), entry.clone()));
}

impl RenderedEntry {
    pub fn from_lines(lines: Vec<Line<'static>>, width: u16) -> RenderedEntry {
        if lines.is_empty() {
            return RenderedEntry::default();
        }
        let height = paragraph_height(&lines, width);
        RenderedEntry {
            blocks: vec![MarkdownBlockData::Paragraph { lines, height }],
            total_height: height,
            links: Vec::new(),
        }
    }

    pub fn reverse_style(&mut self) {
        let reverse = Style::default().add_modifier(Modifier::REVERSED);
        for block in &mut self.blocks {
            block.reverse_style(reverse);
        }
    }
}

impl MarkdownBlockData {
    fn reverse_style(&mut self, reverse: Style) {
        match self {
            MarkdownBlockData::Paragraph { lines, .. } => reverse_lines(lines, reverse),
            MarkdownBlockData::Table { rows, header, .. } => {
                reverse_table(rows, header.as_mut(), reverse);
            }
        }
    }
}

fn reverse_lines(lines: &mut [Line<'static>], reverse: Style) {
    for line in lines {
        line.style = line.style.patch(reverse);
        for span in &mut line.spans {
            span.style = span.style.patch(reverse);
        }
    }
}

fn reverse_table(
    rows: &mut [Vec<Cell<'static>>],
    header: Option<&mut Vec<Cell<'static>>>,
    reverse: Style,
) {
    if let Some(header) = header {
        reverse_cells(header, reverse);
    }
    for row in rows {
        reverse_cells(row, reverse);
    }
}

fn reverse_cells(cells: &mut [Cell<'static>], reverse: Style) {
    for cell in cells {
        *cell = cell.clone().style(reverse);
    }
}

impl Widget for RenderedEntry {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if self.blocks.is_empty() {
            return;
        }

        let constraints: Vec<Constraint> = self
            .blocks
            .iter()
            .map(|block| {
                Constraint::Length(match block {
                    MarkdownBlockData::Paragraph { height, .. } => *height,
                    MarkdownBlockData::Table { height, .. } => *height,
                })
            })
            .collect();
        let areas = Layout::vertical(constraints).split(area);

        for (block, sub_area) in self.blocks.into_iter().zip(areas.iter()) {
            match block {
                MarkdownBlockData::Paragraph { lines, .. } => {
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .render(*sub_area, buf);
                }
                MarkdownBlockData::Table {
                    header,
                    header_height,
                    rows,
                    row_heights,
                    col_widths,
                    ..
                } => {
                    let constraints: Vec<Constraint> = col_widths
                        .iter()
                        .map(|width| Constraint::Length(*width))
                        .collect();
                    let body_rows: Vec<Row<'static>> = rows
                        .into_iter()
                        .zip(row_heights)
                        .map(|(cells, height)| Row::new(cells).height(height))
                        .collect();
                    let mut table = Table::new(body_rows, constraints.clone());

                    if let Some(hdr) = header {
                        let header_row = Row::new(hdr)
                            .height(header_height)
                            .style(Style::default().add_modifier(Modifier::BOLD));
                        table = table.header(header_row);
                    }

                    table.block(Block::bordered()).render(*sub_area, buf);
                }
            }
        }
    }
}

const MIN_WRAPPED_CONTENT_WIDTH: usize = 4;
const TASK_MARKER_WIDTH: usize = 4;

#[derive(Clone, Copy, Debug, Default)]
struct InlineState {
    style: Style,
    link: bool,
}

#[derive(Clone, Debug)]
struct ListState {
    next_index: usize,
    ordered: bool,
    emitted_any: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockKind {
    Paragraph,
    Heading,
    List,
    CodeBlock,
    BlockQuote,
    Table,
    Rule,
    HtmlBlock,
    TightInline,
}

#[derive(Clone, Debug)]
struct ListItemContext {
    nest_spaces: usize,
    pending_marker: Option<(String, Style)>,
    content_offset: usize,
    has_emitted_block: bool,
    last_block_kind: Option<BlockKind>,
}

#[derive(Clone, Debug)]
enum Container {
    BlockQuote {
        has_emitted_block: bool,
        last_block_kind: Option<BlockKind>,
    },
    List(ListState),
    ListItem(ListItemContext),
}

#[derive(Clone, Debug)]
enum PrefixAtom {
    Bar,
    Space(usize),
    Marker(String, Style),
}

#[derive(Clone, Debug, Default)]
struct TableState {
    header: Option<Vec<Vec<Span<'static>>>>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    current_row: Vec<Vec<Span<'static>>>,
    current_row_widths: Vec<u16>,
    body_row_widths: Vec<Vec<u16>>,
    header_widths: Option<Vec<u16>>,
    current_cell_spans: Vec<Span<'static>>,
    current_cell_width: u16,
    in_header: bool,
}

impl TableState {
    fn handle_start(&mut self, tag: &Tag<'_>) {
        match tag {
            Tag::TableHead => self.in_header = true,
            Tag::TableRow => {
                self.current_row.clear();
                self.current_row_widths.clear();
            }
            Tag::TableCell => {
                self.current_cell_spans.clear();
                self.current_cell_width = 0;
            }
            _ => {}
        }
    }

    fn handle_end(&mut self, tag_end: TagEnd) -> bool {
        match tag_end {
            TagEnd::TableHead => {
                self.header = Some(std::mem::take(&mut self.current_row));
                self.header_widths = Some(std::mem::take(&mut self.current_row_widths));
                self.in_header = false;
                false
            }
            TagEnd::TableRow => {
                self.rows.push(std::mem::take(&mut self.current_row));
                self.body_row_widths
                    .push(std::mem::take(&mut self.current_row_widths));
                false
            }
            TagEnd::TableCell => {
                self.current_row
                    .push(std::mem::take(&mut self.current_cell_spans));
                self.current_row_widths.push(self.current_cell_width);
                false
            }
            TagEnd::Table => {
                self.in_header = false;
                true
            }
            _ => false,
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        append_text_to_cell(
            &mut self.current_cell_spans,
            text,
            style,
            &mut self.current_cell_width,
        );
    }

    fn push_inline_span(&mut self, text: String, style: Style) {
        let fragment_width: u16 = UnicodeWidthStr::width(text.as_str())
            .try_into()
            .unwrap_or(u16::MAX);
        self.current_cell_width = self.current_cell_width.saturating_add(fragment_width);
        self.current_cell_spans.push(Span::styled(text, style));
    }

    fn push_newline(&mut self, style: Style) {
        self.current_cell_spans
            .push(Span::styled("\n".to_string(), style));
    }
}

#[derive(Clone, Debug, Default)]
struct BlockTracker {
    container_stack: Vec<Container>,
    top_has_emitted: bool,
}

fn tracker_is_top_level(tracker: &BlockTracker) -> bool {
    tracker.container_stack.is_empty()
}

fn tracker_blockquote_depth(container_stack: &[Container]) -> usize {
    container_stack
        .iter()
        .filter(|c| matches!(c, Container::BlockQuote { .. }))
        .count()
}

fn tracker_needs_separator_before(tracker: &BlockTracker, next_kind: BlockKind) -> Option<usize> {
    let bq_depth = tracker_blockquote_depth(&tracker.container_stack);
    match tracker.container_stack.last() {
        None if tracker.top_has_emitted => Some(0),
        Some(Container::BlockQuote {
            has_emitted_block: true,
            ..
        }) => Some(bq_depth),
        Some(Container::ListItem(item))
            if next_kind != BlockKind::List
                && item.has_emitted_block
                && item.last_block_kind != Some(BlockKind::TightInline) =>
        {
            Some(bq_depth)
        }
        _ => None,
    }
}

fn tracker_needs_direct_nested_list_marker(tracker: &BlockTracker, next_kind: BlockKind) -> bool {
    next_kind == BlockKind::List
        && matches!(
            tracker.container_stack.last(),
            Some(Container::ListItem(item)) if item.pending_marker.is_some()
        )
}

fn tracker_record_emitted(tracker: &mut BlockTracker, kind: BlockKind) {
    match tracker.container_stack.last_mut() {
        None => tracker.top_has_emitted = true,
        Some(Container::BlockQuote {
            has_emitted_block,
            last_block_kind,
        }) => {
            *has_emitted_block = true;
            *last_block_kind = Some(kind);
        }
        Some(Container::ListItem(item)) => {
            item.has_emitted_block = true;
            item.last_block_kind = Some(kind);
            mark_innermost_list_emitted(&mut tracker.container_stack);
        }
        Some(Container::List(list)) => {
            list.emitted_any = true;
        }
    }
}

fn mark_innermost_list_emitted(container_stack: &mut [Container]) {
    for container in container_stack.iter_mut().rev() {
        if let Container::List(list) = container {
            list.emitted_any = true;
            break;
        }
    }
}

fn tracker_push_item(tracker: &mut BlockTracker, base_style: Style) {
    let nest_spaces = current_segment_list_depth(&tracker.container_stack) * 2;
    let marker = tracker
        .container_stack
        .iter_mut()
        .rev()
        .find_map(|c| match c {
            Container::List(list) => Some(list),
            _ => None,
        })
        .map(|list| next_list_prefix(list, base_style))
        .unwrap_or_else(|| ("- ".to_string(), base_style));
    let content_offset = UnicodeWidthStr::width(marker.0.as_str());
    tracker
        .container_stack
        .push(Container::ListItem(ListItemContext {
            nest_spaces,
            pending_marker: Some(marker),
            content_offset,
            has_emitted_block: false,
            last_block_kind: None,
        }));
}

fn tracker_record_popped_item(
    container_stack: &mut [Container],
    popped: Option<Container>,
    force_emitted: bool,
) {
    let emitted = match popped {
        Some(Container::ListItem(item)) => item.has_emitted_block,
        _ => false,
    };
    if emitted || force_emitted {
        mark_innermost_list_emitted(container_stack);
    }
}

fn tracker_try_attach_task_marker(
    tracker: &mut BlockTracker,
    marker: &str,
    base_style: Style,
) -> bool {
    let Some(Container::ListItem(item)) = tracker.container_stack.last_mut() else {
        return false;
    };
    let Some((prefix, prefix_style)) = item.pending_marker.as_mut() else {
        return false;
    };
    prefix.push_str(marker);
    *prefix_style = base_style;
    item.content_offset += TASK_MARKER_WIDTH;
    true
}

#[derive(Clone, Debug)]
struct PendingSeparator {
    stack_depth: usize,
    line: Line<'static>,
}

struct BlockEmitter {
    base_style: Style,
    width: u16,
    blocks: Vec<MarkdownBlockData>,
    current_lines: Vec<Line<'static>>,
    current_spans: Vec<Span<'static>>,
    pending_separator: Option<PendingSeparator>,
    emitted_in_current_leaf: bool,
}

impl BlockEmitter {
    fn new(base_style: Style, width: u16) -> Self {
        Self {
            base_style,
            width,
            blocks: Vec::new(),
            current_lines: Vec::new(),
            current_spans: Vec::new(),
            pending_separator: None,
            emitted_in_current_leaf: false,
        }
    }

    fn clear_pending_separator_at(&mut self, stack_depth: usize) {
        if self
            .pending_separator
            .as_ref()
            .is_some_and(|sep| sep.stack_depth == stack_depth)
        {
            self.pending_separator = None;
        }
    }

    fn materialize_pending_separator(&mut self) {
        let Some(sep) = self.pending_separator.take() else {
            return;
        };
        if sep.stack_depth == 0 {
            self.flush_paragraph_block();
            let height = paragraph_height(std::slice::from_ref(&sep.line), self.width);
            self.blocks.push(MarkdownBlockData::Paragraph {
                lines: vec![sep.line],
                height,
            });
        } else {
            self.current_lines.push(sep.line);
        }
    }

    fn push_unprefixed_or_prepare(
        &mut self,
        tracker: &mut BlockTracker,
        content: Vec<Span<'static>>,
    ) -> Option<(Vec<Span<'static>>, Vec<Span<'static>>, Vec<Span<'static>>)> {
        self.materialize_pending_separator();
        if tracker.container_stack.is_empty() {
            let line = if content.is_empty() {
                Line::default()
            } else {
                Line::from(content)
            };
            self.current_lines.push(line);
            self.emitted_in_current_leaf = true;
            return None;
        }
        let (first_prefix, cont_prefix) = build_line_prefixes(
            &mut tracker.container_stack,
            self.base_style,
            self.width,
            true,
        );
        Some((first_prefix, cont_prefix, content))
    }

    fn emit_empty_item_marker_if_pending(&mut self, tracker: &mut BlockTracker) -> bool {
        let emit_empty = matches!(
            tracker.container_stack.last(),
            Some(Container::ListItem(item)) if item.pending_marker.is_some()
        );
        if emit_empty {
            self.emit_prefixed_spans(tracker, Vec::new());
        }
        emit_empty
    }

    fn emit_prefixed_spans(&mut self, tracker: &mut BlockTracker, content: Vec<Span<'static>>) {
        let Some((first_prefix, cont_prefix, content)) =
            self.push_unprefixed_or_prepare(tracker, content)
        else {
            return;
        };
        let wrapped_lines = wrap_prefixed_spans(first_prefix, cont_prefix, content, self.width);
        self.current_lines.extend(wrapped_lines);
        self.emitted_in_current_leaf = true;
    }

    fn emit_prefixed_code_line(&mut self, tracker: &mut BlockTracker, content: Vec<Span<'static>>) {
        let Some((first_prefix, cont_prefix, content)) =
            self.push_unprefixed_or_prepare(tracker, content)
        else {
            return;
        };
        if content.is_empty()
            && tracker_blockquote_depth(&tracker.container_stack) == 0
            && !first_prefix_has_marker(&first_prefix)
        {
            self.current_lines.push(Line::default());
            self.emitted_in_current_leaf = true;
            return;
        }
        let fits_single_line = self.width == 0
            || spans_width(&first_prefix) + spans_width(&content) <= self.width as usize;
        if fits_single_line {
            let mut spans = first_prefix;
            spans.extend(content);
            self.current_lines.push(Line::from(spans));
        } else {
            let wrapped_lines =
                wrap_prefixed_code_spans(first_prefix, cont_prefix, content, self.width);
            self.current_lines.extend(wrapped_lines);
        }
        self.emitted_in_current_leaf = true;
    }

    fn flush_current_line(&mut self, tracker: &mut BlockTracker) {
        if self.current_spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.current_spans);
        self.emit_prefixed_spans(tracker, spans);
    }

    fn flush_paragraph_block(&mut self) {
        if self.current_lines.is_empty() {
            return;
        }
        let lines = std::mem::take(&mut self.current_lines);
        let height = paragraph_height(&lines, self.width);
        self.blocks
            .push(MarkdownBlockData::Paragraph { lines, height });
    }

    fn append_inline_text(&mut self, tracker: &mut BlockTracker, text: &str, style: Style) {
        for (seg_idx, segment) in text.split('\n').enumerate() {
            if seg_idx > 0 {
                self.flush_current_line(tracker);
            }
            if !segment.is_empty() {
                self.current_spans
                    .push(Span::styled(segment.to_string(), style));
            }
        }
    }

    fn finish(mut self, tracker: &mut BlockTracker, links: Vec<ExtractedLink>) -> RenderedEntry {
        self.flush_current_line(tracker);
        self.flush_paragraph_block();
        let total_height = self
            .blocks
            .iter()
            .map(|block| match block {
                MarkdownBlockData::Paragraph { height, .. } => *height,
                MarkdownBlockData::Table { height, .. } => *height,
            })
            .sum();

        RenderedEntry {
            blocks: self.blocks,
            total_height,
            links,
        }
    }
}

// qual:allow(srp, god_struct) reason: "one handler per kind of parser event, all of them writing to the same line, cell and block state"
struct MarkdownRenderer<'a> {
    emitter: BlockEmitter,
    theme: Option<&'a Theme>,
    inline_stack: Vec<InlineState>,
    heading_style: Option<Style>,
    tracker: BlockTracker,
    in_code_block: bool,
    code_block_lang: Option<String>,
    code_block_buffer: String,
    table_state: Option<TableState>,
    links: Vec<ExtractedLink>,
    current_link: Option<(String, String)>,
    split_url: SplitUrl<'a>,
    linking: Linking,
}

/// Which web links in the text become hyperlinks. Every target takes a slot in
/// a registry that is never emptied, so one that nobody can click must not be
/// registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Linking {
    /// None: the text isn't shown, or the user should see where a link goes.
    Off,
    /// Those whose target is complete, while more text may be on the way. A bare
    /// URL that ends the text may grow, and so may the definition that a
    /// reference link takes its target from. `[text](url)` and `<url>` are links
    /// only once they are closed.
    Streaming,
    All,
}

impl Linking {
    /// The hyperlink part of the style of text that links to `url`.
    fn target_style(self, url: &str) -> Style {
        (self != Self::Off)
            .then_some(url)
            .and_then(web_link_style)
            .unwrap_or_default()
    }

    /// Like [`Linking::target_style`] for a link in Markdown syntax.
    fn markdown_link_style(self, link_type: LinkType, url: &str) -> Style {
        let complete = matches!(
            link_type,
            LinkType::Inline | LinkType::Autolink | LinkType::Email
        );
        if self == Self::Streaming && !complete {
            return Style::default();
        }
        self.target_style(url)
    }

    /// Like [`Linking::target_style`] for a bare URL. `rest` follows it in its
    /// text event, and `source` follows that event.
    fn bare_url_style(self, url: &str, rest: &str, source: &str) -> Style {
        if self == Self::Streaming
            && ![rest, source]
                .iter()
                .any(|text| text.contains(char::is_whitespace))
        {
            return Style::default();
        }
        self.target_style(url)
    }
}

/// Follows a bare URL across the emphasis events pulldown-cmark splits it
/// into. The parser applies emphasis before the renderer sees text, so
/// `https://x.test/pkg/__init__.py` arrives as text `https://x.test/pkg/`,
/// a strong `init` and text `.py`. The link is extracted from the first
/// part right away. While the next events carry on the URL with no gap
/// (an emphasis that opens right after it, text up to whitespace, a control
/// character, `<` or `>`, the closing delimiter), the target grows to the
/// URL as written. Anything else ends it, so `**https://x.test**'s` or a URL
/// in a table cell keeps just the visible URL. So does trailing punctuation
/// that `trimmed_url_len` drops: `https://x.test.**Next**` stops at `test`.
///
/// Until the URL ends, its text is all that gets pushed and none of it is
/// wrapped or moved to a table row. `MarkdownRenderer::finish_split_url` relies
/// on that to link the text once the target is final.
struct SplitUrl<'a> {
    source: &'a str,
    pending: Option<PendingUrl>,
}

struct PendingUrl {
    /// Index of the extracted link in `MarkdownRenderer::links`.
    link: usize,
    /// Index of the URL's first span in `active_spans`.
    first_span: usize,
    /// The URL as written so far: displayed text plus emphasis delimiters.
    written: String,
    /// Source offset the URL has been followed to.
    source_end: usize,
    /// Emphasis spans opened inside the URL and not yet closed.
    depth: usize,
    /// Length of `written` through the last closing delimiter of an
    /// emphasis opened inside the URL. Trimming never cuts below it, so
    /// `pkg/__init__` keeps its closing `__`.
    closed_len: usize,
}

/// The spans that inline text is being added to.
fn active_spans<'a>(
    table: &'a mut Option<TableState>,
    line: &'a mut Vec<Span<'static>>,
) -> &'a mut Vec<Span<'static>> {
    match table {
        Some(table) => &mut table.current_cell_spans,
        None => line,
    }
}

impl SplitUrl<'_> {
    fn source_after(&self, offset: usize) -> &str {
        self.source.get(offset..).unwrap_or_default()
    }

    /// Starts following a URL whose text reaches the end of its event.
    fn start(&mut self, link: usize, first_span: usize, written: &str, source_end: usize) {
        self.pending = Some(PendingUrl {
            link,
            first_span,
            written: written.to_string(),
            source_end,
            depth: 0,
            closed_len: 0,
        });
    }

    /// Whether the URL carries on after a non-text event. Only the start or end
    /// of an emphasis can continue it.
    fn continue_event(&mut self, event: &Event<'_>, range: &Range<usize>) -> bool {
        let source = self.source;
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        match event {
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough) => {
                let opens = source
                    .get(range.start..)
                    .is_some_and(|rest| rest.starts_with(EMPHASIS_DELIMITERS));
                let joined = opens && pending.append_delimiters(source, range.start);
                pending.depth += usize::from(joined);
                joined
            }
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough)
                if pending.depth > 0 =>
            {
                let joined = pending.append_delimiters(source, range.end);
                if joined {
                    pending.depth -= 1;
                    pending.closed_len = pending.written.len();
                }
                joined
            }
            _ => false,
        }
    }

    /// Bytes at the start of `content` that continue the URL. If that isn't all
    /// of it, the URL ends there: trailing punctuation the URL drops is left out.
    fn continue_text(&mut self, content: &str, range: &Range<usize>) -> usize {
        let source = self.source;
        let Some(pending) = self.pending.as_mut() else {
            return 0;
        };
        let run = url_run_len(content);
        if run == 0 || !pending.append_delimiters(source, range.start) {
            return 0;
        }
        let before = pending.written.len();
        pending.written.push_str(&content[..run]);
        let kept = pending.trimmed_len().saturating_sub(before);
        pending.written.truncate(before + kept);
        pending.source_end = range.end;
        kept
    }

    /// Stops following the URL and stores the target it grew to.
    fn finish(&mut self, links: &mut [ExtractedLink]) -> Option<PendingUrl> {
        let pending = self.pending.take()?;
        let url = &pending.written[..pending.trimmed_len()];
        // Only ever lengthen the target: the visible URL is a safe floor.
        if let Some(link) = links
            .get_mut(pending.link)
            .filter(|link| url.len() > link.url.len())
        {
            link.url = url.to_string();
            link.text = url.to_string();
        }
        Some(pending)
    }
}

const EMPHASIS_DELIMITERS: [char; 3] = ['*', '_', '~'];

impl PendingUrl {
    fn trimmed_len(&self) -> usize {
        trimmed_url_len(&self.written).max(self.closed_len)
    }

    /// Appends the source between the URL's end and `to` if it holds only
    /// emphasis delimiters, which the parser drops from the text. A
    /// backslash there starts an escape whose character is in the next
    /// text event, so it's allowed but not part of the URL.
    fn append_delimiters(&mut self, source: &str, to: usize) -> bool {
        let Some(gap) = source.get(self.source_end..to) else {
            return false;
        };
        if !gap
            .chars()
            .all(|c| c == '\\' || EMPHASIS_DELIMITERS.contains(&c))
        {
            return false;
        }
        self.written.extend(gap.chars().filter(|&c| c != '\\'));
        self.source_end = to;
        true
    }
}

impl<'a> MarkdownRenderer<'a> {
    fn new(base_style: Style, width: u16, theme: Option<&'a Theme>, source: &'a str) -> Self {
        Self {
            emitter: BlockEmitter::new(base_style, width),
            theme,
            inline_stack: vec![InlineState::default()],
            heading_style: None,
            tracker: BlockTracker::default(),
            in_code_block: false,
            code_block_lang: None,
            code_block_buffer: String::new(),
            table_state: None,
            links: Vec::new(),
            current_link: None,
            split_url: SplitUrl {
                source,
                pending: None,
            },
            linking: Linking::All,
        }
    }

    /// Ends the bare URL being followed, if any, and links its text. Call it
    /// before pushing anything that isn't part of the URL. `rest` is what's left
    /// of the text event that the URL ends in.
    fn finish_split_url(&mut self, rest: &str) {
        let Some(ended) = self.split_url.finish(&mut self.links) else {
            return;
        };
        let url = &self.links[ended.link].url;
        let source = self.split_url.source_after(ended.source_end);
        let style = self.linking.bare_url_style(url, rest, source);
        let spans = active_spans(&mut self.table_state, &mut self.emitter.current_spans);
        for span in &mut spans[ended.first_span..] {
            span.style = span.style.patch(style);
        }
    }

    fn begin_block(&mut self, next_kind: BlockKind) {
        if self.table_state.is_some() {
            return;
        }
        if !self.emitter.current_spans.is_empty() {
            self.emitter.flush_current_line(&mut self.tracker);
            tracker_record_emitted(&mut self.tracker, BlockKind::TightInline);
        }
        if tracker_needs_direct_nested_list_marker(&self.tracker, next_kind) {
            // Item starts directly with a nested list: emit its marker line first.
            self.emitter
                .emit_prefixed_spans(&mut self.tracker, Vec::new());
        }
        if let Some(bq_depth) = tracker_needs_separator_before(&self.tracker, next_kind) {
            let line = separator_line(
                &self.tracker.container_stack,
                bq_depth,
                self.emitter.base_style,
                self.emitter.width,
            );
            self.emitter.pending_separator = Some(PendingSeparator {
                stack_depth: self.tracker.container_stack.len(),
                line,
            });
        }
    }

    fn flush_code_block(&mut self) {
        let raw = std::mem::take(&mut self.code_block_buffer);
        let lang = self.code_block_lang.take();
        self.in_code_block = false;

        if raw.is_empty() {
            self.emitter
                .clear_pending_separator_at(self.tracker.container_stack.len());
            return;
        }

        let code_lines = split_code_lines(&raw);
        let rendered_lines = highlight_code_lines(
            &code_lines,
            lang.as_deref(),
            self.emitter.base_style,
            self.theme,
        );
        for spans in rendered_lines {
            self.emitter
                .emit_prefixed_code_line(&mut self.tracker, spans);
        }

        tracker_record_emitted(&mut self.tracker, BlockKind::CodeBlock);
        if tracker_is_top_level(&self.tracker) {
            self.emitter.flush_paragraph_block();
        }
    }

    fn handle_event(&mut self, event: Event<'_>, range: Range<usize>) {
        if !matches!(event, Event::Text(_)) && !self.split_url.continue_event(&event, &range) {
            self.finish_split_url("");
        }
        let span_style = resolve_span_style(
            self.emitter.base_style,
            &self.inline_stack,
            self.heading_style,
        );
        match event {
            Event::Start(tag) => self.handle_start(tag),
            Event::End(tag_end) => self.handle_end(tag_end),
            Event::Text(content) => self.handle_text(&content, span_style, range),
            Event::Code(content) => self.handle_code(content.into_string(), span_style),
            Event::Html(content) | Event::InlineHtml(content) => {
                append_link_text(&mut self.current_link, &content);
                self.push_text_or_cell(&content, span_style);
            }
            Event::InlineMath(content) | Event::DisplayMath(content) => {
                let style = span_style.patch(Style::default().fg(Color::Magenta));
                self.push_text_or_cell(&content, style);
            }
            Event::TaskListMarker(checked) => self.handle_task_marker(checked, span_style),
            Event::SoftBreak | Event::HardBreak => self.handle_break(span_style),
            Event::Rule => self.handle_rule(),
            Event::FootnoteReference(content) => {
                let style = span_style.patch(Style::default().add_modifier(Modifier::UNDERLINED));
                push_inline_or_cell(
                    &mut self.table_state,
                    &mut self.emitter.current_spans,
                    format!("[{content}]"),
                    style,
                );
            }
        }
    }

    fn handle_text(&mut self, content: &str, span_style: Style, range: Range<usize>) {
        append_link_text(&mut self.current_link, content);
        if self.in_code_block {
            self.code_block_buffer.push_str(content);
            return;
        }
        if self.current_link.is_some() {
            // Already inside `[text](url)` or `<url>`: the enclosing link owns it.
            self.push_text_or_cell(content, span_style);
            return;
        }
        // pulldown-cmark has no GFM autolink-literal extension, so bare URLs
        // arrive as plain text. Style them and collect them like real links.
        let continued = self.split_url.continue_text(content, &range);
        if continued > 0 {
            self.push_text_or_cell(&content[..continued], span_style.patch(link_style()));
        }
        let content = &content[continued..];
        if !content.is_empty() {
            self.finish_split_url(content);
        }
        let mut cursor = 0;
        for url in find_bare_urls(content) {
            if url.start > cursor {
                self.push_text_or_cell(&content[cursor..url.start], span_style);
            }
            let url_text = &content[url.clone()];
            // Only a URL that runs to the end of the event can continue in
            // the next one; dropped trailing punctuation is a gap that ends it.
            let rest = &content[url.end..];
            let first_span =
                active_spans(&mut self.table_state, &mut self.emitter.current_spans).len();
            let mut url_style = span_style.patch(link_style());
            if !rest.is_empty() {
                let source = self.split_url.source_after(range.end);
                url_style = url_style.patch(self.linking.bare_url_style(url_text, rest, source));
            }
            self.push_text_or_cell(url_text, url_style);
            self.links.push(ExtractedLink {
                text: url_text.to_string(),
                url: url_text.to_string(),
            });
            if rest.is_empty() {
                self.split_url
                    .start(self.links.len() - 1, first_span, url_text, range.end);
            }
            cursor = url.end;
        }
        if cursor < content.len() {
            self.push_text_or_cell(&content[cursor..], span_style);
        }
    }

    fn handle_code(&mut self, content: String, span_style: Style) {
        append_link_text(&mut self.current_link, &content);
        let style = span_style.patch(Style::default().fg(Color::Cyan));
        push_inline_or_cell(
            &mut self.table_state,
            &mut self.emitter.current_spans,
            content,
            style,
        );
    }

    fn push_text_or_cell(&mut self, content: &str, style: Style) {
        if let Some(state) = self.table_state.as_mut() {
            state.push_text(content, style);
        } else {
            self.emitter
                .append_inline_text(&mut self.tracker, content, style);
        }
    }

    fn handle_task_marker(&mut self, checked: bool, span_style: Style) {
        let marker = if checked { "[x] " } else { "[ ] " };
        if let Some(state) = self.table_state.as_mut() {
            state.push_inline_span(marker.to_string(), span_style);
        } else if !self.emitter.current_spans.is_empty()
            || !tracker_try_attach_task_marker(&mut self.tracker, marker, self.emitter.base_style)
        {
            self.emitter
                .current_spans
                .push(Span::styled(marker.to_string(), span_style));
        }
    }

    fn handle_break(&mut self, span_style: Style) {
        if let Some(state) = self.table_state.as_mut() {
            state.push_newline(span_style);
        } else {
            self.emitter.flush_current_line(&mut self.tracker);
        }
    }

    fn handle_rule(&mut self) {
        self.begin_block(BlockKind::Rule);
        self.emitter.emit_prefixed_spans(
            &mut self.tracker,
            vec![Span::styled("────".to_string(), self.emitter.base_style)],
        );
        tracker_record_emitted(&mut self.tracker, BlockKind::Rule);
        if tracker_is_top_level(&self.tracker) {
            self.emitter.flush_paragraph_block();
        }
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.begin_block(BlockKind::Paragraph);
                self.emitter.emitted_in_current_leaf = false;
            }
            Tag::Heading { level, .. } => {
                self.begin_block(BlockKind::Heading);
                self.emitter.emitted_in_current_leaf = false;
                self.heading_style = Some(heading_style_for(level));
            }
            Tag::HtmlBlock => {
                self.begin_block(BlockKind::HtmlBlock);
                self.emitter.emitted_in_current_leaf = false;
            }
            Tag::BlockQuote(_) => {
                self.begin_block(BlockKind::BlockQuote);
                self.tracker.container_stack.push(Container::BlockQuote {
                    has_emitted_block: false,
                    last_block_kind: None,
                });
            }
            Tag::List(start) => {
                self.begin_block(BlockKind::List);
                self.tracker
                    .container_stack
                    .push(Container::List(ListState {
                        next_index: start.unwrap_or(1) as usize,
                        ordered: start.is_some(),
                        emitted_any: false,
                    }));
            }
            Tag::Item => tracker_push_item(&mut self.tracker, self.emitter.base_style),
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough => {
                push_inline(&mut self.inline_stack, inline_style_for_tag(&tag), false);
            }
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                let target = self.linking.markdown_link_style(link_type, &dest_url);
                let style = link_style().patch(target);
                self.current_link = Some((String::new(), dest_url.into_string()));
                push_inline(&mut self.inline_stack, style, true);
            }
            Tag::CodeBlock(kind) => self.start_code_block(kind),
            Tag::Table(_) => {
                self.begin_block(BlockKind::Table);
                self.table_state = Some(TableState::default());
            }
            Tag::TableHead | Tag::TableRow | Tag::TableCell => {
                if let Some(state) = self.table_state.as_mut() {
                    state.handle_start(&tag);
                }
            }
            _ => {}
        }
    }

    fn start_code_block(&mut self, kind: CodeBlockKind<'_>) {
        self.begin_block(BlockKind::CodeBlock);
        self.in_code_block = true;
        self.code_block_lang = match kind {
            CodeBlockKind::Fenced(lang) => Some(lang.into_string()),
            CodeBlockKind::Indented => None,
        };
        self.code_block_buffer.clear();
    }

    fn handle_end(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => self.finish_leaf(BlockKind::Paragraph),
            TagEnd::Heading(_) => {
                self.heading_style = None;
                self.finish_leaf(BlockKind::Heading);
            }
            TagEnd::HtmlBlock => self.finish_leaf(BlockKind::HtmlBlock),
            TagEnd::BlockQuote(_) => {
                self.emitter.flush_current_line(&mut self.tracker);
                let emitted = matches!(
                    self.tracker.container_stack.pop(),
                    Some(Container::BlockQuote {
                        has_emitted_block: true,
                        ..
                    })
                );
                self.finish_container_end(emitted, BlockKind::BlockQuote);
            }
            TagEnd::List(_) => {
                let emitted = matches!(
                    self.tracker.container_stack.pop(),
                    Some(Container::List(list)) if list.emitted_any
                );
                self.finish_container_end(emitted, BlockKind::List);
            }
            TagEnd::Item => self.finish_item_end(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                pop_inline(&mut self.inline_stack);
            }
            TagEnd::Link => self.finish_link_end(),
            TagEnd::CodeBlock => self.flush_code_block(),
            TagEnd::TableHead | TagEnd::TableRow | TagEnd::TableCell | TagEnd::Table => {
                self.finish_table_end(tag_end);
            }
            _ => {}
        }
    }

    fn finish_item_end(&mut self) {
        self.emitter.flush_current_line(&mut self.tracker);
        let emit_empty = self
            .emitter
            .emit_empty_item_marker_if_pending(&mut self.tracker);
        let popped = self.tracker.container_stack.pop();
        tracker_record_popped_item(&mut self.tracker.container_stack, popped, emit_empty);
    }

    fn finish_link_end(&mut self) {
        if let Some((link_text, url)) = self.current_link.take() {
            self.links.push(ExtractedLink {
                text: link_text,
                url,
            });
        }
        pop_inline(&mut self.inline_stack);
    }

    fn finish_table_end(&mut self, tag_end: TagEnd) {
        let finished = self
            .table_state
            .as_mut()
            .is_some_and(|state| state.handle_end(tag_end));
        if finished {
            if let Some(state) = self.table_state.take() {
                self.emitter.materialize_pending_separator();
                self.emitter.flush_current_line(&mut self.tracker);
                self.emitter.flush_paragraph_block();
                self.emitter
                    .blocks
                    .push(build_table_block(state, self.emitter.width));
                tracker_record_emitted(&mut self.tracker, BlockKind::Table);
            }
        }
    }

    fn finish_leaf(&mut self, kind: BlockKind) {
        self.emitter.flush_current_line(&mut self.tracker);
        self.finish_container_end(self.emitter.emitted_in_current_leaf, kind);
    }

    fn finish_container_end(&mut self, emitted: bool, kind: BlockKind) {
        if emitted {
            tracker_record_emitted(&mut self.tracker, kind);
            if tracker_is_top_level(&self.tracker) {
                self.emitter.flush_paragraph_block();
            }
        } else {
            self.emitter
                .clear_pending_separator_at(self.tracker.container_stack.len());
        }
    }

    fn finish(mut self) -> RenderedEntry {
        self.finish_split_url("");
        self.emitter.finish(&mut self.tracker, self.links)
    }
}

fn inline_style_for_tag(tag: &Tag<'_>) -> Style {
    match tag {
        Tag::Emphasis => Style::default().add_modifier(Modifier::ITALIC),
        Tag::Strong => Style::default().add_modifier(Modifier::BOLD),
        Tag::Strikethrough => Style::default().add_modifier(Modifier::CROSSED_OUT),
        _ => Style::default(),
    }
}

fn link_style() -> Style {
    Style::default()
        .fg(Color::Blue)
        .add_modifier(Modifier::UNDERLINED)
}

/// Finds bare `http://` and `https://` URLs in `text`, following the GFM
/// extended-autolink rules where they matter for terminal output:
///
/// - the scheme must not follow a letter or digit (`xhttps://` is not a link);
/// - the URL runs until whitespace, a control character, `<` or `>`;
/// - trailing `? ! . , : ; * _ ~ ' "` are sentence punctuation, not URL;
/// - a trailing `)` or `]` is dropped while it has no opening partner inside
///   the URL, so `(see https://x.test/a_(b))` keeps `https://x.test/a_(b)`.
///
/// Unlike GFM, the host doesn't need a dot, so `http://localhost:8080` links.
fn find_bare_urls(text: &str) -> Vec<Range<usize>> {
    // ASCII lowercasing keeps byte offsets identical to `text`.
    let lower = text.to_ascii_lowercase();
    let mut urls = Vec::new();
    let mut search = 0;
    while let Some(relative) = lower[search..].find("http") {
        let start = search + relative;
        search = start + "http".len();
        let Some(scheme_len) = web_scheme_len(&text[start..]) else {
            continue;
        };
        if text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let raw_end = start + url_run_len(&text[start..]);
        let end = start + trimmed_url_len(&text[start..raw_end]);
        let has_host = text[start + scheme_len..end]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '[');
        if !has_host {
            continue;
        }
        urls.push(start..end);
        search = end;
    }
    urls
}

/// Length of the URL-like run at the start of `text`, before trailing
/// punctuation is trimmed.
fn url_run_len(text: &str) -> usize {
    text.find(|c: char| c.is_whitespace() || c.is_control() || c == '<' || c == '>')
        .unwrap_or(text.len())
}

fn trimmed_url_len(candidate: &str) -> usize {
    let is_punct = |c: char| {
        matches!(
            c,
            '?' | '!' | '.' | ',' | ':' | ';' | '*' | '_' | '~' | '\'' | '"'
        )
    };
    let mut end = candidate.len();
    while let Some(last) = candidate[..end]
        .chars()
        .next_back()
        .filter(|&c| is_punct(c))
    {
        end -= last.len_utf8();
    }
    // Only a trailing closer needs the paren/bracket balance. Skipping the
    // count otherwise keeps a URL split over many text events linear.
    if !candidate[..end].ends_with([')', ']']) {
        return end;
    }
    // Closers minus openers, counted once and updated as closers are
    // trimmed, so a run of `)` in tool output stays linear.
    let balance = |open: char, close: char| {
        candidate[..end].chars().fold(0isize, |count, c| {
            count + isize::from(c == close) - isize::from(c == open)
        })
    };
    let mut parens = balance('(', ')');
    let mut brackets = balance('[', ']');
    while let Some(last) = candidate[..end].chars().next_back() {
        let trim = match last {
            ')' => parens > 0,
            ']' => brackets > 0,
            c => is_punct(c),
        };
        if !trim {
            break;
        }
        parens -= isize::from(last == ')');
        brackets -= isize::from(last == ']');
        end -= last.len_utf8();
    }
    end
}

/// Whitespace-delimited tokens that contain a bare URL. Wrapping treats each
/// as one unbreakable word, so a URL never splits at `/`, `?` or `-` and
/// punctuation glued to it (`(https://x.test).`) stays on the same row.
fn url_token_ranges(text: &str) -> Vec<Range<usize>> {
    let mut tokens: Vec<Range<usize>> = Vec::new();
    for url in find_bare_urls(text) {
        let start = text[..url.start]
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(idx, c)| idx + c.len_utf8());
        let end = text[url.end..]
            .find(char::is_whitespace)
            .map_or(text.len(), |offset| url.end + offset);
        match tokens.last_mut() {
            Some(last) if last.end >= start => last.end = last.end.max(end),
            _ => tokens.push(start..end),
        }
    }
    tokens
}

/// textwrap word separator that keeps URL tokens whole and defers to the
/// default Unicode line-breaking rules everywhere else.
fn url_aware_word_separator(line: &str) -> Box<dyn Iterator<Item = Word<'_>> + '_> {
    let tokens = url_token_ranges(line);
    if tokens.is_empty() {
        return WordSeparator::new().find_words(line);
    }
    let mut words = Vec::new();
    let mut cursor = 0;
    for token in tokens {
        if token.start > cursor {
            words.extend(WordSeparator::new().find_words(&line[cursor..token.start]));
        }
        // Word::from treats trailing ' ' as the word's whitespace.
        let word_end = line[token.end..]
            .find(|c: char| c != ' ')
            .map_or(line.len(), |offset| token.end + offset);
        words.push(Word::from(&line[token.start..word_end]));
        cursor = word_end;
    }
    if cursor < line.len() {
        words.extend(WordSeparator::new().find_words(&line[cursor..]));
    }
    Box::new(words.into_iter())
}

/// Hyphen splitting for ordinary words; none inside URL tokens.
fn url_aware_word_splitter(word: &str) -> Vec<usize> {
    if find_bare_urls(word).is_empty() {
        WordSplitter::HyphenSplitter.split_points(word)
    } else {
        Vec::new()
    }
}

fn append_link_text(current_link: &mut Option<(String, String)>, content: &str) {
    if let Some((link_text, _)) = current_link.as_mut() {
        link_text.push_str(content);
    }
}

fn push_inline_or_cell(
    table_state: &mut Option<TableState>,
    current_spans: &mut Vec<Span<'static>>,
    content: String,
    style: Style,
) {
    if let Some(state) = table_state.as_mut() {
        state.push_inline_span(content, style);
    } else {
        current_spans.push(Span::styled(content, style));
    }
}

fn current_segment_list_depth(container_stack: &[Container]) -> usize {
    container_stack
        .iter()
        .rev()
        .take_while(|c| !matches!(c, Container::BlockQuote { .. }))
        .filter(|c| matches!(c, Container::ListItem(_)))
        .count()
}

fn separator_line(
    container_stack: &[Container],
    bq_depth: usize,
    base_style: Style,
    width: u16,
) -> Line<'static> {
    if bq_depth == 0 {
        return Line::default();
    }
    let mut atoms = separator_prefix_atoms(container_stack, bq_depth);
    if width > 0 {
        clamp_atoms_total(&mut atoms, max_prefix_width(width));
    }
    Line::from(atoms_to_spans(&atoms, base_style))
}

fn next_non_list_is_item(container_stack: &[Container], idx: usize) -> bool {
    matches!(
        container_stack[idx + 1..]
            .iter()
            .find(|c| !matches!(c, Container::List(_))),
        Some(Container::ListItem(_))
    )
}

fn separator_prefix_atoms(container_stack: &[Container], bq_depth: usize) -> Vec<PrefixAtom> {
    let mut atoms = Vec::new();
    let mut seen_bq = 0usize;
    for (i, container) in container_stack.iter().enumerate() {
        let next_is_item = next_non_list_is_item(container_stack, i);
        match container {
            Container::BlockQuote { .. } => {
                atoms.push(PrefixAtom::Bar);
                seen_bq += 1;
                if seen_bq >= bq_depth {
                    break;
                }
            }
            Container::ListItem(item) if !next_is_item => {
                let indent = item.nest_spaces + item.content_offset;
                if indent > 0 {
                    atoms.push(PrefixAtom::Space(indent));
                }
            }
            Container::ListItem(_) | Container::List(_) => {}
        }
    }
    atoms
}

fn build_line_prefixes(
    container_stack: &mut [Container],
    base_style: Style,
    width: u16,
    consume_marker: bool,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let (mut first_atoms, mut cont_atoms) = collect_prefix_atoms(container_stack, consume_marker);
    clamp_prefix_pair(&mut first_atoms, &mut cont_atoms, width);
    (
        atoms_to_spans(&first_atoms, base_style),
        atoms_to_spans(&cont_atoms, base_style),
    )
}

fn collect_prefix_atoms(
    container_stack: &mut [Container],
    consume_marker: bool,
) -> (Vec<PrefixAtom>, Vec<PrefixAtom>) {
    let mut first_atoms = Vec::new();
    let mut cont_atoms = Vec::new();
    let len = container_stack.len();

    for i in 0..len {
        let next_is_item = next_non_list_is_item(container_stack, i);
        match &mut container_stack[i] {
            Container::BlockQuote { .. } => {
                first_atoms.push(PrefixAtom::Bar);
                cont_atoms.push(PrefixAtom::Bar);
            }
            Container::ListItem(item) if !next_is_item => {
                append_item_atoms(item, consume_marker, &mut first_atoms, &mut cont_atoms);
            }
            Container::ListItem(_) | Container::List(_) => {}
        }
    }
    (first_atoms, cont_atoms)
}

fn markdown_parser_options() -> Options {
    Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES
}

pub fn render_markdown(
    text: &str,
    base_style: Style,
    width: u16,
    theme: Option<&Theme>,
) -> RenderedEntry {
    render_linked(text, base_style, width, theme, Linking::All)
}

/// [`render_markdown`] without hyperlinks, for text that the user judges before
/// allowing it. A link's label could hide where it goes.
pub(crate) fn render_unlinked_markdown(
    text: &str,
    base_style: Style,
    width: u16,
    theme: Option<&Theme>,
) -> RenderedEntry {
    render_linked(text, base_style, width, theme, Linking::Off)
}

/// [`render_markdown`] for text that is still arriving. A bare URL becomes a
/// hyperlink once whitespace follows it, a reference link not at all.
pub(crate) fn render_streaming_markdown(
    text: &str,
    base_style: Style,
    width: u16,
    theme: Option<&Theme>,
) -> RenderedEntry {
    render_linked(text, base_style, width, theme, Linking::Streaming)
}

fn render_linked(
    text: &str,
    base_style: Style,
    width: u16,
    theme: Option<&Theme>,
    linking: Linking,
) -> RenderedEntry {
    // The parser emits adjacent `Text` events around entities, escapes and
    // unmatched delimiters (`a=1&amp;b=2` arrives as three events). Merging
    // them lets bare-URL detection see each URL whole.
    let parser = TextMergeWithOffset::new(
        Parser::new_ext(text, markdown_parser_options()).into_offset_iter(),
    );
    let mut renderer = MarkdownRenderer::new(base_style, width, theme, text);
    renderer.linking = linking;

    for (event, range) in parser {
        renderer.handle_event(event, range);
    }

    renderer.finish()
}

/// Whether `url` is an `http://` or `https://` URL. The scheme is
/// case-insensitive (RFC 3986), and bare-URL detection accepts `HTTPS://`,
/// so the openers must too.
pub(crate) fn is_web_url(url: &str) -> bool {
    web_scheme_len(url).is_some()
}

fn web_scheme_len(url: &str) -> Option<usize> {
    ["http://", "https://"]
        .iter()
        .find(|scheme| {
            url.get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
        })
        .map(|scheme| scheme.len())
}

/// Extracts unique links from markdown text, deduplicated by URL (preserving first appearance).
pub fn extract_markdown_links(markdown: &str) -> Vec<ExtractedLink> {
    let rendered = render_linked(markdown, Style::default(), 80, None, Linking::Off);
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for link in rendered.links {
        if link.url.trim().is_empty() {
            continue;
        }
        if seen.insert(link.url.clone()) {
            unique.push(link);
        }
    }
    unique
}

fn push_inline(stack: &mut Vec<InlineState>, style: Style, link: bool) {
    let mut next = *stack.last().unwrap_or(&InlineState::default());
    next.style = next.style.patch(style);
    next.link |= link;
    stack.push(next);
}

fn pop_inline(stack: &mut Vec<InlineState>) {
    if stack.len() > 1 {
        stack.pop();
    }
}

fn resolve_span_style(
    base_style: Style,
    stack: &[InlineState],
    heading_style: Option<Style>,
) -> Style {
    let mut style = base_style;
    if let Some(heading) = heading_style {
        style = style.patch(heading);
    }
    style.patch(stack.last().copied().unwrap_or_default().style)
}

fn heading_style_for(level: HeadingLevel) -> Style {
    match level {
        HeadingLevel::H1 => Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        HeadingLevel::H2 => Style::default().add_modifier(Modifier::BOLD),
        HeadingLevel::H3 => Style::default().add_modifier(Modifier::BOLD | Modifier::ITALIC),
        HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => {
            Style::default().add_modifier(Modifier::ITALIC)
        }
    }
}

fn next_list_prefix(list: &mut ListState, base_style: Style) -> (String, Style) {
    if list.ordered {
        let prefix = format!("{}. ", list.next_index);
        list.next_index += 1;
        (prefix, base_style)
    } else {
        ("- ".to_string(), base_style)
    }
}

fn split_code_lines(raw: &str) -> Vec<&str> {
    let body = if let Some(stripped) = raw.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = raw.strip_suffix('\n') {
        stripped
    } else {
        raw
    };
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn resolve_code_syntax<'s>(
    syntax_set: &'s SyntaxSet,
    lang: Option<&str>,
    code_lines: &[&str],
) -> Option<&'s SyntaxReference> {
    if let Some(syntax) = lang.and_then(|l| find_syntax_by_name(syntax_set, l)) {
        return Some(syntax);
    }
    let first_non_empty = code_lines
        .iter()
        .copied()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    if first_non_empty.starts_with("diff --git") || lang == Some("diff") {
        find_syntax_by_name(syntax_set, "diff")
    } else {
        find_syntax_by_first_line(syntax_set, first_non_empty)
    }
}

fn highlight_code_lines(
    code_lines: &[&str],
    lang: Option<&str>,
    base_style: Style,
    theme: Option<&Theme>,
) -> Vec<Vec<Span<'static>>> {
    if let (Some(syntax_set), Some(theme)) = (SYNTAX_SET.as_ref(), theme) {
        let syntax = resolve_code_syntax(syntax_set, lang, code_lines);
        let mut highlighter = syntax.map(|s| HighlightLines::new(s, theme));
        return code_lines
            .iter()
            .map(|line| {
                highlight_single_code_line(line, highlighter.as_mut(), syntax_set, base_style)
            })
            .collect();
    }

    let fallback_style = base_style.patch(
        Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::DIM),
    );
    code_lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                Vec::new()
            } else {
                vec![Span::styled((*line).to_string(), fallback_style)]
            }
        })
        .collect()
}

fn highlight_single_code_line(
    line: &str,
    highlighter: Option<&mut HighlightLines>,
    syntax_set: &SyntaxSet,
    base_style: Style,
) -> Vec<Span<'static>> {
    match highlighter {
        Some(hl) => highlight_line_to_spans(line, hl, syntax_set, base_style),
        None => non_empty_plain_spans(line, base_style),
    }
}

fn non_empty_plain_spans(line: &str, base_style: Style) -> Vec<Span<'static>> {
    if line.is_empty() {
        Vec::new()
    } else {
        vec![Span::styled(line.to_string(), base_style)]
    }
}

fn max_prefix_width(width: u16) -> usize {
    let min_content = (width as usize / 2).clamp(1, MIN_WRAPPED_CONTENT_WIDTH);
    (width as usize).saturating_sub(min_content)
}

fn append_item_atoms(
    item: &mut ListItemContext,
    consume_marker: bool,
    first_atoms: &mut Vec<PrefixAtom>,
    cont_atoms: &mut Vec<PrefixAtom>,
) {
    if item.nest_spaces > 0 {
        first_atoms.push(PrefixAtom::Space(item.nest_spaces));
        cont_atoms.push(PrefixAtom::Space(item.nest_spaces));
    }
    let marker = if consume_marker {
        item.pending_marker.take()
    } else {
        item.pending_marker.clone()
    };
    if let Some((text, style)) = marker {
        first_atoms.push(PrefixAtom::Marker(text, style));
    } else if item.content_offset > 0 {
        first_atoms.push(PrefixAtom::Space(item.content_offset));
    }
    if item.content_offset > 0 {
        cont_atoms.push(PrefixAtom::Space(item.content_offset));
    }
}

fn clamp_prefix_pair(
    first_atoms: &mut Vec<PrefixAtom>,
    cont_atoms: &mut Vec<PrefixAtom>,
    width: u16,
) {
    if width == 0 {
        return;
    }
    let first_w = atoms_width(first_atoms);
    let cont_w = atoms_width(cont_atoms);
    if first_w < width as usize && cont_w < width as usize {
        return;
    }
    let max_prefix = max_prefix_width(width);
    clamp_atoms_preserving_marker(first_atoms, max_prefix);
    let first_clamped_w = atoms_width(first_atoms);
    let target_cont = max_prefix.min(first_clamped_w.max(cont_w.min(max_prefix)));
    clamp_atoms_total(cont_atoms, target_cont);
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

fn atoms_width(atoms: &[PrefixAtom]) -> usize {
    atoms
        .iter()
        .map(|atom| match atom {
            PrefixAtom::Bar => 2,
            PrefixAtom::Space(n) => *n,
            PrefixAtom::Marker(text, _) => UnicodeWidthStr::width(text.as_str()),
        })
        .sum()
}

fn clamp_atoms_preserving_marker(atoms: &mut Vec<PrefixAtom>, max_width: usize) {
    let mut current = atoms_width(atoms);
    if current <= max_width {
        return;
    }
    // First shrink Space atoms from innermost to outermost.
    for atom in atoms.iter_mut().rev() {
        if current <= max_width {
            break;
        }
        if let PrefixAtom::Space(n) = atom {
            let reduce = (current - max_width).min(*n);
            *n -= reduce;
            current -= reduce;
        }
    }
    atoms.retain(|atom| !matches!(atom, PrefixAtom::Space(0)));
}

fn clamp_atoms_total(atoms: &mut Vec<PrefixAtom>, max_width: usize) {
    clamp_atoms_preserving_marker(atoms, max_width);
    let mut current = atoms_width(atoms);
    if current <= max_width {
        return;
    }
    // If bars/markers still exceed max_width, drop from rightmost.
    while current > max_width {
        match atoms.pop() {
            Some(PrefixAtom::Bar) => current = current.saturating_sub(2),
            Some(PrefixAtom::Space(n)) => current = current.saturating_sub(n),
            Some(PrefixAtom::Marker(text, _)) => {
                current = current.saturating_sub(UnicodeWidthStr::width(text.as_str()));
            }
            None => break,
        }
    }
}

fn atoms_to_spans(atoms: &[PrefixAtom], base_style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for atom in atoms {
        match atom {
            PrefixAtom::Bar => {
                spans.push(Span::styled("│ ", Style::default().fg(Color::DarkGray)));
            }
            PrefixAtom::Space(n) if *n > 0 => {
                spans.push(Span::styled(" ".repeat(*n), base_style));
            }
            PrefixAtom::Space(_) => {}
            PrefixAtom::Marker(text, style) => {
                spans.push(Span::styled(text.clone(), *style));
            }
        }
    }
    spans
}

fn first_prefix_has_marker(spans: &[Span<'_>]) -> bool {
    spans.iter().any(|s| {
        let t = s.content.as_ref();
        !t.is_empty() && !t.chars().all(|c| c == ' ') && t != "│ "
    })
}

fn wrap_prefixed_spans(
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
    content: Vec<Span<'static>>,
    width: u16,
) -> Vec<Line<'static>> {
    if width == 0 {
        let mut spans = first_prefix;
        spans.extend(content);
        return vec![Line::from(spans)];
    }

    if content.is_empty() {
        return vec![Line::from(first_prefix)];
    }

    let cont_w = spans_width(&cont_prefix);
    let avail = width
        .saturating_sub(cont_w.min(u16::MAX as usize) as u16)
        .max(1);

    let mut lines = Vec::new();
    let mut first_prefix = Some(first_prefix);
    for piece in split_long_url_tokens(content, avail as usize) {
        let prefix = first_prefix.take().unwrap_or_else(|| cont_prefix.clone());
        match piece {
            WrapPiece::Text(spans) => {
                lines.extend(wrap_prefixed_text(
                    prefix,
                    &cont_prefix,
                    spans,
                    width,
                    avail,
                ));
            }
            WrapPiece::LongUrl(spans) => lines.extend(hard_wrap_long_url(prefix, spans, width)),
        }
    }
    if let Some(prefix) = first_prefix {
        lines.push(Line::from(prefix));
    }
    lines
}

fn wrap_prefixed_text(
    first_prefix: Vec<Span<'static>>,
    cont_prefix: &[Span<'static>],
    content: Vec<Span<'static>>,
    width: u16,
    avail: u16,
) -> Vec<Line<'static>> {
    let first_w = spans_width(&first_prefix);
    let cont_w = spans_width(cont_prefix);
    let wrapped = wrap_spans(content, avail);

    if wrapped.is_empty() {
        return vec![Line::from(first_prefix)];
    }

    let first_line_fits = first_w < width as usize
        && (first_w <= cont_w || first_w + spans_width(&wrapped[0].spans) <= width as usize);

    let mut lines = Vec::with_capacity(wrapped.len() + usize::from(!first_line_fits));
    if first_line_fits {
        for (idx, line) in wrapped.into_iter().enumerate() {
            let mut spans = if idx == 0 {
                first_prefix.clone()
            } else {
                cont_prefix.to_vec()
            };
            spans.extend(line.spans);
            lines.push(Line::from(spans));
        }
    } else {
        lines.push(Line::from(first_prefix));
        for line in wrapped {
            let mut spans = cont_prefix.to_vec();
            spans.extend(line.spans);
            lines.push(Line::from(spans));
        }
    }
    lines
}

enum WrapPiece {
    Text(Vec<Span<'static>>),
    /// A URL token wider than the indented content column.
    LongUrl(Vec<Span<'static>>),
}

/// Pulls URL tokens that can't fit in `avail` columns out of `content`, so
/// they can be hard-wrapped without the hanging indent. Whitespace around a
/// pulled token is dropped: the token always starts and ends its own rows.
fn split_long_url_tokens(content: Vec<Span<'static>>, avail: usize) -> Vec<WrapPiece> {
    let (plain_text, span_ranges) = flatten_spans(&content);
    let long_tokens: Vec<Range<usize>> = url_token_ranges(&plain_text)
        .into_iter()
        .filter(|token| UnicodeWidthStr::width(&plain_text[token.clone()]) > avail)
        .collect();
    if long_tokens.is_empty() {
        return vec![WrapPiece::Text(content)];
    }

    // Text between pulled tokens; the whitespace that separated it from a
    // token is dropped, leading whitespace of the whole content is kept.
    let text_piece = |start: usize, end: usize| -> Option<WrapPiece> {
        let raw = &plain_text[start..end];
        let leading = if start > 0 {
            raw.len() - raw.trim_start().len()
        } else {
            0
        };
        let text_start = start + leading;
        let text_end = start + raw.trim_end().len();
        (text_start < text_end).then(|| {
            WrapPiece::Text(spans_in_range(
                &plain_text,
                &span_ranges,
                text_start,
                text_end,
            ))
        })
    };
    let mut pieces = Vec::new();
    let mut cursor = 0;
    for token in long_tokens {
        pieces.extend(text_piece(cursor, token.start));
        pieces.push(WrapPiece::LongUrl(spans_in_range(
            &plain_text,
            &span_ranges,
            token.start,
            token.end,
        )));
        cursor = token.end;
    }
    pieces.extend(text_piece(cursor, plain_text.len()));
    pieces
}

/// Lays out a URL token wider than the content column. The first row keeps
/// the line prefix (list marker or hanging indent); continuation rows start
/// at column 0 and use the full width. Indenting them would put spaces
/// inside the URL for anyone copying the rows or relying on the terminal's
/// URL detection, which is the bug this avoids (#3594).
pub(crate) fn hard_wrap_long_url(
    first_prefix: Vec<Span<'static>>,
    url: Vec<Span<'static>>,
    width: u16,
) -> Vec<Line<'static>> {
    let graphemes = spans_to_graphemes(&url);
    let width = (width as usize).max(1);
    let first_avail = width.saturating_sub(spans_width(&first_prefix));
    // Like `wrap_prefixed_code_spans`: when not even the first grapheme fits
    // beside the prefix, leave the prefix alone on its row instead of forcing
    // an overflowing row that the paragraph would re-wrap into an orphan.
    let defer_first = graphemes
        .first()
        .is_some_and(|(_, _, first_width)| *first_width > first_avail);
    let mut idx = 0;
    let mut first_row = first_prefix;
    if !defer_first {
        let (first_spans, next_idx) = take_grapheme_spans(&graphemes, 0, first_avail);
        first_row.extend(first_spans);
        idx = next_idx;
    }
    let mut lines = vec![Line::from(first_row)];
    while idx < graphemes.len() {
        let (row_spans, next_idx) = take_grapheme_spans(&graphemes, idx, width);
        lines.push(Line::from(row_spans));
        idx = next_idx;
    }
    lines
}

fn spans_to_graphemes(spans: &[Span<'static>]) -> Vec<(String, Style, usize)> {
    spans
        .iter()
        .flat_map(|span| {
            span.styled_graphemes(Style::default()).map(|g| {
                let w = UnicodeWidthStr::width(g.symbol);
                (g.symbol.to_string(), g.style, w)
            })
        })
        .collect()
}

fn take_grapheme_spans(
    graphemes: &[(String, Style, usize)],
    start: usize,
    budget: usize,
) -> (Vec<Span<'static>>, usize) {
    let mut idx = start;
    let mut used_width = 0usize;
    let mut spans: Vec<Span<'static>> = Vec::new();
    while let Some((sym, style, gw)) = graphemes.get(idx) {
        if idx > start && used_width + *gw > budget {
            break;
        }
        used_width += *gw;
        if let Some(last) = spans.last_mut().filter(|s| s.style == *style) {
            last.content.to_mut().push_str(sym);
        } else {
            spans.push(Span::styled(sym.clone(), *style));
        }
        idx += 1;
    }
    (spans, idx)
}

/// Width-budget grapheme wrapping for literal code rows (fenced code, code
/// inside list items/blockquotes). Unlike the prose wrapper `wrap_spans`
/// (textwrap), this keeps leading, interior, and trailing spaces verbatim —
/// textwrap collapses whitespace, which corrupts literal code content
/// (#2934 review regression). Code rows must never go through the prose
/// wrapper, and wrapped code rows are distinct from structural blank
/// separators.
fn wrap_prefixed_code_spans(
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
    content: Vec<Span<'static>>,
    width: u16,
) -> Vec<Line<'static>> {
    if width == 0 || content.is_empty() {
        let mut spans = first_prefix;
        spans.extend(content);
        return vec![Line::from(spans)];
    }

    let graphemes = spans_to_graphemes(&content);
    if graphemes.is_empty() {
        return vec![Line::from(first_prefix)];
    }

    let max_width = width as usize;
    let first_w = spans_width(&first_prefix);
    let cont_w = spans_width(&cont_prefix);
    let first_avail = max_width.saturating_sub(first_w);
    let cont_avail = max_width.saturating_sub(cont_w).max(1);

    let defer_first_line = first_avail == 0
        || (first_w > cont_w && graphemes[0].2 > first_avail && graphemes[0].2 <= cont_avail);

    let mut lines = Vec::new();
    let mut idx = 0usize;
    if defer_first_line {
        lines.push(Line::from(first_prefix));
    } else {
        let (first_spans, next_idx) = take_grapheme_spans(&graphemes, 0, first_avail);
        let mut spans = first_prefix;
        spans.extend(first_spans);
        lines.push(Line::from(spans));
        idx = next_idx;
    }

    while idx < graphemes.len() {
        let (cont_spans, next_idx) = take_grapheme_spans(&graphemes, idx, cont_avail);
        let mut spans = cont_prefix.clone();
        spans.extend(cont_spans);
        lines.push(Line::from(spans));
        idx = next_idx;
    }
    lines
}

/// Find a syntax by name or extension, with common language name mappings.
fn find_syntax_by_name<'a>(syntax_set: &'a SyntaxSet, name: &str) -> Option<&'a SyntaxReference> {
    let name_lower = name.to_ascii_lowercase();

    // Check language mapping (e.g., "csharp" -> "C#")
    if let Some(mapped) = LANG_MAPS.get(&name_lower) {
        if let Some(syntax) = syntax_set.find_syntax_by_name(mapped) {
            return Some(syntax);
        }
    }

    // Try by token/extension first (e.g., "rs", "py")
    syntax_set
        .find_syntax_by_token(name_lower.as_str())
        .or_else(|| syntax_set.find_syntax_by_extension(name_lower.as_str()))
        // Try by full name (case-insensitive-ish)
        .or_else(|| syntax_set.find_syntax_by_name(name))
        .or_else(|| {
            // Try uppercase version for languages like "C#"
            syntax_set.find_syntax_by_name(&name_lower.to_uppercase())
        })
        .or_else(|| {
            // Try title case
            let mut title = name_lower.clone();
            if let Some(first) = title.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            syntax_set.find_syntax_by_name(&title)
        })
}

/// Find a syntax by first-line content matching.
fn find_syntax_by_first_line<'a>(
    syntax_set: &'a SyntaxSet,
    line: &str,
) -> Option<&'a SyntaxReference> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Use syntect's built-in first-line detection
    syntax_set.find_syntax_by_first_line(line)
}

/// Highlight a single line using syntect and convert to ratatui Spans.
fn highlight_line_to_spans(
    line: &str,
    highlighter: &mut HighlightLines,
    syntax_set: &SyntaxSet,
    base_style: Style,
) -> Vec<Span<'static>> {
    if line.is_empty() {
        let _ = highlighter.highlight_line("", syntax_set);
        return Vec::new();
    }
    match highlighter.highlight_line(line, syntax_set) {
        Ok(ranges) => ranges
            .into_iter()
            .map(|(style, text)| {
                Span::styled(
                    text.to_string(),
                    syntect_style_to_ratatui(style, base_style),
                )
            })
            .collect(),
        Err(_) => vec![Span::styled(line.to_string(), base_style)],
    }
}

fn syntect_style_to_ratatui(style: syntect::highlighting::Style, base_style: Style) -> Style {
    let mut ratatui_style = Style::default();
    if let Some(fg) = convert_syntect_color(style.foreground) {
        ratatui_style = ratatui_style.fg(fg);
    }
    if style.font_style.contains(FontStyle::BOLD) {
        ratatui_style = ratatui_style.add_modifier(Modifier::BOLD);
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        ratatui_style = ratatui_style.add_modifier(Modifier::ITALIC);
    }
    if style.font_style.contains(FontStyle::UNDERLINE) {
        ratatui_style = ratatui_style.add_modifier(Modifier::UNDERLINED);
    }
    base_style.patch(ratatui_style)
}

/// Convert a syntect Color to a ratatui Color (RGB).
fn convert_syntect_color(color: SyntectColor) -> Option<Color> {
    // Check for fully transparent (syntect default for unspecified)
    if color.a == 0 {
        return None;
    }
    Some(Color::Rgb(color.r, color.g, color.b))
}

fn append_text_to_cell(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    style: Style,
    current_width: &mut u16,
) {
    for (index, part) in text.split('\n').enumerate() {
        if index > 0 {
            spans.push(Span::styled("\n".to_string(), style));
            *current_width = 0;
        }
        if !part.is_empty() {
            let part_width = UnicodeWidthStr::width(part).try_into().unwrap_or(u16::MAX);
            *current_width = (*current_width).saturating_add(part_width);
            spans.push(Span::styled(part.to_string(), style));
        }
    }
}

fn paragraph_height(lines: &[Line<'static>], width: u16) -> u16 {
    Paragraph::new(lines.to_vec())
        .wrap(Wrap { trim: false })
        .line_count(width)
        .try_into()
        .unwrap_or(u16::MAX)
}

fn flatten_spans(spans: &[Span<'static>]) -> (String, Vec<(usize, usize, Style)>) {
    let mut plain_text = String::new();
    let mut span_ranges = Vec::with_capacity(spans.len());
    for span in spans {
        let byte_start = plain_text.len();
        plain_text.push_str(span.content.as_ref());
        span_ranges.push((byte_start, plain_text.len(), span.style));
    }
    (plain_text, span_ranges)
}

fn spans_in_range(
    plain_text: &str,
    span_ranges: &[(usize, usize, Style)],
    start: usize,
    end: usize,
) -> Vec<Span<'static>> {
    span_ranges
        .iter()
        .filter_map(|(span_start, span_end, style)| {
            let overlap_start = (*span_start).max(start);
            let overlap_end = (*span_end).min(end);
            (overlap_start < overlap_end)
                .then(|| Span::styled(plain_text[overlap_start..overlap_end].to_string(), *style))
        })
        .collect()
}

fn wrap_spans(spans: Vec<Span<'static>>, width: u16) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![Line::from(spans)];
    }

    if spans.is_empty() {
        return vec![Line::default()];
    }

    let (plain_text, span_ranges) = flatten_spans(&spans);

    let options = textwrap::Options::new(width as usize)
        .word_separator(WordSeparator::Custom(url_aware_word_separator))
        .word_splitter(WordSplitter::Custom(url_aware_word_splitter));
    let wrapped = textwrap::wrap(&plain_text, options);
    if wrapped.is_empty() {
        return vec![Line::default()];
    }

    let mut search_start = 0usize;
    let mut lines = Vec::with_capacity(wrapped.len());
    for wrapped_line in wrapped {
        let wrapped_line = wrapped_line.as_ref();
        let relative_start = plain_text[search_start..]
            .find(wrapped_line)
            .unwrap_or_default();
        let line_start = search_start + relative_start;
        let line_end = line_start + wrapped_line.len();
        search_start = line_end;

        lines.push(Line::from(spans_in_range(
            &plain_text,
            &span_ranges,
            line_start,
            line_end,
        )));
    }

    lines
}

fn build_table_block(state: TableState, width: u16) -> MarkdownBlockData {
    let column_count = state
        .header
        .as_ref()
        .map(|header| header.len())
        .unwrap_or_else(|| state.rows.first().map(|row| row.len()).unwrap_or(0));
    let mut col_widths = vec![0u16; column_count];

    if let Some(header_widths) = &state.header_widths {
        for (index, cell_width) in header_widths.iter().enumerate() {
            col_widths[index] = col_widths[index].max(*cell_width);
        }
    }
    for row_widths in &state.body_row_widths {
        for (index, cell_width) in row_widths.iter().enumerate() {
            col_widths[index] = col_widths[index].max(*cell_width);
        }
    }

    let natural_widths = col_widths.clone();
    shrink_table_widths(&mut col_widths, width, &natural_widths);

    let mut header_height = 0u16;
    let header = state.header.map(|header| {
        let mut max_line_count = 1u16;
        let cells = header
            .into_iter()
            .enumerate()
            .map(|(index, spans)| {
                let lines = wrap_spans(spans, col_widths[index]);
                max_line_count = max_line_count.max(lines.len().try_into().unwrap_or(u16::MAX));
                Cell::from(Text::from(lines))
            })
            .collect::<Vec<_>>();
        header_height = max_line_count;
        cells
    });
    let mut row_heights = Vec::with_capacity(state.rows.len());
    let rows = state
        .rows
        .into_iter()
        .map(|row| {
            let mut max_line_count = 1u16;
            let cells = row
                .into_iter()
                .enumerate()
                .map(|(index, spans)| {
                    let lines = wrap_spans(spans, col_widths[index]);
                    max_line_count = max_line_count.max(lines.len().try_into().unwrap_or(u16::MAX));
                    Cell::from(Text::from(lines))
                })
                .collect::<Vec<_>>();
            row_heights.push(max_line_count);
            cells
        })
        .collect::<Vec<_>>();
    let height =
        2 + if header.is_some() {
            header_height + 1
        } else {
            0
        } + row_heights.iter().copied().sum::<u16>();

    MarkdownBlockData::Table {
        header,
        header_height,
        rows,
        row_heights,
        col_widths,
        height,
    }
}

fn shrink_table_widths(col_widths: &mut [u16], available_width: u16, natural_widths: &[u16]) {
    if col_widths.is_empty() {
        return;
    }

    let min_widths: Vec<u16> = natural_widths
        .iter()
        .map(|width| if *width > 10 { 10 } else { *width })
        .collect();
    let separators = col_widths.len() as u16 + 1;
    let mut total_width: u16 = col_widths
        .iter()
        .copied()
        .sum::<u16>()
        .saturating_add(separators);
    if total_width <= available_width {
        return;
    }

    let available = available_width
        .saturating_sub(separators)
        .max(min_widths.iter().copied().sum::<u16>());
    let current_sum = col_widths.iter().copied().sum::<u16>().max(1);

    for (index, column_width) in col_widths.iter_mut().enumerate() {
        let proportional = ((*column_width as u32 * available as u32) / current_sum as u32) as u16;
        *column_width = proportional.max(min_widths[index]);
    }

    total_width = col_widths
        .iter()
        .copied()
        .sum::<u16>()
        .saturating_add(separators);
    while total_width > available_width {
        if let Some((index, _)) = col_widths
            .iter()
            .enumerate()
            .filter(|(index, w)| **w > min_widths[*index])
            .max_by_key(|(_, w)| **w)
        {
            col_widths[index] -= 1;
            total_width -= 1;
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        extract_markdown_links, find_bare_urls, is_web_url, render_markdown, shrink_table_widths,
        url_token_ranges, wrap_spans, ExtractedLink, MarkdownBlockData, RenderedEntry,
    };
    use ratatui::{
        style::{Color, Modifier, Style},
        text::Span,
    };
    use syntect::highlighting::Theme;

    #[test]
    fn paragraph_renders_to_paragraph_block() {
        let rendered = render_markdown("plain text", Style::default(), 40, None);
        assert_eq!(rendered.blocks.len(), 1);
        match &rendered.blocks[0] {
            MarkdownBlockData::Paragraph { lines, height } => {
                assert_eq!(
                    lines[0]
                        .spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>(),
                    "plain text"
                );
                assert_eq!(*height, 1);
            }
            other => panic!("expected paragraph block, got {other:?}"),
        }
    }

    #[test]
    fn inline_styles_are_preserved() {
        let rendered = render_markdown("**bold** *italic* `code`", Style::default(), 80, None);
        let MarkdownBlockData::Paragraph { lines, .. } = &rendered.blocks[0] else {
            panic!("expected paragraph block");
        };
        let bold = lines[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "bold")
            .unwrap();
        let italic = lines[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "italic")
            .unwrap();
        let code = lines[0]
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "code")
            .unwrap();

        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        assert!(italic.style.add_modifier.contains(Modifier::ITALIC));
        assert_eq!(code.style.fg, Some(Color::Cyan));
    }

    #[test]
    fn code_fence_renders_as_paragraph_without_fence_markers() {
        let rendered = render_markdown("```rust\nfn main() {}\n```", Style::default(), 80, None);
        assert_eq!(rendered.blocks.len(), 1);
        let MarkdownBlockData::Paragraph { lines, .. } = &rendered.blocks[0] else {
            panic!("expected paragraph block");
        };
        let texts: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert!(texts.iter().any(|line| line.contains("fn main() {}")));
        assert!(!texts.iter().any(|line| line.contains("```")));
    }

    #[test]
    fn gfm_table_renders_table_block_with_widths() {
        let rendered = render_markdown(
            "| alpha | beta | gamma |\n| --- | --- | --- |\n| one | three | seven |\n| two | four | six |",
            Style::default(),
            80,
            None,
        );
        assert_eq!(rendered.blocks.len(), 1);
        match &rendered.blocks[0] {
            MarkdownBlockData::Table {
                header,
                rows,
                col_widths,
                ..
            } => {
                assert!(header.is_some());
                assert_eq!(rows.len(), 2);
                assert_eq!(col_widths, &vec![5, 5, 5]);
            }
            other => panic!("expected table block, got {other:?}"),
        }
    }

    #[test]
    fn wrap_spans_single_span_no_wrap() {
        let lines = wrap_spans(vec![Span::raw("hello")], 10);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 1);
        assert_eq!(lines[0].spans[0].content.as_ref(), "hello");
    }

    #[test]
    fn wrap_spans_single_span_wraps() {
        let lines = wrap_spans(vec![Span::raw("hello world")], 5);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines
                .iter()
                .map(|line| line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>())
                .collect::<Vec<_>>(),
            vec!["hello", "world"]
        );
    }

    #[test]
    fn wrap_spans_multi_span_wraps_at_boundary() {
        let left_style = Style::default().fg(Color::Yellow);
        let right_style = Style::default().fg(Color::Blue);
        let lines = wrap_spans(
            vec![
                Span::styled("hello ", left_style),
                Span::styled("world", right_style),
            ],
            6,
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].spans[0].content.as_ref(), "hello");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Yellow));
        assert_eq!(lines[1].spans[0].content.as_ref(), "world");
        assert_eq!(lines[1].spans[0].style.fg, Some(Color::Blue));
    }

    #[test]
    fn wrap_spans_multi_span_wraps_mid_span() {
        let style = Style::default().fg(Color::Green);
        let lines = wrap_spans(vec![Span::styled("hello world", style)], 7);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines
                .iter()
                .map(|line| line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>())
                .collect::<Vec<_>>(),
            vec!["hello", "world"]
        );
        assert!(lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .all(|span| span.style.fg == Some(Color::Green)));
    }

    #[test]
    fn code_block_theme_parameter_controls_highlighting() {
        let dark = load_builtin_theme("monokai-extended");
        let light = load_builtin_theme("monokai-extended-light");
        let input = "```rust\nlet s = \"hi\";\n```";

        let dark_rendered = render_markdown(input, Style::default(), 80, Some(&dark));
        let light_rendered = render_markdown(input, Style::default(), 80, Some(&light));
        let fallback_rendered = render_markdown(input, Style::default(), 80, None);

        let dark_string = find_span(&dark_rendered, "hi");
        let light_string = find_span(&light_rendered, "hi");
        let fallback_string = find_span(&fallback_rendered, "hi");

        assert_ne!(dark_string.style.fg, light_string.style.fg);
        assert_ne!(dark_string.style, light_string.style);
        assert_eq!(fallback_string.style.fg, Some(Color::DarkGray));
        assert!(fallback_string.style.add_modifier.contains(Modifier::DIM));
    }

    fn load_builtin_theme(name: &str) -> Theme {
        let bytes: &[u8] = match name {
            "monokai-extended" => {
                include_bytes!("../../harnx-render/assets/monokai-extended.theme.bin")
            }
            "monokai-extended-light" => {
                include_bytes!("../../harnx-render/assets/monokai-extended-light.theme.bin")
            }
            other => panic!("unknown builtin theme {other}"),
        };

        syntect::dumps::from_uncompressed_data::<Theme>(bytes).expect("decode builtin theme")
    }

    fn find_span<'a>(rendered: &'a RenderedEntry, needle: &str) -> &'a Span<'static> {
        rendered
            .blocks
            .iter()
            .flat_map(|block| match block {
                MarkdownBlockData::Paragraph { lines, .. } => lines.iter(),
                MarkdownBlockData::Table { .. } => panic!("expected paragraph block"),
            })
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.as_ref().contains(needle))
            .unwrap_or_else(|| panic!("missing span containing {needle:?}"))
    }

    #[test]
    fn wrap_spans_empty() {
        let lines = wrap_spans(Vec::new(), 10);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].spans.is_empty());
    }

    #[test]
    fn wrap_spans_panic() {
        let spans = vec![ratatui::text::Span::raw("a\n💖")];
        let lines = wrap_spans(spans, 1);
        assert!(!lines.is_empty());
    }

    #[test]
    fn wrap_spans_zero_width() {
        let lines = wrap_spans(vec![Span::raw("hello world")], 0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans[0].content.as_ref(), "hello world");
    }

    #[test]
    fn gfm_table_long_content_wraps_and_height_correct() {
        let rendered = render_markdown(
            "| col |\n| --- |\n| this is a very long cell value! |",
            Style::default(),
            13,
            None,
        );
        assert_eq!(rendered.blocks.len(), 1);
        match &rendered.blocks[0] {
            MarkdownBlockData::Table { rows, height, .. } => {
                assert_eq!(rows.len(), 1);
                assert!(*height > rows.len() as u16 + 2);
            }
            other => panic!("expected table block, got {other:?}"),
        }
    }

    #[test]
    fn gfm_table_short_content_no_wrap() {
        let rendered = render_markdown("| ab |\n| --- |\n| cd |", Style::default(), 80, None);
        assert_eq!(rendered.blocks.len(), 1);
        match &rendered.blocks[0] {
            MarkdownBlockData::Table {
                col_widths,
                height,
                rows,
                ..
            } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(col_widths[0], 2);
                assert_eq!(*height, 5);
            }
            other => panic!("expected table block, got {other:?}"),
        }
    }

    #[test]
    fn total_height_sums_block_heights() {
        let rendered = render_markdown("first\n\nsecond", Style::default(), 80, None);
        let expected: u16 = rendered
            .blocks
            .iter()
            .map(|block| match block {
                MarkdownBlockData::Paragraph { height, .. } => *height,
                MarkdownBlockData::Table { height, .. } => *height,
            })
            .sum();
        assert_eq!(rendered.total_height, expected);
    }

    // ========================================
    // shrink_table_widths tests
    // ========================================

    #[test]
    fn shrink_table_widths_fits_no_change() {
        // 3 columns of width [5, 4, 5], available_width=80.
        // Table uses 5+4+5+4 separators = 18 < 80. No shrinkage needed.
        let mut col_widths = vec![5u16, 4, 5];
        let natural_widths = vec![5u16, 4, 5];
        shrink_table_widths(&mut col_widths, 80, &natural_widths);
        assert_eq!(col_widths, vec![5, 4, 5]);
    }

    #[test]
    fn shrink_table_widths_large_columns_shrink_proportionally() {
        // 2 columns natural widths [50, 50], available_width=30.
        // Min per column = 10 (since natural > 10).
        // Total natural = 100, separators = 3, available_for_content = 27.
        // Proportional: floor(50 * 27 / 100) = 13 per column.
        // Total = 13 + 13 + 3 = 29 ≤ 30. Each column >= min (10).
        let mut col_widths = vec![50u16, 50];
        let natural_widths = vec![50u16, 50];
        shrink_table_widths(&mut col_widths, 30, &natural_widths);
        assert_eq!(col_widths, vec![13, 13]);
        // Verify minimum constraint is respected
        assert!(col_widths[0] >= 10);
        assert!(col_widths[1] >= 10);
    }

    #[test]
    fn shrink_table_widths_small_columns_shrink_to_natural_min() {
        // 2 columns natural widths [5, 5], available_width=10.
        // Table needs 5+5+3=13 > 10. Min per column = 5 (since natural <= 10).
        // Loop can't shrink below min. Result should be [5, 5].
        let mut col_widths = vec![5u16, 5];
        let natural_widths = vec![5u16, 5];
        shrink_table_widths(&mut col_widths, 10, &natural_widths);
        assert_eq!(col_widths, vec![5, 5]);
    }

    #[test]
    fn shrink_table_widths_one_large_one_small() {
        // Natural widths [50, 5]. Available_width=20.
        // Min for col 0 = 10, min for col 1 = 5.
        // Proportional: total natural = 55, available_for_content = 20 - 3 = 17.
        // Col 0 gets floor(50*17/55) = 15, col 1 gets floor(5*17/55) = 1 → max(5) = 5.
        // Total = 15+5+3 = 23 > 20.
        // Trim widest (col 0 = 15 > 10) until total <= 20:
        // 14+5+3=22, 13+5+3=21, 12+5+3=20. Result: [12, 5].
        let mut col_widths = vec![50u16, 5];
        let natural_widths = vec![50u16, 5];
        shrink_table_widths(&mut col_widths, 20, &natural_widths);
        assert!(
            col_widths[0] >= 10,
            "col 0 should be >= 10, got {}",
            col_widths[0]
        );
        assert!(
            col_widths[1] >= 5,
            "col 1 should be >= 5, got {}",
            col_widths[1]
        );
        // Also verify the expected exact result
        assert_eq!(col_widths, vec![12, 5]);
    }

    #[test]
    fn shrink_table_widths_empty() {
        // Empty col_widths → no panic, nothing changes.
        let mut col_widths: Vec<u16> = vec![];
        let natural_widths: Vec<u16> = vec![];
        shrink_table_widths(&mut col_widths, 80, &natural_widths);
        assert!(col_widths.is_empty());
    }

    // ========================================
    // Additional wrap_spans tests
    // ========================================

    #[test]
    fn wrap_spans_unicode_multibyte_fits() {
        // Span containing "日本語" (3 CJK chars, each width 2 = total display width 6).
        // Call with width=10. Should return 1 line, content preserved.
        let lines = wrap_spans(vec![Span::raw("日本語")], 10);
        assert_eq!(lines.len(), 1);
        let content: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(content, "日本語");
    }

    #[test]
    fn wrap_spans_long_word_no_break() {
        // Single span "supercalifragilistic" (20 chars) at width=10.
        // textwrap default: long words that exceed width are NOT broken (no hyphenation).
        // They may still be split across lines depending on textwrap's behavior.
        // The important assertion is that the full content is preserved across all lines.
        let lines = wrap_spans(vec![Span::raw("supercalifragilistic")], 10);
        // Collect all content from all lines
        let all_content: String = lines
            .iter()
            .flat_map(|line| line.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert_eq!(all_content, "supercalifragilistic");
    }

    #[test]
    fn wrap_spans_explicit_newline_in_span() {
        // A span containing "line1\nline2" (with actual newline).
        // textwrap treats \n as a hard line break.
        // Assert the result has 2 lines.
        let lines = wrap_spans(vec![Span::raw("line1\nline2")], 10);
        assert_eq!(lines.len(), 2);
        let line_contents: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(line_contents, vec!["line1", "line2"]);
    }

    #[test]
    fn wrap_spans_repeated_substring_distinct_mapping() {
        // Two spans: Span::styled("aa", StyleA) and Span::styled("aa", StyleB).
        // Call with width=10 (no wrap needed).
        // Assert: result is 1 line with 2 spans, first "aa" has StyleA, second "aa" has StyleB.
        let style_a = Style::default().fg(Color::Red);
        let style_b = Style::default().fg(Color::Blue);
        let lines = wrap_spans(
            vec![Span::styled("aa", style_a), Span::styled("aa", style_b)],
            10,
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 2);
        assert_eq!(lines[0].spans[0].content.as_ref(), "aa");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Red));
        assert_eq!(lines[0].spans[1].content.as_ref(), "aa");
        assert_eq!(lines[0].spans[1].style.fg, Some(Color::Blue));
    }

    #[test]
    fn wrap_spans_exact_height_one_line_wraps() {
        // Use width=5, single span "hello world" (11 chars).
        // Assert exactly 2 lines returned, first line = "hello", second line = "world".
        let lines = wrap_spans(vec![Span::raw("hello world")], 5);
        assert_eq!(lines.len(), 2);
        let line_contents: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(line_contents, vec!["hello", "world"]);
    }

    // ========================================
    // Exact height test
    // ========================================

    #[test]
    fn gfm_table_height_exact_formula() {
        // Table with 1 header row and 2 body rows, all content short (≤ 5 chars each, width=80 — no wrapping).
        // Header height = 1, each row height = 1.
        // Expected height = 2 (borders) + 1 (header_height) + 1 (header separator) + 2 (2 body rows × 1) = 6.
        let rendered = render_markdown(
            "| col1 | col2 |\n| --- | --- |\n| abc | def |\n| ghi | jkl |",
            Style::default(),
            80,
            None,
        );
        assert_eq!(rendered.blocks.len(), 1);
        match &rendered.blocks[0] {
            MarkdownBlockData::Table { height, .. } => {
                assert_eq!(*height, 6);
            }
            other => panic!("expected table block, got {other:?}"),
        }
    }

    #[test]
    fn extract_links_basic_and_autolinks() {
        let md =
            "Check out [Rust](https://www.rust-lang.org) and <https://crates.io> for packages.";
        let links = extract_markdown_links(md);
        assert_eq!(
            links,
            vec![
                ExtractedLink {
                    text: "Rust".to_string(),
                    url: "https://www.rust-lang.org".to_string(),
                },
                ExtractedLink {
                    text: "https://crates.io".to_string(),
                    url: "https://crates.io".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extract_links_with_inline_formatting_and_code() {
        let md = "See [**bold** and `code`](https://example.com/formatted).";
        let links = extract_markdown_links(md);
        assert_eq!(
            links,
            vec![ExtractedLink {
                text: "bold and code".to_string(),
                url: "https://example.com/formatted".to_string(),
            }]
        );
    }

    #[test]
    fn extract_links_deduplicates_by_url() {
        let md = "Link [first](https://example.com) and [second](https://example.com) and [other](https://other.com).";
        let links = extract_markdown_links(md);
        assert_eq!(
            links,
            vec![
                ExtractedLink {
                    text: "first".to_string(),
                    url: "https://example.com".to_string(),
                },
                ExtractedLink {
                    text: "other".to_string(),
                    url: "https://other.com".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extract_links_empty_and_no_links() {
        assert!(extract_markdown_links("").is_empty());
        assert!(extract_markdown_links("Plain text without any link.").is_empty());
    }

    #[test]
    fn extract_links_in_table() {
        let md = "| Name | Site |\n| --- | --- |\n| Google | [Search](https://google.com) |";
        let links = extract_markdown_links(md);
        assert_eq!(
            links,
            vec![ExtractedLink {
                text: "Search".to_string(),
                url: "https://google.com".to_string(),
            }]
        );
    }

    #[test]
    fn rendered_entry_contains_links() {
        let rendered = render_markdown(
            "Read [Harnx](https://harnx.ai) for details.",
            Style::default(),
            80,
            None,
        );
        assert_eq!(
            rendered.links,
            vec![ExtractedLink {
                text: "Harnx".to_string(),
                url: "https://harnx.ai".to_string(),
            }]
        );
    }

    fn sum_block_heights(entry: &RenderedEntry) -> u16 {
        entry
            .blocks
            .iter()
            .map(|block| match block {
                MarkdownBlockData::Paragraph { height, .. } => *height,
                MarkdownBlockData::Table { height, .. } => *height,
            })
            .sum()
    }

    fn paint_rows(
        markdown: &str,
        width: u16,
        theme: Option<&Theme>,
    ) -> (RenderedEntry, Vec<String>) {
        use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};

        let entry = render_markdown(markdown, Style::default(), width, theme);
        assert_eq!(entry.total_height, sum_block_heights(&entry));
        let mut buf = Buffer::empty(Rect::new(0, 0, width, entry.total_height));
        entry.clone().render(buf.area, &mut buf);
        let rows = (0..entry.total_height)
            .map(|y| {
                let line: String = (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
                line.trim_end().to_string()
            })
            .collect();
        (entry, rows)
    }

    fn paint_raw_rows(
        markdown: &str,
        width: u16,
        theme: Option<&Theme>,
    ) -> (RenderedEntry, Vec<String>, ratatui::buffer::Buffer) {
        use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};

        let entry = render_markdown(markdown, Style::default(), width, theme);
        assert_eq!(entry.total_height, sum_block_heights(&entry));
        let mut buf = Buffer::empty(Rect::new(0, 0, width, entry.total_height));
        entry.clone().render(buf.area, &mut buf);
        let rows = (0..entry.total_height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        (entry, rows, buf)
    }

    #[test]
    fn top_level_block_boundaries_have_exactly_one_separator_and_no_outer_padding() {
        let md = "# Heading\n\nIntro paragraph.\n\n- one\n- two\n\n> quoted\n\n```txt\ncode\n```\n\n| A |\n| - |\n| 1 |\n\n---\n\nOutro.";
        let (_entry, rows) = paint_rows(md, 40, None);
        assert_eq!(
            rows,
            vec![
                "Heading",
                "",
                "Intro paragraph.",
                "",
                "- one",
                "- two",
                "",
                "│ quoted",
                "",
                "code",
                "",
                "┌──────────────────────────────────────┐",
                "│A                                     │",
                "│1                                     │",
                "│                                      │",
                "└──────────────────────────────────────┘",
                "",
                "────",
                "",
                "Outro.",
            ]
        );
    }

    #[test]
    fn empty_and_single_line_inputs_keep_compact_shape() {
        let (empty, empty_rows) = paint_rows("", 40, None);
        assert!(empty.blocks.is_empty());
        assert_eq!(empty.total_height, 0);
        assert!(empty_rows.is_empty());

        let (single, single_rows) = paint_rows("single compact line", 40, None);
        assert_eq!(single.blocks.len(), 1);
        assert_eq!(single.total_height, 1);
        assert_eq!(single_rows, vec!["single compact line"]);
    }

    #[test]
    fn empty_blocks_do_not_double_separators() {
        let md = "First\n\n```rust\n```\n\n#\n\nSecond";
        let (_entry, rows) = paint_rows(md, 40, None);
        assert_eq!(rows, vec!["First", "", "Second"]);
    }

    #[test]
    fn tight_and_single_para_loose_lists_stay_compact_while_multi_para_loose_separates() {
        let tight = "- a\n- b\n- c";
        let (_, tight_rows) = paint_rows(tight, 40, None);
        assert_eq!(tight_rows, vec!["- a", "- b", "- c"]);

        let loose_single = "- a\n\n- b";
        let (_, loose_single_rows) = paint_rows(loose_single, 40, None);
        assert_eq!(loose_single_rows, vec!["- a", "- b"]);

        let loose_multi = "- first para\n\n  second para\n\n- next item";
        let (_, loose_multi_rows) = paint_rows(loose_multi, 40, None);
        assert_eq!(
            loose_multi_rows,
            vec!["- first para", "", "  second para", "- next item"]
        );
    }

    #[test]
    fn nested_lists_preserve_two_space_hierarchy_and_ordered_starts() {
        let md = "5. fifth\n   - child a\n     10. grand\n6. sixth\n\n-\n  - direct";
        let (_, rows) = paint_rows(md, 40, None);
        assert_eq!(
            rows,
            vec![
                "5. fifth",
                "  - child a",
                "    10. grand",
                "6. sixth",
                "",
                "-",
                "  - direct",
            ]
        );
    }

    #[test]
    fn wrapped_lists_and_task_lists_use_hanging_indentation() {
        let md = "- alpha beta gamma\n10. one two three\n- [ ] todo item wraps\n  - [x] nested done wraps";
        let (_, rows) = paint_rows(md, 16, None);
        assert_eq!(
            rows,
            vec![
                "- alpha beta",
                "  gamma",
                "10. one two",
                "    three",
                "- [ ] todo item",
                "      wraps",
                "  - [x] nested",
                "        done",
                "        wraps",
            ]
        );
    }

    #[test]
    fn blockquote_list_and_nested_blockquote_separators_align_without_multiplying() {
        let md = "> intro\n>\n> - alpha beta gamma\n>\n> outro\n\n- outer\n\n  > q1\n  >\n  > q2";
        let (_, rows) = paint_rows(md, 18, None);
        assert_eq!(
            rows,
            vec![
                "│ intro",
                "│",
                "│ - alpha beta",
                "│   gamma",
                "│",
                "│ outro",
                "",
                "- outer",
                "",
                "  │ q1",
                "  │",
                "  │ q2",
            ]
        );
    }

    #[test]
    fn wrapped_list_preserves_inline_styles_and_link_order() {
        let md = "- first **bold** [link1](https://one.test) and `code` [link2](https://two.test)";
        let (entry, rows) = paint_rows(md, 24, None);
        assert_eq!(
            entry.links,
            vec![
                ExtractedLink {
                    text: "link1".to_string(),
                    url: "https://one.test".to_string(),
                },
                ExtractedLink {
                    text: "link2".to_string(),
                    url: "https://two.test".to_string(),
                },
            ]
        );
        assert!(rows.len() > 1);
        assert!(rows[1].starts_with("  "));
        let bold = find_span(&entry, "bold");
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        let code = find_span(&entry, "code");
        assert_eq!(code.style.fg, Some(Color::Cyan));
        let link1 = find_span(&entry, "link1");
        assert_eq!(link1.style.fg, Some(Color::Blue));
        assert!(link1.style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn fenced_code_blank_rows_paint_with_and_without_theme_and_boundaries() {
        let dark = load_builtin_theme("monokai-extended");
        let md = "# Title\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nAfter.";
        for theme in [None, Some(&dark)] {
            let (entry, rows) = paint_rows(md, 40, theme);
            assert_eq!(entry.total_height, 7);
            assert_eq!(
                rows,
                vec!["Title", "", "let a = 1;", "", "let b = 2;", "", "After.",]
            );
        }

        let (_, single_blank_rows) = paint_rows("```\n\n```", 20, Some(&dark));
        assert_eq!(single_blank_rows, vec![""]);

        let (_, quoted_code_rows) = paint_rows("> ```\n> a\n>\n> b\n> ```", 20, None);
        assert_eq!(quoted_code_rows, vec!["│ a", "│", "│ b"]);

        let (_, list_code_rows) = paint_rows("- ```\n  a\n\n  b\n  ```", 20, None);
        assert_eq!(list_code_rows, vec!["- a", "", "  b"]);
    }

    #[test]
    fn narrow_and_zero_widths_are_safe_and_preserve_height_parity() {
        let md = "# Heading\n\n100. **item** text wraps\n  - [x] sub task\n\n> quoted\n\n| A | B |\n| - | - |\n| x | y |";
        let zero = render_markdown(md, Style::default(), 0, None);
        assert_eq!(zero.total_height, sum_block_heights(&zero));
        assert!(!zero.blocks.is_empty());

        for width in [1u16, 2, 3, 5, 10, 12, 20, 40, 80] {
            let (entry, rows) = paint_rows(md, width, None);
            assert_eq!(rows.len() as u16, entry.total_height, "width={width}");
            let compact_chars: String = rows
                .concat()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            assert!(
                compact_chars.contains("item"),
                "content disappeared at width={width}: {rows:?}"
            );
        }
    }

    #[test]
    fn overflowing_container_code_preserves_literal_whitespace_and_styles() {
        let dark = load_builtin_theme("monokai-extended");
        let quote_end_spaces = "> ```\n> 1234567890123456789012        b\n> ```";
        let quote_cross_spaces = "> ```\n> 12345678901234567890        b\n> ```";
        let list_cross_spaces = "- ```\n  1234567890    b\n  ```";

        for theme in [None, Some(&dark)] {
            let (e1, r1, _) = paint_raw_rows(quote_end_spaces, 24, theme);
            assert_eq!(e1.total_height, 2);
            assert_eq!(
                r1,
                vec!["│ 1234567890123456789012", "│         b             ",]
            );

            let (e2, r2, _) = paint_raw_rows(quote_cross_spaces, 24, theme);
            assert_eq!(e2.total_height, 2);
            assert_eq!(
                r2,
                vec!["│ 12345678901234567890  ", "│       b               ",]
            );

            let (e3, r3, _) = paint_raw_rows(list_cross_spaces, 14, theme);
            assert_eq!(e3.total_height, 2);
            assert_eq!(r3, vec!["- 1234567890  ", "    b         "]);
        }

        // Verify syntect-themed multi-span wrapping preserves prefix and token colors.
        let themed_rust = "> ```rust\n> let alpha_value = \"hello_world\";\n> ```";
        let (e4, r4, buf4) = paint_raw_rows(themed_rust, 20, Some(&dark));
        assert_eq!(e4.total_height, r4.len() as u16);
        assert_eq!(r4[0], "│ let alpha_value = ");
        assert_eq!(r4[1], "│ \"hello_world\";    ");
        assert_eq!(buf4[(0, 0)].fg, Color::DarkGray);
        assert_eq!(buf4[(0, 1)].fg, Color::DarkGray);
        assert!(matches!(buf4[(2, 0)].fg, Color::Rgb(_, _, _)));
        assert!(matches!(buf4[(2, 1)].fg, Color::Rgb(_, _, _)));
    }

    #[test]
    fn overflowing_container_code_preserves_leading_indent_whitespace_rows_and_unicode() {
        let dark = load_builtin_theme("monokai-extended");
        // Indented overflowing token in a list item must keep leading spaces without a phantom blank row.
        let indented_list = "- ```\n      very_long_token\n  ```";
        // Ten literal spaces inside a quoted fence wrap into two prefixed rows.
        let whitespace_only_quote = "> ```\n>           \n> ```";

        for theme in [None, Some(&dark)] {
            let (e1, r1, _) = paint_raw_rows(indented_list, 12, theme);
            assert_eq!(e1.total_height, 2);
            assert_eq!(r1, vec!["-     very_l", "  ong_token "]);

            let (e2, r2, buf2) = paint_raw_rows(whitespace_only_quote, 8, theme);
            assert_eq!(e2.total_height, 2);
            assert_eq!(r2, vec!["│       ", "│       "]);
            if theme.is_none() {
                assert_eq!(buf2[(7, 0)].fg, Color::DarkGray);
                assert_eq!(buf2[(5, 1)].fg, Color::DarkGray);
                assert_eq!(buf2[(6, 1)].fg, Color::Reset);
            }
        }

        // Wide grapheme at wrap boundary stays intact and aligns on continuation line.
        let unicode_quote = "> ```\n> abcdefg💖h\n> ```";
        let (e3, r3, buf3) = paint_raw_rows(unicode_quote, 10, None);
        assert_eq!(e3.total_height, 2);
        assert_eq!(r3[0], "│ abcdefg ");
        assert_eq!(buf3[(2, 1)].symbol(), "💖");
        assert_eq!(buf3[(4, 1)].symbol(), "h");

        // Tiny width (avail=1 with 2-col grapheme) and multi-block separators + literal blank rows remain consistent.
        let tiny = render_markdown("> ```\n> 💖a\n> ```", Style::default(), 3, None);
        assert_eq!(tiny.total_height, sum_block_heights(&tiny));

        let multi = "> intro\n>\n> ```\n> 123456\n>\n> abcdef\n> ```\n>\n> outro";
        let (e4, r4, _) = paint_raw_rows(multi, 6, None);
        assert_eq!(e4.total_height, r4.len() as u16);
        assert_eq!(
            r4,
            vec![
                "│ intr", "│ o   ", "│     ", "│ 1234", "│ 56  ", "│     ", "│ abcd", "│ ef  ",
                "│     ", "│ outr", "│ o   ",
            ]
        );
    }

    const ISSUE_3594_MARKDOWN: &str = "- **Open the PR:**\nhttps://github.com/dobesv/harnx/compare/main...dobesv/webhook-support-for-harnx-pr-tools-pr-watching?expand=1\n- **Review link** (valid only while this session runs):\nhttp://127.0.0.1:37579/dobesv/harnx/compare/9d8bbf8a5143d8ec42c517024946f591b89114db...240a3a5292be44bb7d04281789e64b1853355231?repo_id=1196884206&merge_base_sha=9d8bbf8a5143d8ec42c517024946f591b89114db&base_label=main\n- **Published plan:**\nhttps://github.com/dobesv/harnx/blob/94286fb493a10e398e089eea3d2ebe3e0d435fd5/2026-12-21-dobesv-webhook-support-for-harnx-pr-tools-pr-watching.md\n";

    const ISSUE_3594_URLS: [&str; 3] = [
        "https://github.com/dobesv/harnx/compare/main...dobesv/webhook-support-for-harnx-pr-tools-pr-watching?expand=1",
        "http://127.0.0.1:37579/dobesv/harnx/compare/9d8bbf8a5143d8ec42c517024946f591b89114db...240a3a5292be44bb7d04281789e64b1853355231?repo_id=1196884206&merge_base_sha=9d8bbf8a5143d8ec42c517024946f591b89114db&base_label=main",
        "https://github.com/dobesv/harnx/blob/94286fb493a10e398e089eea3d2ebe3e0d435fd5/2026-12-21-dobesv-webhook-support-for-harnx-pr-tools-pr-watching.md",
    ];

    fn link_urls(markdown: &str) -> Vec<String> {
        extract_markdown_links(markdown)
            .into_iter()
            .map(|link| link.url)
            .collect()
    }

    /// Buffer position `(x, y)` of the first painted occurrence of `needle`.
    fn text_position(rows: &[String], needle: &str) -> (u16, u16) {
        rows.iter()
            .enumerate()
            .find_map(|(y, row)| {
                let byte = row.find(needle)?;
                Some((row[..byte].chars().count() as u16, y as u16))
            })
            .unwrap_or_else(|| panic!("no row contains {needle:?}"))
    }

    fn bare_url_matches(text: &str) -> Vec<&str> {
        find_bare_urls(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    fn is_link_style(style: Style) -> bool {
        style.fg == Some(Color::Blue) && style.add_modifier.contains(Modifier::UNDERLINED)
    }

    /// Joins consecutive link-styled fragments across rendered rows, so a URL
    /// split over several rows comes back as one string. Prefix spans
    /// (markers, indentation) end a run only if they sit between fragments.
    fn link_runs(entry: &RenderedEntry) -> Vec<String> {
        let spans = entry
            .blocks
            .iter()
            .filter_map(|block| match block {
                MarkdownBlockData::Paragraph { lines, .. } => Some(lines),
                MarkdownBlockData::Table { .. } => None,
            })
            .flatten()
            .flat_map(|line| line.spans.iter());
        let mut runs = Vec::new();
        let mut current = String::new();
        for span in spans {
            if is_link_style(span.style) {
                current.push_str(span.content.as_ref());
            } else if !span.content.trim().is_empty() && !current.is_empty() {
                runs.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            runs.push(current);
        }
        runs
    }

    #[test]
    fn bare_url_detection_trims_sentence_punctuation() {
        assert_eq!(
            bare_url_matches("See https://example.com/a. Then http://x.test/b, ok"),
            vec!["https://example.com/a", "http://x.test/b"]
        );
        assert_eq!(
            bare_url_matches("Is it https://x.test/path?q=1? Yes!"),
            vec!["https://x.test/path?q=1"]
        );
        assert_eq!(
            bare_url_matches("(see https://en.wikipedia.org/wiki/Foo_(bar))."),
            vec!["https://en.wikipedia.org/wiki/Foo_(bar)"]
        );
        assert_eq!(
            bare_url_matches("[https://x.test/a] and 'https://x.test/b'"),
            vec!["https://x.test/a", "https://x.test/b"]
        );
        assert_eq!(
            bare_url_matches("local http://localhost:8080/x!"),
            vec!["http://localhost:8080/x"]
        );
        assert_eq!(
            bare_url_matches("HTTPS://Example.com/Path<b>"),
            vec!["HTTPS://Example.com/Path"]
        );
        assert_eq!(
            bare_url_matches("é https://ünïcode.test/päth end"),
            vec!["https://ünïcode.test/päth"]
        );
        assert!(bare_url_matches("xhttps://glued.test").is_empty());
        assert!(bare_url_matches("https:// and http://. and httpx://a.test").is_empty());
        assert!(bare_url_matches("ftp://files.test and www.example.com").is_empty());
    }

    #[test]
    fn bare_urls_render_as_links_and_are_extracted() {
        let md = "Visit https://example.com/docs. See [named](https://named.test) and https://example.com/docs again.";
        let rendered = render_markdown(md, Style::default(), 200, None);
        let url_span = find_span(&rendered, "https://example.com/docs");
        assert_eq!(url_span.content.as_ref(), "https://example.com/docs");
        assert!(is_link_style(url_span.style));
        let trailing = find_span(&rendered, ". See ");
        assert!(!is_link_style(trailing.style));

        assert_eq!(
            extract_markdown_links(md),
            vec![
                ExtractedLink {
                    text: "https://example.com/docs".to_string(),
                    url: "https://example.com/docs".to_string(),
                },
                ExtractedLink {
                    text: "named".to_string(),
                    url: "https://named.test".to_string(),
                },
            ]
        );
    }

    #[test]
    fn bare_urls_survive_entities_and_escapes_that_split_text_events() {
        let md = "see https://x.test/?a=1&amp;b=2 and https://x.test/a\\_b_c_ and https://x.test/[a]b ok";
        assert_eq!(
            extract_markdown_links(md)
                .into_iter()
                .map(|link| link.url)
                .collect::<Vec<_>>(),
            vec![
                "https://x.test/?a=1&b=2",
                "https://x.test/a_b_c",
                "https://x.test/[a]b",
            ]
        );
    }

    #[test]
    fn bare_urls_split_by_emphasis_extract_whole_from_source() {
        // pulldown-cmark turns `__init__`, `*b*`, `_x_` and `~a~` inside
        // these URLs into emphasis before the renderer sees the text.
        let urls = [
            "https://x.test/pkg/__init__.py",
            "https://x.test/a*b*c",
            "https://x.test/_x_/y",
            "https://x.test/~a~/b",
        ];
        let md = format!("see {} ok", urls.join(" and "));
        let (entry, rows) = paint_rows(&md, 200, None);
        assert_eq!(
            rows,
            vec![md
                .replace("__init__", "init")
                .replace("*b*", "b")
                .replace("_x_", "x")
                .replace("~a~", "a")]
        );
        assert_eq!(
            entry
                .links
                .iter()
                .map(|link| link.url.as_str())
                .collect::<Vec<_>>(),
            urls
        );
        let shown = [
            "https://x.test/pkg/init.py",
            "https://x.test/abc",
            "https://x.test/x/y",
            "https://x.test/a/b",
        ];
        assert_eq!(link_runs(&entry), shown);

        // Escapes and entities in any part are decoded, not read raw.
        assert_eq!(
            link_urls("go https://x.test/*a*\\_b now"),
            ["https://x.test/*a*_b"]
        );
        assert_eq!(
            link_urls("go https://x.test/a\\_b/__init__.py now"),
            ["https://x.test/a_b/__init__.py"]
        );
        assert_eq!(
            link_urls("https://x.test/?q=__init__&x=1 and https://x.test/__a&amp;b__c"),
            ["https://x.test/?q=__init__&x=1", "https://x.test/__a&b__c"]
        );
        assert_eq!(link_urls("https://x.test/*a*b>c"), ["https://x.test/*a*b"]);
    }

    #[test]
    fn split_url_trimming_keeps_closing_delimiters_and_stops_at_dropped_punctuation() {
        // Closing `__` of an emphasis opened inside the URL isn't trailing
        // punctuation; a `.` after it still is.
        assert_eq!(
            link_urls("see https://x.test/pkg/__init__ and https://x.test/pkg/__init__. ok"),
            ["https://x.test/pkg/__init__"]
        );

        // A dropped `.` before emphasis is a gap: the URL doesn't continue.
        let (entry, _) = paint_rows("See https://x.test.**Next** steps", 80, None);
        assert_eq!(
            link_urls("See https://x.test.**Next** steps"),
            ["https://x.test"]
        );
        assert_eq!(link_runs(&entry), ["https://x.test"]);
        assert!(!is_link_style(find_span(&entry, "Next").style));
        let (entry, _) = paint_rows("go https://x.test/a.*b* now", 80, None);
        assert_eq!(entry.links[0].url, "https://x.test/a");
        assert_eq!(link_runs(&entry), ["https://x.test/a"]);

        // Link styling covers only the URL, not punctuation after it.
        let (entry, _) = paint_rows("see https://x.test/pkg/__init__.py, ok", 80, None);
        assert_eq!(entry.links[0].url, "https://x.test/pkg/__init__.py");
        assert_eq!(link_runs(&entry), ["https://x.test/pkg/init.py"]);
        assert!(!is_link_style(find_span(&entry, ",").style));
    }

    #[test]
    fn trailing_closer_trimming_keeps_balanced_pairs() {
        assert_eq!(
            bare_url_matches("(see https://x.test/a_(b)))."),
            ["https://x.test/a_(b)"]
        );
        assert_eq!(
            bare_url_matches("[https://x.test/[a]]]"),
            ["https://x.test/[a]"]
        );
        assert_eq!(
            bare_url_matches("https://x.test/a((b)"),
            ["https://x.test/a((b)"]
        );
    }

    #[test]
    fn trailing_closer_trimming_handles_long_closer_runs() {
        // Rescanning per trimmed closer made this quadratic.
        let text = format!("https://x.test/a{}", ")".repeat(200_000));
        assert_eq!(bare_url_matches(&text), ["https://x.test/a"]);
    }

    /// Asserts the link target of `markdown`, its link-styled runs, and
    /// that `plain` is painted without the link style.
    fn assert_split_url(markdown: &str, target: &str, runs: &[&str], plain: &str) {
        assert_eq!(link_urls(markdown), [target]);
        let (entry, _) = paint_rows(markdown, 80, None);
        assert_eq!(link_runs(&entry), runs);
        assert!(!is_link_style(find_span(&entry, plain).style));
    }

    #[test]
    fn split_urls_stop_at_trimmed_continuations_and_keep_balanced_closers() {
        // The parser reads `__init__` as strong emphasis inside the URL; the
        // comma and the bold word after it aren't part of the link.
        assert_split_url(
            "https://x.test/pkg/__init__.py,**Next**",
            "https://x.test/pkg/__init__.py",
            &["https://x.test/pkg/init.py"],
            "Next",
        );
        // The closer arrives in a later text event than its opener.
        assert_split_url(
            "https://x.test/a(*b*) after",
            "https://x.test/a(*b*)",
            &["https://x.test/a(b)"],
            "after",
        );
        // The URL is still pending after its inner emphasis closes, so the
        // `?` is a continuation that trims to nothing and stays plain.
        assert_split_url(
            "https://x.test/a*b*? after",
            "https://x.test/a*b*",
            &["https://x.test/ab"],
            "?",
        );
        // Excess openers keep the closer; excess closers are trimmed.
        assert_split_url(
            "https://x.test/a((*b*) after",
            "https://x.test/a((*b*)",
            &["https://x.test/a((b)"],
            "after",
        );
        assert_split_url(
            "https://x.test/a[[*b*]] after",
            "https://x.test/a[[*b*]]",
            &["https://x.test/a[[b]]"],
            "after",
        );
        assert_split_url(
            "https://x.test/a[*b*]] after",
            "https://x.test/a[*b*]",
            &["https://x.test/a[b]"],
            "after",
        );
    }

    #[test]
    fn bare_urls_end_where_their_text_event_ends_unless_emphasis_continues_them() {
        assert_eq!(
            link_urls("**https://x.test/docs**中文"),
            ["https://x.test/docs"]
        );
        assert_eq!(link_urls("**https://x.test**'s"), ["https://x.test"]);
        assert_eq!(link_urls("**https://x.test**(note)"), ["https://x.test"]);
        assert_eq!(
            link_urls("https://x.test/a[b](https://y.test)"),
            ["https://x.test/a", "https://y.test"]
        );
        assert_eq!(
            link_urls("https://x.test/a\\\nnext line"),
            ["https://x.test/a"]
        );
        assert_eq!(link_urls("https://x.test/a`code`"), ["https://x.test/a"]);
        assert_eq!(link_urls("https://x.test/a *b*"), ["https://x.test/a"]);
        assert_eq!(link_urls("https://x.test/a*b c*"), ["https://x.test/a*b"]);

        // Text after the URL's emphasis isn't link-styled.
        let (entry, _) = paint_rows("**https://x.test/docs**中文", 80, None);
        assert_eq!(link_runs(&entry), ["https://x.test/docs"]);
        assert!(!is_link_style(find_span(&entry, "中文").style));

        // Compact table: the next cell neither extends nor shares the link.
        let md = "|h|i|\n|-|-|\n|https://x.test/a|bee|";
        let (entry, rows, buf) = paint_raw_rows(md, 40, None);
        assert_eq!(link_urls(md), ["https://x.test/a"]);
        let (x, y) = text_position(&rows, "bee");
        assert_eq!(buf[(x, y)].fg, Color::Reset);
        assert_eq!(entry.links.len(), 1);
    }

    #[test]
    fn bare_url_detection_stops_at_angle_brackets_and_control_chars() {
        assert_eq!(
            extract_markdown_links("wrapped &lt;https://example.com&gt; text")
                .into_iter()
                .map(|link| link.url)
                .collect::<Vec<_>>(),
            vec!["https://example.com"]
        );
        assert_eq!(
            bare_url_matches(
                "x>https://a.test/b>c http://[::1]:8080/x; https://a.test/d~ \"https://a.test/e\" https://a.test/f*: https://a.test/g\u{7}h"
            ),
            vec![
                "https://a.test/b",
                "http://[::1]:8080/x",
                "https://a.test/d",
                "https://a.test/e",
                "https://a.test/f",
                "https://a.test/g",
            ]
        );
    }

    #[test]
    fn narrow_table_column_url_keeps_link_style_and_target() {
        let url = "https://example.com/aaaa-bbbb/cccc?dd=1&ee=2";
        let md = format!("| Site | Note |\n| --- | --- |\n| {url} | short note |");
        let (entry, rows, buf) = paint_raw_rows(&md, 30, None);
        assert_eq!(entry.links.len(), 1);
        assert_eq!(entry.links[0].url, url);
        let cell = &buf[text_position(&rows, "https")];
        assert_eq!(cell.fg, Color::Blue);
        assert!(cell.modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn url_tokens_merge_when_urls_touch_and_balanced_brackets_stay() {
        let text = "x https://a.test/b>https://c.test/d y";
        assert_eq!(
            bare_url_matches(text),
            ["https://a.test/b", "https://c.test/d"]
        );
        let tokens: Vec<_> = url_token_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(tokens, ["https://a.test/b>https://c.test/d"]);
        assert_eq!(
            bare_url_matches("see https://x.test/[a]"),
            ["https://x.test/[a]"]
        );
    }

    #[test]
    fn uppercase_scheme_urls_are_extracted_and_openable() {
        let links = extract_markdown_links("see HTTPS://X.TEST/Path and Http://y.test");
        let urls: Vec<_> = links.iter().map(|link| link.url.as_str()).collect();
        assert_eq!(urls, vec!["HTTPS://X.TEST/Path", "Http://y.test"]);
        assert!(urls.iter().all(|url| is_web_url(url)));
        assert!(!is_web_url("cid:plan:x"));
        assert!(!is_web_url("ftp://x.test"));
        assert!(!is_web_url("http:/x"));
        assert!(!is_web_url("htt"));
    }

    #[test]
    fn table_cell_bare_urls_are_link_styled() {
        let url = "https://cell.test/abc";
        let md = format!("| Site | Note |\n| --- | --- |\n| {url} | ok |");
        let (entry, rows, buf) = paint_raw_rows(&md, 40, None);
        let (x, y) = text_position(&rows, url);
        for offset in 0..url.len() as u16 {
            let cell = &buf[(x + offset, y)];
            assert_eq!(cell.fg, Color::Blue, "column {offset}");
            assert!(
                cell.modifier.contains(Modifier::UNDERLINED),
                "column {offset}"
            );
        }
        assert_eq!(entry.links.len(), 1);
        assert_eq!(entry.links[0].url, url);
    }

    #[test]
    fn list_urls_directly_after_marker_wrap_from_marker_or_column_zero() {
        let fits = "https://ex.com/a-b";
        let long = "https://example.com/aaaa-bbbb/cccc?dd=1&ee=2";
        let md = format!("- {fits}\n- {long}\n\n10. {long}");
        let (entry, rows) = paint_rows(&md, 20, None);
        assert_eq!(
            rows,
            vec![
                "- https://ex.com/a-b",
                "- https://example.co",
                "m/aaaa-bbbb/cccc?dd=",
                "1&ee=2",
                "10. https://example.",
                "com/aaaa-bbbb/cccc?d",
                "d=1&ee=2",
            ]
        );
        assert_eq!(link_runs(&entry), vec![fits, long, long]);

        // The marker fills the row: it stays alone instead of forcing a
        // URL grapheme beside it.
        let (entry, rows) = paint_rows(&format!("10. {long}"), 4, None);
        assert_eq!(rows[..3], ["10.", "http", "s://"]);
        assert_eq!(link_runs(&entry), vec![long]);
    }

    #[test]
    fn bare_urls_inside_code_or_existing_links_are_not_relinked() {
        let md = "`https://code.test` [https://x.test/a](https://x.test/a) <https://auto.test> **https://bold.test**\n\n```\nhttps://block.test\n```\n\n| Site |\n| --- |\n| https://cell.test |";
        let rendered = render_markdown(md, Style::default(), 200, None);
        assert_eq!(
            rendered.links,
            vec![
                ExtractedLink {
                    text: "https://x.test/a".to_string(),
                    url: "https://x.test/a".to_string(),
                },
                ExtractedLink {
                    text: "https://auto.test".to_string(),
                    url: "https://auto.test".to_string(),
                },
                ExtractedLink {
                    text: "https://bold.test".to_string(),
                    url: "https://bold.test".to_string(),
                },
                ExtractedLink {
                    text: "https://cell.test".to_string(),
                    url: "https://cell.test".to_string(),
                },
            ]
        );
        let code = find_span(&rendered, "https://code.test");
        assert_eq!(code.style.fg, Some(Color::Cyan));
        let bold = find_span(&rendered, "https://bold.test");
        assert!(is_link_style(bold.style));
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn issue_3594_list_urls_are_extracted_and_never_contain_inserted_spaces() {
        let links = extract_markdown_links(ISSUE_3594_MARKDOWN);
        assert_eq!(
            links,
            ISSUE_3594_URLS
                .iter()
                .map(|url| ExtractedLink {
                    text: url.to_string(),
                    url: url.to_string(),
                })
                .collect::<Vec<_>>()
        );

        for width in [40, 60, 80, 120, 300] {
            let (entry, rows) = paint_rows(ISSUE_3594_MARKDOWN, width, None);
            assert_eq!(link_runs(&entry), ISSUE_3594_URLS, "width {width}");
            // Painted rows hold each URL contiguously too: dropping only the
            // list prefixes of a URL's first row and joining rows gives it back.
            let joined: String = rows.iter().map(|row| row.trim_start()).collect();
            for url in ISSUE_3594_URLS {
                assert!(joined.contains(url), "width {width}: {url} in {rows:#?}");
            }
        }
    }

    #[test]
    fn list_url_that_fits_moves_to_next_row_whole() {
        let url = "https://example.com/a-b/c?expand=1";
        let md = format!("- **Open the PR:** {url} now");
        let (entry, rows) = paint_rows(&md, 38, None);
        assert_eq!(
            rows,
            vec![
                "- Open the PR:".to_string(),
                format!("  {url}"),
                "  now".to_string()
            ]
        );
        assert_eq!(link_runs(&entry), vec![url]);

        // Soft-broken onto its own source line, as in the issue.
        let md = format!("- **Open the PR:**\n{url}");
        let (_, rows) = paint_rows(&md, 40, None);
        assert_eq!(rows, vec!["- Open the PR:".to_string(), format!("  {url}")]);
    }

    #[test]
    fn list_url_wider_than_content_column_hard_wraps_from_column_zero() {
        let url = "https://example.com/aaaa-bbbb/cccc?dd=1&ee=2";
        assert_eq!(url.len(), 44);
        let md = format!("- see {url}, then more text\n  - nested {url}");
        let (entry, rows) = paint_rows(&md, 20, None);
        assert_eq!(
            rows,
            vec![
                "- see",
                "  https://example.co",
                "m/aaaa-bbbb/cccc?dd=",
                "1&ee=2,",
                "  then more text",
                "  - nested",
                "    https://example.",
                "com/aaaa-bbbb/cccc?d",
                "d=1&ee=2",
            ]
        );
        assert_eq!(link_runs(&entry), vec![url, url]);

        // Continuation rows drop blockquote bars too; the URL's first row
        // keeps them, and the following text gets its prefix back.
        let (_, rows) = paint_rows(&format!("> - quoted {url} x"), 20, None);
        assert_eq!(
            rows,
            vec![
                "│ - quoted",
                "│   https://example.",
                "com/aaaa-bbbb/cccc?d",
                "d=1&ee=2",
                "│   x",
            ]
        );
    }

    #[test]
    fn top_level_paragraph_urls_wrap_whole_or_hard_break_without_indent() {
        let fits = "https://example.com/a-b?c=1";
        let long = "https://example.com/aaaa-bbbb/cccc?dd=1&ee=2";
        let md = format!("Open: {fits} and {long} end");
        let (entry, rows) = paint_rows(&md, 30, None);
        // Top-level lines are wrapped by ratatui's Paragraph, which only
        // breaks at whitespace and hard-breaks over-wide words at column 0.
        assert_eq!(
            rows,
            vec![
                "Open:",
                fits,
                "and",
                "https://example.com/aaaa-bbbb/",
                "cccc?dd=1&ee=2 end",
            ]
        );
        assert_eq!(link_runs(&entry), vec![fits, long]);
    }

    #[test]
    fn wrap_spans_keeps_url_tokens_whole_and_hard_breaks_long_ones() {
        let lines = wrap_spans(vec![Span::raw("go https://x.test/a-b?c=d now")], 22);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(texts, vec!["go", "https://x.test/a-b?c=d", "now"]);

        let lines = wrap_spans(vec![Span::raw("(https://x.test/abc-def).")], 10);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(texts, vec!["(https://x", ".test/abc-", "def)."]);

        // Ordinary hyphenated words still split at hyphens.
        let lines = wrap_spans(vec![Span::raw("well-known-word")], 11);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(texts, vec!["well-known-", "word"]);
    }
}
#[test]
fn test_wrap_panic_3() {
    let spans = vec![ratatui::text::Span::raw("💖   ")];
    let lines = wrap_spans(spans, 2);
    println!("{:?}", lines);
}
