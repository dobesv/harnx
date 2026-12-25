use crate::markdown_render::{MarkdownBlockData, RenderedEntry};
use crate::subagent_render::{render_subagent_detail, render_subagent_row};
use crate::types::{
    App, InteractionFocus, ModalState, TranscriptItem, MAX_INPUT_HEIGHT, MIN_INPUT_HEIGHT,
    SPINNER_FRAMES,
};
use crate::types::{RenderEntryState, RenderedCache, Tui};
use harnx_core::event::{AgentEvent, SessionEvent, TurnEvent};
use harnx_runtime::config::GlobalConfig;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;
use syntect::highlighting::Theme;
use unicode_width::UnicodeWidthStr;

mod runtime_note;

use runtime_note::TranscriptDisplay;

fn render_bottom_notice(
    frame: &mut Frame<'_>,
    area: ratatui::layout::Rect,
    y: u16,
    notice: Option<&str>,
) {
    let Some(notice) = notice else {
        return;
    };
    if y >= area.y + area.height {
        return;
    }
    let notice_area = ratatui::layout::Rect::new(area.x, y, area.width, 1);
    let para = Paragraph::new(Line::from(Span::styled(
        format!(" {notice}"),
        Style::default().fg(Color::Yellow),
    )));
    frame.render_widget(para, notice_area);
}

fn dim_style(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::DIM)
}

fn plan_detail_lines(plan: &[harnx_core::event::PlanEntry], label: Style) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled("── plan ──", label))];
    lines.extend(plan.iter().enumerate().map(|(index, entry)| {
        Line::from(vec![
            Span::styled(format!("entry[{index}]: "), label),
            Span::raw(format!("{} [{}]", entry.content, entry.status)),
        ])
    }));
    lines
}

/// Options for `render_list_modal` — bundles the three metadata strings so the
/// function stays within clippy's `too_many_arguments` limit.
struct ListModalOpts<'a> {
    title: &'a str,
    footer: &'static str,
    /// Optional live-filter query. When `Some`, renders a `🔍 <query>█` search
    /// row above the list and a "No matches" placeholder when the list is empty.
    query: Option<&'a str>,
    /// Optional warning shown between the search row and the list. It sits
    /// outside the scrolled rows, so it stays visible whatever is selected.
    notice: Option<&'a str>,
}

/// Viewport-dependent inputs for rendering a single `ToolResultMarkdown` row.
/// Bundled so the render helper stays under the argument-count threshold.
struct RenderToolResultCtx<'a> {
    show_seq: bool,
    show_ts: bool,
    use_utc: bool,
    width: u16,
    skip_cache: bool,
    theme: Option<&'a Theme>,
}

impl Tui {
    pub(super) fn render_model_source_change(&mut self, event: &AgentEvent) -> bool {
        let model = match event {
            AgentEvent::Turn(TurnEvent::ModelFallback { to, .. })
            | AgentEvent::Session(SessionEvent::ModelChanged { to, .. }) => to,
            _ => return false,
        };
        let source = self.app.last_ui_output_source.clone().map(|mut source| {
            source.model = Some(model.clone());
            source
        });
        self.render_ui_output_heading(source.as_ref());
        true
    }

