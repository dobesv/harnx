use serde_json::{Map, Value};

use crate::document::SpecDocument;
use crate::error::{SpecError, SpecResult};

use super::{METHODS, PATH_ITEM_FIELDS};

/// One operation under normalization, with its borrowed document context.
pub(crate) struct OperationSite<'a> {
    pub(crate) document: &'a SpecDocument,
    pub(crate) path: &'a str,
    pub(crate) method: &'a str,
    pub(crate) path_item: &'a Map<String, Value>,
    pub(crate) operation: &'a Map<String, Value>,
    pub(crate) context: String,
}

/// Every operation site of a document, in document order, rejecting malformed
/// path items and unsupported path-item `$ref`s up front.
pub(crate) fn operation_sites<'a>(
    document: &'a SpecDocument,
) -> SpecResult<Vec<OperationSite<'a>>> {
    let Some(paths) = document.root.get("paths").and_then(Value::as_object) else {
        return Err(SpecError::invalid(
            "document",
            "the `paths` field is missing or not an object",
        ));
    };
    let mut sites = Vec::new();
    for (path, path_item) in paths {
        sites.extend(path_item_sites(document, path, path_item)?);
    }
    Ok(sites)
}

/// Diagnostic location for a path-level problem.
fn path_location(path: &str) -> String {
    format!("path {path}")
}

/// The operation sites of one path item.
fn path_item_sites<'a>(
    document: &'a SpecDocument,
    path: &'a str,
    path_item: &'a Value,
) -> SpecResult<Vec<OperationSite<'a>>> {
    let Some(path_item) = path_item.as_object() else {
        return Err(SpecError::invalid(
            path_location(path),
            "the path item is not an object",
        ));
    };
    if path_item.contains_key("$ref") {
        return Err(SpecError::unsupported(
            path_location(path),
            "path-item `$ref` is not supported; inline the referenced path item",
        ));
    }
    let mut sites = Vec::new();
    let methods = if document.version.starts_with("3.2.") {
        &METHODS[..]
    } else {
        &METHODS[..8]
    };
    for &method in methods {
        if let Some(operation) = path_item.get(method) {
            sites.push(operation_site(
                document, path, method, path_item, operation,
            )?);
        }
    }
    if document.version.starts_with("3.2.") {
        sites.extend(additional_sites(document, path, path_item)?);
    }
    for key in path_item.keys() {
        if supported_path_item_key(key, methods, document.version.starts_with("3.2.")) {
            continue;
        }
        return Err(SpecError::unsupported(
            path_location(path),
            format!(
                "unsupported HTTP method `{key}`; supported methods: {}",
                methods.join(", ")
            ),
        ));
    }
    Ok(sites)
}

fn supported_path_item_key(key: &str, methods: &[&str], additional: bool) -> bool {
    methods.contains(&key)
        || (key == "additionalOperations" && additional)
        || PATH_ITEM_FIELDS.contains(&key)
        || key.starts_with("x-")
}

/// The site of one operation, validating that the entry is an object.
fn operation_site<'a>(
    document: &'a SpecDocument,
    path: &'a str,
    method: &'a str,
    path_item: &'a Map<String, Value>,
    operation: &'a Value,
) -> SpecResult<OperationSite<'a>> {
    let Some(operation) = operation.as_object() else {
        return Err(SpecError::invalid(
            format!("{} {path}", method.to_uppercase()),
            "the operation is not an object",
        ));
    };
    Ok(OperationSite {
        document,
        path,
        method,
        path_item,
        operation,
        context: format!("{} {path}", method.to_uppercase()),
    })
}

/// Keep extension-method capitalization exactly as advertised on the wire.
fn additional_sites<'a>(
    document: &'a SpecDocument,
    path: &'a str,
    path_item: &'a Map<String, Value>,
) -> SpecResult<Vec<OperationSite<'a>>> {
    let Some(additional) = path_item.get("additionalOperations") else {
        return Ok(Vec::new());
    };
    let additional = additional.as_object().ok_or_else(|| {
        SpecError::invalid(
            path_location(path),
            "additionalOperations must be an object",
        )
    })?;
    let mut sites = Vec::new();
    for (method, operation) in additional {
        if reqwest::Method::from_bytes(method.as_bytes()).is_err()
            || METHODS
                .iter()
                .any(|fixed| method.eq_ignore_ascii_case(fixed))
        {
            return Err(SpecError::unsupported(path_location(path), format!(
                "invalid additionalOperations method {method:?}; use an HTTP token other than a fixed method"
            )));
        }
        sites.push(operation_site(
            document, path, method, path_item, operation,
        )?);
    }
    Ok(sites)
}
