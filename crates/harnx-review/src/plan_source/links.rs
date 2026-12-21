// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `cid:media:` attachments plan items link to.

use harnx_core::cid_url::CidUrl;

use super::ItemContent;

const MEDIA_PREFIX: &str = "cid:media:";
const MEDIA_HASH_LEN: usize = 64;

/// Media URLs linked from item content, deduplicated in first-seen order,
/// each with the items that link it.
pub(super) fn attachment_links(items: &[ItemContent]) -> Vec<(CidUrl, Vec<String>)> {
    items
        .iter()
        .flat_map(|item| {
            media_links(&item.content)
                .into_iter()
                .map(move |url| (url, &item.url))
        })
        .fold(
            Vec::new(),
            |mut links: Vec<(CidUrl, Vec<String>)>, (url, item)| {
                match links.iter_mut().find(|(known, _)| *known == url) {
                    Some((_, referenced_by)) if referenced_by.contains(item) => {}
                    Some((_, referenced_by)) => referenced_by.push(item.clone()),
                    None => links.push((url, vec![item.clone()])),
                }
                links
            },
        )
}

/// Canonical `cid:media:` URLs in `text`, in order, with duplicates.
fn media_links(text: &str) -> Vec<CidUrl> {
    text.match_indices(MEDIA_PREFIX)
        .filter(|(start, _)| starts_token(&text[..*start]))
        .filter_map(|(start, _)| media_candidate(&text[start + MEDIA_PREFIX.len()..]))
        .filter_map(|candidate| super::parse_canonical(&candidate))
        .collect()
}

/// The `cid:media:<agent>/<session>/<hash>` spelling at the start of `rest` (the text after a
/// `cid:media:` prefix), or `None` when what follows isn't one.
fn media_candidate(rest: &str) -> Option<String> {
    let end = rest.find(|c: char| !is_url_char(c)).unwrap_or(rest.len());
    let (agent, path) = rest[..end].split_once('/')?;
    let (session, tail) = path.split_once('/')?;
    let hash_len = tail
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(tail.len());
    // Check what follows the hash in the whole text, past the URL characters `end` stopped at.
    let after = &rest[agent.len() + session.len() + 2 + hash_len..];
    (hash_len == MEDIA_HASH_LEN && ends_token(after)).then(|| {
        format!(
            "{MEDIA_PREFIX}{agent}/{session}/{}",
            &tail[..MEDIA_HASH_LEN]
        )
    })
}

/// Characters that can continue a URL path, so a link must not start or end next to one.
fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "%_.~/-".contains(c)
}

/// Characters that join a URL to a query, fragment or parameter (`?u=`, `#`, `&b=`). A media
/// URL next to one sits inside some other URL rather than being linked itself.
fn is_url_joiner(c: char) -> bool {
    "?#&=+@$:;,!".contains(c)
}

/// Whether a link may start after `before`: at the start of the text, after whitespace, or
/// after Markdown or quoting punctuation such as `](`, `<`, `"`, `` ` ``, `*` or `|`. A media
/// URL run on from a path, query or fragment (`/x/cid:…`, `?u=cid:…`, `#cid:…`) doesn't count.
/// A reference definition with no space after its colon (`[ref]:cid:…`) does.
fn starts_token(before: &str) -> bool {
    opens_reference_definition(before)
        || before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "([{<\"'`*|>".contains(c))
}

/// CommonMark limits: deeper indentation is a code block, longer labels aren't labels.
const MAX_REFERENCE_INDENT: usize = 3;
const MAX_LABEL_CHARS: usize = 999;

/// Whether the current line of `before` is exactly a CommonMark reference definition's
/// opening, `[label]:`, indented at most three spaces. `a]:` inside some other URL isn't.
/// Looks back at most one label's length, so long lines stay linear.
fn opens_reference_definition(before: &str) -> bool {
    let Some(head) = before.strip_suffix("]:") else {
        return false;
    };
    // The nearest bracket or line break, within the label limit, must be the label's `[`.
    let Some((open, '[')) = head
        .char_indices()
        .rev()
        .take(MAX_LABEL_CHARS + 1)
        .find(|(_, c)| matches!(c, '[' | ']' | '\n'))
    else {
        return false;
    };
    let label = &head[open + 1..];
    // At most three spaces, then the start of the text or of the line.
    let prefix = &head[..open];
    let spaces = prefix
        .chars()
        .rev()
        .take(MAX_REFERENCE_INDENT + 1)
        .take_while(|c| *c == ' ')
        .count();
    spaces <= MAX_REFERENCE_INDENT
        && prefix.chars().rev().nth(spaces).is_none_or(|c| c == '\n')
        && label.chars().any(|c| !c.is_whitespace())
}