    pub(crate) fn render_text_entry(
        prefix: &str,
        text: &str,
        style: Style,
        add_trailing_spacing: bool,
    ) -> Vec<Line<'static>> {
        let mut lines = vec![];
        for (index, line) in text.lines().enumerate() {
            if index == 0 {
                lines.push(Line::from(vec![
                    Span::styled(prefix.to_string(), style),
                    Span::styled(line.to_string(), style),
                ]));
            } else {
                lines.push(Line::from(Span::styled(line.to_string(), style)));
            }
        }
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(prefix.to_string(), style)));
        }
        if add_trailing_spacing {
            lines.push(Line::from(""));
        }
        lines
    }

    fn render_meta_suffix(
        seq: Option<usize>,
        timestamp: Option<chrono::DateTime<chrono::Utc>>,
        show_seq: bool,
        show_ts: bool,
        use_utc: bool,
    ) -> Option<Span<'static>> {
        let mut parts = vec![];
        if show_seq {
            if let Some(n) = seq {
                parts.push(format!("[{n}]"));
            }
        }
        if show_ts {
            if let Some(ts) = timestamp {
                let formatted = if use_utc {
                    ts.format("%H:%M:%S").to_string()
                } else {
                    ts.with_timezone(&chrono::Local)
                        .format("%H:%M:%S")
                        .to_string()
                };
                parts.push(formatted);
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(Span::styled(
            format!("  {}", parts.join(" ")),
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM),
        ))
    }

    /// Render a `ToolResultMarkdown` transcript row, reusing the per-entry
    /// cache when the viewport-dependent inputs are unchanged.
    fn render_tool_result_entry(
        text: &str,
        rendered_cache: &mut RenderedCache,
        ctx: RenderToolResultCtx<'_>,
    ) -> RenderedEntry {
        let key = (ctx.width, ctx.show_seq, ctx.show_ts, ctx.use_utc);
        if let Some((w, ss, sts, utc, cached)) = rendered_cache.as_ref() {
            if (*w, *ss, *sts, *utc) == key {
                return cached.clone();
            }
        }
        let body_base = Style::default().add_modifier(Modifier::DIM);
        let entry = crate::markdown_render::render_markdown(text, body_base, ctx.width, ctx.theme);
        if !ctx.skip_cache {
            *rendered_cache = Some((key.0, key.1, key.2, key.3, entry.clone()));
        }
        entry
    }

    // qual:allow(complexity, max_function_lines=295) reason: "one arm per transcript item kind (tool calls also pass the fold marker); the surface arm delegates to render_surface_row"
    pub(super) fn render_entry(
        entry: &mut TranscriptItem,
        show_seq: bool,
        show_ts: bool,
        use_utc: bool,
        width: u16,
        state: RenderEntryState,
        theme: Option<&Theme>,
    ) -> RenderedEntry {
        let display = TranscriptDisplay {
            show_seq,
            show_ts,
            use_utc,
            width,
        };
        match entry {
            TranscriptItem::SourceHeading(source) => {
                let lines = Self::render_text_entry(
                    "",
                    &crate::render_helpers::source_heading(source),
                    dim_style(Color::DarkGray),
                    false,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::CompactionMarker {
                text, summary_text, ..
            } => {
                let mut lines = Self::render_text_entry(
                    "",
                    text,
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                if !summary_text.is_empty() {
                    lines.extend(Self::render_text_entry(
                        "",
                        summary_text,
                        dim_style(Color::DarkGray),
                        false,
                    ));
                }
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::SystemText(text) => {
                let lines = Self::render_text_entry("", text, dim_style(Color::DarkGray), false);
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::RuntimeNote {
                compact,
                seq,
                timestamp,
                ..
            } => Self::render_runtime_note_entry(compact, *seq, *timestamp, &display),
            TranscriptItem::MutationNotice(text) => {
                let lines = Self::render_text_entry("", text, dim_style(Color::Yellow), false);
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::UserText {
                text,
                seq,
                timestamp,
            } => {
                let mut lines = Self::render_text_entry(
                    "> ",
                    text,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                    true,
                );
                let suffix = Self::render_meta_suffix(*seq, *timestamp, show_seq, show_ts, use_utc);
                Self::append_meta_suffix(&mut lines, suffix);
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::AssistantText {
                text,
                seq,
                timestamp,
                rendered_cache,
            } => {
                if let Some((w, ss, sts, utc, cached)) = rendered_cache.as_ref() {
                    if *w == width && *ss == show_seq && *sts == show_ts && *utc == use_utc {
                        return cached.clone();
                    }
                }
                // Render assistant messages as markdown so headings, lists,
                // code fences, and inline emphasis show their styling.
                // Streaming chunks rebuild this entry on every render — an
                // unclosed `**bold` mid-stream simply renders as literal
                // asterisks for the moment, then upgrades to bold once the
                // closing `**` arrives in a later chunk.
                let mut entry = crate::assistant_render::render_assistant_text(text, width, theme);
                if let Some(suffix) =
                    Self::render_meta_suffix(*seq, *timestamp, show_seq, show_ts, use_utc)
                {
                    Self::append_markdown_suffix(&mut entry, suffix);
                }
                // Match the prior trailing-spacing rule: pad after a
                // single-line message (so the next entry has breathing
                // room) but skip the pad when the text already contains
                // newlines.
                if !text.contains('\n') {
                    entry.blocks.push(MarkdownBlockData::Paragraph {
                        lines: vec![Line::from("")],
                        height: 1,
                    });
                    entry.total_height += 1;
                }
                if !state.skip_cache {
                    *rendered_cache = Some((width, show_seq, show_ts, use_utc, entry.clone()));
                }
                entry
            }
            TranscriptItem::ErrorText(text) | TranscriptItem::ToolFailure { text, .. } => {
                let lines = Self::render_text_entry(
                    "error: ",
                    text,
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                    true,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::ThoughtText(text) => {
                crate::assistant_render::render_thought_text(text, width)
            }
            TranscriptItem::ToolResultMarkdown {
                text,
                rendered_cache,
                ..
            } => Self::render_tool_result_entry(
                text,
                rendered_cache,
                RenderToolResultCtx {
                    show_seq,
                    show_ts,
                    use_utc,
                    width,
                    skip_cache: state.skip_cache,
                    theme,
                },
            ),
            TranscriptItem::StatusLine(text) => {
                let lines = Self::render_text_entry(
                    "",
                    text,
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::Plan(entries) => {
                let mut lines = Self::render_text_entry(
                    "",
                    "Plan:",
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                for entry in entries {
                    lines.extend(Self::render_text_entry(
                        "",
                        &format!("  [{}] {}", entry.status, entry.content),
                        Style::default()
                            .fg(Color::DarkGray)
                            .add_modifier(Modifier::DIM),
                        false,
                    ));
                }
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::ToolCall {
                tool_name,
                body,
                seq,
                timestamp,
                start_anchor,
                final_elapsed_ms,
                id: _,
                rendered_cache,
                title,
                status,
                kind,
                locations,
                ..
            } => {
                // Determine if we should bypass cache: running tool that may need timer update.
                let is_running = final_elapsed_ms.is_none();
                let show_timer = is_running
                    && !harnx_toolset::is_subagent_launcher(tool_name)
                    && start_anchor.elapsed().as_millis()
                        >= harnx_toolset::TOOL_TIMER_MIN_ELAPSED_MS as u128;

                // When not running, use cache if parameters match
                if state.allows_tool_cache(is_running) {
                    if let Some((w, ss, sts, utc, cached)) = rendered_cache.as_ref() {
                        if *w == width && *ss == show_seq && *sts == show_ts && *utc == use_utc {
                            return cached.clone();
                        }
                    }
                }

                let timer_text = if show_timer {
                    let elapsed_ms = start_anchor.elapsed().as_millis() as u64;
                    let seconds = elapsed_ms / 1_000;
                    Some(format!(" ({seconds}s)"))
                } else if let Some(elapsed_ms) = final_elapsed_ms {
                    if *elapsed_ms >= harnx_toolset::TOOL_TIMER_MIN_ELAPSED_MS
                        && !harnx_toolset::is_subagent_launcher(tool_name)
                    {
                        let seconds = *elapsed_ms / 1_000;
                        Some(format!(" ({seconds}s)"))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let mut entry =
                    crate::tool_render::render_tool_call(crate::tool_render::RenderToolCallArgs {
                        tool_name,
                        body: body.as_ref(),
                        title: title.as_deref(),
                        status: *status,
                        kind: *kind,
                        locations,
                        is_running,
                        spinner_index: state.spinner_index,
                        timer: timer_text.as_deref(),
                        fold_marker: state.fold_marker().as_deref(),
                        width,
                        theme,
                    });
                if let Some(suffix) =
                    Self::render_meta_suffix(*seq, *timestamp, show_seq, show_ts, use_utc)
                {
                    // Prepend a line with the suffix
                    let suffix_line = Line::from(suffix);
                    entry.total_height += 1;
                    entry.blocks.insert(
                        0,
                        MarkdownBlockData::Paragraph {
                            lines: vec![suffix_line],
                            height: 1,
                        },
                    );
                }

                // Only cache when not running (timer stable)
                if state.allows_tool_cache(is_running) && !state.skip_cache {
                    *rendered_cache = Some((width, show_seq, show_ts, use_utc, entry.clone()));
                }
                entry
            }
            item @ (TranscriptItem::SubAgentSession { .. }
            | TranscriptItem::HandoffSession { .. }) => {
                Self::render_session_row(item, state.spinner_index, width)
            }
            TranscriptItem::AttachmentHeader(text) => {
                let lines = Self::render_text_entry(
                    "",
                    &format!("{text}:"),
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::AttachmentItem(text) => {
                let lines = Self::render_text_entry(
                    "  - ",
                    text,
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::AttachmentPreviewLine(text) => {
                let lines = Self::render_text_entry(
                    "      ",
                    text,
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                    false,
                );
                RenderedEntry::from_lines(lines, width)
            }
            TranscriptItem::MarkdownLink { text, url } => {
                Self::render_markdown_link(text, url, width)
            }
            item @ TranscriptItem::UserSurface { .. } => Self::render_surface_row(item, width),
        }
    }

    fn append_markdown_suffix(entry: &mut RenderedEntry, suffix: Span<'static>) {
        // Attach suffix to first line of first Paragraph block.
        // If no paragraph block exists (all tables), insert a
        // suffix-only paragraph so metadata is never silently dropped.
        let mut attached = false;
        for block in &mut entry.blocks {
            if let MarkdownBlockData::Paragraph { lines, .. } = block {
                if let Some(first_line) = lines.first_mut() {
                    first_line.spans.push(suffix.clone());
                    attached = true;
                }
                break;
            }
        }
        if !attached {
            let suffix_line = Line::from(suffix);
            entry.total_height += 1;
            entry.blocks.push(MarkdownBlockData::Paragraph {
                lines: vec![suffix_line],
                height: 1,
            });
        }
    }

    fn render_session_row(
        item: &TranscriptItem,
        spinner_index: usize,
        width: u16,
    ) -> RenderedEntry {
        match item {
            TranscriptItem::HandoffSession { agent, session_id } => {
                Self::render_handoff_session(agent, session_id, width)
            }
            item @ TranscriptItem::SubAgentSession { .. } => {
                render_subagent_row(item, spinner_index, width)
            }
            _ => unreachable!("render_session_row only accepts session transcript items"),
        }
    }

    /// Render a static handoff row with handoff icon, agent name, and short session ID.
    /// Format: "↪ handoff @ {agent} [{short_id}]" with cyan styling.
    fn render_handoff_session(agent: &str, session_id: &str, width: u16) -> RenderedEntry {
        let max_w = usize::from(width);
        let prefix = "  ↪ handoff @ ";
        let prefix_w = UnicodeWidthStr::width(prefix);
        if max_w <= prefix_w {
            let truncated: String = prefix.chars().take(max_w).collect();
            return RenderedEntry::from_lines(
                vec![Line::from(vec![Span::styled(
                    truncated,
                    Style::default().fg(Color::DarkGray),
                )])],
                width,
            );
        }

        // Use first 8 chars of session_id for display (char-safe for multibyte UTF-8)
        let short_id: String = session_id.chars().take(8).collect();

        let remaining = max_w - prefix_w;
        let identity = format!("{} [{}]", agent, short_id);
        let display = if UnicodeWidthStr::width(identity.as_str()) <= remaining {
            identity
        } else {
            let agent_budget =
                remaining.saturating_sub(3 + UnicodeWidthStr::width(short_id.as_str())); // 3 for " []"
            if agent_budget > 0 {
                let truncated_agent = truncate_display_str(agent, agent_budget);
                format!("{} [{}]", truncated_agent, short_id)
            } else {
                truncate_display_str(&identity, remaining)
            }
        };

        RenderedEntry::from_lines(
            vec![Line::from(vec![
                Span::styled(prefix, Style::default().fg(Color::DarkGray)),
                Span::styled(display, Style::default().fg(Color::Cyan)),
            ])],
            width,
        )
    }

    fn render_markdown_link(text: &str, url: &str, width: u16) -> RenderedEntry {
        let max_w = usize::from(width);
        let prefix = "  → ";
        let prefix_w = UnicodeWidthStr::width(prefix);
        if max_w <= prefix_w {
            let truncated: String = prefix.chars().take(max_w).collect();
            return RenderedEntry::from_lines(
                vec![Line::from(vec![Span::styled(
                    truncated,
                    Style::default().fg(Color::DarkGray),
                )])],
                width,
            );
        }
        let remaining = max_w - prefix_w;

        let spans = if text.is_empty() || text == url {
            let display_url = truncate_display_str(url, remaining);
            vec![
                Span::styled(prefix, Style::default().fg(Color::DarkGray)),
                Span::styled(display_url, Style::default().fg(Color::Cyan)),
            ]
        } else {
            let text_w = UnicodeWidthStr::width(text);
            let url_formatted = format!(" ({url})");
            let url_w = UnicodeWidthStr::width(url_formatted.as_str());
            if text_w + url_w <= remaining {
                vec![
                    Span::styled(prefix, Style::default().fg(Color::DarkGray)),
                    Span::styled(text.to_string(), Style::default().fg(Color::Cyan)),
                    Span::styled(url_formatted, Style::default().fg(Color::DarkGray)),
                ]
            } else if text_w + 5 <= remaining {
                let url_budget = remaining - text_w;
                let inner_budget = url_budget.saturating_sub(3);
                let truncated_url = truncate_display_str(url, inner_budget);
                vec![
                    Span::styled(prefix, Style::default().fg(Color::DarkGray)),
                    Span::styled(text.to_string(), Style::default().fg(Color::Cyan)),
                    Span::styled(
                        format!(" ({truncated_url})"),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]
            } else {
                let display_text = truncate_display_str(text, remaining);
                vec![
                    Span::styled(prefix, Style::default().fg(Color::DarkGray)),
                    Span::styled(display_text, Style::default().fg(Color::Cyan)),
                ]
            }
        };

        RenderedEntry::from_lines(vec![Line::from(spans)], width)
    }

    fn bottom_region_height(&self, input_width: u16, screen_height: u16) -> u16 {
        if let Some(ModalState::ConfirmInteraction(state)) = &self.app.modal {
            let height = self
                .interaction_modal_height(input_width, state)
                .max(crate::interaction_confirmation::MIN_MODAL_HEIGHT)
                .min(screen_height);
            // A retained read view renders above the focused tray: bound the
            // tray to half the screen so it cannot obscure the view (plan
            // decision 7). A URL dialog may cover it: the user has to see the
            // whole URL to judge it.
            if self.tray_over_read_view() && !crate::interaction_confirmation::is_url(state) {
                return height.min(
                    (screen_height / 2).max(crate::interaction_confirmation::MIN_MODAL_HEIGHT),
                );
            }
            return height;
        }
        if let Some(modal @ ModalState::ConfirmToolUse(_)) = &self.app.modal {
            return self
                .confirm_tool_modal_height(input_width, modal)
                .max(6)
                .min(screen_height);
        }
        if let Some(modal @ ModalState::ConfirmExit { .. }) = &self.app.modal {
            let max_height = (screen_height / 2).max(5);
            return self
                .exit_confirm_modal_height(input_width, modal)
                .clamp(5, max_height);
        }

        if self.has_root_cancellation() && !self.cancellation_editor_restored() {
            return 5;
        }

        let input_height = self
            .input_height(input_width)
            .clamp(MIN_INPUT_HEIGHT, MAX_INPUT_HEIGHT);
        let attachment_height = self
            .pending_attachment_height()
            .min(screen_height.saturating_sub(input_height + 1));
        let status_height =
            u16::from(self.has_root_cancellation() && self.cancellation_editor_restored());
        let notice_height = u16::from(self.app.footer_notice_text().is_some());
        input_height + attachment_height + status_height + notice_height
    }

    fn render_confirmation_tray(
        &mut self,
        frame: &mut Frame<'_>,
        area: ratatui::layout::Rect,
    ) -> bool {
        let scrolls = matches!(
            self.app.modal,
            Some(ModalState::ConfirmInteraction(_) | ModalState::ConfirmToolUse(_))
        );
        // That view would hide a tray: `render_full_screen_modal` draws the modal
        // over it instead.
        if scrolls && self.full_screen_view_open() && !self.tray_over_read_view() {
            return true;
        }
        if matches!(self.app.modal, Some(ModalState::ConfirmInteraction(_))) {
            if let Some(ModalState::ConfirmInteraction(mut state)) = self.app.modal.take() {
                self.render_interaction_modal(frame, area, &mut state);
                self.app.modal = Some(ModalState::ConfirmInteraction(state));
            }
            return true;
        }
        if matches!(self.app.modal, Some(ModalState::ConfirmToolUse(_))) {
            if let Some(mut modal) = self.app.modal.take() {
                self.render_tool_confirm_overlay(frame, area, &mut modal);
                self.app.modal = Some(modal);
            }
            return true;
        }
        if let Some(modal @ ModalState::ConfirmExit { .. }) = self.app.modal.clone() {
            self.render_exit_confirm_modal(frame, area, &modal);
            return true;
        }

        false
    }

    fn render_bottom_region(&mut self, frame: &mut Frame<'_>, area: ratatui::layout::Rect) {
        if self.render_confirmation_tray(frame, area) {
            return;
        }

        if self.has_root_cancellation() && !self.cancellation_editor_restored() {
            self.render_cancellation_tray(frame, area);
            return;
        }

        let show_status = self.has_root_cancellation() && self.cancellation_editor_restored();
        let notice = self.app.footer_notice_text().map(str::to_string);

        let status_height = u16::from(show_status);
        let attachment_height = self
            .pending_attachment_height()
            .min(area.height.saturating_sub(MIN_INPUT_HEIGHT));
        let notice_height = u16::from(notice.is_some());

        let input_area_height = area
            .height
            .saturating_sub(status_height + attachment_height + notice_height)
            .max(1);

        let input_area = ratatui::layout::Rect::new(
            area.x,
            area.y + attachment_height,
            area.width,
            input_area_height,
        );

        let title = self.build_input_title();
        self.app.input.set_block(
            Block::default()
                .borders(Borders::NONE)
                .title(title)
                .border_style(
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::DIM),
                ),
        );
        frame.render_widget(&self.app.input, input_area);

        self.render_pending_attachments(
            frame,
            Rect::new(area.x, area.y, area.width, attachment_height),
        );

        if show_status {
            let y = area.y + input_area_height + attachment_height;
            let status_area = ratatui::layout::Rect::new(area.x, y, area.width, 1);
            self.render_compact_cancellation_status(frame, status_area);
        }

        let notice_y = area.y + input_area_height + attachment_height + status_height;
        render_bottom_notice(frame, area, notice_y, notice.as_deref());
    }

    /// Draw the open modal over the whole screen. It is drawn itself, not a
    /// copy, because it keeps the scroll limits and the area that the mouse
    /// wheel has to hit.
    fn render_full_screen_modal(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if let Some(mut modal) = self.app.modal.take() {
            self.render_modal(frame, area, &mut modal);
            self.app.modal = Some(modal);
        }
    }

    fn render_overlay_modal(&mut self, frame: &mut Frame<'_>, area: ratatui::layout::Rect) {
        if self.app.modal.is_none() && self.app.pending_attachment_view.confirming_delete {
            self.render_simple_modal(frame, area, "Remove pending attachment? [y/N]");
            return;
        }
        if let Some(modal) = &self.app.modal {
            if !matches!(
                modal,
                ModalState::ConfirmToolUse(_)
                    | ModalState::ConfirmInteraction(_)
                    | ModalState::ConfirmExit { .. }
            ) {
                self.render_full_screen_modal(frame, area);
            }
        }
    }

    /// Reading focus: render the active read view fullscreen, reserving one
    /// bottom row for a compact pending-confirmation hint instead of the
    /// fullscreen modal overlay (plan decision 7).
    fn render_reading_view_with_hint(&mut self, frame: &mut Frame<'_>, size: Rect) {
        let hint_height = u16::from(size.height > 1);
        let view = Rect::new(
            size.x,
            size.y,
            size.width,
            size.height.saturating_sub(hint_height).max(1),
        );
        self.render_exclusive_transcript(frame, view);
        let hint = Rect::new(
            size.x,
            size.y + view.height,
            size.width,
            size.height.saturating_sub(view.height),
        );
        self.render_pending_reading_hint(frame, hint);
    }

    fn render_pending_reading_hint(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.height == 0 {
            return;
        }
        let label = match &self.app.modal {
            Some(ModalState::ConfirmInteraction(state)) if state.child.is_some() => {
                "Child confirmation pending"
            }
            Some(ModalState::ConfirmInteraction(state))
                if state.pending.kind == "a2ui" || state.pending.kind == "url" =>
            {
                "Interaction pending"
            }
            _ => "Middleware confirmation pending",
        };
        // Active feedback (refusals, paste consumed, no-target) outranks
        // the generic reminder for the notice's lifetime (review B3).
        let suffix = match self.app.footer_notice_text() {
            Some(notice) => notice.to_string(),
            None => "Esc: return to answer".to_string(),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" ⏸ {label} — {suffix}"),
                Style::default().fg(Color::Yellow),
            ))),
            area,
        );
    }
    pub(crate) fn draw(&mut self, frame: &mut Frame<'_>) {
        let size = frame.area();
        // Reading focus: the active read view renders fullscreen (plan
        // decision 7).
        if self.reading_view_holds_focus() {
            self.render_reading_view_with_hint(frame, size);
            return;
        }
        let input_width = size.width.saturating_sub(2).max(1);

        let bottom_height = self.bottom_region_height(input_width, size.height);
        let chunks = split_bottom(size, bottom_height);

        let show_seq = self.app.show_sequence_numbers;
        let show_ts = self.app.show_timestamps;
        let use_utc = self.app.use_utc_timestamps;
        let selection = self.frame_selection();

        let transcript_entries = self.prepare_transcript_entries(
            chunks[0].width,
            show_seq,
            show_ts,
            use_utc,
            &selection,
        );

        self.app
            .scroll_state
            .render(frame, chunks[0], &transcript_entries, |entry| {
                (entry.total_height as usize, entry.clone())
            });

        self.clamp_scroll_position();

        self.app.last_known_input_width = chunks[1].width.saturating_sub(2).max(1);

        self.render_bottom_region(frame, chunks[1]);

        // A focused tray over a retained read view (explicit child Answer)
        // replaces the main region with that view, bounded by the tray.
        let tray_over_read_view = self.render_read_view_under_tray(frame, chunks[0]);

        // Render completion popup above the input area
        if !self.app.completions.is_empty() {
            let max_visible = 8u16;
            let num_items = self.app.completions.len() as u16;
            let popup_height = num_items.min(max_visible) + 2; // +2 for border
            let popup_width = {
                let max_w = self
                    .app
                    .completions
                    .iter()
                    .map(|(v, d)| {
                        let desc_len = d.as_ref().map(|s| s.len() + 3).unwrap_or(0);
                        v.len() + desc_len
                    })
                    .max()
                    .unwrap_or(20);
                (max_w as u16 + 4).min(size.width.saturating_sub(4))
            };
            let popup_y = chunks[1].y.saturating_sub(popup_height);
            let popup_x = chunks[1].x + 1;
            let popup_area = ratatui::layout::Rect::new(
                popup_x,
                popup_y,
                popup_width.min(size.width.saturating_sub(popup_x)),
                popup_height,
            );

            let items: Vec<Line<'_>> = self
                .app
                .completions
                .iter()
                .enumerate()
                .map(|(i, (value, desc))| {
                    let is_selected = i == self.app.completion_index;
                    let style = if is_selected {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let mut spans = vec![Span::styled(value.clone(), style)];
                    if let Some(d) = desc {
                        spans.push(Span::styled(
                            format!("  {d}"),
                            if is_selected {
                                style.add_modifier(Modifier::DIM)
                            } else {
                                Style::default().add_modifier(Modifier::DIM)
                            },
                        ));
                    }
                    Line::from(spans)
                })
                .collect();

            let popup = Paragraph::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Completions")
                        .border_style(Style::default().fg(Color::DarkGray)),
                )
                .scroll((
                    self.app
                        .completion_index
                        .saturating_sub(max_visible.saturating_sub(2) as usize)
                        as u16,
                    0,
                ));
            frame.render_widget(ratatui::widgets::Clear, popup_area);
            frame.render_widget(popup, popup_area);
        }

        if self.render_exclusive_transcript_area(frame, size, tray_over_read_view) {
            self.render_full_screen_modal(frame, size);
            return;
        }

        // Render other modals on top of everything else
        self.render_overlay_modal(frame, size);
    }

    /// Reading focus while a read view is active: the active read view renders
    /// fullscreen — minus one hint row — and the pending confirmation never
    /// covers it (plan decision 7).
    pub(super) fn reading_view_holds_focus(&self) -> bool {
        self.interaction_reading() && self.read_view_active()
    }

    /// Whether `render_exclusive_transcript` has a view to draw. Unlike
    /// `read_view_active`, that includes browsing without a focused row.
    fn full_screen_view_open(&self) -> bool {
        self.read_view_active() || self.app.transcript_browsing
    }

    /// The pending tray has focus and a retained read view is still open
    /// (explicit child Answer): the tray renders bounded, above that view.
    fn tray_over_read_view(&self) -> bool {
        self.interaction_pending()
            && self.app.interaction_focus == InteractionFocus::Tray
            && self.read_view_active()
    }

    /// Clamp position to the freshly-updated last_max_position.
    ///
    /// `scroll_down()` and `scroll_up()` operate against the *previous*
    /// render's `last_max_position`.  When content grows between frames
    /// (e.g. a streaming LLM response makes a transcript item taller),
    /// the old ceiling is too small: `scroll_down` hits it prematurely and
    /// sets `follow = true` at the wrong value.  On the next render the
    /// real max is updated, but by then `position` is stuck above the
    /// actual maximum.  Every subsequent `scroll_up` tick then burns off
    /// the excess before any visual movement occurs — the "dead zone".
    ///
    /// Clamping here, immediately after the real max is known, prevents
    /// position from ever drifting above `last_max_position`.  This costs
    /// nothing (it is a simple saturating compare) and eliminates the
    /// dead zone completely.
    fn clamp_scroll_position(&mut self) {
        if !self.app.scroll_state.follow {
            self.app.scroll_state.position = self
                .app
                .scroll_state
                .position
                .min(self.app.scroll_state.last_max_position);
        }
    }

    /// Render the retained read view into the main region when the pending
    /// tray has focus over it (explicit child Answer). Returns whether that
    /// is the active layout.
    fn render_read_view_under_tray(&mut self, frame: &mut Frame<'_>, area: Rect) -> bool {
        let over = self.tray_over_read_view();
        if over {
            self.render_exclusive_transcript(frame, area);
        }
        over
    }

    /// The exclusive transcript region (sub-agent/archive/detail) takes the
    /// full area, unless the pending tray already renders over a retained
    /// read view.
    fn render_exclusive_transcript_area(
        &mut self,
        frame: &mut Frame<'_>,
        size: Rect,
        skip: bool,
    ) -> bool {
        !skip && self.render_exclusive_transcript(frame, size)
    }

    pub(super) fn input_height(&self, available_width: u16) -> u16 {
        let lines = self.app.input.lines();
        let body_width = available_width.max(1) as usize;

        let mut body_lines = 0usize;
        for line in lines {
            if line.is_empty() {
                body_lines = body_lines.saturating_add(1);
                continue;
            }
            let wrapped = textwrap::wrap(line, body_width).len().max(1);
            body_lines = body_lines.saturating_add(wrapped);
        }

        let total = body_lines
            .max(1)
            .min((u16::MAX as usize).saturating_sub(2))
            .saturating_add(2);
        total as u16
    }

    /// Aggregate chunks until a boundary so split Markdown syntax is parsed together.
    pub(super) fn append_streaming_assistant_chunk(&mut self, chunk: &str, is_sub_agent: bool) {
        if chunk.is_empty() {
            return;
        }
        let open = self.app.streaming_open
            && matches!(
                self.app.transcript.last(),
                Some(TranscriptItem::AssistantText { .. })
            );
        if !open {
            self.close_assistant_stream();
            self.app.streamed_text_idx = Some(crate::assistant_transcript::begin_assistant_stream(
                &mut self.app.transcript,
            ));
            self.app.streaming_open = true;
        }
        if let Some(TranscriptItem::AssistantText {
            text,
            rendered_cache,
            ..
        }) = self.app.transcript.last_mut()
        {
            text.push_str(chunk);
            // Invalidate the cached render so the appended text repaints.
            *rendered_cache = None;
        }
        if !is_sub_agent {
            self.app.main_streamed_text_idx = Some(self.app.transcript.len() - 1);
        }
        self.pin_transcript_to_bottom();
    }

    pub(super) fn pin_transcript_to_bottom(&mut self) {
        self.app.scroll_state.follow = true;
    }

    #[cfg(test)]
    pub(crate) fn clear_transcript(&mut self) {
        self.app.transcript.clear();
        self.subagent_rows_dirty = true;
        self.app.scroll_state = ratatui_widget_scrolling::ScrollState::new();
        self.app.streaming_open = false;
        self.app.main_streamed_text_idx = None;
        self.app.streamed_text_idx = None;
    }

    fn input_unread_indicator(unread: bool) -> Option<Span<'static>> {
        unread.then(|| Span::styled("● ", Style::default().fg(Color::Yellow)))
    }

    pub(super) fn build_input_title(&self) -> Line<'static> {
        let config_read = self.config.read();
        let mut spans: Vec<_> = Self::input_unread_indicator(self.app.current_session_unread)
            .into_iter()
            .collect();

        let spinner = if self.app.llm_busy && !self.cancellation_failed() {
            SPINNER_FRAMES[self.app.spinner_index]
        } else {
            "•"
        };
        spans.push(Span::styled(
            format!("{spinner} "),
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM),
        ));

        let mut parts = vec![];
        let status = config_read.render_status_line(true);
        if !status.is_empty() {
            parts.push(status);
        }

        if let Some(session) = config_read.session.as_ref() {
            let usage = session.completion_usage();
            if !usage.is_empty() {
                parts.push(usage.to_string());
            }

            let (tokens, percent) = session.tokens_usage();
            if tokens > 0 {
                if percent > 0.0 {
                    parts.push(format!("Context: {}({:.0}%)", tokens, percent));
                } else {
                    parts.push(format!("Context: {}", tokens));
                }
            }
        }

        let text = if parts.is_empty() {
            "Input".to_string()
        } else {
            parts.join("   ")
        };
        spans.push(Span::styled(
            text,
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM),
        ));

        Line::from(spans)
    }

    pub(super) fn refresh_input_chrome(&mut self) {
        let llm_busy = self.app.llm_busy;
        let pending_message = self.app.pending_message.is_some();
        Self::refresh_input_chrome_from_state(
            &self.config,
            &mut self.app,
            llm_busy,
            pending_message,
        );
    }

    pub(super) fn refresh_input_chrome_from_state(
        _config: &GlobalConfig,
        app: &mut App,
        _llm_busy: bool,
        pending_message: bool,
    ) {
        let (input_style, cursor_style) = if pending_message {
            (
                Style::default().fg(Color::Yellow),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            )
        } else if app.transcript_focus.is_some() {
            // Transcript item is focused — input is inactive; hide the cursor.
            (
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::DIM),
                Style::default(), // no REVERSED = invisible cursor
            )
        } else if app.history_preview {
            (
                Style::default().fg(Color::Cyan).add_modifier(Modifier::DIM),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::REVERSED),
            )
        } else {
            (
                Style::default().fg(Color::Reset),
                Style::default().add_modifier(Modifier::REVERSED),
            )
        };
        app.input.set_style(input_style);
        app.input.set_cursor_style(cursor_style);
    }

    /// Render a centered confirmation modal overlay.
    fn render_modal(
        &self,
        frame: &mut Frame<'_>,
        screen_size: ratatui::layout::Rect,
        modal: &mut ModalState,
    ) {
        if let Some(prompt) = modal.simple_confirmation_prompt() {
            self.render_simple_modal(frame, screen_size, &prompt);
            return;
        }
        match modal {
            ModalState::ConfirmInteraction(state) => {
                self.render_interaction_modal(frame, screen_size, state);
            }
            ModalState::SurfaceAction(state) => {
                crate::surfaces::render::render_surface_modal(frame, screen_size, state);
            }
            ModalState::ConfirmToolUse(_) => {
                self.render_tool_confirm_overlay(frame, screen_size, modal);
            }
            ModalState::ConfirmExit { .. } => {
                self.render_exit_confirm_overlay(frame, screen_size, modal);
            }
            ModalState::AgentPicker { .. } => self.render_agent_picker(frame, screen_size, modal),
            ModalState::SessionPicker {
                sessions,
                selected,
                error,
                match_context,
                ..
            } => {
                let title = "Select Session";
                let footer = "↑↓ navigate  Enter select  u/unread  Esc cancel";
                let items =
                    session_picker_items(sessions, error.as_deref(), match_context.as_deref());
                self.render_list_modal(
                    frame,
                    screen_size,
                    &items,
                    // Adjust selected index if error message is prepended
                    session_picker_highlight_index(*selected, error.is_some()),
                    ListModalOpts {
                        title,
                        footer,
                        query: None,
                        notice: None,
                    },
                );
            }
            ModalState::ConfirmDelete { .. } | ModalState::ConfirmRewind { .. } => {
                unreachable!()
            }
        }
    }
    fn render_agent_picker(
        &self,
        frame: &mut Frame<'_>,
        screen_size: ratatui::layout::Rect,
        modal: &ModalState,
    ) {
        let ModalState::AgentPicker {
            agents,
            selected,
            query,
            resume,
        } = modal
        else {
            return;
        };
        let (items, highlight) = agent_picker_items(agents, resume, query, *selected);
        let title = "Select Agent";
        let footer = "type to filter  ↑↓ navigate  Enter select  Esc cancel";
        self.render_list_modal(
            frame,
            screen_size,
            &items,
            highlight,
            ListModalOpts {
                title,
                footer,
                query: Some(query),
                notice: resume.error.as_deref(),
            },
        );
    }

    fn render_simple_modal(
        &self,
        frame: &mut Frame<'_>,
        screen_size: ratatui::layout::Rect,
        prompt_text: &str,
    ) {
        let prompt_len = prompt_text.len() as u16;
        let modal_width = (prompt_len + 6).min(screen_size.width.saturating_sub(4));
        let modal_height = 3u16;

        let modal_x = (screen_size.width.saturating_sub(modal_width)) / 2;
        let modal_y = (screen_size.height.saturating_sub(modal_height)) / 2;
        let modal_area = ratatui::layout::Rect::new(modal_x, modal_y, modal_width, modal_height);

        frame.render_widget(ratatui::widgets::Clear, modal_area);

        let modal = Paragraph::new(Line::from(Span::styled(
            prompt_text,
            Style::default().fg(Color::Reset),
        )))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Reset)),
        );

        frame.render_widget(modal, modal_area);
    }

    fn render_list_modal(
        &self,
        frame: &mut Frame<'_>,
        screen_size: ratatui::layout::Rect,
        items: &[PickerRow],
        selected: usize,
        opts: ListModalOpts<'_>,
    ) {
        let ListModalOpts {
            title,
            footer,
            query,
            notice,
        } = opts;
        let notice = notice.map(|error| format!("⚠ {error}"));
        let header = list_modal_header_lines(query, notice);
        let modal_width = opts.modal_width(items, &header, screen_size.width);
        let list_rows = items
            .iter()
            .take(LIST_MODAL_VISIBLE_ROWS)
            .map(PickerRow::line_count)
            .sum::<usize>()
            .max(1) as u16;
        let (modal_area, capacity) =
            list_modal_area(screen_size, modal_width, header.len() as u16, list_rows);
        frame.render_widget(ratatui::widgets::Clear, modal_area);

        let window = list_modal_window(items, selected, capacity);
        let block = list_modal_block(title, &window, items.len());
        let width = usize::from(modal_width.saturating_sub(2));
        let mut lines = header;
        let footer_row = lines.len().saturating_add(capacity).saturating_add(1);
        let highlight = selected.saturating_sub(window.start);
        append_list_modal_items(&mut lines, &items[window], highlight, width, capacity);
        // Pin the footer even when the next two-line item doesn't fit.
        lines.resize(footer_row, Line::default());
        lines.push(Line::styled(footer, Style::default().fg(Color::DarkGray)));
        let modal = Paragraph::new(lines).block(block);
        frame.render_widget(modal, modal_area);
    }

    /// Render the detail view overlay for the selected transcript range.
    /// Called from draw() when self.app.detail_view_open is true.
    // qual:allow(complexity, max_function_lines=197) reason: "one detail arm per transcript item kind; the surface arm delegates to push_surface_detail_lines"
    pub(super) fn render_entry_detail(entry: &TranscriptItem) -> Vec<Line<'static>> {
        let label_style = Style::default().fg(Color::DarkGray);
        let mut lines = Vec::new();

        // Same body the inline `push_field!` macro used to have, moved to
        // `runtime_note::push_detail_field` to keep this function lean.
        macro_rules! push_field {
            ($key:expr, $value:expr) => {
                runtime_note::push_detail_field(&mut lines, label_style, $key, $value)
            };
        }

        match entry {
            TranscriptItem::ToolCall {
                tool_name,
                body,
                seq,
                timestamp,
                rendered_cache: _,
                start_anchor: _,
                final_elapsed_ms,
                id,
                title,
                status,
                kind,
                locations,
                usage,
                ..
            } => {
                lines.push(Line::from(Span::styled("── tool call ──", label_style)));
                if let Some(s) = seq {
                    push_field!("seq", &s.to_string());
                }
                if let Some(ts) = timestamp {
                    push_field!("timestamp", &ts.to_rfc3339());
                }
                if let Some(i) = id {
                    push_field!("id", i);
                }
                push_field!("tool_name", tool_name);
                if let Some(k) = kind {
                    push_field!("kind", &format!("{k:?}"));
                }
                if let Some(st) = status {
                    push_field!("status", &format!("{st:?}"));
                }
                if let Some(t) = title {
                    push_field!("title", t);
                }
                if !locations.is_empty() {
                    let loc_str = crate::tool_render::format_locations(locations);
                    push_field!("locations", &loc_str);
                }
                if let Some(u) = usage {
                    push_field!("input_tokens", &u.input_tokens.to_string());
                    push_field!("output_tokens", &u.output_tokens.to_string());
                }
                if let Some(elapsed) = final_elapsed_ms {
                    push_field!("elapsed", &format!("{elapsed}ms"));
                }
                if let Some(b) = body {
                    match b {
                        crate::types::ToolCallBody::Yaml(y) => push_field!("body (yaml)", y),
                        crate::types::ToolCallBody::Markdown(m) => {
                            push_field!("body (markdown)", m)
                        }
                    }
                }
            }
            TranscriptItem::UserText {
                text,
                seq,
                timestamp,
            } => Self::push_message_detail(
                &mut lines,
                label_style,
                "── user ──",
                (text, *seq, *timestamp),
            ),
            TranscriptItem::RuntimeNote {
                text,
                seq,
                timestamp,
                ..
            } => Self::push_message_detail(
                &mut lines,
                label_style,
                "── runtime note ──",
                (text, *seq, *timestamp),
            ),
            TranscriptItem::AssistantText {
                text,
                seq,
                timestamp,
                rendered_cache: _,
            } => Self::push_message_detail(
                &mut lines,
                label_style,
                "── assistant ──",
                (text, *seq, *timestamp),
            ),
            item @ TranscriptItem::ToolResultMarkdown { .. } => {
                lines.push(Line::from(Span::styled("── tool result ──", label_style)));
                push_field!("result", item.tool_result_detail_text().unwrap_or(""));
            }
            TranscriptItem::SourceHeading(source) => {
                lines.push(Line::from(Span::styled("── source ──", label_style)));
                push_field!("source", &crate::render_helpers::source_heading(source));
            }
            TranscriptItem::CompactionMarker {
                text,
                summary_text,
                from_seq,
                to_seq,
                detail_text,
            } => {
                lines.push(Line::from(Span::styled(
                    "── compacted session ──",
                    label_style,
                )));
                push_field!("text", text);
                if !summary_text.is_empty() {
                    push_field!("summary", summary_text);
                }
                let seq_range = match (from_seq, to_seq) {
                    (Some(from), Some(to)) => format!("{from}–{to}"),
                    _ => "n/a".to_string(),
                };
                push_field!("seq_range", &seq_range);
                push_field!("detail", detail_text);
            }
            TranscriptItem::SystemText(text) => {
                lines.push(Line::from(Span::styled("── system ──", label_style)));
                push_field!("text", text);
            }
            TranscriptItem::ErrorText(text) | TranscriptItem::ToolFailure { text, .. } => {
                lines.push(Line::from(Span::styled("── error ──", label_style)));
                push_field!("error", text);
            }
            TranscriptItem::ThoughtText(text) => {
                lines.push(Line::from(Span::styled("── thinking ──", label_style)));
                push_field!("thought", text);
            }
            TranscriptItem::StatusLine(text) => {
                lines.push(Line::from(Span::styled("── status ──", label_style)));
                push_field!("status", text);
            }
            TranscriptItem::Plan(plan) => lines.extend(plan_detail_lines(plan, label_style)),
            TranscriptItem::AttachmentHeader(text) => {
                lines.push(Line::from(Span::styled("── attachment ──", label_style)));
                push_field!("text", text);
            }
            TranscriptItem::AttachmentItem(text) => {
                lines.push(Line::from(Span::styled(
                    "── attachment item ──",
                    label_style,
                )));
                push_field!("text", text);
            }
            TranscriptItem::AttachmentPreviewLine(text) => {
                lines.push(Line::from(Span::styled(
                    "── attachment preview ──",
                    label_style,
                )));
                push_field!("text", text);
            }
            TranscriptItem::MutationNotice(text) => {
                lines.push(Line::from(Span::styled("── notice ──", label_style)));
                push_field!("text", text);
            }
            item @ TranscriptItem::SubAgentSession { .. } => {
                lines.extend(render_subagent_detail(item));
            }
            TranscriptItem::MarkdownLink { text, url } => {
                lines.push(Line::from(Span::styled("── link ──", label_style)));
                push_field!("text", text);
                push_field!("url", url);
            }
            TranscriptItem::HandoffSession { agent, session_id } => {
                lines.push(Line::from(Span::styled("── handoff ──", label_style)));
                push_field!("agent", agent);
                push_field!("session_id", session_id);
            }
            TranscriptItem::UserSurface {
                surface_id,
                payload,
                resolved,
            } => push_surface_detail_lines(
                &mut lines,
                label_style,
                surface_id,
                payload,
                resolved.as_deref(),
            ),
        }
        lines
    }

    fn cid_document_entries(&self, width: u16) -> Vec<RenderedEntry> {
        let Some(view) = &self.app.doc_view else {
            return Vec::new();
        };
        if width == 0 {
            return Vec::new();
        }
        let mut entries = vec![crate::markdown_render::render_markdown(
            &view.text,
            Style::default(),
            width,
            self.code_theme.as_ref(),
        )];
        if view.links.is_empty() {
            return entries;
        }
        entries.push(RenderedEntry::from_lines(
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    "Links",
                    Style::default().add_modifier(Modifier::BOLD),
                )),
            ],
            width,
        ));
        entries.extend(view.links.iter().enumerate().map(|(index, link)| {
            let mut rendered = Self::render_markdown_link(&link.text, &link.url, width);
            if view.focused_link == Some(index) {
                rendered.reverse_style();
            }
            rendered
        }));
        entries
    }

    fn render_detail_content(
        &mut self,
        frame: &mut Frame<'_>,
        area: ratatui::layout::Rect,
        standard: Option<(Vec<Vec<Line<'static>>>, String)>,
    ) {
        if let Some((entries, _)) = standard {
            self.render_standard_detail_content(frame, area, &entries);
        } else {
            self.render_cid_document_content(frame, area);
        }
    }

    fn render_standard_detail_content(
        &mut self,
        frame: &mut Frame<'_>,
        area: ratatui::layout::Rect,
        entries: &[Vec<Line<'static>>],
    ) {
        self.app
            .detail_view_scroll
            .render(frame, area, entries, |lines| {
                let paragraph = Paragraph::new(lines.clone()).wrap(Wrap { trim: false });
                let height = paragraph.line_count(area.width);
                (height, paragraph)
            });
    }

    fn render_cid_document_content(&mut self, frame: &mut Frame<'_>, area: ratatui::layout::Rect) {
        let areas = cid_document_scroll_areas(area);
        let entries = self.cid_document_entries(areas.content.width);
        self.app
            .detail_view_scroll
            .render_in_areas(frame, areas, &entries, |entry| {
                (usize::from(entry.total_height.max(1)), entry.clone())
            });
    }

    pub(super) fn render_detail_view(
        &mut self,
        frame: &mut Frame<'_>,
        size: ratatui::layout::Rect,
    ) {
        // Clear the full area first
        frame.render_widget(ratatui::widgets::Clear, size);

        // The root detail view follows the transcript focus. Under a pending
        // interaction this is the only transcript render, so refold here too:
        // a run that grew must not leave the focus on a hidden row.
        if self.app.doc_view.is_none() && self.app.detail_view_entry.is_none() {
            self.refold_transcript();
        }

        // Split vertically: content area + footer
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(size);

        let standard_content = self
            .app
            .doc_view
            .is_none()
            .then(|| crate::detail_view::detail_view_content(&self.app));
        let title = self
            .app
            .doc_view
            .as_ref()
            .map(|view| view.title.clone())
            .or_else(|| standard_content.as_ref().map(|(_, title)| title.clone()))
            .unwrap_or_else(|| "Detail".to_string());

        // Create block with horizontal (top + bottom) borders and a title.
        //
        // Left/right borders are intentionally omitted: terminal text selection
        // of multi-line content would otherwise capture the vertical `|` border
        // glyphs on every line, polluting copied text (issue #710). Horizontal
        // borders are kept — the top border anchors the title and the bottom
        // border separates the content from the footer — without affecting
        // multi-line copy, since they never appear inside the selected lines.
        let block = Block::default()
            .borders(Borders::TOP | Borders::BOTTOM)
            .title(title.as_str());

        // Get inner area for content
        let inner_area = block.inner(chunks[0]);

        // Render the block into the content chunk
        frame.render_widget(block, chunks[0]);

        self.render_detail_content(frame, inner_area, standard_content);

        // Clamp position to the freshly-updated last_max_position
        self.app.detail_view_scroll.position = self
            .app
            .detail_view_scroll
            .position
            .min(self.app.detail_view_scroll.last_max_position);

        self.render_detail_footer(frame, chunks[1]);
        self.render_pending_attachment_confirmation(frame, size);
    }

    fn render_detail_footer(&self, frame: &mut Frame<'_>, area: Rect) {
        // Render footer. The notice (shown only for the root-transcript
        // footer) uses a brighter color than the dim hint legend.
        let footer_text = crate::detail_view::detail_view_footer_text(&self.app);
        let showing_notice = self.app.doc_view.is_none()
            && self.app.detail_view_entry.is_none()
            && self.app.footer_notice_text().is_some();
        let footer_color = if showing_notice {
            Color::Yellow
        } else {
            Color::DarkGray
        };
        let footer = Paragraph::new(footer_text).style(Style::default().fg(footer_color));
        frame.render_widget(footer, area);
    }

    fn render_pending_attachment_confirmation(&self, frame: &mut Frame<'_>, size: Rect) {
        if self.app.pending_attachment_view.confirming_delete {
            self.render_simple_modal(frame, size, "Remove pending attachment? [y/N]");
        }
    }

    /// Fold the transcript and read the selected range for one frame.
    fn frame_selection(&mut self) -> FrameSelection {
        let fold = self.refold_transcript();
        let range = self.app.transcript_focus.map(|f| {
            let anchor = self.app.transcript_selection_anchor.unwrap_or(f);
            anchor.min(f)..=anchor.max(f)
        });
        FrameSelection { fold, range }
    }

    /// Fold the transcript for a frame or keypress. A focus or selection anchor on a
    /// row that a growing run just folded away moves to the run's folded row,
    /// so the highlight, footer count, detail view and actions stay on it.
    pub(super) fn refold_transcript(&mut self) -> crate::tool_fold::TranscriptFold {
        let fold = crate::tool_fold::TranscriptFold::compute(&self.app.transcript);
        for index in [
            &mut self.app.transcript_focus,
            &mut self.app.transcript_selection_anchor,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(stand_in) = fold.stand_in(*index) {
                *index = stand_in;
            }
        }
        fold
    }

    /// Build the rendered transcript entries for the given viewport width, applying
    /// cache invalidation, per-item render, and selection highlighting. Called from
    /// both the main view and the browsing view so the logic lives in one place.
    fn prepare_transcript_entries(
        &mut self,
        width: u16,
        show_seq: bool,
        show_ts: bool,
        use_utc: bool,
        selection: &FrameSelection,
    ) -> Vec<RenderedEntry> {
        // Invalidate caches when the viewport width changes.
        if Some(width) != self.app.cache_valid_width {
            for item in &mut self.app.transcript {
                match item {
                    TranscriptItem::AssistantText { rendered_cache, .. } => *rendered_cache = None,
                    TranscriptItem::ToolResultMarkdown { rendered_cache, .. } => {
                        *rendered_cache = None
                    }
                    TranscriptItem::ToolCall { rendered_cache, .. } => *rendered_cache = None,
                    _ => {}
                }
            }
            self.app.cache_valid_width = Some(width);
        }

        if self.app.transcript.is_empty() {
            return vec![RenderedEntry::from_lines(
                vec![Line::from(Span::raw(""))],
                width,
            )];
        }

        // The open streaming run is always the trailing item; skip its render
        // cache so in-progress text repaints each frame.
        let streaming_idx = self
            .app
            .streaming_open
            .then(|| self.app.transcript.len().checked_sub(1))
            .flatten();
        self.app
            .transcript
            .iter_mut()
            .enumerate()
            .map(|(i, entry)| {
                // Earlier members of a folded run keep their slot at zero
                // height so item indices stay aligned with the transcript.
                if selection.fold.is_hidden(i) {
                    return RenderedEntry::default();
                }
                let mut rendered = Self::render_entry(
                    entry,
                    show_seq,
                    show_ts,
                    use_utc,
                    width,
                    RenderEntryState::new(Some(i) == streaming_idx, self.app.spinner_index)
                        .with_fold_count(selection.fold.count_at(i)),
                    self.code_theme.as_ref(),
                );
                if let Some(range) = &selection.range {
                    if range.contains(&i) {
                        rendered.reverse_style();
                    }
                }
                rendered
            })
            .collect()
    }

    pub(super) fn render_browsing_view(
        &mut self,
        frame: &mut Frame<'_>,
        size: ratatui::layout::Rect,
    ) {
        // Clear the full area first
        frame.render_widget(ratatui::widgets::Clear, size);

        // Split vertically: content area + footer (2 rows)
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(2)])
            .split(size);

        let show_seq = self.app.show_sequence_numbers;
        let show_ts = self.app.show_timestamps;
        let use_utc = self.app.use_utc_timestamps;
        let selection = self.frame_selection();

        if self.app.scroll_to_focused_item {
            if let Some(focus) = self.app.transcript_focus {
                // Prime the browsing-view height cache from the main scroll state so that
                // scroll_position_to_show_item has accurate per-item heights even on the
                // very first render of the browsing overlay (before it has rendered anything
                // itself). Without this, the cache defaults to height=1 per item, producing
                // a wildly incorrect scroll position for multi-line transcript items.
                self.app
                    .browsing_view_scroll
                    .copy_height_cache_from(&self.app.scroll_state);
                let position = self.app.browsing_view_scroll.scroll_position_to_show_item(
                    focus,
                    chunks[0].width,
                    chunks[0].height as usize,
                    self.app.transcript.len(),
                );
                self.app.browsing_view_scroll.position = position;
            }
            self.app.scroll_to_focused_item = false;
        }

        let transcript_entries = self.prepare_transcript_entries(
            chunks[0].width,
            show_seq,
            show_ts,
            use_utc,
            &selection,
        );

        self.app
            .browsing_view_scroll
            .render(frame, chunks[0], &transcript_entries, |entry| {
                (entry.total_height as usize, entry.clone())
            });

        // Clamp position to the freshly-updated last_max_position
        self.app.browsing_view_scroll.position = self
            .app
            .browsing_view_scroll
            .position
            .min(self.app.browsing_view_scroll.last_max_position);

        self.render_browsing_footer(frame, chunks[1], &selection.fold);
    }

    fn render_browsing_footer(
        &self,
        frame: &mut Frame<'_>,
        area: ratatui::layout::Rect,
        fold: &crate::tool_fold::TranscriptFold,
    ) {
        // Count navigable items and find display index
        let mut navigable_count = 0;
        let mut display_idx = 0;
        for i in 0..self.app.transcript.len() {
            if fold.is_navigable(&self.app.transcript, i) {
                navigable_count += 1;
                if Some(i) == self.app.transcript_focus {
                    display_idx = navigable_count;
                }
            }
        }

        // Split footer into two rows
        let footer_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Length(1)])
            .split(area);

        let counter_text = format!(" Item {} of {} (navigable)", display_idx, navigable_count);
        let counter_para = Paragraph::new(counter_text).style(Style::default().fg(Color::DarkGray));
        frame.render_widget(counter_para, footer_chunks[0]);

        // A notice replaces the hint legend and uses a brighter color so
        // refusals stand out from the dim hints.
        let (shortcuts_text, color) = match self.app.footer_notice_text() {
            Some(notice) => (format!(" {notice}"), Color::Yellow),
            None => (
                " ↑↓/browse  ENTER/view raw  e/edit  d/delete  r/rewind  c/copy  ESC/close"
                    .to_string(),
                Color::DarkGray,
            ),
        };
        let shortcuts_para = Paragraph::new(shortcuts_text).style(Style::default().fg(color));
        frame.render_widget(shortcuts_para, footer_chunks[1]);
    }
}

