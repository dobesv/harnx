const MAX_DIAGNOSTIC_DETAILS: usize = 8;
const MAX_DIAGNOSTIC_CHARS: usize = 512;

/// Emit catalog findings once after successful construction. Patch output may
/// contain operator secrets, so patched diagnostics expose counts only.
pub(super) fn emit_catalog_diagnostics(schema: &[String], credentials: &[String], patched: bool) {
    if schema.is_empty() && credentials.is_empty() {
        return;
    }
    if patched {
        tracing::warn!(
            schema_diagnostic_count = schema.len(),
            credential_diagnostic_count = credentials.len(),
            "OpenAPI catalog diagnostics withheld because --spec-patch may contain secrets"
        );
        return;
    }

    let mut details = Vec::new();
    for (kind, messages) in [("schema", schema), ("credential", credentials)] {
        for message in messages
            .iter()
            .take(MAX_DIAGNOSTIC_DETAILS.saturating_sub(details.len()))
        {
            let mut characters = message.chars().map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            });
            let mut bounded: String = characters.by_ref().take(MAX_DIAGNOSTIC_CHARS).collect();
            if characters.next().is_some() {
                bounded.push('…');
            }
            details.push(format!("{kind}: {bounded}"));
        }
    }
    let omitted = schema.len() + credentials.len() - details.len();
    tracing::warn!(
        schema_diagnostic_count = schema.len(),
        credential_diagnostic_count = credentials.len(),
        omitted_diagnostic_count = omitted,
        diagnostics = %details.join("\n"),
        "OpenAPI catalog has diagnostics; operations remain registered"
    );
}
