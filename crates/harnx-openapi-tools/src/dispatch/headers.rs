use std::collections::{HashMap, HashSet};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use serde_json::{json, Map, Value};

use crate::normalize::NormalizedOperation;

use super::{
    config::DispatchConfig,
    error::{DispatchConfigError, DispatchError, DispatchResult},
    identity::{identity_headers, IdentityHeaders},
    limits::{HEADER_BYTES, HEADER_COUNT},
    params,
};

pub(super) struct HeaderPolicy {
    pub(super) fixed: HeaderMap,
    additional: HashSet<HeaderName>,
    protected: HashSet<String>,
    pub(super) identity: IdentityHeaders,
}

impl HeaderPolicy {
    pub(super) fn from_config(
        config: &DispatchConfig,
        protected: Vec<String>,
    ) -> Result<Self, DispatchConfigError> {
        let fixed = fixed_headers(config)?;
        let credential_names = &protected;
        let identity = identity_headers(config, &fixed, credential_names)?;
        let mut protected: HashSet<_> = protected.into_iter().collect();
        // Reserve the identity names before validating --allow-header so the
        // model-facing schema drops them and a supplied one is rejected.
        for name in identity.names() {
            protected.insert(name.as_str().to_string());
        }
        let additional = config
            .allow_headers
            .iter()
            .map(|text| allowed_name(text, &fixed, &protected))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            fixed,
            additional,
            protected,
            identity,
        })
    }

    pub(super) fn has_authorization(&self) -> bool {
        self.fixed.contains_key(AUTHORIZATION)
    }

    fn model_can_set(&self, name: &HeaderName) -> bool {
        !blocked_model_header(name.as_str())
            && !self.fixed.contains_key(name)
            && !self.protected.contains(name.as_str())
    }

    pub(super) fn operation_headers(
        &self,
        op: &NormalizedOperation,
    ) -> Result<HashMap<HeaderName, String>, DispatchConfigError> {
        let mut names = HashMap::new();
        for param in &op.header_params {
            let name = parse_name(&param.name)?;
            if self.model_can_set(&name) && names.insert(name, param.name.clone()).is_some() {
                return Err(DispatchConfigError::new(
                    "API operation declares duplicate case-insensitive header names",
                ));
            }
        }
        for name in &self.additional {
            names
                .entry(name.clone())
                .or_insert_with(|| name.as_str().into());
        }
        Ok(names)
    }

    pub(super) fn request_headers(
        &self,
        op: &NormalizedOperation,
        group: Option<&Map<String, Value>>,
    ) -> DispatchResult<HeaderMap> {
        let mut headers = self.fixed.clone();
        for (key, value) in group.into_iter().flatten() {
            let name = HeaderName::from_bytes(key.as_bytes())
                .map_err(|_| DispatchError::invalid("invalid HTTP header name"))?;
            let param = op.header_params.iter().find(|param| param.name == *key);
            let value = params::header_value(value, param.map(|p| p.style))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| DispatchError::invalid("invalid HTTP header value"))?;
            headers.insert(name, value);
        }
        Ok(headers)
    }
}

pub(super) fn shape_schema(schema: &mut Value, names: &HashMap<HeaderName, String>) {
    let mut properties = schema
        .pointer("/properties/headers/properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let canonical: HashSet<&str> = names.values().map(String::as_str).collect();
    properties.retain(|key, _| canonical.contains(key.as_str()));
    for name in names.values() {
        if !properties.contains_key(name) {
            properties.insert(name.clone(), json!({"type":"string"}));
        }
    }
    let required: Vec<_> = schema
        .pointer("/properties/headers/required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.as_str().is_some_and(|key| canonical.contains(key)))
        .cloned()
        .collect();
    replace_group(schema, properties, required);
}

fn replace_group(schema: &mut Value, properties: Map<String, Value>, required: Vec<Value>) {
    if properties.is_empty() {
        if let Some(all) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            all.shift_remove("headers");
        }
    } else {
        if schema.get("properties").is_none() {
            schema["properties"] = json!({});
        }
        schema["properties"]["headers"] =
            json!({"type":"object","additionalProperties":false,"properties":properties});
        if !required.is_empty() {
            schema["properties"]["headers"]["required"] = Value::Array(required.clone());
        }
    }
    if required.is_empty() {
        if let Some(groups) = schema.get_mut("required").and_then(Value::as_array_mut) {
            groups.retain(|name| name != "headers");
        }
    }
}

pub(super) fn canonicalize_headers(
    args: &mut Value,
    names: &HashMap<HeaderName, String>,
) -> DispatchResult<()> {
    let Some(group) = args.get_mut("headers").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut canonical = Map::new();
    for (key, value) in std::mem::take(group) {
        let name = HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| DispatchError::invalid("invalid HTTP header name"))?;
        let spelling = names.get(&name).ok_or_else(|| {
            DispatchError::invalid(
                "header is protected, fixed by the operator, or not allowed for this operation",
            )
        })?;
        if canonical.insert(spelling.clone(), value).is_some() {
            return Err(DispatchError::invalid(
                "duplicate case-insensitive HTTP header",
            ));
        }
    }
    *group = canonical;
    Ok(())
}