/// Detail-view lines for one surface row (render_entry_detail's surface arm).
fn push_surface_detail_lines(
    lines: &mut Vec<Line<'static>>,
    label_style: Style,
    surface_id: &str,
    payload: &serde_json::Value,
    resolved: Option<&str>,
) {
    lines.push(Line::from(Span::styled("── surface ──", label_style)));
    runtime_note::push_detail_field(
        lines,
        label_style,
        "headline",
        &crate::surfaces::surface_headline(payload),
    );
    runtime_note::push_detail_field(lines, label_style, "surface_id", surface_id);
    if let Some(resolved) = resolved {
        runtime_note::push_detail_field(lines, label_style, "answered", resolved);
    }
}

pub(crate) fn cid_document_scroll_areas(
    inner_area: ratatui::layout::Rect,
) -> ratatui_widget_scrolling::ScrollAreas {
    if inner_area.is_empty() {
        return ratatui_widget_scrolling::ScrollAreas {
            content: ratatui::layout::Rect::new(inner_area.x, inner_area.y, 0, 0),
            scrollbar: None,
        };
    }

    let top_margin = u16::from(inner_area.height >= 2);
    let content_y = inner_area.y + top_margin;
    let content_height = inner_area.height - top_margin;

    // Reserve the rightmost column for overflow scrollbar chrome outside the
    // blank right margin whenever at least one content column still fits.
    let (scrollbar, usable_width) = if inner_area.width >= 2 {
        (
            Some(ratatui::layout::Rect::new(
                inner_area.right() - 1,
                content_y,
                1,
                content_height,
            )),
            inner_area.width - 1,
        )
    } else {
        (None, inner_area.width)
    };

    let (left_margin, right_margin) = match usable_width {
        0 | 1 => (0, 0),
        2 => (1, 0),
        3 | 4 => (1, 1),
        _ => (2, 2),
    };
    let content_width = usable_width - left_margin - right_margin;

    ratatui_widget_scrolling::ScrollAreas {
        content: ratatui::layout::Rect::new(
            inner_area.x + left_margin,
            content_y,
            content_width,
            content_height,
        ),
        scrollbar,
    }
}

