//! Byte paging: raw body text from a byte position, cut between whole
//! characters, used for `byte_offset` reads and for a line too long to fit
//! a page on its own.

use super::page::{fit_largest, Found, Shown};
use super::text::{ceil_boundary, floor_boundary, BodyText};
use super::too_small;
use serde_json::{json, Value};

/// How a byte page continues: the caller's `byte_limit`, and the line it
/// switched from when line paging met a line too long for one page.
#[derive(Debug, Clone, Copy)]
struct ByteRun {
    byte_limit: Option<usize>,
    switched_from: Option<usize>,
}

impl Found<'_> {
    /// The first requested line alone is over the budget: show as much of
    /// it as fits and continue by byte position.
    pub(super) fn long_line(&self, text: &BodyText, line: usize) -> Result<Value, String> {
        let (start, end) = (text.line_start(line), text.line_end(line));
        if start == end {
            return Err(too_small(self.budget));
        }
        self.byte_slices(
            text,
            start,
            end,
            ByteRun {
                byte_limit: None,
                switched_from: Some(line),
            },
        )
    }

    /// Raw body bytes from `byte_offset`, at most `byte_limit` of them.
    pub(super) fn bytes(
        &self,
        text: &BodyText,
        byte_offset: usize,
        byte_limit: Option<usize>,
    ) -> Result<Value, String> {
        let body = text.body;
        if byte_offset > body.len() {
            return Err(format!(
                "byte_offset {byte_offset} is past the end of the body ({} bytes)",
                body.len()
            ));
        }
        if !body.is_char_boundary(byte_offset) {
            return Err(format!(
                "byte_offset {byte_offset} is not at a UTF-8 character boundary; next valid \
                 offset is {}",
                ceil_boundary(body, byte_offset)
            ));
        }
        if byte_offset == body.len() {
            let shown = self.byte_page(
                text,
                byte_offset,
                byte_offset,
                byte_offset,
                ByteRun {
                    byte_limit,
                    switched_from: None,
                },
            );
            return self.checked(self.assemble(text, shown));
        }
        let proposed = byte_limit.map_or(body.len(), |limit| byte_offset.saturating_add(limit));
        self.byte_slices(
            text,
            byte_offset,
            proposed,
            ByteRun {
                byte_limit,
                switched_from: None,
            },
        )
    }

    /// The longest slice from `start` up to `proposed` that fits, at least
    /// one whole character, so paging always moves on.
    fn byte_slices(
        &self,
        text: &BodyText,
        start: usize,
        proposed: usize,
        run: ByteRun,
    ) -> Result<Value, String> {
        let body = text.body;
        let one = ceil_boundary(body, start + 1);
        let end = floor_boundary(body, proposed).max(one);
        // The slice is part of the response, so it can't be longer than the
        // budget; this keeps the search short for a huge line.
        let page = fit_largest(
            (end - start).min(self.budget.applied),
            self.budget,
            |count| {
                let stop = floor_boundary(body, start + count).max(one);
                self.assemble(text, self.byte_page(text, start, stop, end, run))
            },
        );
        page.map(|(_, page)| page)
            .ok_or_else(|| too_small(self.budget))
    }

    fn byte_page(
        &self,
        text: &BodyText,
        start: usize,
        stop: usize,
        end: usize,
        run: ByteRun,
    ) -> Shown {
        let ByteRun {
            byte_limit,
            switched_from,
        } = run;
        let body = text.body;
        let next = (stop < body.len()).then(|| {
            self.next(json!({
                "byte_offset": stop,
                "byte_limit": byte_limit.filter(|_| switched_from.is_none()),
            }))
        });
        let note = match (&next, switched_from) {
            (None, _) => "[end of body]".to_string(),
            (Some(next), Some(line)) => format!(
                "[line {line} alone is over max_output_bytes, so this page is its first {} \
                 bytes; byte paging continues with {next}]",
                stop - start
            ),
            (Some(next), None) if stop < end => {
                format!("[cut at max_output_bytes: continue with {next}]")
            }
            (Some(next), None) => format!("[more bytes: continue with {next}]"),
        };
        let start_line = text.line_of(start);
        Shown {
            detail: format!("bytes {start}-{stop}, from line {start_line}"),
            text: body[start..stop].to_string(),
            note,
            fields: json!({
                "mode": "bytes",
                "byte_offset": start,
                "byte_end": stop,
                "start_line": start_line,
                "text": &body[start..stop],
                "rows": [],
            }),
            truncated: stop < end || switched_from.is_some(),
            next,
        }
    }
}
