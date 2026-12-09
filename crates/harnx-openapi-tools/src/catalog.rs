//! The normalized catalog: one operation table plus its compact `ToolSpec`s.
//!
//! This is the stable T2 interface consumed by T3 (dispatch reads the
//! [`NormalizedOperation`] table; discovery publishes only the compact
//! [`ToolSpec`] list) and T4 (the server registers the serialized specs).
//! Dispatch data — path templates, parameter styles, media branches — stays
//! here, never in discovery payloads.

use harnx_toolset::ToolSpec;
use serde_json::Value;

use crate::document::{SpecDocument, SpecKind};
use crate::error::SpecResult;
use crate::naming::Namer;
use crate::normalize::{normalize_document, NormalizeDiagnostics, NormalizedOperation};
use crate::security::SecuritySchemes;

/// A whole normalized specification, ready for discovery and dispatch.
#[derive(Clone, Debug)]
pub struct Catalog {
    /// The standalone server name the raw names were budgeted for.
    pub server_name: String,
    pub spec_kind: SpecKind,
    pub spec_version: String,
    /// `info.title`, informational.
    pub title: String,
    /// `info.version`, informational.
    pub info_version: String,
    /// Normalized server URLs (Swagger 2.0 `host`/`basePath`/`schemes`,
    /// OpenAPI 3.x `servers[].url`) — documentation only. The configured
    /// `--base-url` controls execution and is never taken from here.
    pub server_metadata: Vec<String>,
    /// Startup diagnostics for credential placements this release cannot
    /// supply. No values, only scheme/parameter names.
    pub credential_diagnostics: Vec<String>,
    /// Startup diagnostics for upstream schemas that contradict themselves
    /// (for example a `required` name with no property and
    /// `additionalProperties: false`). The schemas are preserved verbatim —
    /// no compatibility weakening — so an operation with one stays
    /// constructible only up to its source; see the plan's blocked-acceptance
    /// record.
    pub schema_diagnostics: Vec<String>,
    /// Startup diagnostics for `x-harnx-call-template` /
    /// `x-harnx-result-template` values that were dropped because they are
    /// not strings or do not compile. Each names the tool and the extension,
    /// never the template text. Like schema diagnostics they describe the
    /// source document and survive operation selection.
    pub template_diagnostics: Vec<String>,
    /// The document's declared scheme names, informational.
    pub security_scheme_names: Vec<String>,
    pub(crate) credential_header_names: Vec<String>,
    pub(crate) credential_query_names: Vec<String>,
    pub operations: Vec<NormalizedOperation>,
}

/// Normalize the effective (post-patch) source into a catalog through the
/// sanitized post-patch seam shared by both public builders.
///
/// With no patches this is plain [`Catalog::build`]: located document
/// diagnostics pass through unchanged. With patches applied, a
/// document-derived failure (root re-validation or any deeper
/// normalization) is sanitized to the final stage's index and a safe
/// category — the patched document may embed operator secrets, and its
/// own diagnostics would echo them. Source-independent configuration
/// errors keep their ordinary text either way. The caller passes the same
/// effective document it will use for selection, so patches are applied
/// exactly once per build.
pub(crate) fn build_from_patched(
    effective: &SpecDocument,
    server_name: &str,
    patches: &[String],
) -> SpecResult<Catalog> {
    if patches.is_empty() {
        return Catalog::build(effective, server_name);
    }
    Catalog::build(effective, server_name)
        .map_err(|error| crate::spec_patch::post_patch_failure(patches, error))
}

impl Catalog {
    /// Normalize a document into a catalog for the given server name.
    ///
    /// Fails on the first unsupported or invalid construct, with method/path
    /// context — nothing registers partially.
    pub fn build(document: &SpecDocument, server_name: &str) -> SpecResult<Self> {
        let mut namer = Namer::new(server_name)?;
        let schemes = SecuritySchemes::collect(document)?;
        let mut diagnostics = NormalizeDiagnostics::default();
        let operations = normalize_document(document, &mut namer, &schemes, &mut diagnostics)?;
        Ok(Self {
            server_name: server_name.to_string(),
            spec_kind: document.kind,
            spec_version: document.version.clone(),
            title: info_field(&document.root, "title"),
            info_version: info_field(&document.root, "version"),
            server_metadata: server_metadata(document),
            credential_diagnostics: dedup(&schemes.unsupported_scheme_types),
            schema_diagnostics: diagnostics.schema,
            template_diagnostics: diagnostics.template,
            security_scheme_names: schemes.scheme_names,
            credential_header_names: schemes.header_api_keys.into_keys().collect(),
            credential_query_names: schemes.query_api_keys.into_keys().collect(),
            // Document order (the workspace preserves JSON key order), which
            // keeps names and inventory deterministic.
            operations,
        })
    }

