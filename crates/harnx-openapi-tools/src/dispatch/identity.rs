//! The operator's opt-in trusted identity headers (`--session-id-header` /
//! `--user-id-header`): validation at construction and insertion of the
//! trusted per-invocation values.

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::{config::DispatchConfig, error::DispatchConfigError, headers::blocked_model_header};

/// Trusted identity values for one invocation, taken from the
/// transport-attested `ToolInvocationContext`, never from model arguments.
#[derive(Clone, Default)]
pub(crate) struct InvocationIdentity {
    pub(crate) session: Option<String>,
    pub(crate) user: Option<String>,
}

/// The operator's two validated identity header names. `None` means the flag
/// was not passed; a configured name is reserved from the model-facing schema
/// and rejected when a call supplies it (see `HeaderPolicy::from_config`).
#[derive(Default)]
pub(super) struct IdentityHeaders {
    session: Option<HeaderName>,
    user: Option<HeaderName>,
}

impl IdentityHeaders {
    pub(super) fn names(&self) -> impl Iterator<Item = &HeaderName> {
        self.session.iter().chain(self.user.iter())
    }

    pub(super) fn configured(&self) -> bool {
        self.session.is_some() || self.user.is_some()
    }

    /// Insert the trusted identity values into the prepared request. Absent
    /// or empty values are omitted without error. A value that cannot travel
    /// as an HTTP header value — including raw non-ASCII bytes and values
    /// padded with surrounding whitespace, which `HeaderValue::from_str`
    /// alone would accept — is omitted with a warning that names the header
    /// but never the value.
    pub(super) fn apply(&self, headers: &mut HeaderMap, identity: &InvocationIdentity) {
        let pairs = [
            (self.session.as_ref(), identity.session.as_deref()),
            (self.user.as_ref(), identity.user.as_deref()),
        ];
        for (name, value) in pairs {
            let Some(name) = name else { continue };
            let Some(value) = value.filter(|value| !value.is_empty()) else {
                continue;
            };
            let mut value = match HeaderValue::from_str(value)
                .ok()
                .filter(|_| is_portable_header_value(value))
            {
                Some(value) => value,
                None => {
                    tracing::warn!(
                        header = name.as_str(),
                        "identity header value is not valid as an HTTP header value; header omitted"
                    );
                    continue;
                }
            };
            // Same treatment as fixed headers: marks the value as sensitive,
            // which masks it in the standard `Debug` output of `HeaderMap` —
            // the value itself still travels on the wire.
            value.set_sensitive(true);
            headers.insert(name.clone(), value);
        }
    }
}

