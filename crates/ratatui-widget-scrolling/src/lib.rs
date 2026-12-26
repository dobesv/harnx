//! Scroll-state helper shared by the TUI transcript and detail views.
//!
//! Testing note: `cargo nextest run -p ratatui_widget_scrolling` alone fails
//! at link time with `undefined symbol: _critical_section_1_0_acquire`: this
//! crate depends on `ratatui-core` with `default-features = false`, and the
//! `critical-section` backend is only feature-unified when built together
//! with `harnx-tui` (via the `ratatui` crate's std features). Run both
//! packages together: `cargo nextest run -p harnx-tui -p ratatui_widget_scrolling`.

use std::collections::HashMap;
use std::iter::zip;
use std::ops::Range;

use ratatui_core::buffer::{Buffer, Cell, CellWidth};
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::widgets::Widget;

pub type ElementHeight = usize;
pub type IndexInHeightLog = usize;
pub type PartialTopItem = Option<(IndexInHeightLog, Rect)>;
pub type FullItems = Option<(std::ops::Range<IndexInHeightLog>, Rect)>;
/// `(item_index, screen_area, lines_above_viewport)`
///
/// `lines_above_viewport` is the number of lines of this item that are
/// scrolled above the top of the viewport.  The renderer must skip that
/// many lines before copying content into the frame.
/// `(item_index, screen_area, lines_above_viewport)`
///
/// `lines_above_viewport` is the number of lines of this item that have been
/// scrolled past the *top* edge of the viewport (not the bottom).  The
/// renderer must skip exactly that many lines from the start of the item
/// buffer before copying content into the frame.
///
/// For a tall item that is anchored at the bottom of the viewport (the most
/// recent transcript entry), this is `max(0, item_height - scroll_offset -
/// viewport_height)` — the portion of the item that overflows above the
/// visible area.  When the item does not overflow above the viewport
/// (i.e. it fits between the bottom of the viewport and somewhere inside it),
/// this is `0`.
pub type PartialBottomItem = Option<(IndexInHeightLog, Rect, usize)>;

/// Geometry for rendering scrollable items and optional scrollbar chrome separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollAreas {
    pub content: Rect,
    pub scrollbar: Option<Rect>,
}

pub struct ScrollState {
    pub last_max_position: usize,
    pub position: usize,
    pub follow: bool,
    render_height_cache: HashMap<u16, Vec<usize>>,
    /// Width and height that [`ScrollState::lay_out`] last ran for.
    laid_out: Option<(u16, u16)>,
}

impl Default for ScrollState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollState {
    pub fn new() -> Self {
        Self {
            last_max_position: 0,
            position: 0,
            follow: true,
            render_height_cache: HashMap::new(),
            laid_out: None,
        }
    }

    pub const fn scroll_down(&mut self) -> bool {
        let value_change = self.position < self.last_max_position;
        if value_change {
            self.position = self.position.saturating_add(1);
        }
        // When scrolled all the way to the bottom, auto follow the feed ("sticky behavior")
        self.follow = self.position == self.last_max_position;

        value_change
    }

    pub const fn scroll_up(&mut self) -> bool {
        self.follow = false;

        // Can't scroll up when already on top
        let value_change = self.position > 0;
        self.position = self.position.saturating_sub(1);

        value_change
    }

    /// Jump to the top of the scrollable content.
    /// Sets `position` to 0 and disables follow mode.
    /// Returns whether `position` actually changed.
    pub const fn scroll_to_top(&mut self) -> bool {
        self.follow = false;
        let changed = self.position != 0;
        self.position = 0;
        changed
    }

    /// Jump to the bottom of the scrollable content.
    /// Sets `position` to `last_max_position` and enables follow mode.
    /// Returns whether `position` actually changed.
    pub const fn scroll_to_bottom(&mut self) -> bool {
        self.follow = true;
        let changed = self.position != self.last_max_position;
        self.position = self.last_max_position;
        changed
    }

    /// Returns the cached element heights recorded for `width`, if any.
    pub fn cached_heights_for_width(&self, width: u16) -> Option<&[usize]> {
        self.render_height_cache.get(&width).map(Vec::as_slice)
    }

    /// Sets the height of every element before they are drawn in `area`.
    /// Rendering alone learns only the heights of elements it draws and takes
    /// the others for one line, which puts the position wrong after a resize or
    /// before the first draw.
    ///
    /// Keeps the position within the content, which may have shrunk. A position
    /// past the end would make the next scrolls up show nothing.
    ///
    /// Scrolls to `focus` if `show` is set, or if resizing the area moved it
    /// from the screen. A focus the user scrolled away from stays where it is,
    /// also when they went to the end: the view then keeps following it. An area
    /// without lines can't show the focus, so resizing to it moves nothing.
    pub fn lay_out(&mut self, area: Rect, heights: Vec<usize>, focus: Option<usize>, show: bool) {
        let was_visible = focus.is_some_and(|item| self.is_visible(item));
        let size = (area.width, area.height);
        let resized = self.laid_out.replace(size) != Some(size) && area.height > 0;
        let max = heights
            .iter()
            .sum::<usize>()
            .saturating_sub(usize::from(area.height));
        self.render_height_cache.insert(area.width, heights);
        self.position = if self.follow {
            max
        } else {
            self.position.min(max)
        };
        if let Some(item) = focus
            && (show || (resized && !self.follow && was_visible && !self.is_visible(item)))
        {
            self.scroll_to_item(item);
        }
    }

    /// Scrolls as [`ScrollState::scroll_position_to_show_item`] says for the last
    /// layout, and stops following the end.
    pub fn scroll_to_item(&mut self, item: usize) {
        let Some((width, height)) = self.laid_out else {
            return;
        };
        let count = self.cached_heights_for_width(width).map_or(0, <[_]>::len);
        self.position = self.scroll_position_to_show_item(item, width, height.into(), count);
        self.follow = false;
    }

    /// Whether all lines of `item` were on screen in the last layout.
    pub fn is_fully_visible(&self, item: usize) -> bool {
        self.lines(item)
            .is_some_and(|(lines, screen)| screen.start <= lines.start && lines.end <= screen.end)
    }

    fn is_visible(&self, item: usize) -> bool {
        self.lines(item)
            .is_some_and(|(lines, screen)| lines.start < screen.end && screen.start < lines.end)
    }

