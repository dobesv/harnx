// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shortens what reviewers wrote so that a prompt stays within its size limit.

/// Room kept for the marker that ends cut text.
pub(super) const CUT_MARKER_BYTES: usize = 64;

/// `text` if it fits in `max` bytes, else its start and a marker saying how much was cut.
/// Text the marker wouldn't shorten stays whole.
pub(super) fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub(CUT_MARKER_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = format!(
        "{}\n[cut short: {} more bytes in the review]",
        &text[..end],
        text.len() - end
    );
    if cut.len() < text.len() {
        cut
    } else {
        text.to_owned()
    }
}

/// How many bytes each of `lengths` may use so that they take about `budget` together: the short
/// ones all they need, and the others the same share of what is left.
pub(super) fn fair_shares(lengths: &[usize], budget: usize) -> Vec<usize> {
    let mut shortest_first: Vec<usize> = (0..lengths.len()).collect();
    shortest_first.sort_by_key(|&at| lengths[at]);
    let mut shares = vec![0; lengths.len()];
    let mut room = budget;
    for (done, &at) in shortest_first.iter().enumerate() {
        shares[at] = lengths[at].min(room / (lengths.len() - done));
        room -= shares[at];
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_never_lengthens_text() {
        let short = "x".repeat(CUT_MARKER_BYTES / 2);
        assert_eq!(cut(&short, 1), short);
    }

    #[test]
    fn cut_keeps_whole_characters_and_reports_the_rest() {
        assert_eq!(cut("short", 10), "short");
        let long = "é".repeat(100);
        let text = cut(&long, CUT_MARKER_BYTES + 5);
        assert!(text.starts_with("éé\n[cut short: 196 more bytes"), "{text}");
        assert!(text.len() <= CUT_MARKER_BYTES + 5);
    }

    #[test]
    fn long_texts_share_what_short_ones_leave() {
        assert_eq!(fair_shares(&[500, 10, 900], 110), [50, 10, 50]);
        assert_eq!(fair_shares(&[5, 10], 100), [5, 10]);
        assert!(fair_shares(&[], 100).is_empty());
    }
}
