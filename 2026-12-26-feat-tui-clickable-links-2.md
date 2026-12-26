# Clickable web links in the TUI (OSC 8)

## Summary
Markdown web links in the harnx TUI become clickable in terminals that support OSC 8 hyperlinks (the escape sequence that attaches a URL to displayed text). Today `[docs](https://example.com)` is only blue and underlined; the terminal never receives the destination. Requested for the Orca IDE terminal, where Codex's links are clickable.

## Issue
https://github.com/dobesv/harnx/issues/3719

## Context

### Goals and Non-Goals
- **R1** Every `http`/`https` markdown link rendered in the TUI carries its full destination to the terminal: explicit, reference, `<autolink>` and bare URLs, in paragraphs, lists, quotes, headings and table cells. Example: `[docs](https://example.com/a)` displays `docs`, and all four cells link to `https://example.com/a`.
- **R2** The `→ text (url)` link rows stay, for keyboard use and terminals without OSC 8. Their text and URL are clickable too, with the full destination even when the visible text is cut with `…`.
  - **Changed by the user during execution (overrides the truncation wording here and in T2):** `→` rows are never truncated. The full URL is always shown and wraps at the right edge, continuing from column 0 with no added whitespace, so a terminal's own link detection can read the whole URL. Labels aren't cut either. Focus, selection, scrolling and cached heights must handle a link row that takes several screen lines. T2's `→` row criterion becomes: a wrapped row shows the complete URL, continuation lines have no indent, and each segment links to the full target. Update tests that expect `…`.
- **R3** Wrapped, partially scrolled and partially redrawn links keep the full destination.
- **R4** Other destinations (`file:`, `cid:`, `mailto:`, `javascript:`, relative and absolute paths) look and behave as today and emit no OSC 8. So do invalid or overlong URLs.
- **R5** When emission is disabled, output has no OSC 8. In either mode, no link ID leaks as an underline color (SGR 58). The reset `CSI 59 m` that ratatui already writes on every draw is fine. The URL confirmation dialog keeps its stricter validation.

Non-goals: local file links (the user explicitly declined them), click handling inside harnx, changes to mouse capture, a new setting, terminal allowlists, tmux passthrough, hiding the `→` rows, and the non-TUI renderer `harnx-render`.

### Repository Knowledge
Paths are under `crates/harnx-tui/src/` unless noted. Researched on the current branch.