/// Whether the text after a 64-hex hash ends the link there. A hash run into more path,
/// query or fragment characters (`/x`, `%2F`, `-v2`, `.png`, `?x=1`, `#top`, `&b`) is part of
/// some longer token, which mustn't authorize its truncated prefix. Sentence punctuation
/// (`.`, `?`, `!`, `,`, `;`, `:`) followed by a space or the end of the text is fine.
fn ends_token(after: &str) -> bool {
    let mut chars = after.chars();
    match chars.next() {
        None => true,
        Some(c) if ".?!,;:".contains(c) => chars
            .next()
            .is_none_or(|next| !is_url_char(next) && !is_url_joiner(next)),
        Some(c) => !is_url_char(c) && !is_url_joiner(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_source::PlanItemKind;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn media(hash: &str) -> String {
        format!("cid:media:pantheon%2Fdaedalus/ayLHiQ/{hash}")
    }

    #[test]
    fn media_links_are_found_in_markdown_and_trimmed() {
        let other = "f".repeat(64);
        let text = format!(
            "See [report]({}). Also <{}>, again {}.\nBroken cid:media:x/y and cid:media:pantheon%2Fdaedalus/ayLHiQ/abc, too long {}, run on {}xyz.",
            media(HASH),
            media(&other),
            media(HASH),
            media(&"a".repeat(65)),
            media(HASH),
        );
        let urls: Vec<_> = media_links(&text).iter().map(|u| u.to_string()).collect();
        assert_eq!(urls, vec![media(HASH), media(&other), media(HASH)]);
    }

    #[test]
    fn media_links_need_a_token_boundary_on_both_sides() {
        let rejected = [
            format!("{}/extra", media(HASH)),
            format!("{}%2Fextra", media(HASH)),
            format!("{}-v2", media(HASH)),
            format!("{}_x", media(HASH)),
            format!("{}.png", media(HASH)),
            format!("https://example.com/{}", media(HASH)),
            format!("x{}", media(HASH)),
            format!("https://example.com/?u={}", media(HASH)),
            format!("https://example.com/#{}", media(HASH)),
            format!("https://example.com/?a=1&b={}", media(HASH)),
            format!("see:{}", media(HASH)),
            format!("https://example.com/a]:{}", media(HASH)),
            format!("http://[::1]:{}", media(HASH)),
            format!("text [ref]:{}", media(HASH)),
            format!("    [ref]:{}", media(HASH)),
            format!("[]:{}", media(HASH)),
            format!("[a]b]:{}", media(HASH)),
            format!("[a[b]:{}", media(HASH)),
            format!("[   ]:{}", media(HASH)),
            format!("[{}]:{}", "x".repeat(1000), media(HASH)),
            format!("{}?x=1", media(HASH)),
            format!("{}#top", media(HASH)),
            format!("{}&b=2", media(HASH)),
            format!("{}=1", media(HASH)),
        ];
        for text in &rejected {
            assert!(media_links(text).is_empty(), "{text}");
        }
        let accepted = [
            format!("{}.", media(HASH)),
            format!("({})", media(HASH)),
            format!("\"{}\"", media(HASH)),
            format!("{}, next", media(HASH)),
            format!("`{}`", media(HASH)),
            format!("Is it {}?", media(HASH)),
            format!("{}! Next", media(HASH)),
            format!("{}: the report", media(HASH)),
            format!("[a]({})", media(HASH)),
            format!("| {} |", media(HASH)),
            format!("**{}**", media(HASH)),
            format!("<{}>", media(HASH)),
            format!("[ref]:{}", media(HASH)),
            format!("[ref]: {}", media(HASH)),
            format!("Intro.\n   [ref]:{}", media(HASH)),
            format!("Intro.\r\n[ref]:{}", media(HASH)),
            format!("[{}]:{}", "x".repeat(999), media(HASH)),
            media(HASH),
        ];
        for text in &accepted {
            assert_eq!(media_links(text).len(), 1, "{text}");
        }
    }

    /// Every `cid:media:` hit looks back a bounded distance, so one long line full of
    /// near-misses is linear. A whole-line scan per hit would take minutes here.
    #[test]
    fn long_lines_of_near_miss_links_stay_linear() {
        let line = format!("{}{}", "a]:cid:media:".repeat(200_000), media(HASH));
        assert!(media_links(&line).is_empty());
        let line = format!(
            "{} [{}]:{}",
            "x".repeat(2_000_000),
            "y".repeat(999),
            media(HASH)
        );
        assert!(media_links(&line).is_empty());
    }

    #[test]
    fn attachment_links_dedupe_and_track_referencing_items() {
        let item = |url: &str, content: String| ItemContent {
            url: url.into(),
            kind: PlanItemKind::Task,
            title: String::new(),
            content,
            revision: 1,
        };
        let links = attachment_links(&[
            item("a", format!("{} {}", media(HASH), media(HASH))),
            item("b", media(HASH)),
        ]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].0.to_string(), media(HASH));
        assert_eq!(links[0].1, vec!["a".to_string(), "b".to_string()]);
    }
}
