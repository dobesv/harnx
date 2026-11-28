use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{Map, Value};
use url::Url;

use crate::normalize::{ParamSpec, ParamStyle};

use super::{
    error::{DispatchError, DispatchResult},
    limits::TARGET_BYTES,
};

const DATA: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

type Group = Map<String, Value>;

fn encode_data(value: &str) -> String {
    utf8_percent_encode(value, DATA).to_string()
}

pub(super) fn route(
    base: &Url,
    template: &str,
    params: &[ParamSpec],
    group: Option<&Group>,
) -> DispatchResult<Url> {
    if !template.starts_with('/')
        || template.starts_with("//")
        || template.contains(['?', '#', '\\'])
        || template.chars().any(char::is_control)
    {
        return Err(DispatchError::invalid(
            "operation has an unsafe HTTP path template",
        ));
    }
    // Substitute in one pass. Never interpret braces from model input, and
    // never use Url::join (a leading slash or // would reset the prefix).
    let prefix = base.path().strip_suffix('/').unwrap_or(base.path());
    let mut path = prefix.to_owned();
    let mut rest = template;
    while let Some((literal, placeholder)) = rest.split_once('{') {
        push_target(&mut path, literal)?;
        let (name, tail) = placeholder
            .split_once('}')
            .ok_or_else(|| DispatchError::invalid("invalid operation path placeholder"))?;
        let param = params
            .iter()
            .find(|param| param.name == name)
            .ok_or_else(|| DispatchError::invalid("unknown path parameter"))?;
        let value = group
            .and_then(|group| group.get(name))
            .ok_or_else(|| DispatchError::invalid("missing path parameter"))?;
        push_target(&mut path, &joined(value, explode(param.style), path_atom)?)?;
        rest = tail;
    }
    push_target(&mut path, rest)?;
    check_path(&path)?;
    let mut url = base.clone();
    url.set_path(&path);
    // Also reject routes normalized by the URL parser (e.g. dot segments).
    // A plain `starts_with` would let a sibling path through: `/tenant-a`
    // is a prefix of `/tenant-a-admin`, but only `/…`-continuations stay
    // inside the configured prefix.
    if !within_prefix(url.path(), prefix) {
        return Err(DispatchError::invalid(
            "operation path escaped its configured prefix",
        ));
    }
    Ok(url)
}

/// True when `final_path` is exactly the configured prefix or a child path
/// of it, i.e. the prefix is respected on a segment boundary.
fn within_prefix(final_path: &str, prefix: &str) -> bool {
    matches!(
        final_path.strip_prefix(prefix),
        Some(rest) if rest.is_empty() || rest.starts_with('/')
    )
}

fn path_atom(value: &str) -> DispatchResult<String> {
    check_path(value)?;
    Ok(encode_data(value))
}

fn check_path(value: &str) -> DispatchResult<()> {
    let mut current = value.to_owned();
    const PATH_DECODE_PASSES: usize = 8;
    for _ in 0..PATH_DECODE_PASSES {
        if current.contains('\\')
            || current
                .split('/')
                .any(|segment| matches!(segment.split(';').next(), Some("." | "..")))
        {
            return Err(DispatchError::invalid(
                "path traversal components are not allowed",
            ));
        }
        let decoded = percent_decode_str(&current).decode_utf8_lossy();
        if decoded == current {
            return Ok(());
        }
        current = decoded.into_owned();
    }
    Err(DispatchError::invalid(
        "path contains excessive percent-encoding layers",
    ))
}

pub(super) fn query(
    url: &mut Url,
    params: &[ParamSpec],
    group: Option<&Group>,
    protected: &[String],
) -> DispatchResult<()> {
    let mut wire = String::new();
    for param in params {
        if let Some(value) = group.and_then(|group| group.get(&param.name)) {
            query_parameter(&mut wire, param, value, protected)?;
        }
    }
    if !wire.is_empty() {
        url.set_query(Some(&wire));
    }
    if url.as_str().len() > TARGET_BYTES {
        return Err(DispatchError::limit(
            "HTTP request target exceeds the inline URL budget",
        ));
    }
    Ok(())
}

fn query_parameter(
    out: &mut String,
    param: &ParamSpec,
    value: &Value,
    protected: &[String],
) -> DispatchResult<()> {
    let encode = |value: &str| Ok(encode_data(value));
    let emit = |out: &mut String, name: &str, value: &str| {
        if protected
            .iter()
            .any(|key| name == key || name.split('[').next() == Some(key.as_str()))
        {
            return Err(DispatchError::invalid(
                "model input cannot supply a protected query credential",
            ));
        }
        push_query_pair(out, &encode_data(name), value)
    };
    match (param.style, value) {
        (ParamStyle::Form { explode: true }, Value::Array(items)) => {
            for item in items {
                emit(out, &param.name, &encode_data(&scalar(item)?))?;
            }
            Ok(())
        }
        (ParamStyle::Form { explode: true }, Value::Object(items)) => {
            for (key, item) in items {
                emit(out, key, &encode_data(&scalar(item)?))?;
            }
            Ok(())
        }
        _ => emit(
            out,
            &param.name,
            &joined(value, explode(param.style), encode)?,
        ),
    }
}

