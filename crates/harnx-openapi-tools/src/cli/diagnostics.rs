const MAX_DIAGNOSTIC_DETAILS: usize = 8;
const MAX_DIAGNOSTIC_CHARS: usize = 512;

/// Catalog findings collected during construction, by kind.
pub(super) struct CatalogDiagnostics {
    pub(super) schema: Vec<String>,
    pub(super) credentials: Vec<String>,
    /// Dropped `x-harnx-call-template` / `x-harnx-result-template` values.
    pub(super) templates: Vec<String>,
}

impl CatalogDiagnostics {
    /// Move the findings out of a built catalog before it goes to dispatch.
    pub(super) fn take(catalog: &mut crate::Catalog) -> Self {
        Self {
            schema: std::mem::take(&mut catalog.schema_diagnostics),
            credentials: std::mem::take(&mut catalog.credential_diagnostics),
            templates: std::mem::take(&mut catalog.template_diagnostics),
        }
    }

    fn total(&self) -> usize {
        self.schema.len() + self.credentials.len() + self.templates.len()
    }
}

/// Emit catalog findings once after successful construction. Patch output may
/// contain operator secrets, so patched diagnostics expose counts only.
pub(super) fn emit_catalog_diagnostics(diagnostics: &CatalogDiagnostics, patched: bool) {
    let CatalogDiagnostics {
        schema,
        credentials,
        templates,
    } = diagnostics;
    if diagnostics.total() == 0 {
        return;
    }
    if patched {
        tracing::warn!(
            schema_diagnostic_count = schema.len(),
            credential_diagnostic_count = credentials.len(),
            template_diagnostic_count = templates.len(),
            "OpenAPI catalog diagnostics withheld because --spec-patch may contain secrets"
        );
        return;
    }

    let mut details = Vec::new();
    for (kind, messages) in [
        ("schema", schema),
        ("credential", credentials),
        ("template", templates),
    ] {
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
    let omitted = diagnostics.total() - details.len();
    tracing::warn!(
        schema_diagnostic_count = schema.len(),
        credential_diagnostic_count = credentials.len(),
        template_diagnostic_count = templates.len(),
        omitted_diagnostic_count = omitted,
        diagnostics = %details.join("\n"),
        "OpenAPI catalog has diagnostics; operations remain registered"
    );
}