/// A value the dispatcher is willing to send as an identity header: visible
/// ASCII (interior spaces allowed) with no leading or trailing whitespace.
/// `HeaderValue::from_str` alone accepts raw high bytes and padded values,
/// which corrupt recipients' parsing.
fn is_portable_header_value(value: &str) -> bool {
    value.trim() == value
        && value
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

/// Validate the identity header configuration. Every error names the flag;
/// the collision and reserved-name errors also quote the validated header,
/// while the malformed-name and length-limit errors deliberately name only
/// the flag and the reason, never the raw value (see `identity_name`).
pub(super) fn identity_headers(
    config: &DispatchConfig,
    fixed: &HeaderMap,
    credential_names: &[String],
) -> Result<IdentityHeaders, DispatchConfigError> {
    let session = identity_name(
        "--session-id-header",
        &config.session_id_header,
        fixed,
        credential_names,
        &config.allow_headers,
    )?;
    let user = identity_name(
        "--user-id-header",
        &config.user_id_header,
        fixed,
        credential_names,
        &config.allow_headers,
    )?;
    if let (Some(session), Some(user)) = (&session, &user) {
        if session == user {
            return Err(DispatchConfigError::identity(format!(
                "--session-id-header and --user-id-header must not name the same header ({session})"
            )));
        }
    }
    Ok(IdentityHeaders { session, user })
}

fn identity_name(
    flag: &str,
    raw: &Option<String>,
    fixed: &HeaderMap,
    credential_names: &[String],
    allow_headers: &[String],
) -> Result<Option<HeaderName>, DispatchConfigError> {
    let Some(raw) = raw else { return Ok(None) };
    const MAX_HEADER_NAME_BYTES: usize = 256;
    // The malformed-name and length-limit errors name the flag and the reason
    // without echoing the raw argv value — which could be a token pasted as
    // the name — matching the crate's no-echo convention for flag values.
    // Collision errors below quote the validated (normalized) name.
    let name = HeaderName::from_bytes(raw.as_bytes()).map_err(|_| {
        DispatchConfigError::identity(format!("{flag} must be a valid HTTP header name"))
    })?;
    if raw.len() > MAX_HEADER_NAME_BYTES {
        return Err(DispatchConfigError::identity(format!(
            "{flag} exceeds the {MAX_HEADER_NAME_BYTES}-byte header name limit"
        )));
    }
    if blocked_model_header(name.as_str()) {
        return Err(DispatchConfigError::identity(format!(
            "{flag} {name} is reserved for the transport or encoder"
        )));
    }
    if client_owned_header(name.as_str()) {
        return Err(DispatchConfigError::identity(format!(
            "{flag} {name} is set by the HTTP client itself; pick a header the dispatcher owns"
        )));
    }
    if fixed.contains_key(&name) {
        return Err(DispatchConfigError::identity(format!(
            "{flag} {name} conflicts with a fixed --header of the same name"
        )));
    }
    if allow_headers
        .iter()
        .any(|allowed| HeaderName::from_bytes(allowed.as_bytes()).is_ok_and(|n| n == name))
    {
        return Err(DispatchConfigError::identity(format!(
            "{flag} {name} conflicts with --allow-header of the same name"
        )));
    }
    if credential_names
        .iter()
        .any(|cred| cred.eq_ignore_ascii_case(name.as_str()))
    {
        return Err(DispatchConfigError::identity(format!(
            "{flag} {name} conflicts with a spec-declared credential header slot"
        )));
    }
    Ok(Some(name))
}

/// Header names the HTTP client fills itself when vacant: reqwest inserts
/// `Accept: */*` on every request (and `Accept-Encoding` when a compression
/// feature is enabled). An identity slot with one of these names would carry
/// the client default on calls that have no identity, contradicting the
/// omission contract.
fn client_owned_header(name: &str) -> bool {
    matches!(name, "accept" | "accept-encoding")
}

/// Extract the trusted identity values from the invocation context: the
/// session header value is the caller's local session id
/// (`invoking_session.session_id`), never the storage key; the user header
/// value is the transport-stamped user id. Both are omitted when absent.
pub(super) fn trusted_identity(
    context: &harnx_toolset::ToolInvocationContext,
) -> InvocationIdentity {
    InvocationIdentity {
        session: context
            .invoking_session
            .as_ref()
            .map(|session| session.session_id.clone()),
        user: context.user_id.clone(),
    }
}

#[cfg(test)]
mod sensitivity_tests {
    use reqwest::header::{HeaderMap, HeaderName};

    use super::{IdentityHeaders, InvocationIdentity};

    /// Both inserted identity values are marked sensitive, so the standard
    /// `Debug` output of the header map renders neither value. This line is
    /// the one piece of `apply` no integration test can observe — dispatch
    /// logs under `NoSubscriber` and sensitivity never changes wire bytes —
    /// so the property is pinned here.
    #[test]
    fn inserted_identity_values_are_sensitive_and_masked_in_debug() {
        let identity = IdentityHeaders {
            session: Some(HeaderName::from_static("x-harnx-session")),
            user: Some(HeaderName::from_static("x-harnx-user")),
        };
        let mut headers = HeaderMap::new();
        identity.apply(
            &mut headers,
            &InvocationIdentity {
                session: Some("sess-ab12cd".to_string()),
                user: Some("alice@example.com".to_string()),
            },
        );
        for name in ["x-harnx-session", "x-harnx-user"] {
            let value = headers
                .get(name)
                .unwrap_or_else(|| panic!("{name} inserted"));
            assert!(value.is_sensitive(), "{name} value must be sensitive");
        }
        let rendered = format!("{headers:?}");
        assert!(
            !rendered.contains("sess-ab12cd") && !rendered.contains("alice@example.com"),
            "Debug output must mask both identity values: {rendered}"
        );
    }
}