impl ListModalOpts<'_> {
    fn modal_width(&self, items: &[PickerRow], header: &[Line<'_>], screen_width: u16) -> u16 {
        const MARGIN: usize = 4;
        const BORDERS: usize = 2;
        let widest = items
            .iter()
            .flat_map(PickerRow::text_lines)
            .map(UnicodeWidthStr::width)
            .max()
            .unwrap_or(0);
        let header_width = header.iter().map(Line::width).max().unwrap_or(0);
        let content = (widest + BORDERS)
            .max(header_width)
            .max(self.title.len())
            .max(self.footer.len());
        (content + MARGIN).min(usize::from(screen_width).saturating_sub(MARGIN)) as u16
    }
}

fn list_modal_area(
    screen_size: Rect,
    modal_width: u16,
    header_rows: u16,
    list_rows: u16,
) -> (Rect, usize) {
    const LIST_MODAL_OUTER_MARGIN: u16 = 4;
    let fixed_rows = LIST_MODAL_CHROME_ROWS + header_rows;

    // Give up the outer margins before clipping the selected session.
    let available = screen_size
        .height
        .saturating_sub(LIST_MODAL_OUTER_MARGIN)
        .max(fixed_rows + 2);
    let modal_height = (list_rows + fixed_rows)
        .min(available)
        .min(screen_size.height);
    let capacity = usize::from(modal_height.saturating_sub(fixed_rows).max(1));

    let modal_x = (screen_size.width.saturating_sub(modal_width)) / 2;
    let modal_y = (screen_size.height.saturating_sub(modal_height)) / 2;
    let modal_area = Rect::new(modal_x, modal_y, modal_width, modal_height);

    (modal_area, capacity)
}