    /// The lines that `item` takes up and those on screen, both counted from the
    /// start of the content. `None` if the screen has no lines.
    fn lines(&self, item: usize) -> Option<(Range<usize>, Range<usize>)> {
        let (width, height) = self.laid_out.filter(|(_, height)| *height > 0)?;
        let heights = self.cached_heights_for_width(width)?;
        let start = heights.iter().take(item).sum();
        let screen = self.position..self.position + usize::from(height);
        Some((start..start + heights.get(item)?, screen))
    }

    fn get_height_log_from_cache_for_width(
        &mut self,
        width: u16,
        num_elements: usize,
    ) -> &Vec<usize> {
        let list = self.render_height_cache.entry(width).or_default();
        // Resize the cached height log to the current element count: pad new
        // entries with a default height of 1, and drop stale trailing entries
        // when the element count shrinks (e.g. when compaction replaces many
        // transcript items with a single summary, or blanks the transcript).
        // Computing the growth count as `num_elements - list.len()` underflowed
        // once the list became shorter than the cache — a panic in debug, and in
        // release a wraparound that pushed ~usize::MAX entries (runaway
        // allocation / out-of-memory).
        list.resize(num_elements, 1);
        list
    }

    /// Computes the `position` needed to scroll such that `item_index` is visible.
    /// Uses the height cache for `viewport_width`. If cache is empty or incomplete
    /// for this width, it returns a best-effort position.
    pub fn scroll_position_to_show_item(
        &mut self,
        item_index: usize,
        viewport_width: u16,
        viewport_height: usize,
        num_elements: usize,
    ) -> usize {
        let height_log = self.get_height_log_from_cache_for_width(viewport_width, num_elements);

        let top_offset: usize = height_log.iter().take(item_index).sum();
        let item_height = height_log.get(item_index).copied().unwrap_or(1);

        let max_scroll_offset = height_log
            .iter()
            .sum::<usize>()
            .saturating_sub(viewport_height);
        if max_scroll_offset == 0 {
            return 0; // Everything fits
        }

        // `position` in this widget = distance from top (0 = top, max_scroll_offset = bottom/follow).
        // The render loop converts: scroll_offset = max_scroll_offset - position.
        // So position = desired_scroll_offset (lines of content above the viewport top).
        //
        // We want the item centred, or top-aligned if it is taller than the viewport.
        if item_height >= viewport_height {
            top_offset // align top of item with top of viewport
        } else {
            top_offset.saturating_sub((viewport_height - item_height) / 2) // centre
        }
        .min(max_scroll_offset)
    }

    fn render_scrollbar(
        frame: &mut Frame,
        areas: ScrollAreas,
        scroll_position: usize,
        max_scroll_offset: usize,
    ) {
        use ratatui_widgets::scrollbar::{Scrollbar, ScrollbarState};

        let Some(scrollbar_area) = areas.scrollbar else {
            return;
        };
        if scrollbar_area.is_empty() || max_scroll_offset == 0 {
            return;
        }
        let scrollbar = Scrollbar::default()
            .begin_symbol(Some("↑"))
            .end_symbol(Some("↓"));
        let mut scrollbar_state =
            ScrollbarState::new(max_scroll_offset).position(max_scroll_offset - scroll_position);
        let column = scrollbar_area.right().saturating_sub(1);
        let buffer = &*frame.buffer_mut();
        let content: Vec<_> = scrollbar_area
            .rows()
            .filter(|row| takes_cell(buffer, areas.content, column, row.y))
            .map(|row| (row.y, buffer[(column, row.y)].clone()))
            .collect();
        frame.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
        for (row, cell) in content {
            frame.buffer_mut()[(column, row)] = cell;
        }
    }

    fn scroll_offsets(
        &mut self,
        height_log: &[ElementHeight],
        viewport_height: usize,
    ) -> (usize, usize) {
        let total_height: usize = height_log.iter().sum();
        let max_scroll_offset = total_height.saturating_sub(viewport_height);
        if self.follow {
            self.position = max_scroll_offset;
        }
        let scroll_offset = max_scroll_offset.saturating_sub(self.position);
        (max_scroll_offset, scroll_offset)
    }

    /// Renders the currently visible elements according to the scroll position.
    /// The `render_element` closure receives a reference to an element and has to
    /// return the expected height of the rendered element and a widget that renders it.
    /// Elements can be taller than the screen, up to 65,535 lines (`u16::MAX`).
    /// The closure might get called zero or more times.
    pub fn render<'a, Element, ElementWidget, F>(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        elements: &'a [Element],
        render_element: F,
    ) where
        ElementWidget: Widget,
        F: Fn(&'a Element) -> (ElementHeight, ElementWidget),
    {
        use ratatui_core::layout::Margin;

        self.render_in_areas(
            frame,
            ScrollAreas {
                content: area,
                scrollbar: Some(area.outer(Margin {
                    vertical: 0,
                    horizontal: 1,
                })),
            },
            elements,
            render_element,
        );
    }

    /// Renders visible elements into `areas.content` and paints overflow scrollbar
    /// chrome into `areas.scrollbar` (or suppresses it when `None`).
    ///
    /// The content may include the scrollbar's column. The scrollbar then leaves
    /// out the rows where an element took that column.
    // qual:allow(iosp) — retry loop converges cached element heights across try_render_scroll_state passes
    pub fn render_in_areas<'a, Element, ElementWidget, F>(
        &mut self,
        frame: &mut Frame,
        areas: ScrollAreas,
        elements: &'a [Element],
        render_element: F,
    ) where
        ElementWidget: Widget,
        F: Fn(&'a Element) -> (ElementHeight, ElementWidget),
    {
        const MAX_RENDER_ATTEMPTS: usize = 10;

        let area = areas.content;
        let viewport_height = area.height as usize;
        let viewport_width = area.width;
        let mut height_log = self
            .get_height_log_from_cache_for_width(viewport_width, elements.len())
            .clone();

        // Retry when the cached height log diverges from actual rendered heights.
        for _ in 0..MAX_RENDER_ATTEMPTS {
            let (max_scroll_offset, scroll_offset) =
                self.scroll_offsets(&height_log, viewport_height);
            let result = try_render_scroll_state(
                frame,
                area,
                scroll_offset,
                &mut height_log,
                elements,
                &render_element,
            );
            if result.is_ok() {
                self.render_height_cache.insert(viewport_width, height_log);
                self.last_max_position = max_scroll_offset;
                Self::render_scrollbar(frame, areas, scroll_offset, max_scroll_offset);
                break;
            }
        }
    }
}

