# TUI: markdown rendering breaks up bare links in bulleted lists

# Goal
Fix issue #3594: TUI markdown renderer splits bare URLs (autolinks) across lines with inserted indentation whitespace (e.g. in bulleted lists), and bare URLs are not included/selectable in the footer link list after markdown blocks.

Desired behavior:
- Bare URLs (GFM autolink literals like `https://...` in text) are parsed as links with URL as both text and target.
- Rendered so wrapping doesn't insert whitespace inside the URL (copy/paste and terminal link detection work; prefer OSC 8 hyperlinks if the renderer already uses them).
- Bare URLs appear in the selectable link list after markdown blocks (arrow-key selection).

## Repository Knowledge
See `repository-knowledge` note (pytheas). Key: `crates/harnx-tui/src/markdown_render.rs` — pulldown-cmark 0.13 has no GFM autolink-literal option, bare URLs arrive as `Event::Text`; `wrap_spans` uses textwrap (breaks URLs at `/ ? -`), `wrap_prefixed_spans` prepends list `cont_prefix` to continuation lines; links collected in `finish_link_end` -> `ExtractedLink` -> `extract_markdown_links` -> `TranscriptItem::MarkdownLink`.

## Steps
1. (hephaestus) Detect bare URLs in text events, style + collect as links; keep URLs unbroken/no inserted whitespace on wrap; tests; changeset.
2. Pre-submit checks, Aristarchus review, delivery.

## Tasks

No tasks recorded.

## Decisions and learnings

### Repository conventions (pytheas)

- **Workspace & Async**: Rust workspace, Tokio async I/O, NATS between frontends/workers/tool servers. Toolchain pinned in `rust-toolchain.toml`; shared dependency versions in root `Cargo.toml`.
- **Shared rules**:
  - Use `anyhow::Result` / `anyhow::bail!` and async Tokio I/O. Preserve license headers (MIT OR Apache-2.0).
  - Keep dependency versions in workspace `Cargo.toml` and follow existing crate boundaries.
  - Call `Value::sort_all_objects()` before hashing JSON for semantic comparison (`serde_json/preserve_order` enabled).
  - Durable `SessionLogEntry` variants are protocol changes (deploy readers before writers). `TranscriptItem` is TUI-local (not serialized to NATS).
  - Add a changeset (`.changeset/*.md`) for user-visible behavior changes; never edit released `CHANGELOG.md` entries. Use Conventional Commits.
- **TUI scoped guidance**: `crates/harnx-tui/AGENTS.md`, `docs/development/tui.md`, `docs/development/rendering.md`.
- **Verification pipeline** (`docs/development/verification.md`, `AGENTS.md`):
  1. `cargo build --workspace`
  2. `cargo fmt --all`
  3. `cargo clippy --workspace --all-targets -- -D warnings`
  4. `cargo xtask test` (affected packages; use `cargo nextest run` for targeted/stress runs, never `cargo test`)
  5. `cargo nextest run --workspace -E 'test(=<full::module::path>)' --stress-count=20` (for added/modified timing-sensitive tests)
  6. `cargo xtask quality`
  7. `python3 scripts/check_changesets.py`
- **Issue tracker**: GitHub Issues (`dobesv/harnx`).

### Repository knowledge (pytheas)

Research for issue #3594 ("TUI: markdown rendering breaks up bare links in bulleted lists").

#### 1. TUI Markdown Renderer, Link Styling, and Wrapping

- **Crate & module**: `crates/harnx-tui/src/markdown_render.rs` (note: `crates/harnx-render/src/markdown.rs` is the separate CLI/ANSI renderer).
- **Parsing**: `render_markdown` (`markdown_render.rs:1104`) uses `pulldown_cmark` (`0.13.6`) with `markdown_parser_options()` (`:1100`):
  `Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES`.
  - `pulldown-cmark` 0.13 does **not** parse bare `http://` / `https://` URLs (only `[text](url)` and `<https://...>` angle-bracket autolinks emit `Tag::Link`). Bare URLs arrive as `Event::Text`.