/// The main region and the bottom one, `height` rows high. The main region keeps
/// a row unless the bottom one needs the whole screen.
fn split_bottom(screen: Rect, height: u16) -> [Rect; 2] {
    Layout::vertical([
        Constraint::Min(u16::from(height < screen.height)),
        Constraint::Length(height),
    ])
    .areas(screen)
}

fn list_modal_block<'a>(
    title: &'a str,
    window: &std::ops::Range<usize>,
    count: usize,
) -> Block<'a> {
    crate::interaction_confirmation::more_titles(Block::bordered().title(title), window, count)
}

/// One logical picker row. Selection, navigation and scrolling treat both
/// lines as a unit, even when single-line entries surround a session.
#[derive(Debug)]
pub(crate) struct PickerRow {
    pub(crate) heading: String,
    detail: Option<String>,
}

impl PickerRow {
    fn plain(heading: impl Into<String>) -> Self {
        Self {
            heading: heading.into(),
            detail: None,
        }
    }

    fn session(
        session: &harnx_runtime::config::SessionMeta,
        agent: Option<&str>,
        matched: bool,
    ) -> Self {
        let indent = if agent.is_some() { "  " } else { "" };
        let marker = if matched { SESSION_MATCH_MARKER } else { "" };
        Self {
            heading: format!("{indent}{marker}{}", session.picker_heading(agent)),
            detail: session
                .picker_context_label()
                .map(|context| format!("{indent}  {context}")),
        }
    }

