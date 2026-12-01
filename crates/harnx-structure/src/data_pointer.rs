use super::{Entry, Index};

pub(super) fn matches<'a>(index: &'a Index, selector: &str) -> Result<Vec<&'a Entry>, String> {
    if !selector.is_empty() && !selector.starts_with('/') {
        return Err("Data selectors must be an outline ID or an exact JSON Pointer (empty string for root, /key/0 for children; YAML starts with /document_index).".into());
    }
    validate_json_pointer(selector)?;
    for (end, _) in selector.match_indices('/').skip(1) {
        let ancestors: Vec<_> = index
            .entries
            .iter()
            .filter(|e| e.qualified == selector[..end])
            .collect();
        if ancestors.len() > 1 {
            return Err("Ambiguous data path: an ancestor has duplicate keys. Request an outline and select the desired entry ID.".into());
        }
    }
    Ok(index
        .entries
        .iter()
        .filter(|e| e.qualified == selector)
        .collect())
}

/// Validate RFC 6901 syntax independently of the document being addressed.
pub fn validate_json_pointer(pointer: &str) -> Result<(), String> {
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err("JSON Pointer must be empty or start with /".into());
    }
    let mut chars = pointer.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return Err("Invalid JSON Pointer escape: use ~0 for tilde and ~1 for slash.".into());
        }
    }
    Ok(())
}
