//! OSC 8 hyperlinks: a terminal escape sequence that attaches a URL to
//! printed text.
//!
//! ratatui 0.30 has no hyperlink API and its buffer drops control characters,
//! so an escape sequence embedded in a span never reaches the terminal.
//! Instead, [`link_style`] registers a URL and returns a style that carries
//! its ID in `underline_color`. ratatui copies and diffs that field like any
//! other, so the ID survives wrapping and partial redraws without taking up
//! columns. [`HyperlinkBackend`] turns it back into the URL as cells are drawn.
//!
//! This reserves `underline_color` in the TUI: the backend clears it on every
//! cell, so a real underline color would never show.

use crate::interaction_confirmation::MODAL_WRAP;
use crate::markdown_render::is_web_url;
use fancy_regex::Regex;
use indexmap::IndexSet;
use parking_lot::Mutex;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellWidth};
use ratatui::layout::{Position, Rect, Size};
use ratatui::style::{Color, Style};
use ratatui::text::Span;
use ratatui::widgets::{Paragraph, Widget};
use std::io::{self, Write};
use std::sync::{Arc, LazyLock};
use url::Url;

/// VTE and iTerm2 ignore longer link targets.
const MAX_TARGET_BYTES: usize = 2083;

/// Every 16-bit ID. Bounds the memory held by a long-running TUI.
const MAX_LINKS: usize = 1 << 16;

/// Process-wide because styles are built where no `Tui` is at hand.
static LINKS: LazyLock<Mutex<LinkRegistry>> =
    LazyLock::new(|| Mutex::new(LinkRegistry::new(MAX_LINKS)));

/// Link targets, identified by insertion index. Entries are never removed:
/// cached rendered text may still hold their IDs.
struct LinkRegistry {
    urls: IndexSet<Arc<str>>,
    capacity: usize,
}

impl LinkRegistry {
    fn new(capacity: usize) -> Self {
        Self {
            urls: IndexSet::new(),
            capacity,
        }
    }

    /// The color standing for `url`, or `None` when the registry is full.
    fn register(&mut self, url: &str) -> Option<Color> {
        let index = match self.urls.get_index_of(url) {
            Some(index) => index,
            None if self.urls.len() < self.capacity => self.urls.insert_full(url.into()).0,
            None => return None,
        };
        let [high, low] = u16::try_from(index).ok()?.to_be_bytes();
        Some(Color::Rgb(0, high, low))
    }

    fn resolve(&self, color: Color) -> Option<Link> {
        let Color::Rgb(0, high, low) = color else {
            return None;
        };
        let id = u16::from_be_bytes([high, low]);
        let url = self.urls.get_index(usize::from(id))?.clone();
        Some(Link { id, url })
    }
}

struct Link {
    id: u16,
    url: Arc<str>,
}

/// A style patch that links text to `url`, or `None` when the URL is too long
/// or the registry is full. Callers check first that the URL is one they are
/// willing to link.
pub(crate) fn link_style(url: &Url) -> Option<Style> {
    // The serialized form is ASCII without control characters, as OSC 8 needs.
    let target = url.as_str();
    if target.len() > MAX_TARGET_BYTES {
        return None;
    }
    let color = LINKS.lock().register(target)?;
    Some(Style::default().underline_color(color))
}

/// A style patch that links text to `url` if it is an absolute `http` or
/// `https` URL. Other schemes and paths stay plain: the terminal opens a target
/// on the user's machine, where the model's paths and schemes mean nothing, or
/// something else.
pub(crate) fn web_link_style(url: &str) -> Option<Style> {
    // The parser drops tabs and newlines, which would link to a URL other than
    // the one shown.
    let accepted =
        is_web_url(url) && url.len() <= MAX_TARGET_BYTES && !url.chars().any(char::is_control);
    accepted
        .then(|| Url::parse(url).ok())
        .flatten()
        .and_then(|url| link_style(&url))
}

/// Spaces, which wrapping may drop, and characters that a terminal shows as
/// nothing or uses to reorder text. U+2800 is the blank braille pattern.
static INVISIBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Z}\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\u{2800}]").expect("valid regex")
});