- **Link rendering**:
  - No OSC 8 in `markdown_render.rs`. (`crates/harnx-tui/src/hyperlink.rs` implements PUA-sentinel -> OSC 8 rewriting via `HyperlinkWriter`, wired in `terminal.rs:352`, but currently used only by the URL interaction modal `url_span`.)
  - `Tag::Link` pushes `link_style()` (`:978`: `Color::Blue` + `Modifier::UNDERLINED`) onto `inline_stack` (`:843`) and records `current_link = Some((String::new(), dest_url))`. Only the link's inner text is pushed into rendered spans (`handle_text` / `handle_code`); `dest_url` is not shown inline unless it is the link text.
- **Word wrapping & list continuation indentation**:
  - `tracker_push_item` (`:389`) computes `nest_spaces = current_segment_list_depth * 2` and `content_offset = UnicodeWidthStr::width(marker)` (e.g. `2` for `"- "`, `4` for `"10. "`, `+4` for task marker `"[ ] "`).
  - `collect_prefix_atoms` / `append_item_atoms` (`:1076`, `:1274`) produce `first_atoms` (marker on first line) and `cont_atoms` (`nest_spaces + content_offset` spaces, plus `"│ "` for any enclosing `BlockQuote`). `build_line_prefixes` (`:1062`) clamps prefixes via `clamp_prefix_pair` (`:1299`).
  - Inside containers (`!tracker.container_stack.is_empty()`), `BlockEmitter::emit_prefixed_spans` (`:535`) calls `wrap_prefixed_spans(first_prefix, cont_prefix, content, width)` (`:1401`):
    - Computes `avail = width.saturating_sub(cont_w).max(1)` and wraps content with `wrap_spans(content, avail)` (`:1662`).
    - `wrap_spans` flattens spans to `plain_text` and calls `textwrap::wrap(&plain_text, width as usize)` (`:1680`). `textwrap` `0.16.2` (`Cargo.lock:11057`) enables `unicode-linebreak` + `smawk` by default (`WordSeparator::UnicodeBreakProperties`, `WordSplitter::HyphenSplitter`), so long URLs break at UAX #14 / hyphen opportunities (`?`, `/`, `-`, etc.).
    - `wrap_prefixed_spans` then prepends `cont_prefix` (list indentation, e.g. `"  "`) to every wrapped line after the first (or before all wrapped lines if `first_w > cont_w` and the first wrapped line didn't fit next to `first_prefix`). That inserts spaces into the middle of split URLs across lines.
  - Top-level paragraphs (`tracker.container_stack.is_empty()`) skip `wrap_prefixed_spans` in `push_unprefixed_or_prepare` (`:499`) and rely on `ratatui::widgets::Paragraph::new(lines).wrap(Wrap { trim: false })` at measure/render time (`RenderedEntry::render` `:143`, `paragraph_height` `:1654`) — which has no list prefix, though `Paragraph::wrap` still wraps lines exceeding `width`.
  - Note: if `wrap_spans` emits a line wider than `width` (e.g., an unbroken URL > `avail`), `Paragraph::new(lines).wrap(Wrap { trim: false })` in `RenderedEntry::render` (`:143`) and `paragraph_height` (`:1654`) will still hard-wrap at `width` at draw time (on top of `cont_prefix` on that line), and `wrap_spans` (`:1689`) maps wrapped slices back to `span_ranges` via `plain_text[search_start..].find(wrapped_line)`. Note also `wrap_prefixed_code_spans` (`:1483`) exists for literal code blocks (grapheme-budget wrap without `textwrap`).

#### 2. Selectable Link List ("Footer of Markdown Block") & Arrow-Key Selection

- **Collection**: `MarkdownRenderer::handle_start(Tag::Link)` / `handle_text` / `handle_code` / `finish_link_end` (`markdown_render.rs:843-927`) pushes `ExtractedLink { text, url }` into `self.links`.
- `extract_markdown_links(markdown)` (`:1121`) calls `render_markdown(markdown, Style::default(), 80, None)` and deduplicates non-empty `url`s preserving first appearance.
- **Transcript projection** (`TranscriptItem::MarkdownLink { text, url }`, `types.rs:1524`):
  - Extracted immediately after owning blocks via `lifecycle::append_markdown_links` (`lifecycle.rs:285`, called for `UserText`, `AssistantText`, agent banner, replay), `assistant_transcript::refresh_assistant_links` (`assistant_transcript.rs:72`, live streaming & tool boundaries), `tool_transcript::tool_completed_to_transcript_items` (`tool_transcript.rs`), `tool_render.rs`, `subagent_transcript.rs`, `event_isolation.rs`, `agent_events.rs`.
  - Also used by `CidDocView` (`subagent_sessions.rs:603`, `render.rs:1619-1638`) to render a `"Links"` footer section in fullscreen `cid:` docs.
- **Rendering & selection**:
  - `Tui::render_markdown_link` (`render.rs:568`) renders `"  → {text} ({url})"` (or `"  → {url}"` when `text.is_empty() || text == url`), truncated with `truncate_display_str` to `width`.
  - `TranscriptItem::is_navigable()` (`types.rs:1642`) includes `MarkdownLink`. `Up`/`Down` in `input.rs` (`handle_up_key` `:580`, `handle_down_key` `:628`) move `app.transcript_focus` across navigable items.
  - `Enter` calls `open_focused_root_item` -> `focused_root_link` -> `open_link` (`subagent_sessions.rs:92, 111, 514`), opening `http(s)://` via `open::that_detached` or `cid:` via `load_cid_url`. Child transcripts (`open_focused_child_item` `:208`) and `CidDocView` (`detail_view.rs:34-61`, `Tab`/`Down` & `BackTab`/`Up`) support the same.
- **Why bare URLs are excluded**: `pulldown-cmark` emits `Event::Text` (not `Tag::Link`) for bare `http(s)://` URLs, so `MarkdownRenderer` never creates `ExtractedLink` entries for them.

#### 3. Existing Tests & Verification Checklist

- **Unit tests in `markdown_render.rs`** (`:1839-2731`, 44 tests): cover `render_markdown`, `wrap_spans`, `extract_markdown_links` (including `<https://...>` angle autolinks), `paint_rows`/`paint_raw_rows`, hanging indentation (`wrapped_lists_and_task_lists_use_hanging_indentation`), link order in wrapped lists (`wrapped_list_preserves_inline_styles_and_link_order`), tables, code blocks. Ran `cargo nextest run -p harnx-tui -E 'test(/markdown_render::tests/)'`: 44/44 passed.
- **Link accessibility & integration tests**:
  - `crates/harnx-tui/src/tests.rs` (around lines `12400-13055`): navigation across `MarkdownLink`, `render_markdown_link_compact`, `cid_document_*` tests.
  - `crates/harnx-tui/src/tests/markdown_link_accessibility_tests.rs` & `crates/harnx-tui/src/tests/intermediate_assistant_links.rs`.
  - `crates/harnx-tui/src/tests/cid_document_tests.rs` (includes `insta` snapshot `cid_document_plan_fixture_80x24`).
- **Snapshot tests (`insta`)**: located in `crates/harnx-tui/src/snapshots/`, `crates/harnx-tui/src/tests/snapshots/`, `crates/harnx-tui/src/session_overlay/snapshots/`, `crates/harnx-tui/src/test_utils/snapshots/`. Note `tests/thought_rendering_tests.rs` (`assistant_think_block`), `tests/cid_document_tests.rs`, `tests.rs` (`screen_overflow_and_word_wrap`, `basic_message_and_streaming_response`, etc.).
- **Pre-submit checklist** (`AGENTS.md`, `docs/development/verification.md`):
  - `cargo build --workspace`
  - `cargo fmt --all`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo xtask test` (or `cargo nextest run -p harnx-tui ...`; never `cargo test`)
  - `cargo nextest run --workspace -E 'test(=<full::path>)' --stress-count=20` (for timing-sensitive added/modified tests)
  - `cargo xtask quality`
  - `python3 scripts/check_changesets.py` (add `.changeset/*.md` for user-visible changes)

#### 4. Related Issues, PRs & Git History

- **Open target issue**: #3594 ("TUI: markdown rendering breaks up bare links in bulleted lists").
- **Closed related issues / merged PRs**:
  - #2199 (`03c29e159`): "Extract markdown links and render selectable links in TUI" (introduced `ExtractedLink`, `extract_markdown_links`, `TranscriptItem::MarkdownLink`, `Enter` browser launch).
  - #2384 / PR #2385 (`837594e41`): "Ensure consistent keyboard-accessible TUI Markdown links" (unified link extraction across assistant turns, tool calls/results, subagents, replay; added `docs/development/tui.md` invariants).
  - #2934 / PR #2948 (`0253fe252`): "Improve TUI Markdown spacing, list layout, and document margins" (reworked `markdown_render.rs` with `BlockTracker`, `BlockEmitter`, `wrap_prefixed_spans`, `wrap_prefixed_code_spans`, hanging list indentation, `cid_document_tests.rs`).
  - PR #3397 (`31e10965b`): "feat: preview UI mockups and flow diagrams from Daedalus plans".
  - PR #495 (`ea9eb0a51`) / issue #492: added `wrap_spans` using `textwrap::wrap` for table cells, later reused by `wrap_prefixed_spans` in #2948.
- **No conflicting open PRs** touching TUI markdown rendering/links found in open PR list.

### Implementation report (hephaestus)

Bare URL links + URL-safe wrapping implemented in commit 02d554e73 on dobesv/tui-markdown-rendering-breaks-up-bare-links-in-b (not pushed).

- `markdown_render.rs`: `find_bare_urls` (GFM-like: http/https, not after alnum, ends at whitespace/`<`, trims `?!.,:;*_~'"` and unbalanced `)`/`]`, host need not contain a dot). `handle_text` splits URLs out (skipped in code blocks and inside `current_link`), styles them `link_style()`, pushes `ExtractedLink{text=url,url}`.
- `render_markdown` now wraps the parser in `TextMergeStream`: pulldown-cmark splits Text at `&amp;`, `\_`, `[`, trailing `_`, which cut URLs.
- `wrap_spans` uses textwrap with custom `url_aware_word_separator` (URL-containing whitespace token = one Word) and `url_aware_word_splitter` (no hyphen splits inside URL tokens). No change for text without URLs.
- `wrap_prefixed_spans` now splits content into `WrapPiece::Text` / `WrapPiece::LongUrl` (URL token wider than avail). Long URLs: first row keeps the prefix, continuation rows start at column 0 at full width (no list indent or `│ ` bars inside the URL). Text after resumes with cont prefix.
- Top-level paragraphs: ratatui Paragraph wrap already keeps URLs whole or hard-breaks at col 0; pinned by a test.
- Emphasis delimiters inside URLs (`a*b*c`) still become emphasis, same as GFM.
- Checks: fmt, clippy -p harnx-tui -D warnings, nextest -p harnx-tui 1042/1042, check_changesets OK. No snapshot changes.

### Review fixes

Commit e7bd9c1ed addresses Aristarchus findings urania-F2, erato-g1-F2, aeacus-N1, erato-g1-F1, thalia-g1-F2/F3/F4, calliope-g1-F1 and euterpe-g1-F1.

- Emphasis inside a URL: render_markdown now uses `TextMergeWithOffset` + `into_offset_iter`. `MarkdownSource::resolve_url` / `source_url` read the full URL back from the source. Later text events up to `url_end` are link-styled. If escapes or entities appear in the extension (`\`, backtick, `&`), the URL isn't extracted at all.
- `>` stops a URL. New `is_web_url` (case-insensitive scheme) is used by `open_link` (subagent_sessions.rs) and `open_focused_doc_link` (detail_view.rs).
- In `hard_wrap_long_url`, the prefix sits alone on its row when the first grapheme doesn't fit beside it.
- Renamed `take_code_line_spans` to `take_grapheme_spans`.
- Splitting `MarkdownSource` out of the renderer keeps rustqual's srp_struct check under its method cap.

Not addressed: urania-F4 (URLs in image alt text), urania-F5 (CLI renderer follow-up), urania-F6 (question).

### Follow-up review fixes

Commit 78cd292d9 fixes the follow-up review (urania-fu-F1 blocker, urania-fu-F2, thalia-g1-F1..F4, euterpe nits).

- Removed source scanning (`source_url`/`MarkdownSource`). New `SplitUrl` follows a URL across parser events and starts tracking when the URL's text reaches the end of its event. It continues only through `Start(Emphasis|Strong|Strikethrough)` at the URL's source end (source begins with `*_~`), text with no URL terminator, and `End` while depth > 0.
- Gaps between events may contain only `*_~` or an escape backslash. Delimiters are written back into the target; backslashes are dropped.
- Any other event ends tracking, and `finish` only lengthens the link already extracted from the visible text.
- Tables, `**url**中文`, `'s`, `(note)`, `[b](..)`, hard breaks and code spans therefore keep the visible URL.
- `web_scheme_len` is shared by `find_bare_urls` and `is_web_url`; `url_run_len` is a new helper.
- The dispatch tests in tests.rs use the schemes `HTTP://` and `HttpS://`.