    fn text_lines(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.heading.as_str()).chain(self.detail.as_deref())
    }

    fn line_count(&self) -> usize {
        1 + usize::from(self.detail.is_some())
    }
}

/// The session picker always includes "New session", so only an empty
/// agent search can reach the placeholder.
// qual:allow(iosp) — apply the same selection style and width to both lines in one pass over visible items.
fn append_list_modal_items(
    lines: &mut Vec<Line<'static>>,
    items: &[PickerRow],
    selected: usize,
    width: usize,
    capacity: usize,
) {
    if items.is_empty() {
        lines.push(Line::styled(
            "No matches",
            Style::default().fg(Color::DarkGray),
        ));
    }
    for (i, item) in items.iter().enumerate() {
        let style = if i == selected {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        for line in item.text_lines().take(capacity) {
            lines.push(Line::styled(truncate_display_str(line, width), style));
        }
    }
}

/// Session-picker rows: an optional error line, "New session", then one
/// row per session with the match marker where it applies.
pub(crate) fn session_picker_items(
    sessions: &[harnx_runtime::config::SessionMeta],
    error: Option<&str>,
    match_context: Option<&harnx_runtime::config::PickerQueryContext>,
) -> Vec<PickerRow> {
    // The error line goes first so an unreachable cluster stays visible.
    let error_row = error.map(|err| PickerRow::plain(format!("⚠ {err}")));
    error_row
        .into_iter()
        .chain(std::iter::once(PickerRow::plain("✦ New session")))
        .chain(sessions.iter().map(|s| session_row_label(s, match_context)))
        .collect()
}

/// Rows a list modal shows at once.
const LIST_MODAL_VISIBLE_ROWS: usize = 10;
/// Rows kept above the selection while scrolling, when there are enough.
const LIST_MODAL_ROWS_ABOVE_SELECTION: usize = 4;

/// Lines of a list modal besides its header and item rows: two borders,
/// the spacer above the footer and the footer.
const LIST_MODAL_CHROME_ROWS: u16 = 4;

/// Reserve the selection first, then give it up to four preceding items.
/// Fill below it and backfill above when we reach the end of the list.
/// With only one line available, show just the selected heading.
fn list_modal_window(
    items: &[PickerRow],
    selected: usize,
    capacity: usize,
) -> std::ops::Range<usize> {
    let Some(item) = items.get(selected) else {
        return 0..0;
    };
    let mut window = selected..selected + 1;
    let mut remaining = capacity.saturating_sub(item.line_count());
    while remaining > 0 {
        let above = window
            .start
            .checked_sub(1)
            .filter(|&i| items[i].line_count() <= remaining);
        let below = items
            .get(window.end)
            .filter(|row| row.line_count() <= remaining);
        if let Some(i) = above.filter(|_| {
            below.is_none() || selected - window.start < LIST_MODAL_ROWS_ABOVE_SELECTION
        }) {
            window.start = i;
            remaining -= items[i].line_count();
        } else if let Some(row) = below {
            window.end += 1;
            remaining -= row.line_count();
        } else {
            break;
        }
    }
    window
}

/// Fixed lines above a list modal's scrolled rows: the search row (with
/// its spacer) and the notice. Neither scrolls with the selection.
fn list_modal_header_lines(query: Option<&str>, notice: Option<String>) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    // Search input row with magnifying-glass icon and simulated cursor.
    if let Some(q) = query {
        lines.push(Line::from(vec![
            Span::styled("🔍 ", Style::default().fg(Color::Yellow)),
            Span::styled(q.to_string(), Style::default().fg(Color::Reset)),
            Span::styled("█", Style::default().fg(Color::Yellow)),
        ]));
        lines.push(Line::from(""));
    }
    if let Some(notice) = notice {
        lines.push(Line::from(Span::styled(
            notice,
            Style::default().fg(Color::Red),
        )));
    }
    lines
}

