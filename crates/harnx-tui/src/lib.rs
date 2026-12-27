//! harnx-tui — interactive terminal UI front-end for the harnx agent
//! harness (plan P49, β+ progressive peel finale). Extracted from
//! `harnx::tui`. Binds ratatui-based rendering to harnx-runtime's
//! Config/Input/Client/tool and dispatches via AgentEventSink.

pub mod agent_event_sink;
mod agent_events;
mod assistant_render;
mod assistant_transcript;
mod attachment_picker;
mod cancellation;
mod event_isolation;
pub mod event_source;
mod exit_confirmation;
mod history_work;
pub mod hyperlink;
pub mod input;
mod input_attachments;
mod input_commands;
mod input_modal;
mod interaction_confirmation;
pub mod lifecycle;
pub mod markdown_render;
mod pasted_images;
mod pending_attachments;
pub mod prompt;
pub mod render;
pub mod render_helpers;
mod session_activity;
mod session_file;
mod session_history_loader;
mod session_overlay;
mod subagent_failure;
mod subagent_monitor;
mod subagent_progress;
mod subagent_rebuild;
mod subagent_render;
mod subagent_rows;
mod subagent_sessions;
mod subagent_transcript;
mod surfaces;
pub mod terminal;
pub mod terminal_status;
pub mod test_utils;
mod tool_confirmation;
mod tool_fold;
pub(crate) mod tool_render;
mod tool_transcript;
pub mod types;

mod compaction_history;
mod completion;
mod credentials;
mod detail_view;
mod operator_tools;
mod remote_session;
mod resume_candidates;

#[cfg(test)]
mod tests;

pub use types::TranscriptItem;
pub use types::Tui;

/// Strip ANSI escape sequences from a string for safe display in the TUI.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if c.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if c == '\x07' || c == '\x1b' {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}
