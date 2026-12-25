//! Shared pieces used by both the T4.2 interaction modals and the T5.1
//! non-modal surface form (plan T5.1 Part B), so the per-concern modules stay
//! free of duplicated layout and attach logic.

use super::{a2ui, a2ui_render};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;
use std::ops::Range;

/// Rows one wheel event moves, as in the transcript.
const WHEEL_ROWS: u16 = 3;

/// Crate-visible form renderer for non-modal surfaces (plan T5.1): reuses the
/// T4.2 A2UI widgets instead of growing a second form renderer.
pub(crate) fn render_a2ui_form(
    form: &a2ui::A2UIFormState,
    width: u16,
) -> Vec<ratatui::text::Line<'static>> {
    a2ui_render::render_form_lines(form, width)
}

/// Shared attach for the per-concern session observers (T4.2 interactions and
/// T5.1 surfaces): both watch the same durable log stream.
pub(crate) async fn attach_event_stream(
    config: &harnx_runtime::config::GlobalConfig,
    target: &(String, String),
) -> anyhow::Result<harnx_runtime::nats_event_sink::SessionEventStream> {
    let snapshot = config.read().clone();
    let client = snapshot.nats_client(&target.1).await?;
    harnx_runtime::nats_event_sink::SessionEventStream::attach(
        async_nats::jetstream::new(client.clone()),
        client,
        &target.0,
    )
    .await
}

/// Shared note-area rendering for the A2UI modals (T4.2 interaction
/// confirmation and the T5.1 surface action form).
pub(crate) fn render_note_area(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    note: &mut ratatui_textarea::TextArea<'static>,
    focused: bool,
    title: &'static str,
) {
    let border_style = if focused {
        ratatui::style::Style::default().fg(ratatui::style::Color::Yellow)
    } else {
        ratatui::style::Style::default().fg(ratatui::style::Color::DarkGray)
    };
    note.set_block(
        ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::TOP)
            .title(title)
            .border_style(border_style),
    );
    note.set_cursor_line_style(ratatui::style::Style::default());
    note.set_wrap_mode(ratatui_textarea::WrapMode::Word);
    frame.render_widget(&*note, area);
}

/// How modal bodies wrap. `hyperlink::url_style` depends on it to find out what
/// a body shows.
pub(crate) const MODAL_WRAP: Wrap = Wrap { trim: false };

/// How far a modal body is scrolled, and what its last frame looked like.
#[derive(Clone, Debug, Default)]
pub(crate) struct ModalScroll {
    /// Body rows hidden above the top. Drawing limits it to the content.
    position: u16,
    /// Rows a page key moves.
    page: u16,
    /// The modal's area on the screen.
    area: Rect,
}

impl ModalScroll {
    pub(crate) fn page_up(&mut self) {
        self.position = self.position.saturating_sub(self.page.max(1));
    }

    pub(crate) fn page_down(&mut self) {
        self.position = self.position.saturating_add(self.page.max(1));
    }

    /// Scroll if the mouse, at this column and row, is over the modal. Returns
    /// whether it is.
    pub(crate) fn wheel(&mut self, mouse: (u16, u16), up: bool) -> bool {
        if !self.area.contains(mouse.into()) {
            return false;
        }
        let rows = self.page.clamp(1, WHEEL_ROWS);
        self.position = if up {
            self.position.saturating_sub(rows)
        } else {
            self.position.saturating_add(rows)
        };
        true
    }

    /// Limit the position to a body that shows `height` of `total` rows, and
    /// return the rows shown.
    fn fit(&mut self, height: u16, total: usize) -> Range<usize> {
        let max = total.saturating_sub(usize::from(height));
        self.position = self.position.min(u16::try_from(max).unwrap_or(u16::MAX));
        let start = usize::from(self.position);
        start..start + usize::from(height)
    }
}

/// The modal pieces [`render_modal`] lays out.
pub(crate) struct ModalParts<'a> {
    pub title: &'static str,
    pub body: Vec<Line<'static>>,
    pub link: Option<BodyLink<'a>>,
    pub footer: Text<'static>,
    pub note_height: u16,
}

/// The body line that shows `url`, a link only while all of it is on screen.
pub(crate) struct BodyLink<'a> {
    pub line: usize,
    pub url: &'a str,
}

/// Rows moved by a page key: as many as the body shows, or fewer if that could
/// skip every position that shows all of a link `link_rows` high.
fn page_rows(height: u16, link_rows: usize) -> u16 {
    match u16::try_from(link_rows) {
        Ok(rows) if (1..=height).contains(&rows) => height - rows + 1,
        _ => height,
    }
}

/// Rows that `line` takes up in a modal body `width` columns wide.
fn line_height(line: &Line<'_>, width: u16) -> usize {
    // Borrows the text: a tool's message can be long, and this runs every frame.
    let spans = line.spans.iter().map(|span| Span::raw(&*span.content));
    Paragraph::new(Line::from_iter(spans))
        .wrap(MODAL_WRAP)
        .line_count(width.max(1))
}

/// Shared modal layout (T4.2 interactions, T5.1 surfaces): draw the border, the
/// scrolled body and the footer, and return the note area between those.
pub(crate) fn render_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    mut parts: ModalParts<'_>,
    scroll: &mut ModalScroll,
) -> Rect {
    let block = Block::bordered()
        .title(parts.title)
        .border_style(Style::default().fg(Color::Yellow));
    let inner = block.inner(area);
    let footer = Paragraph::new(parts.footer)
        .wrap(MODAL_WRAP)
        .style(Style::default().fg(Color::Yellow));
    let footer_height = footer.line_count(inner.width.max(1));
    let [body_area, note_area, footer_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(parts.note_height),
        Constraint::Length(u16::try_from(footer_height).unwrap_or(u16::MAX)),
    ])
    .areas(inner);

    // Lines wrap independently, so their heights add up.
    let heights: Vec<usize> = parts
        .body
        .iter()
        .map(|line| line_height(line, body_area.width))
        .collect();
    let total = heights.iter().sum();
    let shown = scroll.fit(body_area.height, total);
    scroll.area = area;
    scroll.page = body_area.height;
    if let Some(BodyLink { line, url }) = parts.link {
        let start = heights[..line].iter().sum();
        let end = start + heights[line];
        scroll.page = page_rows(body_area.height, heights[line]);
        if shown.start <= start && end <= shown.end {
            parts.body[line].style = crate::hyperlink::url_style(url, body_area.width);
        }
    }

    frame.render_widget(Clear, area);
    frame.render_widget(more_titles(block, &shown, total), area);
    let body = Paragraph::new(parts.body).wrap(MODAL_WRAP);
    frame.render_widget(body.scroll((scroll.position, 0)), body_area);
    frame.render_widget(footer, footer_area);
    note_area
}

/// Say on the border that more than the rows or items in `shown` exist.
pub(crate) fn more_titles<'a>(
    mut block: Block<'a>,
    shown: &Range<usize>,
    count: usize,
) -> Block<'a> {
    if shown.start > 0 {
        block = block.title_top(Line::from(" ↑ more ").right_aligned());
    }
    if shown.end < count {
        block = block.title_bottom(Line::from(" ↓ more ").right_aligned());
    }
    block
}