/// The part of `text`, which has no spaces, that fits inside a modal body of
/// `width` columns.
fn drawn_text(text: &str, width: u16) -> String {
    // Lay the text out instead of predicting the result: ratatui drops
    // graphemes that take up no cells or are wider than a line, and may let one
    // wide grapheme, or the one after it, run over the end of a line. The extra
    // column stands for the modal's border, where the latter can start.
    let paragraph = Paragraph::new(Span::raw(text)).wrap(MODAL_WRAP);
    let height = u16::try_from(paragraph.line_count(width)).unwrap_or(u16::MAX);
    let columns = width.saturating_add(1);
    let mut buffer = Buffer::empty(Rect::new(0, 0, columns, height));
    paragraph.render(Rect::new(0, 0, width, height), &mut buffer);
    let drawn: String = buffer
        .content
        .chunks(usize::from(columns))
        .flat_map(|row| row.iter().zip((0..=width).rev()))
        .filter(|(cell, columns_left)| cell.cell_width() <= *columns_left)
        .map(|(cell, _)| cell.symbol())
        .collect();
    drawn.replace(' ', "")
}

/// The style of the URL in a `url` interaction modal whose body is `width`
/// columns wide. It makes a link only if the URL passes the policy for `url`
/// challenges and is drawn completely: otherwise it could look like a different
/// URL. The modal applies it only while no row of the URL is scrolled out.
pub(crate) fn url_style(url: &str, width: u16) -> Style {
    // `url` comes from a tool and is laid out on every frame, so check its size
    // first. `link_style` checks the encoded size.
    Some(url)
        .filter(|url| url.len() <= MAX_TARGET_BYTES)
        .and_then(|url| harnx_toolset::ToolInputRequired::validate_url(url).ok())
        .filter(|()| !INVISIBLE.is_match(url).unwrap_or(true))
        .filter(|()| drawn_text(url, width) == url)
        .and_then(|()| Url::parse(url).ok())
        .and_then(|url| link_style(&url))
        .unwrap_or_default()
}

/// A [`CrosstermBackend`] that writes cells styled with [`link_style`] as
/// OSC 8 hyperlinks, or as plain text when `enabled` is false.
pub(crate) struct HyperlinkBackend<W: Write> {
    inner: CrosstermBackend<W>,
    enabled: bool,
}

impl<W: Write> HyperlinkBackend<W> {
    pub(crate) fn new(writer: W, enabled: bool) -> Self {
        Self {
            inner: CrosstermBackend::new(writer),
            enabled,
        }
    }

    /// Draw consecutive cells that share one link color, already cleared from
    /// the cells themselves.
    fn draw_run(&mut self, color: Color, run: &[(u16, u16, Cell)]) -> io::Result<()> {
        let cells = run.iter().map(|(x, y, cell)| (*x, *y, cell));
        let link = LINKS.lock().resolve(color);
        let Some(Link { id, url }) = link else {
            return self.inner.draw(cells);
        };
        let drawn =
            write!(self.inner, "\x1b]8;id={id};{url}\x1b\\").and_then(|()| self.inner.draw(cells));
        // Close even after a failure, or later output would join the link.
        let closed = write!(self.inner, "\x1b]8;;\x1b\\");
        drawn.and(closed)
    }
}

impl<W: Write> Backend for HyperlinkBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut run = Vec::new();
        let mut run_color = Color::Reset;
        for (x, y, cell) in content {
            let mut cell = cell.clone();
            let color = std::mem::replace(&mut cell.underline_color, Color::Reset);
            let color = if self.enabled { color } else { Color::Reset };
            if color != run_color && !run.is_empty() {
                self.draw_run(run_color, &run)?;
                run.clear();
            }
            run_color = color;
            run.push((x, y, cell));
        }
        self.draw_run(run_color, &run)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

/// The target that `cell` links to.
#[cfg(test)]
pub(crate) fn cell_target(cell: &Cell) -> Option<Arc<str>> {
    let link = LINKS.lock().resolve(cell.underline_color)?;
    Some(link.url)
}

