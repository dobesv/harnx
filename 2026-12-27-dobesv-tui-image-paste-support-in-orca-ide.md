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

- Delivered PR 1 of 1: branch dobesv/tui-image-paste-support-in-orca-ide, head 08778c0819c5517a6a37cfc6fdad8bb16a278afc, https://github.com/dobesv/harnx/compare/main...dobesv/tui-image-paste-support-in-orca-ide?expand=1. Aristarchus approved. Not tested by hand inside Orca.