    // qual:api — the future tool server CLI (T4) applies the operator's
    // repeatable `--spec-patch <JAQ>` values through this seam; the patched
    // (effective) source then drives discovery and dispatch together.
    /// Normalize a document after applying the ordered operator patch list.
    ///
    /// An empty patch list behaves exactly like [`Catalog::build`]. Any
    /// patch failure — compile, runtime, cardinality, non-object output,
    /// limit, or a patched document that fails re-validation or
    /// normalization — fails atomically: nothing registers from a
    /// half-patched source. A document-derived failure after patching is
    /// reported as a sanitized indexed patch failure (see
    /// [`build_from_patched`]); source-independent configuration errors
    /// keep their ordinary diagnostics.
    pub fn build_patched(
        document: &SpecDocument,
        server_name: &str,
        patches: &[String],
        limits: crate::spec_patch::SpecPatchLimits,
    ) -> SpecResult<Self> {
        let effective = crate::spec_patch::apply_spec_patches(document, patches, limits)?;
        build_from_patched(&effective, server_name, patches)
    }

    /// The compact discovery list. One `ToolSpec` per operation.
    ///
    /// `meta` carries the operation's display templates when it declares
    /// any, and stays `None` otherwise.
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.operations
            .iter()
            .map(|operation| {
                let mut spec = ToolSpec {
                    name: operation.raw_tool_name.clone(),
                    description: operation.description.clone(),
                    input_schema: operation.input_schema.clone(),
                    cancellation_guarantee: Default::default(),
                    idempotent_hint: operation.is_idempotent(),
                    read_only_hint: operation.is_read_only(),
                    timeout_secs: None,
                    meta: None,
                };
                if let Some(template) = &operation.call_template {
                    spec = spec.with_call_template(template);
                }
                if let Some(template) = &operation.result_template {
                    spec = spec.with_result_template(template);
                }
                spec
            })
            .collect()
    }

    // qual:api — the serialized size is the payload a NATS KV registration
    // (T4) must carry; tests pin it against the broker limit.
    /// Serialized size of the discovery list — the payload a stock NATS KV
    /// registration must carry for all operations. Byte budget is a transport
    /// concern of the server (T4), but the measurement belongs here so tests
    /// can pin it.
    pub fn serialized_tool_catalog_bytes(&self) -> usize {
        serde_json::to_vec(&self.tool_specs())
            .map(|bytes| bytes.len())
            .unwrap_or(0)
    }

    // qual:api — dispatch (T3) resolves operations by raw tool name.
    /// Look up an operation by its raw tool name.
    pub fn find_operation(&self, raw_name: &str) -> Option<&NormalizedOperation> {
        self.operations
            .iter()
            .find(|operation| operation.raw_tool_name == raw_name)
    }

    // qual:api — dispatch (T3) resolves operations by method and path.
    /// Look up an operation by method and path template.
    pub fn find_by_method_path(&self, method: &str, path: &str) -> Option<&NormalizedOperation> {
        self.operations
            .iter()
            .find(|operation| operation.method == method && operation.path == path)
    }

    /// The `(method, path)` inventory, in document order.
    pub fn inventory(&self) -> Vec<(String, String)> {
        self.operations
            .iter()
            .map(|operation| (operation.method.clone(), operation.path.clone()))
            .collect()
    }
}

impl NormalizedOperation {
    /// Conservative idempotency hint: read-only methods and PUT/DELETE are
    /// wire-idempotent for API replay purposes.
    fn is_idempotent(&self) -> bool {
        matches!(
            self.method.as_str(),
            "get" | "head" | "options" | "query" | "put" | "delete"
        )
    }
}