#[cfg(test)]
pub(crate) fn is_registered(url: &str) -> bool {
    LINKS.lock().urls.contains(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web_target(url: &str) -> Option<String> {
        let color = web_link_style(url)?.underline_color?;
        let link = LINKS.lock().resolve(color).expect("registered link");
        Some(link.url.to_string())
    }

    #[test]
    fn web_links_need_an_http_or_https_url_with_a_host() {
        for (url, target) in [
            ("https://example.com/a?b=c#d", "https://example.com/a?b=c#d"),
            ("http://example.com/remote", "http://example.com/remote"),
            ("HTTPS://Example.COM", "https://example.com/"),
            ("https://münchen.de/ü", "https://xn--mnchen-3ya.de/%C3%BC"),
        ] {
            assert_eq!(web_target(url).as_deref(), Some(target));
        }
        for url in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "cid:document",
            "mailto:me@example.com",
            "ftp://example.com/",
            "docs/guide.md",
            "/docs/guide.md",
            "//example.com/a",
            "#section",
            "https://",
            "https:example.com",
            "https://example.com:port/",
            "https://[::1/",
            " https://example.com/",
            "",
        ] {
            assert_eq!(web_target(url), None, "{url:?}");
        }
    }

    #[test]
    fn web_links_have_no_control_characters() {
        for control in ('\0'..='\u{9f}').filter(|c| c.is_control()) {
            for url in [
                format!("https://example.com/a{control}b"),
                format!("https://example.com/ab{control}"),
                format!("https://exam{control}ple.com/"),
            ] {
                assert_eq!(web_target(&url), None, "{url:?}");
            }
        }
    }

    #[test]
    fn web_link_length_limit_counts_given_and_serialized_bytes() {
        let base = "https://example.com/";
        let longest = format!("{base}{}", "y".repeat(MAX_TARGET_BYTES - base.len()));
        assert_eq!(web_target(&longest).as_ref(), Some(&longest));
        for path in ["y".repeat(2100), "ü".repeat(400), "../".repeat(700)] {
            assert_eq!(web_target(&format!("{base}{path}")), None);
        }
        assert_eq!(web_target(&format!("{longest}y")), None);
    }

    /// The target a dialog URL links to.
    fn dialog_target(url: &str) -> Option<String> {
        dialog_target_at(url, 80)
    }

    fn dialog_target_at(url: &str, width: u16) -> Option<String> {
        let color = url_style(url, width).underline_color?;
        let link = LINKS.lock().resolve(color).expect("registered link");
        Some(link.url.to_string())
    }

    #[test]
    fn full_registry_leaves_new_urls_unlinked_and_keeps_existing_ids() {
        let mut links = LinkRegistry::new(2);
        let a = links.register("https://a.test/").unwrap();
        let b = links.register("https://b.test/").unwrap();
        assert_ne!(a, b);

        assert_eq!(links.register("https://c.test/"), None);

        assert_eq!(links.register("https://a.test/"), Some(a));
        assert_eq!(&*links.resolve(a).unwrap().url, "https://a.test/");
        assert_eq!(&*links.resolve(b).unwrap().url, "https://b.test/");
    }

    #[test]
    fn every_id_up_to_the_cap_resolves_to_its_own_url() {
        let mut links = LinkRegistry::new(MAX_LINKS);
        let colors: Vec<_> = (0..MAX_LINKS)
            .map(|n| links.register(&n.to_string()).unwrap())
            .collect();
        assert_eq!(links.register("one too many"), None);
        for (n, color) in colors.into_iter().enumerate() {
            assert_eq!(*links.resolve(color).unwrap().url, *n.to_string());
        }
    }

    #[test]
    fn dialog_links_https_and_loopback_http_only() {
        for url in [
            "https://example.com/connect?a=b#c",
            "http://127.0.0.1:8080/callback?code=xyz",
            "http://localhost:8080/callback",
        ] {
            assert_eq!(dialog_target(url).as_deref(), Some(url));
        }
        for url in [
            "http://example.com/connect",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://",
            "not a url",
            "",
        ] {
            assert_eq!(dialog_target(url), None, "{url}");
        }
    }

    #[test]
    fn dialog_targets_are_serialized_as_ascii() {
        for (url, target) in [
            ("https://münchen.de/x", "https://xn--mnchen-3ya.de/x"),
            (
                "https://example.com/über/uns",
                "https://example.com/%C3%BCber/uns",
            ),
            (
                "https://example.com/\u{E000}test\u{E001}",
                "https://example.com/%EE%80%80test%EE%80%81",
            ),
        ] {
            assert_eq!(dialog_target(url).as_deref(), Some(target));
        }
    }

    #[test]
    fn dialog_leaves_urls_with_unseen_characters_unlinked() {
        let hidden = [
            "\t\n\r\0\u{1b}\u{7f}\u{85}",               // controls
            " \u{a0}\u{3000}\u{2028}",                  // spaces and separators
            "\u{200b}\u{202e}\u{2066}\u{feff}\u{ad}",   // format characters
            "\u{200c}\u{200d}\u{34f}\u{fe0f}\u{e0061}", // drawn as part of the `a`
            "\u{2800}\u{3164}",                         // blank, but take up cells
            "\u{600}",  // a number sign that joins the next character
            "\u{1161}", // a vowel that ratatui drops without its consonant
        ];
        for hidden in hidden.iter().flat_map(|group| group.chars()) {
            for url in [
                format!("https://example.com/a{hidden}b"),
                format!("https://example.com/ab{hidden}"),
                format!("{hidden}https://example.com/ab"),
            ] {
                assert_eq!(dialog_target(&url), None, "{url:?}");
            }
        }
    }

    #[test]
    fn dialog_leaves_a_url_with_line_breaks_unlinked() {
        assert_eq!(dialog_target("https://example.com/a\r\nb"), None);
    }

    #[test]
    fn dialog_links_a_url_only_where_it_fits() {
        let url = "https://example.com/文"; // 22 columns
        let target = Some("https://example.com/%E6%96%87".to_string());
        assert_eq!(dialog_target_at(url, 22), target);
        // ratatui doesn't wrap here, so half of the last character runs over.
        assert_eq!(dialog_target_at(url, 21), None);
        assert_eq!(dialog_target_at(url, 20), target);
        assert_eq!(dialog_target_at(url, 2), target);
        // Too narrow for the last character.
        assert_eq!(dialog_target_at(url, 1), None);
        assert_eq!(dialog_target_at(url, 0), None);

        // A 19-column grapheme fills the line and pushes the `.` over its end.
        let url = format!("https://e.com/{}.test", "\u{ff9e}".repeat(9));
        assert_eq!(dialog_target_at(&url, 19), None);
    }

    #[test]
    fn dialog_links_visible_non_ascii_text() {
        for (path, encoded) in [
            ("e\u{301}", "e%CC%81"), // combining acute accent
            ("文档", "%E6%96%87%E6%A1%A3"),
            ("नि", "%E0%A4%A8%E0%A4%BF"), // spacing vowel sign
            ("😀", "%F0%9F%98%80"),
        ] {
            assert_eq!(
                dialog_target(&format!("https://example.com/{path}")),
                Some(format!("https://example.com/{encoded}"))
            );
        }
    }

    #[test]
    fn target_length_limit_counts_given_and_serialized_bytes() {
        let base = "https://example.com/";
        let longest = format!("{base}{}", "x".repeat(MAX_TARGET_BYTES - base.len()));
        assert_eq!(dialog_target(&longest), Some(longest.clone()));
        assert_eq!(dialog_target(&format!("{longest}x")), None);
        // Under the limit as written, over it once percent-encoded.
        assert_eq!(dialog_target(&format!("{base}{}", "ü".repeat(400))), None);
        // Over it as written, although it encodes to a short URL.
        assert_eq!(dialog_target(&format!("{base}{}", "../".repeat(700))), None);
    }

    // crossterm may bypass the writer on Windows, so the bytes can only be
    // checked elsewhere.
    #[cfg(not(windows))]
    mod escape_bytes {
        mod markdown;

        use super::*;
        use crate::interaction_confirmation::{
            InteractionKey, InteractionModal, PendingConfirmation,
        };
        use pretty_assertions::assert_eq;
        use ratatui::text::Line;
        use ratatui::{Frame, Terminal, TerminalOptions, Viewport};

        const LONG_URL: &str = "https://example.com/oauth/authorize?client_id=12345&redirect_uri=http%3A%2F%2F127.0.0.1%3A8080%2Fcallback&state=xyz";
        /// Tall enough to show the whole modal body at any width.
        const HEIGHT: u16 = 250;

        #[derive(Clone, Default)]
        struct SharedWriter(Arc<Mutex<Vec<u8>>>);

        impl Write for SharedWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().write(buf)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        /// A terminal that reports what each frame wrote.
        struct Screen {
            terminal: Terminal<HyperlinkBackend<SharedWriter>>,
            out: SharedWriter,
        }

        impl Screen {
            fn new(width: u16, height: u16, enabled: bool) -> Self {
                let out = SharedWriter::default();
                let options = TerminalOptions {
                    viewport: Viewport::Fixed(Rect::new(0, 0, width, height)),
                };
                let backend = HyperlinkBackend::new(out.clone(), enabled);
                let terminal = Terminal::with_options(backend, options).unwrap();
                Self { terminal, out }
            }

            fn draw(&mut self, render: impl FnOnce(&mut Frame)) -> Vec<Printed> {
                self.out.0.lock().clear();
                self.terminal.draw(render).unwrap();
                parse(&self.out.0.lock())
            }

            fn draw_line(&mut self, line: Line<'static>) -> Vec<Printed> {
                self.draw(|frame| frame.render_widget(Paragraph::new(line), frame.area()))
            }
        }

        /// Text printed between two OSC 8 sequences, and the link it is in.
        #[derive(Debug, PartialEq)]
        struct Printed {
            target: Option<String>,
            text: String,
        }

        fn linked(target: &str, text: &str) -> Printed {
            Printed {
                target: Some(target.into()),
                text: text.into(),
            }
        }

        fn plain(text: &str) -> Printed {
            Printed {
                target: None,
                text: text.into(),
            }
        }

        /// Split terminal output by link, keeping links around no text. Panics
        /// if a link is left open, opened inside another, or if an underline
        /// color (SGR 58) is set.
        fn parse(bytes: &[u8]) -> Vec<Printed> {
            let mut rest = std::str::from_utf8(bytes).unwrap();
            let mut printed = Vec::new();
            let mut current = plain("");
            while !rest.is_empty() {
                if let Some(csi) = rest.strip_prefix("\x1b[") {
                    let end = csi.find(|c| matches!(c, '@'..='~')).unwrap();
                    let is_sgr = csi[end..].starts_with('m');
                    assert!(
                        !(is_sgr && csi[..end].split(';').any(|param| param == "58")),
                        "underline color set: {csi:?}"
                    );
                    rest = &csi[end + 1..];
                } else if let Some(osc) = rest.strip_prefix("\x1b]8;") {
                    let (link, after) = osc.split_once("\x1b\\").unwrap();
                    let (params, url) = link.split_once(';').unwrap();
                    let target = (!url.is_empty()).then(|| url.to_string());
                    assert_ne!(target.is_some(), current.target.is_some(), "{link}");
                    assert_eq!(target.is_some(), params.starts_with("id="), "{link}");
                    let next = Printed {
                        target,
                        text: String::new(),
                    };
                    printed.push(std::mem::replace(&mut current, next));
                    rest = after;
                } else {
                    let c = rest.chars().next().unwrap();
                    assert!(!c.is_control(), "unexpected control character {c:?}");
                    current.text.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
            assert_eq!(current.target, None, "link left open");
            printed.push(current);
            printed.retain(|part| part.target.is_some() || !part.text.is_empty());
            printed
        }

        fn link(label: &str, url: &str) -> Span<'static> {
            let style = link_style(&Url::parse(url).unwrap()).unwrap();
            Span::styled(label.to_string(), style)
        }

        /// A `url` interaction modal.
        struct UrlModal {
            tui: crate::types::Tui,
            state: InteractionModal,
        }

        impl UrlModal {
            /// Draw the modal over the whole screen.
            fn draw(&mut self, screen: &mut Screen) -> Vec<Printed> {
                let Self { tui, state } = self;
                screen.draw(|frame| tui.render_interaction_modal(frame, frame.area(), state))
            }

            /// The linked text if the modal body is `body_width` columns wide.
            fn link_text(&mut self, body_width: u16) -> String {
                self.draw(&mut Screen::new(body_width + 2, HEIGHT, true))
                    .into_iter()
                    .filter(|part| part.target.is_some())
                    .map(|part| part.text)
                    .collect()
            }
        }

        fn url_modal(url: &str) -> UrlModal {
            let config = crate::tests::test_config();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let tui = rt.block_on(crate::types::Tui::init(&config)).unwrap();
            let state = InteractionModal {
                generation: 1,
                pending: PendingConfirmation {
                    key: InteractionKey {
                        id: "test".into(),
                        request_seq: 1,
                    },
                    message: "Connect Jira".into(),
                    kind: "url".into(),
                    payload: serde_json::json!({ "url": url }),
                    pending_count: 0,
                },
                child: None,
                a2ui: None,
                note: ratatui_textarea::TextArea::default(),
                scroll: Default::default(),
                submitting: false,
                error: None,
                last_key_at: std::time::Instant::now(),
                decision_guard_until: None,
            };
            UrlModal { tui, state }
        }

        fn draw_modal(url: &str, width: u16, enabled: bool) -> Vec<Printed> {
            url_modal(url).draw(&mut Screen::new(width, HEIGHT, enabled))
        }

        /// The linked text covers exactly the visible URL, and every row of it
        /// carries the whole target.
        fn assert_modal_link(url: &str, target: &str, width: u16) {
            let printed = draw_modal(url, width, true);
            let links: Vec<_> = printed.iter().filter(|p| p.target.is_some()).collect();
            for link in &links {
                assert_eq!(link.target.as_deref(), Some(target), "width {width}");
            }
            let text: String = links.iter().map(|link| link.text.as_str()).collect();
            assert_eq!(text, url, "width {width}");
            let rows = url.chars().count().div_ceil(usize::from(width - 2));
            assert_eq!(links.len(), rows, "width {width}");
        }

        fn assert_modal_plain(url: &str, width: u16, enabled: bool) {
            let printed = draw_modal(url, width, enabled);
            let [Printed { target: None, text }] = printed.as_slice() else {
                panic!("width {width}: expected only plain text: {printed:?}");
            };
            // Undo the wrapping: drop the borders and the padding.
            let text = text.replace(['│', ' '], "");
            assert!(text.contains(url), "width {width}: {text}");
        }

        #[test]
        fn parser_reports_links_around_no_text() {
            let url = "https://example.com/a";
            let output = format!("\x1b]8;id=1;{url}\x1b\\\x1b]8;;\x1b\\");
            assert_eq!(parse(output.as_bytes()), [linked(url, "")]);
        }

        #[test]
        fn modal_url_links_every_wrapped_row_to_the_full_target() {
            for width in [25, 35, 45, 60, 80, 120] {
                assert_modal_link(LONG_URL, LONG_URL, width);
            }
        }

        #[test]
        fn modal_non_ascii_url_links_to_its_ascii_form() {
            for width in [30, 80] {
                assert_modal_link(
                    "https://münchen.de/oauth/authorize?client_id=12345",
                    "https://xn--mnchen-3ya.de/oauth/authorize?client_id=12345",
                    width,
                );
                assert_modal_link(
                    "https://example.com/über/uns/oauth/authorize?client_id=12345",
                    "https://example.com/%C3%BCber/uns/oauth/authorize?client_id=12345",
                    width,
                );
            }
        }

        #[test]
        fn modal_links_a_url_only_if_all_of_it_is_drawn() {
            // The `/` and the marks are one grapheme, 101 columns wide to
            // ratatui. Without it, the modal shows another host.
            let marks = "\u{ff9e}".repeat(50);
            let disguised = format!("https://evil.com/{marks}.trusted.com/login");
            for (url, plain_at, linked_at) in [
                (disguised.as_str(), 1..=100, 118..=130),
                ("https://example.com/文档/", 1..=1, 4..=40),
                ("https://example.com/ｶﾞ/", 1..=2, 4..=40),
            ] {
                let mut modal = url_modal(url);
                for width in plain_at {
                    assert_eq!(modal.link_text(width), "", "{url} at {width}");
                }
                for width in linked_at {
                    assert_eq!(modal.link_text(width), url, "at {width}");
                }
            }
        }

        #[test]
        fn scrolling_links_the_modal_url_only_while_all_of_it_shows() {
            // 4 rows in a body of 5, under a message and a blank row.
            let url = &LONG_URL[..100];
            let mut modal = url_modal(url);
            // Keeps the footer at 2 rows: otherwise it counts down.
            modal.state.submitting = true;
            let mut screen = Screen::new(27, 9, true);
            let mut link = |modal: &mut UrlModal| -> Option<Printed> {
                let printed = modal.draw(&mut screen);
                // Rows whose borders didn't change are printed as one link.
                printed
                    .into_iter()
                    .filter(|part| part.target.is_some())
                    .reduce(|all, row| {
                        assert_eq!(row.target, all.target);
                        linked(url, &(all.text + &row.text))
                    })
            };

            assert_eq!(link(&mut modal), None);
            modal.state.scroll.page_down();
            assert_eq!(link(&mut modal), Some(linked(url, url)));
            modal.state.scroll.page_up();
            assert_eq!(link(&mut modal), None);
        }

        #[test]
        fn modal_rejected_url_stays_plain_text() {
            for width in [30, 80] {
                assert_modal_plain("http://example.com/connect/abcdefghijklm", width, true);
                assert_modal_plain("javascript:alert(1)", width, true);
            }
        }

        #[test]
        fn disabled_backend_draws_links_as_plain_text() {
            for width in [25, 35, 45, 60, 80, 120] {
                assert_modal_plain(LONG_URL, width, false);
            }
        }

        #[test]
        fn redrawing_one_cell_keeps_the_full_target() {
            let url = "https://example.com/a";
            let mut screen = Screen::new(20, 1, true);
            screen.draw_line(link("docs", url).into());

            let printed = screen.draw_line(link("dots", url).into());
            assert_eq!(printed, [linked(url, "t")]);
        }

        #[test]
        fn only_a_changed_target_redraws_the_link() {
            let (a, b) = ("https://example.com/a", "https://example.com/b");
            let mut screen = Screen::new(20, 1, true);
            assert_eq!(
                screen.draw_line(link("docs", a).into()),
                [linked(a, "docs")]
            );
            assert_eq!(screen.draw_line(link("docs", a).into()), []);
            assert_eq!(
                screen.draw_line(link("docs", b).into()),
                [linked(b, "docs")]
            );
            assert_eq!(screen.draw_line("docs".into()), [plain("docs")]);
        }

        #[test]
        fn text_around_links_is_not_linked() {
            let (a, b) = ("https://example.com/a", "https://example.com/b");
            let line = Line::from(vec![
                "see:".into(),
                link("文档", a),
                link("two", b),
                ",now".into(),
            ]);
            assert_eq!(
                Screen::new(15, 1, true).draw_line(line),
                [
                    plain("see:"),
                    linked(a, "文档"),
                    linked(b, "two"),
                    plain(",now"),
                ]
            );
        }

        #[test]
        fn unregistered_ids_are_drawn_unlinked() {
            for color in [Color::Rgb(0, 255, 255), Color::Rgb(255, 0, 0)] {
                let span = Span::styled("text", Style::default().underline_color(color));
                assert_eq!(
                    Screen::new(4, 1, true).draw_line(span.into()),
                    [plain("text")]
                );
            }
        }

        #[test]
        fn private_use_characters_are_ordinary_text() {
            let text = "\u{E000}https://example.com\u{E001}";
            for enabled in [true, false] {
                let printed = Screen::new(21, 1, enabled).draw_line(text.into());
                assert_eq!(printed, [plain(text)]);
            }
        }

        /// Fails when the cell `X` is printed, and from then on if `stays_broken`.
        struct FailingWriter {
            out: SharedWriter,
            stays_broken: bool,
            failures: usize,
        }

        impl Write for FailingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if buf == b"X" || (self.stays_broken && self.failures > 0) {
                    self.failures += 1;
                    return Err(io::Error::other(format!("failure {}", self.failures)));
                }
                self.out.write(buf)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        #[test]
        fn failed_draw_closes_the_link_and_returns_the_first_error() {
            let url = "https://example.com/a";
            let mut cells = [Cell::new("a"), Cell::new("X"), Cell::new("b")];
            for cell in &mut cells {
                cell.set_style(link("", url).style);
            }
            for stays_broken in [false, true] {
                let out = SharedWriter::default();
                let writer = FailingWriter {
                    out: out.clone(),
                    stays_broken,
                    failures: 0,
                };
                let error = HyperlinkBackend::new(writer, true)
                    .draw((0..).zip(&cells).map(|(x, cell)| (x, 0, cell)))
                    .unwrap_err();
                assert_eq!(error.to_string(), "failure 1");
                if !stays_broken {
                    assert_eq!(parse(&out.0.lock()), [linked(url, "a")]);
                }
            }
        }

        #[test]
        fn other_backend_methods_write_what_crossterm_does() {
            fn run<B: Backend<Error = io::Error>>(mut backend: B, out: &SharedWriter) -> Vec<u8> {
                backend.append_lines(2).unwrap();
                backend.hide_cursor().unwrap();
                backend.show_cursor().unwrap();
                backend.set_cursor_position((3, 4)).unwrap();
                backend.clear().unwrap();
                backend.clear_region(ClearType::CurrentLine).unwrap();
                backend.draw(std::iter::empty()).unwrap();
                backend.flush().unwrap();
                out.0.lock().clone()
            }
            let (ours, theirs) = (SharedWriter::default(), SharedWriter::default());
            assert_eq!(
                run(HyperlinkBackend::new(ours.clone(), true), &ours),
                run(CrosstermBackend::new(theirs.clone()), &theirs)
            );
        }
    }
}
