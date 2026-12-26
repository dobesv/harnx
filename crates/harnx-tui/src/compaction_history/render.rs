use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use crate::markdown_render::{render_entries, EntryFocus, RenderedEntry};
use crate::types::{RenderEntryState, Tui};

impl Tui {
    pub(crate) fn render_archive_view(&mut self, frame: &mut Frame<'_>, size: Rect) {
        frame.render_widget(Clear, size);
        let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(size);
        // Captured before the mutable archive borrow below.
        let footer_notice = self.app.footer_notice_text().map(str::to_string);
        let browser = self.app.archive_browser.as_mut().expect("archive browser");
        let depth = browser.views.len();
        let view = browser.views.last_mut().expect("archive view");
        let entries = view
            .items
            .iter_mut()
            .enumerate()
            .map(|(index, item)| {
                let mut entry = Self::render_entry(
                    item,
                    self.app.show_sequence_numbers,
                    self.app.show_timestamps,
                    self.app.use_utc_timestamps,
                    chunks[0].width,
                    RenderEntryState::new(false, 0),
                    self.code_theme.as_ref(),
                );
                if view.focus == Some(index) {
                    entry.reverse_style();
                }
                entry
            })
            .collect::<Vec<_>>();
        render_archive_entries(view, frame, chunks[0], &entries);
        let earlier_hint = if view.focused_compaction().is_some() {
            "  ENTER/earlier history"
        } else {
            ""
        };
        // An active notice outranks the hint line for its short lifetime;
        // otherwise reading feedback is invisible in the archive view
        // (review B3).
        let footer = match footer_notice.as_deref() {
            Some(notice) => format!(
                " Earlier history before compaction {} (level {depth}, read-only)\n {notice}",
                view.before,
            ),
            None => format!(
                " Earlier history before compaction {} (level {depth}, read-only)\n ↑↓/browse{earlier_hint}  PgUp/PgDn/scroll  ESC/back",
                view.before,
            ),
        };
        frame.render_widget(Paragraph::new(footer), chunks[1]);
    }
}

fn render_archive_entries(
    view: &mut super::ArchiveView,
    frame: &mut Frame<'_>,
    area: Rect,
    entries: &[RenderedEntry],
) {
    let show = std::mem::take(&mut view.scroll_to_focus);
    let item = view.focus;
    let focus = EntryFocus { item, show };
    render_entries(frame, area, &mut view.scroll, entries, focus);
}