fn push_query_pair(out: &mut String, key: &str, value: &str) -> DispatchResult<()> {
    if !out.is_empty() {
        push_target(out, "&")?;
    }
    push_target(out, key)?;
    push_target(out, "=")?;
    push_target(out, value)
}

fn push_target(out: &mut String, item: &str) -> DispatchResult<()> {
    if item.len() > TARGET_BYTES.saturating_sub(out.len()) {
        return Err(DispatchError::limit(
            "HTTP request target exceeds the inline URL budget",
        ));
    }
    out.push_str(item);
    Ok(())
}

pub(super) fn header_value(value: &Value, style: Option<ParamStyle>) -> DispatchResult<String> {
    joined(
        value,
        style.is_some_and(explode),
        |data| Ok(data.to_owned()),
    )
}

fn explode(style: ParamStyle) -> bool {
    match style {
        ParamStyle::Form { explode } | ParamStyle::Simple { explode } => explode,
    }
}

fn joined(
    value: &Value,
    explode: bool,
    atom: impl Fn(&str) -> DispatchResult<String>,
) -> DispatchResult<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| atom(&scalar(item)?))
            .collect::<DispatchResult<Vec<_>>>()
            .map(|items| items.join(",")),
        Value::Object(items) => {
            let delimiter = if explode { "=" } else { "," };
            items
                .iter()
                .map(|(name, item)| {
                    Ok(format!(
                        "{}{delimiter}{}",
                        atom(name)?,
                        atom(&scalar(item)?)?
                    ))
                })
                .collect::<DispatchResult<Vec<_>>>()
                .map(|items| items.join(","))
        }
        _ => atom(&scalar(value)?),
    }
}

fn scalar(value: &Value) -> DispatchResult<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(boolean) => Ok(boolean.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err(DispatchError::invalid(
            "HTTP parameters support scalars or flat arrays and objects of scalars",
        )),
    }
}

#[cfg(test)]
mod route_prefix_tests {
    use url::Url;

    use super::{route, within_prefix};
    use crate::normalize::{ParamSpec, ParamStyle};

    use serde_json::json;

    fn spec() -> ParamSpec {
        ParamSpec {
            name: "id".into(),
            required: true,
            style: ParamStyle::Simple { explode: false },
            schema: json!({"type": "string"}),
        }
    }

    fn base(prefix: &str) -> Url {
        Url::parse(&format!("https://api.example{prefix}")).unwrap()
    }

    #[test]
    fn within_prefix_accepts_only_segment_boundaries() {
        assert!(within_prefix("/tenant-a", "/tenant-a"));
        assert!(within_prefix("/tenant-a/", "/tenant-a"));
        assert!(within_prefix("/tenant-a/items/42", "/tenant-a"));
        assert!(within_prefix("/any/path", ""));
        // Siblings share the text prefix but not the segment boundary.
        assert!(!within_prefix("/tenant-a-admin", "/tenant-a"));
        assert!(!within_prefix("/tenant", "/tenant-a"));
    }

    #[test]
    fn route_preserves_the_base_prefix_and_encodes_dynamic_values() {
        let spec = spec();
        let group = json!({"id": "a/b?c"});
        let url = route(
            &base("/ex/jira"),
            "/items/{id}",
            std::slice::from_ref(&spec),
            group.as_object(),
        )
        .expect("legitimate route resolves");
        assert_eq!(url.path(), "/ex/jira/items/a%2Fb%3Fc");
    }

    #[test]
    fn route_rejects_control_characters_that_set_path_would_strip() {
        // `Url::set_path` strips TAB/CR/LF before dot-segment resolution, so
        // `..\t` would reach the parser as `..` and pop the prefix segment.
        let spec = spec();
        for template in [
            "/..\t/tenant-a-admin",
            "/items\r/../../x",
            "/items\n",
            "/ite\x00ms",
        ] {
            assert!(
                route(
                    &base("/tenant-a"),
                    template,
                    std::slice::from_ref(&spec),
                    None
                )
                .is_err(),
                "template {template:?} must be rejected"
            );
        }
    }

    #[test]
    fn route_rejects_traversal_and_sibling_escapes() {
        let spec = spec();
        for template in [
            "/../tenant-a-admin",
            "/%2e%2e/tenant-a-admin",
            "/items/%2e%2e%2f%2e%2e/tenant-a-admin",
            "//elsewhere",
            "/items#frag",
            "/items?x=1",
        ] {
            assert!(
                route(
                    &base("/tenant-a"),
                    template,
                    std::slice::from_ref(&spec),
                    None
                )
                .is_err(),
                "template {template:?} must be rejected"
            );
        }
    }
}
