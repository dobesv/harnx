//! Rendering of the interaction tray: modal geometry and body lines.

use super::{footer::interaction_footer, InteractionModal, PendingConfirmation, Tui};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

const NOTE_HEIGHT: u16 = 3;
const BORDERS_HEIGHT: usize = 2;
pub(crate) const MIN_MODAL_HEIGHT: u16 = 6;
const A2UI_BODY_COLUMNS: u16 = 80;
/// Index of the URL in [`url_body_lines`].
const URL_LINE: usize = 2;

// qual:allow(coupling, oi) reason: "Rendering and key handling extend the shared TUI, following the existing per-concern modules."
impl Tui {
    pub(crate) fn interaction_modal_height(&self, width: u16, state: &InteractionModal) -> u16 {
        let body_width = width.saturating_sub(2).max(1);
        let height = Paragraph::new(interaction_body(state))
            .wrap(super::MODAL_WRAP)
            .line_count(body_width);
        let footer = interaction_footer(
            state,
            self.interactions.read_error.as_deref(),
            self.app.footer_notice_text(),
        );
        let footer_height = Paragraph::new(footer)
            .wrap(Wrap { trim: false })
            .line_count(body_width);
        u16::try_from(
            height
                .saturating_add(footer_height)
                .saturating_add(usize::from(note_height(state)) + BORDERS_HEIGHT),
        )
        .unwrap_or(u16::MAX)
    }

    pub(crate) fn render_interaction_modal(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        state: &mut InteractionModal,
    ) {
        let is_url = is_url(state);
        let note_area = super::render_modal(
            frame,
            area,
            super::ModalParts {
                title: if state.child.is_some() {
                    "Child confirmation"
                } else if state.a2ui.is_some() || is_url {
                    "Interaction"
                } else {
                    "Middleware confirmation"
                },
                body: interaction_body(state),
                link: is_url.then(|| super::BodyLink {
                    line: URL_LINE,
                    url: url(&state.pending),
                }),
                footer: interaction_footer(
                    state,
                    self.interactions.read_error.as_deref(),
                    self.app.footer_notice_text(),
                )
                .into(),
                note_height: note_height(state),
            },
            &mut state.scroll,
        );
        let note_focused = state
            .a2ui
            .as_ref()
            .is_some_and(|f| f.focus == super::a2ui::FocusTarget::Note);
        if !is_url {
            super::render_note_area(
                frame,
                note_area,
                &mut state.note,
                note_focused,
                "Note (optional)",
            );
        }
    }
}

pub(crate) fn is_url(state: &InteractionModal) -> bool {
    state.a2ui.is_none() && state.pending.kind == "url"
}

/// `url` interactions carry no note (decision 6: the stored response is the
/// action alone), so their modal shows no note area.
fn note_height(state: &InteractionModal) -> u16 {
    if is_url(state) {
        0
    } else {
        NOTE_HEIGHT
    }
}

fn interaction_body(state: &InteractionModal) -> Vec<Line<'static>> {
    if let Some(form) = &state.a2ui {
        let mut lines = super::a2ui_render::render_form_lines(form, A2UI_BODY_COLUMNS);
        lines.extend(more_pending_lines(state));
        return lines;
    }
    if is_url(state) {
        return url_body_lines(state);
    }
    confirm_body_lines(state)
}

/// `2 more pending; shown one at a time.` — only one request is ever on
/// screen; this says how many queue behind it.
fn more_pending_lines(state: &InteractionModal) -> Vec<Line<'static>> {
    if state.pending.pending_count == 0 {
        return Vec::new();
    }
    vec![
        Line::from(""),
        Line::from(format!(
            "{} more pending; shown one at a time.",
            state.pending.pending_count
        )),
    ]
}

fn url_body_lines(state: &InteractionModal) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(state.pending.message.clone()),
        Line::from(""),
        Line::from(url(&state.pending).to_string()),
    ];
    lines.extend(more_pending_lines(state));
    lines
}

fn url(pending: &PendingConfirmation) -> &str {
    pending
        .payload
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

fn confirm_body_lines(state: &InteractionModal) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(state.pending.message.clone())];
    if state.pending.kind != "confirm" {
        lines.push(Line::from(format!(
            "Interaction kind '{}' is not supported by this client. Deny only.",
            state.pending.kind
        )));
    }
    lines.extend(more_pending_lines(state));
    // Literal text, not markdown: a confirm message cannot add links or actions.
    lines
        .into_iter()
        .flat_map(|line| {
            line.to_string()
                .split('\n')
                .map(|part| Line::from(part.to_string()))
                .collect::<Vec<_>>()
        })
        .collect()
}
