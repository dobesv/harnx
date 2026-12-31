// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading the markup in the text of a Slack message.

/// The text as the person typed it, with links written out.
///
/// Slack escapes `&`, `<` and `>` in what people type, so an unescaped `<` always starts markup.
/// Mentions stay as they are, because their IDs say more than any text.
pub(super) fn plain(text: &str) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, (inside, after))) = rest
        .split_once('<')
        .and_then(|(before, markup)| Some((before, markup.split_once('>')?)))
    {
        plain.push_str(&unescaped(before));
        match link(inside) {
            Some(link) => plain.push_str(&link),
            None => plain.push_str(&format!("<{}>", unescaped(inside))),
        }
        rest = after;
    }
    plain + &unescaped(rest)
}

/// What to write for `address` or `address|label`. `None` if it is a mention.
fn link(inside: &str) -> Option<String> {
    if inside.starts_with(['@', '#', '!']) {
        return None;
    }
    let (address, label) = inside.split_once('|').unwrap_or((inside, ""));
    let (address, label) = (unescaped(address), unescaped(label));
    // Slack makes a link of an address that someone typed without its scheme.
    let without_scheme = address
        .split_once("://")
        .or_else(|| address.split_once(':'))
        .map(|(_, rest)| rest);
    if label.is_empty() || label == address || Some(label.as_str()) == without_scheme {
        Some(address)
    } else {
        Some(format!("{label} ({address})"))
    }
}

/// `&amp;` comes last, so that `&amp;lt;` becomes `&lt;`.
fn unescaped(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reads_as_it_was_typed() {
        for (text, expected) in [
            ("hello", "hello"),
            ("a &lt; b &amp;&amp; c -&gt; d", "a < b && c -> d"),
            ("write &amp;lt; for &lt;", "write &lt; for <"),
            ("&lt;https://x.example&gt;", "<https://x.example>"),
            ("&lt;@U1&gt;", "<@U1>"),
            ("a < b", "a < b"),
        ] {
            assert_eq!(plain(text), expected);
        }
    }

    #[test]
    fn links_are_written_out() {
        for (text, expected) in [
            (
                "<https://x.example/?a=1&amp;b=2>",
                "https://x.example/?a=1&b=2",
            ),
            ("see <http://x.example|x.example>.", "see http://x.example."),
            ("<https://x.example|https://x.example>", "https://x.example"),
            ("<mailto:a@x.example|a@x.example>", "mailto:a@x.example"),
            (
                "<https://x.example|the &lt;docs&gt;> and <https://y.example>",
                "the <docs> (https://x.example) and https://y.example",
            ),
        ] {
            assert_eq!(plain(text), expected);
        }
    }

    #[test]
    fn mentions_stay_as_they_are() {
        for text in [
            "<@U1> hi",
            "<#C1|general>",
            "<!here>",
            "<!subteam^S1|@team>",
        ] {
            assert_eq!(plain(text), text);
        }
    }
}
