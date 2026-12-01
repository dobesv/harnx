//! IDs bind immutable source projections, not a mutable tail or a display label.
use super::{json, NavigationContext, SessionLogEntry, Value};
use sha2::{Digest, Sha256};

const HASH_BYTES: usize = 16;
const HASH_HEX_LEN: usize = HASH_BYTES * 2;
const MAX_HISTORY_ID_BYTES: usize = 64;

pub(super) fn selected_index(id: &str) -> Result<u64, String> {
    if id.len() > MAX_HISTORY_ID_BYTES {
        return Err("history select ID is too long".into());
    }
    let parts: Vec<_> = id.split(':').collect();
    let ["h1", index, hash] = parts.as_slice() else {
        return Err("select must be an h1 history ID from view=outline; use section for a symbol or JSON Pointer".into());
    };
    if hash.len() != HASH_HEX_LEN
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err("invalid history select digest".into());
    }
    index
        .parse()
        .map_err(|_| "invalid history entry index in select".into())
}

pub(super) fn history_entry_id(
    index: u64,
    entry: &SessionLogEntry,
    context: &NavigationContext<'_>,
) -> Result<String, String> {
    let rendered = canonical_projection(entry)?.to_string();
    let mut hash = Sha256::new();
    for part in [
        "history-navigation-v1",
        context.session,
        &index.to_string(),
        &json!(context.call_id).to_string(),
        &rendered,
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    let digest: String = hash
        .finalize()
        .iter()
        .take(HASH_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("h1:{index}:{digest}"))
}

pub(super) fn canonical_projection(entry: &SessionLogEntry) -> Result<Value, String> {
    let mut value =
        serde_json::to_value(entry).map_err(|e| format!("cannot project history entry: {e}"))?;
    // Typed records contain randomized HashMaps (notably DataUrls). Both IDs
    // and navigation source bytes must use this same deterministic projection.
    value.sort_all_objects();
    Ok(value)
}

pub(super) fn validate_history_pointer(pointer: &str) -> Result<(), String> {
    harnx_structure::validate_json_pointer(pointer)
        .map_err(|message| format!("Invalid content_pointer: {message}"))
}

pub(super) fn selection_arguments(id: &str, call_id: Option<&str>) -> Value {
    let mut args = json!({"select":id});
    if let Some(call_id) = call_id {
        args["call_id"] = call_id.into();
    }
    args
}
