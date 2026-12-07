# Move attachment picker off Ctrl+A

## Summary
In the harnx TUI, `Ctrl+A` opened the external attachment picker, shadowing the standard Emacs/readline "move to start of line" shortcut (`CursorMove::Head`) in the input editor. This plan rebinds the picker to `Ctrl+O`, restores `Ctrl+A` to line-start navigation, updates user-facing hints and documentation, adds a changeset, and strengthens tests.

## Issue
https://github.com/dobesv/harnx/issues/3297

## Goals and Non-Goals
- **R1:** In the input editor, `Ctrl+A` moves the cursor to the start of the current line (`ratatui-textarea`'s `CursorMove::Head`) and never opens the attachment picker.
- **R2:** `Ctrl+O` opens the picker with identical behavior to the previous `Ctrl+A` binding (`pick_attachment_files()`, terminal suspend/restore hooks, and queued-message handling).
- **R3:** The pending-attachments hint and live documentation name `Ctrl+O`.
- **R4:** A regression test fails if `Ctrl+A` ever opens the picker again.
- **Non-goals:** Configurable keymaps (including the unused `Config.keybindings` / `HARNX_KEYBINDINGS`), opening the picker via bare `.attach`, changing picker behavior, or editing the historical `CHANGELOG.md` entry.

## Context and Design
- **Root cause:** In `crates/harnx-tui/src/input.rs` (`Tui::handle_key`), `(KeyCode::Char('a'), KeyModifiers::CONTROL) => self.pick_attachment_files().await` ran before the fallthrough to `handle_draft_key`, which forwards keys to `self.app.input.input(...)` (`ratatui_textarea::TextArea`).
- **Replacement key:** `Ctrl+O` was chosen because it is unbound in both `ratatui-textarea` 0.9.4 and the TUI, does not conflict with line-editing commands, avoids terminal control/suspend issues under raw mode, and avoids macOS Option-key or kitty-protocol ambiguities that affect alternatives (`Ctrl+T`, `Ctrl+L`, `Ctrl+G`, `Ctrl+S`, `Ctrl+Q`, `Ctrl+Z`, `Ctrl+I/M/H/[`, `Alt+A`, `Ctrl+Shift+A`).
- **Queued message behavior:** `Ctrl+A` routes through `handle_draft_key`, so like `Home` and arrow keys it unqueues a queued message back into the draft while moving the cursor to column 0. `Ctrl+O` preserves a queued message when the picker fails or is cancelled, and clears it only when files are attached.
- **UI and docs updated:**
  - `crates/harnx-tui/src/pending_attachments.rs` hint changed to `"↑ select · Ctrl+O attach"`.
  - `docs/tui-guide.md` and `docs/environment-variables.md` updated from `Ctrl+A` to `Ctrl+O`.
  - `.changeset/tui-attachment-picker-ctrl-o.md` added (`harnx: patch`).
  - `CHANGELOG.md` left untouched.

## Tasks
- [x] T1: Rebind the picker to Ctrl+O, restore Ctrl+A, update references, tests and the changeset (closed)

## Decisions and learnings
- **Decisions:**
  - Rebind the external attachment picker from `Ctrl+A` to `Ctrl+O` while keeping hardcoded `match (key.code, key.modifiers)` arms rather than introducing a keymap configuration layer.
  - Keep `Ctrl+A` consistent with `Home` and arrow keys for queued messages via `handle_draft_key`.
- **Implementation notes:**
  - Workspace builds in this environment require `PROTOC=/usr/bin/protoc` due to a `noexec` cargo registry mount.
  - Because queueing retains the draft text in the editor, unqueueing clears both `app.pending_message` and `shared_pending_message` while keeping the editor text intact.
  - Added portable regression test `ctrl_a_moves_to_line_start_and_never_opens_the_picker`, and strengthened the Unix-only picker tests (`attachment_picker_hotkey_restores_terminal_hooks_and_keeps_original_file` and `failed_or_cancelled_picker_preserves_a_queued_message`) using `tui_before_editor` hook launch counts (proving the picker was reached 1/2/3 times) and checking both local and shared pending-message state.
  - Review follow-up strengthened `failed_or_cancelled_picker_preserves_a_queued_message` to assert exact transcript error messages for missing/failed file attachments and verify cancellation (`exit 130`) emits no extra error, with `transcript_errors` gated by `#[cfg(unix)]`.
- **Verification & review:**
  - Initial pass: `cargo fmt`, `cargo clippy`, workspace build, `cargo xtask affected` under `cargo nextest` (5,619 passed across `harnx`, `harnx-a2a-server`, `harnx-runtime`, `harnx-tui`), 20x stress run of the 3 picker/shortcut tests, quality gate (0 added findings), and `python3 scripts/check_changesets.py` all passed; code review approved (an optional suggestion to assert `"Ctrl+O attach"` in a render test was deferred).
  - Follow-up verification: `cargo fmt --all --check`, `cargo clippy -p harnx-tui --all-targets -- -D warnings`, `cargo nextest run -p harnx-tui -E 'test(/pending_attachment_tests/)'` (10 passed), and `git diff --check` all passed; code review approved.