/// `info.<field>` as a string, empty when absent.
fn info_field(root: &Value, field: &str) -> String {
    root.get("info")
        .and_then(|info| info.get(field))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The input messages in order, without duplicates.
fn dedup(messages: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for message in messages {
        if !seen.contains(message) {
            seen.push(message.clone());
        }
    }
    seen
}

/// Server URLs declared by the document, for documentation only.
fn server_metadata(document: &SpecDocument) -> Vec<String> {
    let mut urls = Vec::new();
    match document.kind {
        SpecKind::Swagger2 => {
            let host = document
                .root
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("localhost");
            let base_path = document
                .root
                .get("basePath")
                .and_then(Value::as_str)
                .unwrap_or("/");
            let schemes: Vec<String> = document
                .root
                .get("schemes")
                .and_then(Value::as_array)
                .map(|schemes| {
                    schemes
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_else(|| vec!["https".to_string()]);
            for scheme in schemes {
                urls.push(format!("{scheme}://{host}{base_path}"));
            }
        }
        SpecKind::OpenApi3 => {
            if let Some(servers) = document.root.get("servers").and_then(Value::as_array) {
                for server in servers {
                    if let Some(url) = server.get("url").and_then(Value::as_str) {
                        urls.push(url.to_string());
                    }
                }
            }
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(value: Value) -> SpecDocument {
        SpecDocument::from_value(value).unwrap()
    }

    #[test]
    fn swagger2_host_and_basepath_become_documentation_metadata() {
        harnx_core::require_nextest();
        let document = document(json!({
            "swagger": "2.0",
            "info": {"title": "Pets", "version": "1.0"},
            "host": "petstore.example.com",
            "basePath": "/v2",
            "schemes": ["https"],
            "paths": {
                "/pets": {
                    "get": {
                        "operationId": "listPets",
                        "summary": "List pets",
                        "parameters": [
                            {"name": "limit", "in": "query", "type": "integer"}
                        ]
                    }
                }
            }
        }));
        let catalog = Catalog::build(&document, "petstore").unwrap();
        assert_eq!(
            catalog.server_metadata,
            vec!["https://petstore.example.com/v2".to_string()]
        );
        assert_eq!(catalog.title, "Pets");
        assert_eq!(catalog.operations.len(), 1);
        let operation = &catalog.operations[0];
        assert_eq!(operation.raw_tool_name, "listPets");
        assert_eq!(operation.method, "get");
        assert_eq!(operation.query_params[0].name, "limit");
        assert_eq!(catalog.find_operation("listPets").unwrap().path, "/pets");
    }

    #[test]
    fn catalog_exposes_inventory_and_specs() {
        harnx_core::require_nextest();
        let document = document(json!({
            "swagger": "2.0",
            "paths": {
                "/a": {"get": {"operationId": "getA"}},
                "/b": {"post": {"operationId": "createB"}}
            }
        }));
        let catalog = Catalog::build(&document, "srv").unwrap();
        assert_eq!(
            catalog.inventory(),
            vec![
                ("get".to_string(), "/a".to_string()),
                ("post".to_string(), "/b".to_string())
            ]
        );
        let specs = catalog.tool_specs();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].name, "getA");
        assert!(specs[0].idempotent_hint);
        assert!(specs[0].read_only_hint);
        assert!(!specs[1].idempotent_hint);
        assert!(catalog.serialized_tool_catalog_bytes() > 0);
    }

    #[test]
    fn media_branches_survive_into_dispatch_data_only() {
        harnx_core::require_nextest();
        let document = document(json!({
            "openapi": "3.0.1",
            "paths": {
                "/upload": {
                    "post": {
                        "operationId": "upload",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {"file": {"type": "string", "format": "binary"}}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }));
        let catalog = Catalog::build(&document, "srv").unwrap();
        let operation = catalog.find_operation("upload").unwrap();
        let branches: Vec<String> = operation
            .body
            .as_ref()
            .unwrap()
            .branches
            .iter()
            .map(|branch| branch.media_type.to_string())
            .collect();
        assert_eq!(branches, vec!["multipart/form-data"]);
        // The published input is the envelope; branches stay out of it.
        assert!(operation.input_schema["properties"]["body"]["properties"]["parts"].is_object());
    }

    /// One searchable operation whose extensions the caller supplies, next
    /// to a plain operation that declares none.
    fn template_document(extensions: Value) -> SpecDocument {
        let mut search = json!({
            "operationId": "searchMessages",
            "parameters": [{
                "name": "query",
                "in": "query",
                "schema": {"type": "string", "x-vendor-hint": "drop-me"}
            }],
            "responses": {"200": {"description": "ok"}}
        });
        search
            .as_object_mut()
            .unwrap()
            .extend(extensions.as_object().unwrap().clone());
        document(json!({
            "openapi": "3.0.1",
            "paths": {
                "/search": {"get": search},
                "/plain": {"get": {"operationId": "plain", "responses": {}}}
            }
        }))
    }

    fn spec<'a>(specs: &'a [ToolSpec], name: &str) -> &'a ToolSpec {
        specs.iter().find(|spec| spec.name == name).unwrap()
    }

    #[test]
    fn operation_templates_become_tool_meta() {
        harnx_core::require_nextest();
        let catalog = Catalog::build(
            &template_document(json!({
                "x-harnx-call-template": "Searched for \"{{ args.query.query }}\"",
                "x-harnx-result-template": "HTTP {{ result.status }}"
            })),
            "srv",
        )
        .unwrap();
        assert!(catalog.template_diagnostics.is_empty());
        let specs = catalog.tool_specs();
        let meta = spec(&specs, "searchMessages").meta.as_ref().unwrap();
        assert_eq!(
            Value::Object(meta.clone()),
            json!({
                "call_template": "Searched for \"{{ args.query.query }}\"",
                "result_template": "HTTP {{ result.status }}"
            })
        );
        assert!(spec(&specs, "plain").meta.is_none());
    }

    #[test]
    fn operations_without_templates_keep_meta_none() {
        harnx_core::require_nextest();
        let catalog = Catalog::build(&template_document(json!({})), "srv").unwrap();
        assert!(catalog.template_diagnostics.is_empty());
        assert!(catalog.tool_specs().iter().all(|spec| spec.meta.is_none()));
    }

    #[test]
    fn schema_extensions_are_stripped_while_operation_templates_survive() {
        harnx_core::require_nextest();
        let catalog = Catalog::build(
            &template_document(json!({"x-harnx-call-template": "Searched"})),
            "srv",
        )
        .unwrap();
        let specs = catalog.tool_specs();
        let search = spec(&specs, "searchMessages");
        assert_eq!(
            search.meta.as_ref().unwrap()["call_template"],
            json!("Searched")
        );
        assert!(
            !search.input_schema.to_string().contains("x-vendor-hint"),
            "schema x-* keys must still be compacted away: {}",
            search.input_schema
        );
        assert_eq!(
            search.input_schema["properties"]["query"]["properties"]["query"],
            json!({"type": "string"})
        );
    }

    #[test]
    fn invalid_or_non_string_template_is_dropped_and_its_sibling_kept() {
        harnx_core::require_nextest();
        for (extensions, kept_key, kept_value, dropped_key, problem) in [
            (
                json!({
                    "x-harnx-call-template": "{{ args.query.query",
                    "x-harnx-result-template": "HTTP {{ result.status }}"
                }),
                "result_template",
                "HTTP {{ result.status }}",
                "x-harnx-call-template",
                "it does not compile as a MiniJinja template",
            ),
            (
                json!({
                    "x-harnx-call-template": "Searched",
                    "x-harnx-result-template": 42
                }),
                "call_template",
                "Searched",
                "x-harnx-result-template",
                "it is not a string",
            ),
        ] {
            let catalog = Catalog::build(&template_document(extensions), "srv").unwrap();
            let specs = catalog.tool_specs();
            assert_eq!(specs.len(), 2, "the operation stays listed");
            let meta = spec(&specs, "searchMessages").meta.as_ref().unwrap();
            assert_eq!(meta.len(), 1, "only the valid key survives: {meta:?}");
            assert_eq!(meta[kept_key], json!(kept_value));
            assert_eq!(
                catalog.template_diagnostics,
                vec![format!(
                    "API tool searchMessages (GET /search): dropped {dropped_key} because \
                     {problem}; the tool keeps its default display"
                )]
            );
        }
    }
}
