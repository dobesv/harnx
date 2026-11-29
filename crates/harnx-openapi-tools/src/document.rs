//! Parsed specification document: version detection and byte parsing.
//!
//! Supports Swagger 2.0 and OpenAPI 3.0.x–3.2.x from JSON or YAML. Other
//! versions are rejected with an actionable message. This module is
//! pure: it turns bytes into a [`SpecDocument`] and never touches the
//! network. Bounded local reads and policy-gated remote fetches live in
//! [`crate::load`], which hands the loaded bytes to the same parser with
//! its configured byte budget.

mod yaml;

use std::path::Path;

use serde_json::Value;

use crate::{
    error::{SpecError, SpecResult},
    load::DEFAULT_MAX_SPEC_BYTES,
};

// Bound non-string values and container allocations independently of text.
const MAX_YAML_VALUES: usize = 256 * 1024;

/// Which dialect a document declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecKind {
    /// `swagger: "2.0"`.
    Swagger2,
    /// `openapi: "3.0.x"`, `"3.1.x"` or `"3.2.x"`.
    OpenApi3,
}

/// A parsed specification, kept as the raw JSON value tree.
///
/// Order of paths, media entries and map keys is preserved (the workspace
/// enables `serde_json/preserve_order`), which is what makes catalog names
/// deterministic for a given document.
#[derive(Clone, Debug)]
pub struct SpecDocument {
    pub kind: SpecKind,
    /// The raw `swagger` / `openapi` version string.
    pub version: String,
    pub root: Value,
}

impl SpecDocument {
    /// Classify an already-parsed document tree.
    pub fn from_value(root: Value) -> SpecResult<Self> {
        let openapi = root.get("openapi").and_then(Value::as_str);
        let swagger = root.get("swagger").and_then(Value::as_str);
        let (kind, version) = match (openapi, swagger) {
            (Some(version), _) if supported_openapi_version(version) => {
                (SpecKind::OpenApi3, version)
            }
            (Some(version), _) => {
                return Err(SpecError::unsupported(
                    "document",
                    format!(
                        "unknown OpenAPI version {version:?}; supported versions are Swagger 2.0 \
                         and OpenAPI 3.0.x, 3.1.x, 3.2.x (stable versions only)"
                    ),
                ));
            }
            (None, Some("2.0")) => (SpecKind::Swagger2, "2.0"),
            (None, Some(version)) => {
                return Err(SpecError::unsupported(
                    "document",
                    format!(
                        "unknown Swagger version {version:?}; supported versions are Swagger 2.0 \
                         and OpenAPI 3.0.x, 3.1.x, 3.2.x (stable versions only)"
                    ),
                ));
            }
            (None, None) => {
                return Err(SpecError::unsupported(
                    "document",
                    "neither an `openapi` (3.0.x–3.2.x) nor a `swagger: \"2.0\"` field was found",
                ));
            }
        };
        if !root.get("paths").map(Value::is_object).unwrap_or(false) {
            return Err(SpecError::invalid(
                "document",
                "the `paths` field is missing or not an object",
            ));
        }
        Ok(Self {
            kind,
            version: version.to_string(),
            root,
        })
    }

    /// Parse specification bytes. JSON (leading `{`) and YAML are both
    /// accepted; YAML decoding is bounded as in [`Self::from_yaml`].
    pub fn parse(bytes: &[u8]) -> SpecResult<Self> {
        Self::parse_with_yaml_byte_limit(bytes, DEFAULT_MAX_SPEC_BYTES)
    }

    // qual:allow(iosp) — two-way JSON/YAML dispatch: the branch decision and
    // the two parser calls cannot be separated without hiding the dispatch.
    pub(crate) fn parse_with_yaml_byte_limit(bytes: &[u8], max_bytes: usize) -> SpecResult<Self> {
        let leading = bytes
            .iter()
            .find(|b| !b.is_ascii_whitespace())
            .copied()
            .unwrap_or(0);
        if leading == b'{' {
            Self::from_json(bytes)
        } else {
            Self::from_yaml_with_limits(bytes, max_bytes, MAX_YAML_VALUES)
        }
    }

    /// Parse a JSON specification.
    pub fn from_json(bytes: &[u8]) -> SpecResult<Self> {
        let root: Value = serde_json::from_slice(bytes).map_err(|error| {
            SpecError::invalid("document", format!("invalid JSON specification: {error}"))
        })?;
        Self::from_value(root)
    }

    /// Parse a YAML specification. Aliases are allowed within the decoded
    /// limits: 8 MiB of UTF-8 strings and keys, and 262,144 values.
    pub fn from_yaml(bytes: &[u8]) -> SpecResult<Self> {
        Self::from_yaml_with_limits(bytes, DEFAULT_MAX_SPEC_BYTES, MAX_YAML_VALUES)
    }