- `markdown_render.rs`: `handle_start` receives `Tag::Link { dest_url }`, pushes `link_style()` and records the URL in `RenderedEntry.links`; the spans carry no destination. `handle_text` finds bare URLs with `find_bare_urls`.
- `SplitUrl` (same file) handles bare URLs that markdown splits at emphasis characters, such as `https://x.test/pkg/__init__.py`. The first spans are pushed before the full URL is known; `SplitUrl::finish` then updates `links[pending.link].url`. A non-text event ends a pending URL before its own handler runs. A text event can also end it, and then `continue_text` calls `finish` before `handle_text` pushes that event's last URL fragment. This works the same inside a table cell; the cell boundary ends the URL. The displayed text of that example is `https://x.test/pkg/init.py`, because markdown consumes the underscores.
- Wrapping (`wrap_prefixed_spans`, `take_grapheme_spans`, `wrap_spans`) preserves span styles. Table cells are wrapped in `build_table_block` and can't be restyled afterwards.
- `hyperlink.rs`: `HyperlinkWriter` turns private-use characters U+E000/U+E001 in the output bytes into OSC 8. Its only text producer is `url_span`, called from `interaction_confirmation/render.rs`. It derives the target from visible text, so it can't represent a label that differs from its URL, and it treats those characters as markers in any output.
- `terminal.rs`: `setup_terminal` and `restore_terminal` name `Terminal<CrosstermBackend<HyperlinkWriter<Stdout>>>`. `hyperlink_emission_ok()` requires a TTY, `TERM` other than `dumb`, and `CI` unset. `lifecycle.rs::run_loop_inner` is already generic over `Backend`.
- ratatui is 0.30.2 and crossterm 0.29. `underline_color` isn't used anywhere in the repository. `crates/ratatui-widget-scrolling/src/lib.rs` copies whole cells when partially scrolling, so it keeps the field.
- `RenderedCache` (`types.rs`) keeps rendered entries across frames; streaming items are re-rendered. Rendering runs on the UI event-loop task. `render_markdown` is a free function with many callers; `extract_markdown_links` also calls it only to read links.
- `render.rs::render_markdown_link` builds `→` rows and truncates them. `subagent_sessions.rs::open_link` opens only `http(s)` and `cid:` links.
- `harnx_toolset::ToolInputRequired::validate_url` (`crates/harnx-toolset/src/lib.rs`) allows `https` and loopback `http` only. That is the dialog's policy; it is too strict for markdown.
- `credentials.rs:67-68` says its markdown link is an OSC 8 hyperlink. It isn't yet; PR 2 makes that true.
- History to preserve: PR #2385 (keyboard-accessible link rows, issue #2384), PR #3595 (bare URL detection and wrapping, issue #3594). PR #2835 added `HyperlinkWriter`. No competing open PR was found by keyword search.
- `docs/development/tui.md`, "TUI Markdown link extraction and transcript order", documents the link contract. `crates/harnx-tui/AGENTS.md` keeps portable tests apart from escape-byte assertions.
- External facts: Codex also allows only `http(s)` for ordinary markdown links. VTE and iTerm2 limit URIs to 2083 bytes. OSC 8 parameters and URIs must be printable ASCII. ratatui has no hyperlink API yet (ratatui#2854). tmux forwards OSC 8 from 3.4 when its `hyperlinks` terminal feature is on; GNU screen doesn't.
- Limitation: nobody has tested the result in Orca. Its xterm.js base opens OSC 8 links, but the behavior under harnx's mouse capture is inferred.

### Decisions and Design
[Flow from markdown link to terminal output](visual-196f2558696a46909761db9e8c0f694668ede216d3ade57a88f70f77467a088b.html): check the two points where a link falls back to plain styling. On-screen appearance doesn't change, so there is no screen mockup.

**User decisions:** no local file links. The user also accepted keeping the `→` rows, adding no setting, leaving clicks to the terminal, and delivering two PRs.

**Agent choices:**

1. **Carry a link ID in the cell's `underline_color`.** `hyperlink.rs` owns a registry of ID → URL and a helper that returns a `Style` patch, encoding the ID as `Color::Rgb`. ratatui copies and compares this field, so the ID survives wrapping, scrolling and diffing without adding width or characters. The cost is that the TUI can't use real RGB underline colors; nothing does today. Keep the encoding private to `hyperlink.rs`, so a native ratatui API can replace it later.
2. **`HyperlinkBackend` wraps `CrosstermBackend`.** In `Backend::draw` it groups consecutive incoming cells by link ID, resets `underline_color` on the cells, and delegates each group to the inner backend. Around a linked group it writes `ESC ]8;id=<id>;<url>ESC \` and `ESC ]8;;ESC \`. It keeps the original coordinates and changes only delegated copies of the cells. If drawing a linked group fails, it still tries to write the close sequence, then returns the original error. It delegates every other `Backend` method. An RGB value with no registry entry is reset and drawn unlinked. Disabled mode resets IDs and writes no OSC 8.
3. **Registry.** Process-wide, because `render_markdown` has no `Tui` argument. Equal URLs share an ID, which keeps IDs stable when streaming text is re-rendered. Never evict or reuse an ID, since cached entries may hold it. Cap it at 65,536 URLs; after that, new URLs render unlinked. Two occurrences of one URL may highlight together on hover, which is fine.
4. **Markdown target policy.** Parse with `url::Url`; require `http` or `https` and a host; reject input containing control characters before parsing (the parser silently drops some). Emit the parser's serialized ASCII form and reject it if over 2083 bytes. The dialog uses `validate_url` first, then the same serialization and length checks.
5. **Resolve after the URL is final.** Explicit, reference and `<autolink>` targets are final at `Tag::Link`, so patch the ID into the style pushed on the inline stack there. Bare URLs that can't continue are final when found. Only a pending `SplitUrl` needs deferral: track the spans it owns, including the last fragment pushed after `finish`, and assign their ID once the URL is final. That must happen before their line is wrapped (`BlockEmitter::flush_current_line` can wrap before the paragraph ends), before `TableState::handle_end(TableCell)` moves the cell's spans, and before the renderer's final flush. Never register a partial target from within one render. The bookkeeping is the implementer's choice.

**Rejected:** extending the U+E000/U+E001 writer (limits above, and the markers take layout columns); Codex's separate column ranges remapped after wrapping (needs changes through wrapping, tables, caching and scrolling); escape bytes in cell symbols (width and partial-redraw problems).

**Delegated:** type and helper names, registry data structure, and test layout, within the contracts above. No migration or rollout step is needed; reverting PR 2 turns the feature off.

## Prerequisites
No open decisions. Set up nextest and the sandbox as `docs/development/verification.md` describes.

## Tasks

### Status Summary
- **T1 (PR 1): HyperlinkBackend and link registry, used by the URL confirmation dialog** — `COMPLETED`
- **T2 (PR 2): Link IDs on markdown links and → rows** — `IN_PROGRESS` (depends on T1; being delivered by this PR)

### PR 1: Replace the dialog-only link writer with a general backend
Delivers the ID mechanism and moves the URL confirmation dialog onto it. Markdown links are unchanged until PR 2.

- [x] T1: `HyperlinkBackend` and link registry, used by the URL confirmation dialog
  - Status: `COMPLETED`
  - Depends on: none
  - Files: `crates/harnx-tui/src/hyperlink.rs`, `crates/harnx-tui/src/terminal.rs`, `crates/harnx-tui/src/interaction_confirmation/render.rs`, `crates/harnx-tui/Cargo.toml` (add the workspace `url` dependency), `Cargo.lock`, one new `.changeset/*.md`
  - Changes: Implement decisions 1–3 and the dialog part of decision 4. Leave the markdown policy for T2, so this PR has no unused code. Make `url_span` attach an ID instead of marker characters, falling back to plain text when `validate_url` rejects the URL. Wrap the real terminal in `HyperlinkBackend`, enabled by `hyperlink_emission_ok()`. Delete `HyperlinkWriter`, its byte parser and the marker constants. A type alias for the terminal is welcome.
  - Interfaces: produces the registry's "validated URL → optional link `Style` patch" helper, which T2 calls after its own policy check, and `HyperlinkBackend`.
  - Acceptance criteria:
    - Dialog URLs, wrapped at several widths, emit the full target for every segment. Non-ASCII URLs use the serialized ASCII target; this replaces the current expectation of raw text, so mention it in the PR.
    - Redrawing one cell of a link emits its full target. Changing or removing only the target redraws the link. An unchanged frame emits no link.
    - Every opened link is closed within the same `draw` call. Text after a link isn't linked.
    - Remote `http://` and invalid URLs in the dialog stay plain text.
    - Disabled mode emits no OSC 8, and neither mode emits SGR 58. `CSI 59 m` is allowed.
    - U+E000/U+E001 in ordinary text reach the terminal unchanged.
    - A portable small-capacity test shows that a full registry leaves new URLs unlinked while existing IDs still resolve.
  - Verification: byte-level tests that make successive `Terminal::draw` calls through `HyperlinkBackend` over a `CrosstermBackend` with a captured writer. Adapt the fixed-viewport setup in `hyperlink.rs::render_modal_to_writer`; `TestBackend` can't see OSC bytes. Assert which printed text sits inside each OSC 8 pair, not only that the URL appears. Port the cases in `hyperlink.rs` `mod tests` that still describe existing behavior. Gate escape-byte tests, their helpers and imports with `#[cfg(not(windows))]`; keep the URL policy tests portable, without crossterm. Run the new tests directly while iterating, then the full pipeline under Success Criteria.

### PR 2: Make markdown web links clickable
Turns the mechanism on for markdown and `→` rows, with user docs. Closes #3719.

- [ ] T2: Link IDs on markdown links and → rows
  - Status: `IN_PROGRESS` (delivering in PR 2)
  - Depends on: T1 (merged)
  - Files: `crates/harnx-tui/src/markdown_render.rs`, `crates/harnx-tui/src/render.rs`, `crates/harnx-tui/src/hyperlink.rs`, `docs/tui-guide.md`, `docs/development/tui.md`, one new `.changeset/*.md`
  - Changes: Add the markdown target policy from decision 4. Attach IDs in `render_markdown` (R1, R3, R4) following decision 5, including inline code and nested emphasis inside a link. In `render_markdown_link`, tag the text and URL spans with the full URL, but not the `→` prefix (R2). Don't register URLs when called through `extract_markdown_links`. Leave `RenderedEntry.links`, link colors and keyboard opening unchanged.
  - Interfaces: consumes T1's style helper.
  - Docs: in `docs/tui-guide.md`, near "Selecting and copying text", say that web links are clickable in terminals with OSC 8 support, that some terminals need a modifier (for example Shift+click in kitty and WezTerm, Cmd+click in iTerm2) because harnx captures the mouse, that tmux needs 3.4+ with the `hyperlinks` feature, and that the `→` rows still work from the keyboard. In `docs/development/tui.md`, document the reserved `underline_color` and the resolve-before-wrap rule.
  - Acceptance criteria:
    - Byte tests assert the exact target and the printed text it covers for a label different from its URL, reference links, autolinks, bare URLs, wrapped labels, CJK labels, headings, list and quote content, table cells, and a link containing inline code and nested emphasis.
    - `https://x.test/pkg/__init__.py` links all of its displayed text (`https://x.test/pkg/init.py`) to `https://x.test/pkg/__init__.py`, in a paragraph, in a wrapped list item and in a table cell. With `,**Next**` appended, `Next` and the comma aren't linked. In `|https://x.test/a|bee|`, `bee` isn't linked.
    - A link in an entry drawn through the real partial-scroll copy keeps the full target. So does a truncated `→` row, whose prefix isn't linked.
    - `javascript:`, `file:`, `cid:`, `mailto:`, relative and absolute paths, and URLs over 2083 bytes emit no OSC 8 and keep today's styling. Portable policy tests also reject raw control characters and malformed web URLs, and accept remote `http://`, which the dialog still rejects. The bare-URL scanner may still link the valid text before a control character.
    - Rendering the same markdown twice yields the same IDs.
    - A portable test with isolated registry state shows that `extract_markdown_links` registers no URLs, and that rendering the same markdown afterwards does.
    - Existing link, `SplitUrl`, snapshot and keyboard-navigation tests pass without weakened assertions.
  - Verification: same test approach as T1, then the full pipeline. If an OSC 8 terminal is available, click a labelled link in it; otherwise say in the PR that no real terminal was checked.

## Success Criteria
- R1, R3 and R4 are proven by T2's byte tests on top of T1's partial-redraw tests; R2 by T2's `→` row test; R5 by T1's disabled-mode and dialog tests.
- For each PR, these pass: `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`, `python3 scripts/check_changesets.py`. Also run the new tests with `cargo nextest run --workspace -E 'test(=<full test path>)' --stress-count=20`, as `docs/development/verification.md` describes, and confirm that the run reports the expected nonzero number of tests.
- A manual click in Orca is the final confirmation of the original request. It is not a merge blocker; report it as unchecked if nobody ran it.

## Decisions and learnings

### Decisions
User decisions (chat, 2026-12-25): web links only; "We don't need the file links". The user replied OK to these stated assumptions: keep the `→` rows and make them clickable, add no setting, leave clicks to the terminal, deliver two small PRs.

Agent choices, with rationale in the plan: link ID in `underline_color`, backend wrapper, process-wide registry capped at 65,536 URLs, 2083-byte URL limit, `id=` shared by equal URLs.

Repository knowledge is recorded in the plan's Repository Knowledge section. Unverified: real click behavior in Orca with harnx's mouse capture.

### Delivery
PR 1 of 2 (T1): branch `feat/tui-clickable-links`, approved after rebase with identical patches.

PR 2 (T2) starts from the default branch after PR 1 merges, on `feat/tui-clickable-links-2`. It closes #3719. `→` rows must wrap from the right edge to the left edge with no added whitespace and never truncate (see R2).
PR 1 merged 2026-12-25 as `82a0f5247` (https://github.com/dobesv/harnx/pull/3725). Its macOS CI never ran: GitHub had no runner, twice. PR 2 is in progress on `feat/tui-clickable-links-2` from `82a0f5247`.

### T1: URL dialog grows and scrolls; what PR 2 needs to know
**For PR 2**
- `hyperlink::url_span(url, width) -> Line` is now `hyperlink::url_style(url, width) -> Style` (default style when refused). It is for the URL dialog only. `link_style` is unchanged and is the one markdown and `→` rows need.
- The rule "link only while every row is on screen" lives in `interaction_confirmation::render_modal` (`ModalParts.link`). It doesn't touch transcript links: partly scrolled ones there keep their full target, as R3 says.
- Tests can read links without escape bytes, so also on Windows: draw to a `TestBackend` and look for cells whose `underline_color` isn't `Reset` (`interaction_confirmation/tests/url_dialog.rs`).
- The backend prints vertically adjacent linked rows as one OSC 8 run when the cells between them (borders) didn't change since the last frame. Don't assert one run per row on a redraw.

**Reproduced at f2d2f0dde**
80x24, read view open, tray focused: 62 frames of PgDn and PgUp never showed the real host row after the @ separator, while the spoofed prefix was linked.

**Behavior**
- `render_modal` replaces `render_modal_body` and is shared by interaction and surface dialogs. `ModalScroll` replaces their `scroll: u16`.
- A page key moves by the body's height. In the URL dialog it moves less, so that it can't step over every position that shows the whole URL.
- The wheel scrolls the dialog only when the mouse is over it; elsewhere it still scrolls the view beside it.
- When a dialog needs the whole screen, the main region gets 0 rows (was at least 1).
- A new interaction closes the composer's completion popup, which could otherwise cover part of a full-height dialog.

**Round 5 (review of 600cd74bc)**
- Surface action dialogs were drawn twice: in the bottom region, then over the whole screen from a clone. Only the hidden first copy recorded the area the wheel hits. They are now drawn once, over the whole screen, from the real state (`Tui::render_full_screen_modal`). `surface_modal_height` is gone.
- Anything a dialog's drawing writes back (scroll limits, page step, area) is lost if the dialog is drawn from a clone. Draw the real state.
- `BodyLink` now holds the URL, and `render_modal` calls `url_style` only while the URL is on screen.
- Tests of any A2UI-form dialog can use `test_utils::{long_form, assert_form_pages, wheel}`.
- A URL test needs `pending_count = 1` to check the page step: with nothing below the URL, the end of the content is always a position that shows all of it.

**Dialogs over a full-screen view**
- A tool confirmation reaches `render_full_screen_modal` in normal use: it can arrive while any full-screen view is open.
- An interaction dialog reaches it only while `transcript_browsing` is set without a `transcript_focus`. All code that leaves browsing clears both, so this is a safety net. Its test forces that state.
- `render_confirmation_tray` no longer draws these two dialogs under a view that will cover them. The hidden tray copy used to keep the scroll state current, which hid the effect of drawing the visible dialog from a clone.

### T1 implementation notes, and what T2 needs to know
**For T2**
- `hyperlink::link_style(&url::Url) -> Option<Style>` is the shared helper. It checks the 2083-byte limit on the serialized URL and returns `None` when that fails or the registry is full. T2 only needs its own policy check (scheme, host, raw control characters) before calling it. Apply the result with `style.patch(..)`.
- The registry is an `IndexSet<Arc<str>>`; the ID is the insertion index, encoded as `Color::Rgb(0, high, low)`.
- The backend clears `underline_color` on every cell, including named colors, so SGR 58 is never written.
- A widget drawn over a link in the same frame without `Clear` keeps the link ID, because `set_style` leaves an unset `underline_color` alone. Not an issue for the dialog; check overlays on the transcript in T2.
- `escape_bytes` tests in `hyperlink.rs` have a `parse` helper that splits output into (target, printed text) and fails on unclosed links or SGR 58. `Terminal::draw` does not reprint blank cells that were already blank, so spaces can be missing from the parsed text.

**Decisions**
- The dialog runs `validate_url`, then serialization and the length check, as decision 4 says. It does not reject raw control characters; that check is in the markdown policy only.
- `docs/development/tui.md` is unchanged; the plan assigns the reserved `underline_color` docs to T2. The module docs in `hyperlink.rs` state it meanwhile.

**Environment**
- `cargo build` fails here with `Permission denied` from the vendored protoc. Use `PROTOC=/usr/bin/protoc`, as `docs/development/verification.md` describes.

### T1 review fixes: dialog URLs with unseen characters stay unlinked
- `Span::styled_graphemes` in ratatui-core 0.1.2 drops whole graphemes containing a control character; `Paragraph` skips zero-width graphemes. ratatui does no bidi reordering. `Span` construction also removes `\n`.
- Checking grapheme width alone isn't enough: U+200D, U+FE0F and U+034F join the previous visible character, so ratatui keeps them although nobody sees them. `url_span` therefore also rejects Unicode spaces, format characters, default-ignorable code points and U+2800.
- Combining marks attached to a base character still link. Emoji that need U+FE0F or U+200D stay plain.
- Letters of right-to-left scripts still link. They display as themselves, but a terminal with bidi support may reorder them.
- The rule is for the dialog only. In markdown a label may differ from its target, so T2 doesn't need it.
- The escape-byte test parser now keeps links around no text, so an empty OSC 8 pair fails "no link" assertions.

**Round 2: text that wrapping drops**
- Reproduced at dialog level: with a grapheme wider than the body, the dialog showed `https://evil.com.trusted.com/login` and linked it to evil.com.
- `WordWrapper` drops graphemes wider than the line. It can also let the last wide grapheme of a line, or the character after a line-filling one, run over the line's end into the border.
- `url_span` now takes the body width, lays the URL out with the modal's own wrapping (`MODAL_WRAP`) in a scratch buffer, and links only if all of it fits.
- Side effect: a URL ending in a 2-column character is plain at the one width where that character would half overrun the line.
- Superseded: vertical scrolling now unlinks the dialog's URL. See T1 dialog size and scroll above.

### T2 (PR 2): what was built, decisions, measured cost, known limits
## Built
- `hyperlink.rs::web_link_style`: http/https with a host, no control characters, at most 2083 bytes as given and as serialized.
- `markdown_render.rs`: `Linking::{Off, Streaming, All}`. Explicit links get their target at `Tag::Link`. Bare URLs get it when the URL ends (`finish_split_url`), before wrapping or table layout.
- `render.rs::render_markdown_link`: whole label and URL through `hard_wrap_long_url`, continuing at column 0.
- `ScrollState::lay_out`: exact heights before drawing. It replaces `copy_height_cache_from`. All transcript views go through `markdown_render::render_entries`.

## Decisions
- `extract_markdown_links` registers nothing. While text streams, a bare URL at its very end isn't linked: the registry never evicts, so each chunk would register another wrong prefix.
- Document viewer: `→` rows ignore the 2-column margins and cover the scrollbar's column (`render_over_margins`). The body keeps its margins.
- After a resize, a focus that was visible is scrolled back into view. One the user had scrolled away from isn't.
- Tab and arrows in a document scroll to the focused link unless all of it is visible.

## Popups
Every popup over linked text already draws `Clear`, so nothing needed fixing. `popups_over_a_link_do_not_open_it` covers completions, pickers, attachment removal, exit, tool, interaction and surface dialogs. New popups must draw `Clear` too.

## Cost (optimized build, 200x60 screen, 1160 links)
- Every link changed: 0.65 ms and 10 KB per frame unlinked, 0.89 ms and 106 KB linked. Unchanged frame: no difference.
- `→` rows are wrapped again on every frame: 500 ordinary rows 3.6 ms, one 100 KB URL 10 ms, one 1 MB URL (such as `data:`) about 97 ms. Cache them if that ever shows up.

## Known limits
- Not checked in a real OSC 8 terminal, only the written bytes.
- A wide character that doesn't fit the last column leaves that column blank. A `→` row stops at 65535 lines.
- A long bare URL in a document body still continues at the body's left margin; its `→` row doesn't.
- `TestBackend` keeps the old cell under the second half of a wide character, so a screen dump can show text that a terminal wouldn't.

## After the review (replaces what it contradicts above)
- `render_over_margins` is gone. The document viewer passes content of the full width to `lay_out` and `render_in_areas`; `DocEntry` keeps the body's margins. Heights are cached by full width, so a resize between widths 2, 3 and 4, where the body stays one column wide, is noticed.
- The scrollbar skips a cell in its column only if that column is part of the content and an element took the cell: it isn't `Cell::EMPTY` (spaces in `→` rows are styled), or a wide character to its left covers it. Outside the content it always draws. Before this, it disappeared on the border of tool approval dialogs, which draw it over `│`.
- Tool approval dialogs use `render_unlinked_markdown` (`Linking::Off`): no OSC 8, nothing registered.
- While text streams, reference links (full, collapsed, shortcut) have no target. A definition at the end of the text parses with a partial URL. Inline links and autolinks only parse once closed.
- `lay_out` doesn't return to the focus after a resize while the view follows the end. The archive view used to clear `follow` on every frame; it no longer does. Moving the focus in a document clears `follow` even if nothing scrolls.
- A blank last column where a wide character didn't fit isn't part of the row's text, so the scrollbar may show there.