/// Whether an element drawn in `content` takes the cell at `column` and `row`: it
/// changed the cell, if only the style of a space, or a wide character to the
/// left of it extends into it. Ratatui leaves the second cell of those empty.
fn takes_cell(buffer: &Buffer, content: Rect, column: u16, row: u16) -> bool {
    let covers = |x: u16| {
        buffer
            .cell((x, row))
            .is_some_and(|cell| x + cell.symbol().cell_width() > column)
    };
    content.contains((column, row).into())
        && (buffer[(column, row)] != Cell::EMPTY || (content.x..column).any(covers))
}

/// This functions tries to render the elements that are visible with the given scroll position.
///
/// To figure out, how many elements to scroll (partially) past, it looks up the elements
/// height (in lines) in the provided `height_log`.
/// Once it starts rendering, it compares the actual height of the rendering result with the height
/// from the log. If they differ, the incorrect height inside the log gets corrected / replaced.
/// Only if the height of all rendered elements matches the heights in the log will this function
/// return `Ok(())`, otherwise it returns `Err(())`.
///
/// Because this functions updates the height log (if necessary) on every call, you can call it
/// repeatedly with the same height log and eventually you will get a `Ok(())` result.
///
/// This design allows to have caching for the height log, that does not need to be updated directly
/// but can get out of sync over time, as the rendering will update the cache on-the-fly with this
/// function. The caching is a performance optimisation: To calculate which element(s) to show,
/// given a scroll position, you need the height of every element in the list. Because the height of
/// a element depends on the width of the viewable area (e.g. line wrapping), the height can often
/// only be known after a full rendering. This means that you will have to render *every* element
/// in the list at least once, to figure out which element to show.
/// The `height_log` caches the height after rendering and can then be used for the next rendering.
#[allow(clippy::result_unit_err)]
pub fn try_render_scroll_state<'a, Element, ElementWidget, F>(
    frame: &mut Frame,
    draw_area: Rect,
    scroll_positon: usize,
    height_log: &mut [ElementHeight],
    elements: &'a [Element],
    render_element: F,
) -> Result<(), ()>
where
    ElementWidget: Widget,
    F: Fn(&'a Element) -> (ElementHeight, ElementWidget),
{
    fn copy_partial_top_widget_to_frame(
        frame: &mut Frame,
        area: Rect,
        buffer: Buffer,
        widget_height: usize,
    ) {
        // Only take what can be shown on screen
        let visible_content = buffer
            .content
            .into_iter()
            // Skip all content that is outside the visible area
            // (.skip() is cell-wise, so we multiply with the width to get from number of lines to cells)
            .skip(area.width as usize * (widget_height - area.height as usize))
            .take(area.area() as usize);
        for (i, cell) in visible_content.enumerate() {
            let x = i as u16 % area.width;
            let y = i as u16 / area.width;
            frame.buffer_mut()[(area.x + x, area.y + y)] = cell;
        }
    }

    fn copy_partial_bottom_widget_to_frame(
        frame: &mut Frame,
        area: Rect,
        buffer: Buffer,
        lines_above: usize,
    ) {
        // Skip the lines of this item that are scrolled above the viewport,
        // then take only as many lines as fit in the visible area.
        // This is analogous to copy_partial_top_widget_to_frame which also
        // skips a leading portion before copying.
        let visible_content = buffer
            .content
            .into_iter()
            .skip(area.width as usize * lines_above)
            .take(area.area() as usize);
        for (i, cell) in visible_content.enumerate() {
            let x = i as u16 % area.width;
            let y = i as u16 / area.width;
            frame.buffer_mut()[(area.x + x, area.y + y)] = cell;
        }
    }

    let mut update_needed = false;
    let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
        get_areas_to_render_from_scroll_position(draw_area, scroll_positon, height_log);

    if let (Some((_, area)), Some(element), Some(cached_height)) = (
        partial_draw_top,
        partial_draw_top.and_then(|(i, _)| elements.get(i)),
        partial_draw_top.and_then(|(i, _)| height_log.get_mut(i)),
    ) {
        let (widget_height, widget) = render_element(element);

        if widget_height == *cached_height {
            let buffer_area = Rect::new(
                0,
                0,
                area.width,
                widget_height.try_into().unwrap_or(u16::MAX),
            );
            let mut buffer = Buffer::empty(buffer_area);

            widget.render(buffer.area, &mut buffer);
            copy_partial_top_widget_to_frame(frame, area, buffer, widget_height);
        } else {
            *cached_height = widget_height;
            update_needed = true;
        }
    }

    if let (Some((_, area, lines_above)), Some(element), Some(cached_height)) = (
        partial_draw_bottom,
        partial_draw_bottom.and_then(|(i, _, _)| elements.get(i)),
        partial_draw_bottom.and_then(|(i, _, _)| height_log.get_mut(i)),
    ) {
        let (widget_height, widget) = render_element(element);

        if widget_height == *cached_height {
            let buffer_area = Rect::new(
                0,
                0,
                area.width,
                widget_height.try_into().unwrap_or(u16::MAX),
            );
            let mut buffer = Buffer::empty(buffer_area);

            widget.render(buffer.area, &mut buffer);
            copy_partial_bottom_widget_to_frame(frame, area, buffer, lines_above);
        } else {
            *cached_height = widget_height;
            update_needed = true;
        }
    }

    if let Some((range, area)) = full_draw_middle {
        use ratatui_core::layout::{Constraint, Layout};
        let mut widget_blocks = vec![];
        let mut constrains = vec![];
        for index in range {
            if let (Some(element), Some(cached_height)) =
                (elements.get(index), height_log.get_mut(index))
            {
                let (height, widget) = render_element(element);

                if height != *cached_height {
                    *cached_height = height;
                    update_needed = true;
                }

                if !update_needed {
                    widget_blocks.push(widget);
                    constrains.push(Constraint::Length(height.try_into().unwrap_or(u16::MAX)));
                }
            }
        }

        if !update_needed && !constrains.is_empty() {
            let areas: Vec<Rect> = Layout::vertical(constrains).split(area).to_vec();
            for (a, widget) in zip(areas, widget_blocks) {
                widget.render(a, frame.buffer_mut());
            }
        }
    }

    if update_needed { Err(()) } else { Ok(()) }
}

/// Scrolling for arbitrary sized items.
///
/// Given an array of your items height (`height_log`), a scroll offset (`scroll_offset`) and
/// the area (`area`) where the items will (later) be rendered into, returns which items will
/// be shown and where they need to be rendered.  
pub fn get_areas_to_render_from_scroll_position(
    area: Rect,
    mut scroll_offset: usize,
    height_log: &[ElementHeight],
) -> (PartialTopItem, FullItems, PartialBottomItem) {
    // These are going to be our return values
    let mut area_for_partial_draw_top = None;
    let mut area_for_fully_drawn = None;
    let mut area_for_partial_draw_bottom = None;

    // The entire viewspace
    let viewable_space = usize::from(area.height);
    // Our iterator index, we iterate backwards
    let mut current_index = height_log.len();

    // If we need to compute the area of a partially drawn Item on the top
    let mut has_partial_item_top: Option<IndexInHeightLog> = None;
    // .. and/or on the bottom
    let mut has_partial_item_bottom: Option<IndexInHeightLog> = None;

    let mut middle_space_available = viewable_space;
    let mut middle_space_used = 0;

    // Scroll backwards through the items until:
    // there are no items left
    // or we have no scroll offset left
    // or we still have scroll offset left but its too little for the next item
    while scroll_offset > 0 && current_index > 0 {
        current_index -= 1;
        let current_item_height = height_log[current_index];
        // Do we have enough scroll_offset left to scroll past the current item?
        if current_item_height > scroll_offset {
            // No, we don't.
            // So the current item will be drawn at the bottom
            // (At the bottom because it is the most recent item)
            has_partial_item_bottom = Some(current_index);
            break;
        }
        // Yes we can completly scroll past this item
        scroll_offset -= current_item_height;
    }

    // At which item do we need to stop drawing?
    // When we have a partial item at the bottom, that item is also the stop item.
    // If we don't have a partial item at the bottom,
    // the stop item is the lastest item, it's just outside our viewable space.
    // e.g. if we have a scroll_offset of 0 (no scrolling going on), the stop item
    // will be `current_index`'s initial value of height_log.len().
    let stop_item_full_drawn = current_index;

    if let Some(index) = has_partial_item_bottom {
        // Calculate the amount of space of the partial item that is still
        // inside the viewable area.
        let remaining_item_bottom_height_after_scrolling = height_log[index] - scroll_offset;
        let partial_item_bottom_height =
            // There is one edge case, where the item is so big, it overflows the
            // viewable area. In that case, there is no space left for anything else,
            // and the item is limited to the viewable space.
            if remaining_item_bottom_height_after_scrolling > viewable_space {
                middle_space_available = 0;
                viewable_space
            } else {
                // Calculate how much space remains for other items
                middle_space_available -= remaining_item_bottom_height_after_scrolling;
                remaining_item_bottom_height_after_scrolling
            };

        // Lines of this item that are above the *top* of the viewport — the
        // portion that overflows upward beyond what the viewport can show.
        // Equals `(height - scroll_offset) - viewport_height` when the item
        // overflows the top of the viewport, otherwise `0`.
        //
        // The renderer skips this many lines from the start of the item's
        // buffer before copying.  Passing `scroll_offset` here (which counts
        // lines below the viewport, not above) makes the visible window
        // through a tall item slide in the wrong direction as the user
        // scrolls — the bug fixed here.
        let lines_above_viewport =
            remaining_item_bottom_height_after_scrolling.saturating_sub(viewable_space);

        area_for_partial_draw_bottom = Some((
            index,
            Rect {
                // We add the remaining space as we start drawing from the bottom up
                y: area.y
                    + middle_space_available
                        .try_into()
                        .unwrap_or(u16::MAX - area.y),
                height: partial_item_bottom_height.try_into().unwrap_or(u16::MAX),
                ..area
            },
            lines_above_viewport,
        ));
    }

    // Calculate how many items fit inside the remaining available space in the middle.
    // (in the middle between Option<partially top> and Option<partially bottom>)
    // We do that until:
    // There are not items left
    // or there is no space left to fit the next item
    while current_index > 0 && middle_space_available > 0 {
        current_index -= 1;
        let current_item_height = height_log[current_index];
        // Does the item fit into the remaining space?
        if current_item_height > middle_space_available {
            // No it does not.
            // This means we need to have a partially drawn item at the top
            has_partial_item_top = Some(current_index);

            // This is going to be the start item for the fully drawn items.
            // Since the current item is already only partially drawn, we offset by 1.
            current_index += 1;
            break;
        }
        middle_space_available -= current_item_height;

        // Track how much space we covered with fully drawn items.
        middle_space_used += current_item_height;
    }

    // Just a rename for clarity. This tells us where with which item we should start
    // drawing the fully drawn items.
    let start_item_full_draw = current_index;

    // How much space is covered by the top item that is only partially drawn (if any)?
    let remaining_space_top = if let Some(index) = has_partial_item_top {
        let remaining_space_top = middle_space_available.try_into().unwrap_or(u16::MAX);
        area_for_partial_draw_top = Some((
            index,
            Rect {
                height: remaining_space_top,
                ..area
            },
        ));
        remaining_space_top
    } else {
        // If we don't have a partial top item, it covers no space at all
        0
    };

    // Only draw full items...if we actually managed to fit any.
    if middle_space_used > 0 {
        area_for_fully_drawn = Some((
            start_item_full_draw..stop_item_full_drawn,
            Rect {
                // Offset to not overlap with the partially drawn top item (if any)
                y: area.y + remaining_space_top,
                height: middle_space_used.try_into().unwrap_or(u16::MAX),
                ..area
            },
        ));
    }

    (
        area_for_partial_draw_top,
        area_for_fully_drawn,
        area_for_partial_draw_bottom,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_core::style::{Modifier, Style};
    use ratatui_core::text::{Line, Text};

    #[test]
    fn single_item_no_fit_no_scroll() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [14];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_some());
        let (index, area) = partial_draw_top.unwrap();
        assert_eq!(index, 0);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 10,
                width: 5,
            }
        );
        assert!(full_draw_middle.is_none());
        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn single_item_no_fit_with_partial_scroll() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 2;
        let height_log = [14];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());
        assert!(full_draw_middle.is_none());
        assert!(partial_draw_bottom.is_some());
        let (index, area, _lines_above) = partial_draw_bottom.unwrap();
        assert_eq!(index, 0);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 10,
                width: 5,
            }
        );
    }

    #[test]
    fn single_item_no_fit_full_scroll() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 4;
        let height_log = [14];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());
        assert!(full_draw_middle.is_none());
        assert!(partial_draw_bottom.is_some());
        let (index, area, _lines_above) = partial_draw_bottom.unwrap();
        assert_eq!(index, 0);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 10,
                width: 5,
            }
        );
    }

    #[test]
    fn single_item_fits_with_remaining_space() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [4];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 0..1);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 4,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn single_item_fits_perfect() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [10];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 0..1);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 10,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn two_item_fits_with_remaining_space() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [4, 5];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 0..2);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 4 + 5,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn two_item_fits_perfect() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [4, 6];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 0..2);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 4 + 6,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn three_item_no_fit() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 0;
        let height_log = [4, 5, 3];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_some());
        let (index, area) = partial_draw_top.unwrap();
        assert_eq!(index, 0);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 2,
                width: 5,
            }
        );

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 1..3);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 2,
                height: 5 + 3,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn three_item_no_fit_scrolled() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 1;
        let height_log = [4, 5, 3];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_some());
        let (index, area) = partial_draw_top.unwrap();
        assert_eq!(index, 0);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 3,
                width: 5,
            }
        );

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 1..2);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 3,
                height: 5,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_some());
        let (index, area, _lines_above) = partial_draw_bottom.unwrap();
        assert_eq!(index, 2);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 8,
                height: 2,
                width: 5,
            }
        );
    }

    #[test]
    fn two_item_perfect_fit_scrolled() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 3;
        let height_log = [4, 6, 3];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 0..2);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 4 + 6,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn three_item_perfect_fit_scrolled() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 30;
        // ....................|.......|..<< 30...
        let height_log = [4, 6, 3, 6, 1, 20, 9, 1];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_none());

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 2..5);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 3 + 6 + 1,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_none());
    }

    #[test]
    fn three_item_no_fit_scrolled_far() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let scroll_offset = 33;
        // ..................|.....|.....<< 33...
        let height_log = [4, 6, 3, 6, 1, 20, 9, 1];

        let (partial_draw_top, full_draw_middle, partial_draw_bottom) =
            get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);

        assert!(partial_draw_top.is_some());
        let (index, area) = partial_draw_top.unwrap();
        assert_eq!(index, 1);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                height: 3,
                width: 5,
            }
        );

        let (range, area) = full_draw_middle.unwrap();
        assert_eq!(range, 2..3);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 3,
                height: 3,
                width: 5,
            }
        );

        assert!(partial_draw_bottom.is_some());
        let (index, area, _lines_above) = partial_draw_bottom.unwrap();
        assert_eq!(index, 3);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 6,
                height: 4,
                width: 5,
            }
        );
    }

    /// `lines_above_viewport` (the third tuple field of `PartialBottomItem`)
    /// must equal the number of item lines scrolled past the *top* of the
    /// viewport, not the number scrolled past the bottom.  These two values
    /// only coincide at one specific scroll position; everywhere else,
    /// passing the wrong one makes the visible window through a tall item
    /// slide in the wrong direction.
    ///
    /// For a single item with H = 20 in a viewport with V = 10:
    ///
    /// | scroll_offset (S) | expected lines_above = max(0, H - S - V) |
    /// |-------------------|------------------------------------------|
    /// |                 1 |                                        9 |
    /// |                 5 |                                        5 |
    /// |                10 |                                        0 |
    /// |                15 |                                        0 (item no longer overflows top) |
    #[test]
    fn partial_bottom_lines_above_is_overflow_above_not_offset_below() {
        let area = Rect {
            x: 0,
            y: 0,
            height: 10,
            width: 5,
        };
        let height_log = [20];

        for (scroll_offset, expected_lines_above) in [(1, 9), (5, 5), (10, 0), (15, 0)] {
            let (_, _, partial_bottom) =
                get_areas_to_render_from_scroll_position(area, scroll_offset, &height_log);
            let (_, _, lines_above) = partial_bottom.unwrap_or_else(|| {
                panic!("expected partial_bottom for scroll_offset={scroll_offset}")
            });
            assert_eq!(
                lines_above, expected_lines_above,
                "scroll_offset={scroll_offset}: lines_above must be max(0, H-S-V), not S"
            );
        }
    }

    // ========================================
    // Tests for scroll_position_to_show_item
    // ========================================

    /// Helper to create a ScrollState with a pre-populated height cache.
    fn scroll_state_with_heights(width: u16, heights: Vec<usize>) -> ScrollState {
        let mut state = ScrollState::new();
        state.render_height_cache.insert(width, heights);
        state
    }

    /// Test 1: Everything fits in viewport — returns 0
    #[test]
    fn scroll_position_to_show_item_everything_fits() {
        let mut state = scroll_state_with_heights(80, vec![2, 3, 2]); // total = 7
        let viewport_height = 10;

        // Request any item — should return 0 since all fit
        let pos = state.scroll_position_to_show_item(1, 80, viewport_height, 3);
        assert_eq!(pos, 0, "all items fit, position should be 0");
    }

    /// Test 2: Item at top (first item) with content taller than viewport — returns 0
    #[test]
    fn scroll_position_to_show_item_first_item_returns_zero() {
        let mut state = scroll_state_with_heights(80, vec![5, 5, 5, 5]); // total = 20
        let viewport_height = 10;

        let pos = state.scroll_position_to_show_item(0, 80, viewport_height, 4);
        assert_eq!(pos, 0, "first item should be at position 0");
    }

    /// Test 3: Item in middle — returns offset that centers the item
    #[test]
    fn scroll_position_to_show_item_middle_item_centered() {
        // heights: [3, 3, 3, 3, 3] = 15 total
        // viewport_height = 10, so max_scroll_offset = 15 - 10 = 5
        // item_index = 2, top_offset = 3 + 3 = 6
        // centering: 6 - (10 - 3) / 2 = 6 - 3 = 3, clamped to max_scroll_offset = 5
        let mut state = scroll_state_with_heights(80, vec![3, 3, 3, 3, 3]);
        let viewport_height = 10;

        // Item at index 2: top_offset = items[0] + items[1] = 6
        // Centered: 6 - (10-3)/2 = 6 - 3 = 3
        let pos = state.scroll_position_to_show_item(2, 80, viewport_height, 5);
        assert_eq!(pos, 3, "middle item should be centered");
    }

    /// Test 4: Item at bottom (last item) — returns max_scroll_offset
    #[test]
    fn scroll_position_to_show_item_last_item_returns_max() {
        // heights: [2, 3, 4, 6] = 15 total
        // viewport_height = 10, max_scroll_offset = 5
        // item_index = 3, top_offset = 2 + 3 + 4 = 9
        // item_height = 6, centering: 9 - (10-6)/2 = 9 - 2 = 7, clamped to 5
        let mut state = scroll_state_with_heights(80, vec![2, 3, 4, 6]);
        let viewport_height = 10;

        let pos = state.scroll_position_to_show_item(3, 80, viewport_height, 4);
        assert_eq!(pos, 5, "last item should be at max_scroll_offset");
    }

    /// Test 5: Item taller than viewport — top-aligns (returns top_offset, clamped to max)
    #[test]
    fn scroll_position_to_show_item_taller_than_viewport_top_aligned() {
        // heights: [3, 15, 3] = 21 total
        // viewport_height = 10, max_scroll_offset = 11
        // item_index = 1, top_offset = 3, item_height = 15 >= viewport_height
        // Since item is taller, top-align: return 3
        let mut state = scroll_state_with_heights(80, vec![3, 15, 3]);
        let viewport_height = 10;

        let pos = state.scroll_position_to_show_item(1, 80, viewport_height, 3);
        assert_eq!(pos, 3, "tall item should be top-aligned at its top_offset");
    }

    /// Test 5b: Item taller than viewport at bottom — clamped to max_scroll_offset
    #[test]
    fn scroll_position_to_show_item_taller_than_viewport_clamped() {
        // heights: [5, 20] = 25 total
        // viewport_height = 10, max_scroll_offset = 15
        // item_index = 1, top_offset = 5, item_height = 20 >= viewport_height
        // Top-align would be 5, but it's already within bounds
        let mut state = scroll_state_with_heights(80, vec![5, 20]);
        let viewport_height = 10;

        let pos = state.scroll_position_to_show_item(1, 80, viewport_height, 2);
        assert_eq!(pos, 5, "tall item at bottom should be at its top_offset");
    }

    /// Test 6: Empty/no cache — returns best-effort (doesn't panic)
    #[test]
    fn scroll_position_to_show_item_empty_cache_no_panic() {
        let mut state = ScrollState::new(); // No cache populated
        let viewport_height = 10;

        // Without cache, get_height_log_from_cache_for_width creates vec![1; n]
        // For 5 elements: heights = [1, 1, 1, 1, 1], total = 5 < viewport_height
        // So max_scroll_offset = 0, returns 0
        let pos = state.scroll_position_to_show_item(2, 80, viewport_height, 5);
        assert_eq!(
            pos, 0,
            "empty cache creates default heights, everything fits"
        );
    }

    /// Test 6b: Empty cache with more elements than viewport height
    #[test]
    fn scroll_position_to_show_item_empty_cache_with_many_elements() {
        let mut state = ScrollState::new();
        let viewport_height = 5;

        // 10 elements with default height 1 each = 10 total
        // max_scroll_offset = 10 - 5 = 5
        // item_index = 5, top_offset = 5, item_height = 1
        // centering: 5 - (5-1)/2 = 5 - 2 = 3
        let pos = state.scroll_position_to_show_item(5, 80, viewport_height, 10);
        assert_eq!(
            pos, 3,
            "empty cache with many elements should center the item"
        );
    }

    /// Regression: the width-keyed height cache must tolerate the element count
    /// shrinking between renders. Compaction can replace many transcript items
    /// with a single summary (or blank the transcript entirely), so a render at
    /// the pre-compaction count is followed by one with far fewer elements. The
    /// cache still holds the larger length, so the helper must shrink it rather
    /// than computing `num_elements - list.len()`, which underflowed — panicking
    /// in debug and, in release, wrapping into an unbounded push loop that
    /// exhausted memory.
    #[test]
    fn height_cache_tolerates_element_count_shrinking() {
        let mut state = ScrollState::new();
        // Prime the width-80 cache with 10 elements (pre-compaction).
        let _ = state.scroll_position_to_show_item(0, 80, 10, 10);
        // Compaction drops us to 2 elements; must not panic or underflow.
        let pos = state.scroll_position_to_show_item(0, 80, 10, 2);
        assert_eq!(
            pos, 0,
            "content fits after shrinking, so position clamps to 0"
        );
    }

    #[test]
    fn scroll_to_top_and_bottom() {
        let mut state = ScrollState::new();
        state.last_max_position = 10;
        state.position = 5;
        state.follow = true;

        // scroll_to_top: should set position to 0 and follow to false
        let changed = state.scroll_to_top();
        assert!(
            changed,
            "scroll_to_top should return true when position changes"
        );
        assert_eq!(state.position, 0, "scroll_to_top should set position to 0");
        assert!(!state.follow, "scroll_to_top should set follow to false");

        // scroll_to_top again: should return false (no change)
        let changed_again = state.scroll_to_top();
        assert!(
            !changed_again,
            "scroll_to_top should return false when already at top"
        );

        // Reset to mid position
        state.position = 5;
        state.follow = false;

        // scroll_to_bottom: should set position to last_max_position and follow to true
        let changed_bottom = state.scroll_to_bottom();
        assert!(
            changed_bottom,
            "scroll_to_bottom should return true when position changes"
        );
        assert_eq!(
            state.position, 10,
            "scroll_to_bottom should set position to last_max_position"
        );
        assert!(state.follow, "scroll_to_bottom should set follow to true");

        // scroll_to_bottom again: should return false (no change)
        let changed_bottom_again = state.scroll_to_bottom();
        assert!(
            !changed_bottom_again,
            "scroll_to_bottom should return false when already at bottom"
        );
    }

    struct PlainLines(&'static [&'static str]);

    impl Widget for PlainLines {
        fn render(self, area: Rect, buf: &mut ratatui_core::buffer::Buffer) {
            for (dy, text) in self.0.iter().enumerate() {
                let y = area.y + dy as u16;
                if y >= area.bottom() {
                    break;
                }
                for (dx, ch) in text.chars().enumerate() {
                    let x = area.x + dx as u16;
                    if x >= area.right() {
                        break;
                    }
                    buf[(x, y)].set_char(ch);
                }
            }
        }
    }

    fn draw_rows<F>(width: u16, height: u16, f: F) -> Vec<String>
    where
        F: FnOnce(&mut Frame),
    {
        use ratatui_core::backend::TestBackend;
        use ratatui_core::terminal::Terminal;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(f).unwrap();
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn render_default_paints_scrollbar_immediately_outside_content() {
        let mut state = ScrollState::new();
        state.follow = false;
        let items = [PlainLines(&["line1", "line2", "line3", "line4", "line5"])];

        let rows = draw_rows(8, 3, |frame| {
            state.render(frame, Rect::new(0, 0, 7, 3), &items, |item| {
                (item.0.len(), PlainLines(item.0))
            });
        });

        assert_eq!(state.last_max_position, 2);
        assert_eq!(rows[0].chars().nth(7), Some('↑'));
        assert_eq!(rows[2].chars().nth(7), Some('↓'));
        assert!(rows[0].starts_with("line1"));
    }

    #[test]
    fn render_in_areas_paints_scrollbar_in_separate_column_leaving_margins_blank() {
        let mut state = ScrollState::new();
        state.follow = false;
        let items = [PlainLines(&["aaa", "bbb", "ccc", "ddd", "eee", "fff"])];

        // 10-column area: 2 left margin + 5 content + 2 right margin + 1 scrollbar
        let rows = draw_rows(10, 4, |frame| {
            state.render_in_areas(
                frame,
                ScrollAreas {
                    content: Rect::new(2, 1, 5, 3),
                    scrollbar: Some(Rect::new(9, 1, 1, 3)),
                },
                &items,
                |item| (item.0.len(), PlainLines(item.0)),
            );
        });

        assert_eq!(state.last_max_position, 3);
        assert_eq!(rows[0], "          ");
        assert!(rows[1].starts_with("  aaa    "));
        assert_eq!(rows[1].chars().nth(9), Some('↑'));
        assert_eq!(rows[1].chars().nth(7), Some(' '));
        assert_eq!(rows[1].chars().nth(8), Some(' '));
        assert_eq!(rows[3].chars().nth(9), Some('↓'));
    }

    #[test]
    fn render_in_areas_without_scrollbar_hides_chrome_but_keeps_scrolling() {
        let mut state = ScrollState::new();
        state.follow = false;
        let items = [PlainLines(&["row0", "row1", "row2", "row3"])];

        let _ = draw_rows(4, 2, |frame| {
            state.render_in_areas(
                frame,
                ScrollAreas {
                    content: Rect::new(0, 0, 4, 2),
                    scrollbar: None,
                },
                &items,
                |item| (item.0.len(), PlainLines(item.0)),
            );
        });
        assert_eq!(state.last_max_position, 2);
        assert!(state.scroll_to_bottom());

        let rows = draw_rows(4, 2, |frame| {
            state.render_in_areas(
                frame,
                ScrollAreas {
                    content: Rect::new(0, 0, 4, 2),
                    scrollbar: None,
                },
                &items,
                |item| (item.0.len(), PlainLines(item.0)),
            );
        });
        assert_eq!(rows, vec!["row2", "row3"]);
        assert!(!rows.iter().any(|r| r.contains('↑') || r.contains('↓')));
    }

    /// A state laid out for items of `heights` in 10 rows, scrolled to `position`.
    fn laid_out(heights: &[usize], position: usize) -> ScrollState {
        let mut state = ScrollState::new();
        state.follow = false;
        state.position = position;
        state.lay_out(Rect::new(0, 0, 80, 10), heights.to_vec(), None, false);
        state
    }

    #[test]
    fn lay_out_keeps_the_position_within_the_content() {
        assert_eq!(laid_out(&[4, 20, 6], 7).position, 7);
        assert_eq!(laid_out(&[4, 20, 6], 99).position, 20);
        assert_eq!(laid_out(&[4], 3).position, 0);
        assert_eq!(laid_out(&[], 3).position, 0);
    }

    #[test]
    fn lay_out_follows_the_end() {
        let mut state = ScrollState::new();
        for (width, heights, end) in [(80, vec![4, 20, 6], 20), (20, vec![9, 60, 11], 70)] {
            state.lay_out(Rect::new(0, 0, width, 10), heights, Some(0), false);
            assert_eq!((state.position, state.follow), (end, true));
        }
    }

    #[test]
    fn lay_out_shows_the_focus_when_asked() {
        let mut state = laid_out(&[30, 5, 30], 0);
        let area = Rect::new(0, 0, 80, 10);
        state.lay_out(area, vec![30, 5, 30], Some(1), false);
        assert_eq!(state.position, 0);
        state.lay_out(area, vec![30, 5, 30], None, true);
        assert_eq!(state.position, 0);
        state.lay_out(area, vec![30, 5, 30], Some(1), true);
        assert_eq!(state.position, 28);
        assert!(state.is_fully_visible(1));

        state.follow = true;
        state.lay_out(area, vec![30, 5, 30], Some(0), true);
        assert_eq!((state.position, state.follow), (0, false));
    }

    #[test]
    fn lay_out_returns_to_a_visible_focus_only_after_a_resize() {
        let wide = Rect::new(0, 0, 80, 10);
        let start = || {
            let mut state = laid_out(&[30, 5, 30], 0);
            state.scroll_to_item(1);
            state
        };
        // Narrower: the items above grew.
        let mut state = start();
        state.lay_out(Rect::new(0, 0, 20, 10), vec![99, 9, 99], Some(1), false);
        assert_eq!(state.position, 99);
        // Shorter, so that the item no longer fits below the same position.
        let mut state = start();
        state.position = 22;
        state.lay_out(Rect::new(0, 0, 80, 4), vec![30, 5, 30], Some(1), false);
        assert_eq!(state.position, 30);
        // Same size: new content above doesn't pull the view along.
        let mut state = start();
        state.lay_out(wide, vec![99, 9, 99], Some(1), false);
        assert_eq!(state.position, 28);
        // Out of sight before the resize.
        let mut state = start();
        state.position = 0;
        state.lay_out(Rect::new(0, 0, 20, 10), vec![99, 9, 99], Some(1), false);
        assert_eq!(state.position, 0);
        // Still partly visible, so there's no need to move.
        let mut state = start();
        state.lay_out(Rect::new(0, 0, 70, 10), vec![36, 5, 30], Some(1), false);
        assert_eq!(state.position, 28);
    }

    #[test]
    fn scroll_to_item_waits_for_a_layout_and_stops_following() {
        let mut state = ScrollState::new();
        state.scroll_to_item(1);
        assert_eq!((state.position, state.follow), (0, true));

        state.lay_out(Rect::new(0, 0, 80, 10), vec![30, 40, 30], None, false);
        state.scroll_to_item(1);
        assert_eq!((state.position, state.follow), (30, false));
    }

    #[test]
    fn is_fully_visible_needs_every_line_on_screen() {
        assert!(!ScrollState::new().is_fully_visible(0));
        for (position, visible) in [(5, false), (6, true), (9, true), (10, false)] {
            let state = laid_out(&[9, 7, 30], position);
            assert_eq!(state.is_fully_visible(1), visible, "{position}");
        }
        let state = laid_out(&[12, 7], 0);
        assert!(!state.is_fully_visible(0));
        assert!(!state.is_fully_visible(2));
    }

    #[test]
    fn heights_from_lay_out_place_an_item_that_was_never_drawn() {
        let lines = PlainLines(&["a1", "a2", "a3", "a4", "a5"]);
        let items = [lines, PlainLines(&["b1", "b2"]), PlainLines(&["c1"])];
        let mut state = ScrollState::new();
        let rows = draw_rows(3, 2, |frame| {
            let area = Rect::new(0, 0, 2, 2);
            state.lay_out(area, vec![5, 2, 1], Some(1), true);
            state.render(frame, area, &items, |item| {
                (item.0.len(), PlainLines(item.0))
            });
        });
        assert_eq!(rows, ["b1 ", "b2 "]);
    }

    /// Draws a 9-line element in an area of `size` whose last column is both
    /// the element's and the scrollbar's. The element starts with `lines`.
    fn under_scrollbar(size: (u16, u16), lines: &[&str], style: Style) -> Vec<String> {
        let mut state = ScrollState::new();
        state.follow = false;
        draw_rows(size.0, size.1, |frame| {
            let content = frame.area();
            let areas = ScrollAreas {
                content,
                scrollbar: Some(Rect::new(content.right() - 1, 0, 1, content.height)),
            };
            state.render_in_areas(frame, areas, &[()], |()| {
                let lines = lines.iter().map(|line| Line::styled(*line, style));
                (9, Text::from_iter(lines))
            });
        })
    }

    #[test]
    fn the_scrollbar_leaves_out_rows_that_reach_its_column() {
        assert_eq!(
            under_scrollbar((7, 4), &["abcdefg", "abcdef", "abcdefg"], Style::new()),
            ["abcdefg", "abcdef█", "abcdefg", "      ↓"]
        );
    }

    #[test]
    fn content_that_fits_has_no_scrollbar() {
        let rows = under_scrollbar((3, 9), &["ab"], Style::new());
        assert_eq!(rows.concat().trim_end(), "ab");
    }

    #[test]
    fn a_scrollbar_outside_the_content_covers_what_is_there() {
        let mut state = ScrollState::new();
        state.follow = false;
        let rows = draw_rows(3, 3, |frame| {
            frame.render_widget(PlainLines(&["  |", "  |", "  |"]), frame.area());
            state.render(frame, Rect::new(0, 0, 2, 3), &[()], |()| {
                (4, PlainLines(&["a", "b", "c", "d"]))
            });
        });
        assert_eq!(rows, ["a ↑", "b █", "c ↓"]);
    }

    #[test]
    fn the_scrollbar_leaves_styled_spaces() {
        let style = Style::new().add_modifier(Modifier::DIM);
        assert_eq!(
            under_scrollbar((3, 3), &["ab cd"], style),
            ["ab ", "  █", "  ↓"]
        );
    }

    #[test]
    fn the_scrollbar_leaves_a_wide_character_whole() {
        // The second cell is under the scrollbar in all but the third row.
        let lines = ["abcde文", "abcde⚠️", "abcd文", "abcde文"];
        assert_eq!(
            under_scrollbar((7, 4), &lines, Style::new()),
            ["abcde文 ", "abcde⚠️ ", "abcd文 ║", "abcde文 "]
        );
    }

    #[test]
    fn lay_out_keeps_following_the_end_when_the_focus_leaves_the_screen() {
        let mut state = laid_out(&[30, 5, 3], 0);
        state.scroll_to_bottom();
        state.lay_out(Rect::new(0, 0, 80, 10), vec![30, 5, 3], Some(1), false);
        assert!(state.is_fully_visible(1));
        state.lay_out(Rect::new(0, 0, 20, 10), vec![90, 15, 12], Some(1), false);
        assert_eq!((state.position, state.follow), (107, true));
        assert!(!state.is_visible(1));

        state.lay_out(Rect::new(0, 0, 20, 10), vec![90, 15, 12], Some(1), true);
        assert_eq!((state.position, state.follow), (90, false));
    }

    #[test]
    fn nothing_is_visible_on_a_screen_without_lines() {
        let mut state = laid_out(&[30, 5, 30], 32);
        assert!(state.is_visible(1));
        state.lay_out(Rect::new(0, 0, 80, 0), vec![30, 5, 30], None, false);
        assert_eq!(state.position, 32);
        assert!(!state.is_visible(1));
        assert!(!state.is_fully_visible(1));
    }

    #[test]
    fn resizing_to_no_lines_and_back_keeps_the_position() {
        let mut state = laid_out(&[4, 40, 4], 20);
        for height in [0, 10] {
            let area = Rect::new(0, 0, 80, height);
            state.lay_out(area, vec![4, 40, 4], Some(1), false);
            assert_eq!(state.position, 20, "height {height}");
        }
    }
}