pub(super) fn check_header_budget(headers: &HeaderMap) -> DispatchResult<()> {
    const LINE_DELIMITERS: usize = b": \r\n".len();
    let bytes = headers
        .iter()
        .map(|(name, value)| name.as_str().len() + value.len() + LINE_DELIMITERS)
        .sum::<usize>();
    if headers.len() > HEADER_COUNT || bytes > HEADER_BYTES {
        return Err(DispatchError::limit(
            "HTTP headers exceed the inline header budget",
        ));
    }
    Ok(())
}

fn fixed_headers(config: &DispatchConfig) -> Result<HeaderMap, DispatchConfigError> {
    let mut headers = HeaderMap::new();
    for raw in &config.headers {
        let (key, value) = raw.split_once(':').ok_or_else(|| {
            DispatchConfigError::new("fixed headers must be configured as name: value")
        })?;
        insert_fixed(
            &mut headers,
            parse_name(key.trim())?,
            value.trim_matches([' ', '\t']),
        )?;
    }
    if let Some(token) = &config.bearer_token {
        if token.is_empty() || token.bytes().any(|c| c.is_ascii_whitespace()) {
            return Err(DispatchConfigError::new("invalid configured bearer token"));
        }
        insert_fixed(&mut headers, AUTHORIZATION, &format!("Bearer {token}"))?;
    }
    check_header_budget(&headers).map_err(|_| {
        DispatchConfigError::new("configured headers exceed the inline header budget")
    })?;
    Ok(headers)
}

fn insert_fixed(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: &str,
) -> Result<(), DispatchConfigError> {
    if blocked_model_header(name.as_str()) && name != AUTHORIZATION {
        return Err(DispatchConfigError::new(
            "configured header is reserved for the transport or encoder",
        ));
    }
    let mut value = HeaderValue::from_str(value)
        .map_err(|_| DispatchConfigError::new("invalid fixed HTTP header value"))?;
    if !value.as_bytes().is_ascii() {
        return Err(DispatchConfigError::new("fixed HTTP headers must be ASCII"));
    }
    value.set_sensitive(true);
    if headers.insert(name, value).is_some() {
        return Err(DispatchConfigError::new(
            "duplicate fixed HTTP header or conflicting Authorization configuration",
        ));
    }
    Ok(())
}

fn parse_name(raw: &str) -> Result<HeaderName, DispatchConfigError> {
    HeaderName::from_bytes(raw.as_bytes())
        .map_err(|_| DispatchConfigError::new("invalid HTTP header name"))
}

fn allowed_name(
    raw: &str,
    fixed: &HeaderMap,
    protected: &HashSet<String>,
) -> Result<HeaderName, DispatchConfigError> {
    let name = parse_name(raw)?;
    const MAX_HEADER_NAME_BYTES: usize = 256;
    if raw.len() > MAX_HEADER_NAME_BYTES
        || blocked_model_header(name.as_str())
        || fixed.contains_key(&name)
        || protected.contains(name.as_str())
    {
        return Err(DispatchConfigError::new(
            "allowed header conflicts with a protected or fixed header",
        ));
    }
    Ok(name)
}

pub(super) fn blocked_model_header(name: &str) -> bool {
    matches!(
        name,
        "authorization"
            | "cookie"
            | "cookie2"
            | "set-cookie"
            | "set-cookie2"
            | "host"
            | "content-type"
            | "content-length"
            | "transfer-encoding"
            | "content-encoding"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "upgrade"
            | "expect"
            | "forwarded"
            | "via"
            | "x-real-ip"
            | "x-http-method"
            | "x-method-override"
            | "x-http-method-override"
            | "x-original-url"
            | "x-rewrite-url"
            | "x-original-uri"
            | "x-forwarded-client-cert"
            | "http2-settings"
    ) || name.starts_with("proxy-")
        || name.starts_with("x-forwarded-")
}
