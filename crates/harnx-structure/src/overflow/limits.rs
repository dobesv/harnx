//! Cheap overflow predicates for unselected text; no source copies on the hot path.
use harnx_core::safety::{sanitize_output_text, truncate_output, TruncateOpts};

// Keep this predicate aligned with safety::sanitize_output_text; parity tests
// compare both counters with the ordinary renderer at byte and line boundaries.
fn visible(ch: char) -> bool {
    ch != '\u{fffd}' && (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
}
fn unselected(opts: &TruncateOpts) -> bool {
    opts.offset.is_none()
        && opts.limit.is_none()
        && opts.line_head_bytes == 0
        && opts.line_tail_bytes == 0
}
fn over_limits(bytes: usize, lines: usize, opts: &TruncateOpts) -> bool {
    let window = opts.head_lines.saturating_add(opts.tail_lines);
    bytes > opts.max_output_bytes.max(1) || (window > 0 && lines > window)
}

pub fn exceeds(source: &str, opts: &TruncateOpts) -> bool {
    if !unselected(opts) {
        let sanitized = sanitize_output_text(source);
        return truncate_output(&sanitized, opts) != sanitized;
    }
    let (mut bytes, mut lines, mut active) = (0, 0, false);
    for ch in source.chars().filter(|ch| visible(*ch)) {
        if !active {
            lines += 1;
            active = true;
        }
        bytes += ch.len_utf8();
        if over_limits(bytes, lines, opts) {
            return true;
        }
        if ch == '\n' {
            active = false;
        }
    }
    false
}

/// Match sanitized content-read rows, including CRLF removal and the absence of
/// a final newline after joining. A CR is held until we know whether LF follows.
pub fn read_exceeds(source: &str, opts: &TruncateOpts, numbered: bool) -> bool {
    if !unselected(opts) {
        return selected_read_exceeds(source, opts, numbered);
    }
    let (mut bytes, mut lines, mut active, mut pending_cr) = (0usize, 0usize, false, false);
    let mut last_line_start = 0;
    for ch in source.chars().filter(|ch| visible(*ch)) {
        if !active {
            bytes += usize::from(lines > 0);
            last_line_start = bytes;
            lines += 1;
            if numbered {
                bytes += lines.ilog10() as usize + 1 + ": ".len();
            }
            active = true;
        }
        match ch {
            '\n' => {
                pending_cr = false;
                active = false;
            }
            '\r' => {
                bytes += usize::from(pending_cr);
                pending_cr = true;
            }
            _ => {
                bytes += ch.len_utf8() + usize::from(pending_cr);
                pending_cr = false;
            }
        }
        let rendered_lines = lines.saturating_sub(usize::from(bytes == last_line_start));
        if over_limits(bytes, rendered_lines, opts) {
            return true;
        }
    }
    let bytes = bytes + usize::from(pending_cr);
    let rendered_lines = lines.saturating_sub(usize::from(bytes == last_line_start));
    over_limits(bytes, rendered_lines, opts)
}

fn selected_read_exceeds(source: &str, opts: &TruncateOpts, numbered: bool) -> bool {
    let sanitized = sanitize_output_text(source);
    let rendered = sanitized
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if numbered {
                format!("{}: {line}", i + 1)
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    truncate_output(&rendered, opts) != rendered
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn streaming_counts_match_normal_rendering_at_byte_and_line_boundaries() {
        for source in [
            "",
            "a\n",
            "a\r",
            "\r\n",
            "a\r\nb\n",
            "\n\n",
            "\n\n\n",
            "a\n\n",
            "\r\r\n",
            "日本語\u{fffd}\u{1b}\t\n",
            "a\r\u{1b}\nb",
            "a\nb\nc",
        ] {
            for cap in 0..30 {
                let opts = TruncateOpts {
                    max_output_bytes: cap,
                    head_lines: 1,
                    tail_lines: 1,
                    ..Default::default()
                };
                let clean = sanitize_output_text(source);
                assert_eq!(
                    exceeds(source, &opts),
                    truncate_output(&clean, &opts) != clean,
                    "{source:?}, cap {cap}"
                );
                for numbered in [false, true] {
                    assert_eq!(
                        read_exceeds(source, &opts, numbered),
                        selected_read_exceeds(source, &opts, numbered),
                        "{source:?}, cap {cap}, numbered {numbered}"
                    );
                }
            }
        }
    }
}
