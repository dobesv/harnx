//! Which MIME types hold text, for code that stores or displays attachments.

/// `application/` subtypes that hold text.
const TEXT_APPLICATION_SUBTYPES: &[&str] = &[
    "ecmascript",
    "javascript",
    "json",
    "jsonl",
    "ndjson",
    "typescript",
    "x-javascript",
    "x-jsonlines",
    "x-ndjson",
    "x-python",
    "x-rust",
    "x-yaml",
    "xml",
    "yaml",
];

/// Whether an attachment of this MIME type holds text. Parameters and case
/// don't matter. Any `type/name+json` or `type/name+xml` counts, so SVG does.
/// A value without both a type and a subtype is never text.
///
/// Attachment tools that store files and ones that display them both ask
/// this, so whatever is stored as text can be read back as text.
pub fn is_text_mime_type(mime_type: &str) -> bool {
    let base = mime_type.split(';').next().unwrap_or_default();
    let base = base.trim().to_ascii_lowercase();
    let Some((kind, subtype)) = base.split_once('/') else {
        return false;
    };
    let malformed = |part: &str| part.is_empty() || part.contains(['/', ' ', '\t']);
    if malformed(kind) || malformed(subtype) {
        return false;
    }
    let has_text_suffix = ["+json", "+xml"]
        .iter()
        .filter_map(|suffix| subtype.strip_suffix(suffix))
        .any(|name| !name.is_empty());
    kind == "text"
        || has_text_suffix
        || (kind == "application" && TEXT_APPLICATION_SUBTYPES.contains(&subtype))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_mime_types_ignore_case_and_parameters() {
        for (mime_type, expected) in [
            ("text/plain", true),
            ("TEXT/Markdown; charset=utf-8", true),
            ("application/json", true),
            (" Application/X-Yaml ; charset=utf-8", true),
            ("application/javascript", true),
            ("application/x-rust", true),
            ("application/ld+json", true),
            ("application/ld+json; profile=\"a\"", true),
            ("image/svg+xml", true),
            ("image/png", false),
            ("application/octet-stream", false),
            ("application/octet-stream; name=a+json", false),
            ("application/jsonish", false),
            ("application/epub+zip", false),
            ("", false),
            ("text", false),
            ("text/", false),
            ("+json", false),
            ("foo+json", false),
            ("foo+xml", false),
            ("/ld+json", false),
            ("application/+json", false),
            ("application/a/b+json", false),
            ("application/a b+json", false),
        ] {
            assert_eq!(is_text_mime_type(mime_type), expected, "{mime_type}");
        }
    }
}
