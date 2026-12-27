# TUI: attach images pasted as file paths

# Goal
Pasting an image in Orca attaches it to the next TUI message, as Codex and Claude Code do.

## Repository Knowledge
- Orca (`stablyai/orca`, `terminal-clipboard-paste.ts`, `clipboard-image-temp-file.ts`) saves the clipboard image as `<tmp>/orca-paste-<ms>-<uuid>.png` and sends the raw path as a forced bracketed paste.
- `Tui::handle_paste` (`crates/harnx-tui/src/input_attachments.rs`) inserts short pastes inline, so the agent receives only a path its sandbox can't read.
- `Tui::attach_input_file` already copies a file into the pending attachments; `harnx-runtime/src/config/input.rs` sends png/jpg/jpeg/webp/gif attachments as image parts.
- Issue #1044 (web paste) is separate. No parallel PR found.

## Tasks
### PR 1
1. When a whole paste is one or more absolute paths (raw, or shell-quoted) of existing files with a supported image extension, attach them instead of inserting text. Anything else keeps current behavior. Include tests, TUI guide, changeset.

## Decisions and learnings

No notes recorded.