/// Agent-picker row text and the display index of the selected row. With
/// resume suggestions, both sections are headed and their rows indented;
/// without them the rows are the plain agent names.
pub(crate) fn agent_picker_items(
    agents: &[String],
    resume: &crate::types::ResumeSection,
    query: &str,
    selected: usize,
) -> (Vec<PickerRow>, usize) {
    use crate::types::AgentPickerRow;
    let rows = ModalState::agent_picker_rows(agents, resume, query);
    let sectioned = rows
        .iter()
        .any(|row| matches!(row, AgentPickerRow::Header(_)));
    let indent = if sectioned { "  " } else { "" };
    // Past the last row (nothing highlighted) unless `selected` exists.
    let mut highlight = rows.len();
    let mut selectable = 0;
    let mut items = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        if row.item().is_some() {
            if selectable == selected {
                highlight = index;
            }
            selectable += 1;
        }
        items.push(match row {
            AgentPickerRow::Header(header) => PickerRow::plain(*header),
            AgentPickerRow::Resume(candidate) => {
                PickerRow::session(&candidate.session, Some(&candidate.display), true)
            }
            AgentPickerRow::Agent(name) => PickerRow::plain(format!("{indent}{name}")),
        });
    }
    (items, highlight)
}

/// Prefix for picker rows whose session matches the current folder or
/// repo+branch. Distinct from the `●` unread marker in `picker_label`.
pub(crate) const SESSION_MATCH_MARKER: &str = "◆ ";

