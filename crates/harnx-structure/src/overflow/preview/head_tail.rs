//! Head/tail previews: keep both ends of oversized text and name the omitted
//! byte range, cutting at line and UTF-8 boundaries.
use super::Recovery;
use crate::overflow::recovery_json;
use crate::size::human_size;
use harnx_core::safety::sanitize_output_text;

pub(super) fn head_tail(source: &str, budget: usize, recover: Option<&Recovery<'_>>) -> String {
    let size = human_size(source.len());
    let notice = |start: usize, end: usize| match recover {
        Some(recover) => {
            let mut args = recover.args.clone();
            if let Some(map) = args.as_object_mut() {
                map.insert("byte_offset".into(), start.into());
                map.insert("byte_limit".into(), (end - start).into());
            }
            format!(
                "\n[… {} bytes omitted (bytes {start}:{end} of {size}). Read them with {} {}]\n",
                end - start,
                recover.tool,
                recovery_json(&args)
            )
        }
        None => format!(
            "\n[… {} bytes omitted (bytes {start}:{end} of {size}); original not retained]\n",
            end - start
        ),
    };
    // Widest possible notice: `notice(len, len)` already has `start` and `end`
    // at full width, but the omitted count (`end - start`, printed once in the
    // text and once as `byte_limit` when recoverable) is a single `0` there.
    // Each of those two can grow to the width of `len`.
    let reserve = notice(source.len(), source.len()).len() + 2 * source.len().to_string().len();
    if reserve >= budget {
        return notice(0, source.len()).trim().to_string();
    }
    let available = budget - reserve;
    let head_end = prefer_line_end(source, floor_boundary(source, available / 2));
    let tail_len = available - head_end;
    let tail_start = prefer_line_start(source, ceil_boundary(source, source.len() - tail_len));
    let mut preview = sanitize_output_text(&source[..head_end]);
    preview.push_str(&notice(head_end, tail_start));
    preview.push_str(&sanitize_output_text(&source[tail_start..]));
    preview
}

/// Cut the head after a newline when one is in its second half.
fn prefer_line_end(source: &str, end: usize) -> usize {
    match source[..end].rfind('\n') {
        Some(newline) if newline + 1 >= end / 2 => newline + 1,
        _ => end,
    }
}

/// Start the tail after a newline when one is in its first half.
fn prefer_line_start(source: &str, start: usize) -> usize {
    let half = (source.len() - start) / 2;
    match source[start..].find('\n') {
        Some(newline) if newline < half => start + newline + 1,
        _ => start,
    }
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Final guarantee: never return more than `budget` bytes.
pub(super) fn clip(mut text: String, budget: usize) -> String {
    if text.len() > budget {
        text.truncate(floor_boundary(&text, budget));
    }
    text
}