    fn from_yaml_with_limits(
        bytes: &[u8],
        max_bytes: usize,
        max_values: usize,
    ) -> SpecResult<Self> {
        let root = yaml::decode(bytes, max_bytes, max_values).map_err(|error| {
            SpecError::invalid("document", format!("invalid YAML specification: {error}"))
        })?;
        Self::from_value(root)
    }

    // qual:api — local file loading is the documented entry point for the
    // tool server (T3/T4) and the test fixtures.
    /// Read and parse a local specification file. Never contacts the network.
    pub fn from_path(path: &Path) -> SpecResult<Self> {
        let bytes = std::fs::read(path)?;
        Self::parse(&bytes)
    }
}

fn supported_openapi_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    matches!(parts.as_slice(), ["3", "0" | "1" | "2", patch]
        if !patch.is_empty()
            && patch.bytes().all(|byte| byte.is_ascii_digit())
            && (patch.len() == 1 || !patch.starts_with('0')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> SpecResult<SpecDocument> {
        SpecDocument::parse(text.as_bytes())
    }

    const MINIMAL_SWAGGER: &str = r#"{"swagger": "2.0", "paths": {}}"#;
    const MINIMAL_OAS3: &str = r#"{"openapi": "3.0.1", "paths": {}}"#;

    #[test]
    fn detects_swagger2_and_oas3() {
        harnx_core::require_nextest();
        let swagger = parse(MINIMAL_SWAGGER).unwrap();
        assert_eq!(swagger.kind, SpecKind::Swagger2);
        let oas3 = parse(MINIMAL_OAS3).unwrap();
        assert_eq!(oas3.kind, SpecKind::OpenApi3);
    }

    #[test]
    fn accepts_yaml_documents() {
        harnx_core::require_nextest();
        let document = parse("swagger: \"2.0\"\npaths: {}\n").unwrap();
        assert_eq!(document.kind, SpecKind::Swagger2);
    }

    #[test]
    fn yaml_counts_values_inside_aliased_collections() {
        harnx_core::require_nextest();
        let yaml = b"openapi: 3.0.1\npaths: {}\nx-defaults: &defaults {items: [false, null, 1]}\nx-copy: *defaults\n";
        let error = SpecDocument::from_yaml_with_limits(yaml, 1024, 12)
            .unwrap_err()
            .to_string();
        assert!(error.contains("decoded YAML exceeds the limit of 12 values"));

        let document = SpecDocument::from_yaml_with_limits(yaml, 1024, 13).unwrap();
        assert_eq!(
            document.root["x-copy"]["items"],
            serde_json::json!([false, null, 1])
        );
    }

    #[test]
    fn yaml_counts_utf8_bytes_in_aliased_keys() {
        harnx_core::require_nextest();
        let yaml = b"openapi: 3.0.1\npaths: {}\nx-key: &key \"\\u00e9\"\nx-ext:\n  *key : 0\n";
        let error = SpecDocument::from_yaml_with_limits(yaml, 30, 32)
            .unwrap_err()
            .to_string();
        assert!(error.contains("decoded YAML exceeds the limit of 30 bytes of strings and keys"));

        let document = SpecDocument::from_yaml_with_limits(yaml, 31, 32).unwrap();
        assert_eq!(document.root["x-key"], "é");
        assert_eq!(document.root["x-ext"]["é"], 0);
    }

    #[test]
    fn detects_all_stable_openapi_lines_in_json_and_yaml() {
        harnx_core::require_nextest();
        for version in [
            "3.0.0", "3.0.4", "3.1.0", "3.1.1", "3.1.2", "3.2.0", "3.2.1",
        ] {
            for source in [
                format!(r#"{{"openapi":"{version}","paths":{{}}}}"#),
                format!("openapi: {version}\npaths: {{}}\n"),
            ] {
                let document = parse(&source).unwrap();
                assert_eq!(document.kind, SpecKind::OpenApi3);
                assert_eq!(document.version, version);
            }
        }
    }

    #[test]
    fn rejects_malformed_future_and_prerelease_versions() {
        harnx_core::require_nextest();
        for version in [
            "3.0",
            "3.00.1",
            "3.0.01",
            "3.0.1.2",
            "3.01.0",
            "3.1",
            "3.10.0",
            "3.2.0-rc1",
            "3.2.1+build",
            "3.3.0",
            "4.0.0",
        ] {
            let error = parse(&format!(r#"{{"openapi":"{version}","paths":{{}}}}"#))
                .unwrap_err()
                .to_string();
            assert!(error.contains("supported versions"), "{version}: {error}");
        }
    }

    #[test]
    fn rejects_missing_paths_and_unknown_versions() {
        harnx_core::require_nextest();
        assert!(parse(r#"{"openapi": "4.0.0"}"#).is_err());
        assert!(parse(r#"{"swagger": "1.2"}"#).is_err());
        assert!(parse(r#"{"info": {}}"#).is_err());
        assert!(parse(r#"{"openapi": "3.0.1"}"#).is_err());
    }
}