/// Picker row text for `session`: its label, prefixed with
/// [`SESSION_MATCH_MARKER`] when it matches `match_context`. The context is
/// the one stored with the listing, so rendering never observes git state.
pub(crate) fn session_row_label(
    session: &harnx_runtime::config::SessionMeta,
    match_context: Option<&harnx_runtime::config::PickerQueryContext>,
) -> PickerRow {
    let matched = match_context
        .is_some_and(|context| harnx_runtime::config::session_matches_context(session, context));
    PickerRow::session(session, None, matched)
}

pub(crate) fn session_picker_highlight_index(selected: usize, has_error: bool) -> usize {
    if has_error {
        selected + 1
    } else {
        selected
    }
}

fn truncate_display_str(s: &str, max_width: usize) -> String {
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    if max_width <= 1 {
        return "…".to_string();
    }
    let budget = max_width - 1;
    let mut current_width = 0;
    let mut result = String::new();
    for ch in s.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + ch_width > budget {
            break;
        }
        result.push(ch);
        current_width += ch_width;
    }
    result.push('…');
    result
}

/// One frame's folded transcript and selected item range.
struct FrameSelection {
    fold: crate::tool_fold::TranscriptFold,
    range: Option<std::ops::RangeInclusive<usize>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_modal_window_fits_clamped_height() {
        let mut rows: Vec<_> = (0..10).map(|_| PickerRow::plain("agent")).collect();
        assert_eq!(list_modal_window(&rows, 9, 6), 4..10);
        assert_eq!(list_modal_window(&rows, 7, 1), 7..8);
        assert_eq!(list_modal_window(&rows[..3], 2, 6), 0..3);

        for row in &mut rows[1..6] {
            row.detail = Some("context".into());
        }
        assert_eq!(list_modal_window(&rows, 5, 6), 3..6);
        assert_eq!(list_modal_window(&rows, 5, 3), 5..7);
        assert_eq!(list_modal_window(&rows, 5, 1), 5..6);
        assert_eq!(list_modal_window(&rows, 9, 6), 5..10);
    }

    #[test]
    fn test_session_picker_highlight_index() {
        // - error: Some, selected: 0 → highlighted display row is "✦ New session" (display index 1), NOT the ⚠ error row (index 0).
        assert_eq!(session_picker_highlight_index(0, true), 1);
        // - error: Some, selected: 1 → highlighted display row is the first session (display index 2).
        assert_eq!(session_picker_highlight_index(1, true), 2);
        // - error: None, selected: 0 → highlighted row is "New session" (display index 0).
        assert_eq!(session_picker_highlight_index(0, false), 0);
    }

    #[test]
    fn cid_document_scroll_areas_margins_and_tiny_fallback() {
        use ratatui::layout::Rect;
        use ratatui_widget_scrolling::ScrollAreas;

        // Zero-sized or height-0 inner area yields empty content and no scrollbar.
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 0, 0, 0)),
            ScrollAreas {
                content: Rect::new(0, 0, 0, 0),
                scrollbar: None,
            }
        );
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 20, 0)),
            ScrollAreas {
                content: Rect::new(0, 1, 0, 0),
                scrollbar: None,
            }
        );

        // Width 1 cannot hold content + separate scrollbar: hide chrome, keep content.
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 1, 1)),
            ScrollAreas {
                content: Rect::new(0, 1, 1, 1),
                scrollbar: None,
            }
        );

        // Width 2..5 shrink margins first while retaining content >= 1 and rightmost chrome.
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 2, 2)),
            ScrollAreas {
                content: Rect::new(0, 2, 1, 1),
                scrollbar: Some(Rect::new(1, 2, 1, 1)),
            }
        );
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 3, 4)),
            ScrollAreas {
                content: Rect::new(1, 2, 1, 3),
                scrollbar: Some(Rect::new(2, 2, 1, 3)),
            }
        );
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 4, 4)),
            ScrollAreas {
                content: Rect::new(1, 2, 1, 3),
                scrollbar: Some(Rect::new(3, 2, 1, 3)),
            }
        );
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 5, 4)),
            ScrollAreas {
                content: Rect::new(1, 2, 2, 3),
                scrollbar: Some(Rect::new(4, 2, 1, 3)),
            }
        );

        // Width >= 6 gets 2 left blank cols, content >= 1, 2 right blank cols, 1 outer scrollbar.
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 6, 4)),
            ScrollAreas {
                content: Rect::new(2, 2, 1, 3),
                scrollbar: Some(Rect::new(5, 2, 1, 3)),
            }
        );
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 80, 21)),
            ScrollAreas {
                content: Rect::new(2, 2, 75, 20),
                scrollbar: Some(Rect::new(79, 2, 1, 20)),
            }
        );
        // Wide viewports do not cap width.
        assert_eq!(
            cid_document_scroll_areas(Rect::new(0, 1, 140, 27)),
            ScrollAreas {
                content: Rect::new(2, 2, 135, 26),
                scrollbar: Some(Rect::new(139, 2, 1, 26)),
            }
        );
    }
}
