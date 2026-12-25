//! How one credential's secret material reaches the upstream transport.
//!
//! The token implementation lives here; OAuth plugs in through the same
//! factory by building an rmcp `AuthorizationManager` from the stored
//! registration and the `harnx-credentials` refresh adapters. The pool
//! re-exports these traits because every consumer reaches them through
//! `native::pool`.

use anyhow::{Context, Result};
use async_trait::async_trait;
use harnx_credentials::{CredentialMaterial, CredentialRecord, Versioned};
use reqwest::header::{HeaderName, HeaderValue};
use std::borrow::Cow;
use std::sync::Arc;

use crate::secret_redaction::redact_secrets;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

/// How one credential's secret material reaches the upstream transport, and
/// how its echo is redacted from upstream-sourced text.
#[async_trait]
pub trait UpstreamAuth: Send + Sync {
    /// Stamp cached credentials onto one transport config without I/O.
    fn apply(&self, config: &mut StreamableHttpClientTransportConfig);

    /// Stamp credentials for a send without I/O. If a refreshable provider
    /// loses its cached credential, a failed initial stamp gets one more
    /// freshness check and stamp. A failed replay stamp is final.
    fn apply_for_request(&self, config: &mut StreamableHttpClientTransportConfig) -> Result<()> {
        self.apply(config);
        Ok(())
    }

    /// Refresh before use when the access token is near expiry; token
    /// material is a no-op.
    async fn ensure_fresh(&self) -> Result<()> {
        Ok(())
    }

    /// Whether an upstream 401 should force one refresh and a single retry.
    /// Token material is never refreshable.
    fn refreshable(&self) -> bool {
        false
    }

    /// Refresh after a 401 unless another caller has installed a usable
    /// replacement. On success the caller uses [`Self::apply_for_request`]
    /// without another [`Self::ensure_fresh`]. If the credential has since
    /// been invalidated, stamping can fail and prevent the replay.
    async fn refresh_after_rejection(&self, _rejected: Option<&HeaderValue>) -> Result<()> {
        anyhow::bail!("upstream credential rejected")
    }

    fn reconnect_message(&self) -> String {
        "upstream credential rejected; reconnect this server".into()
    }

    /// Redact this credential's secret material from upstream-sourced text.
    /// A provider can echo the submitted credential back — in a JSON-RPC
    /// error, in tool result content, in a handshake failure — and that text
    /// must never reach a tool result, page or the journal as-is.
    /// Implementations list every form the secret can appear in (raw token,
    /// `scheme token`, `Bearer <token>`).
    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(text)
    }
}

/// Builds the [`UpstreamAuth`] for one stored credential.
pub trait UpstreamAuthFactory: Send + Sync {
    fn build(&self, record: &Versioned<CredentialRecord>) -> Result<Arc<dyn UpstreamAuth>>;
}

/// Token/API-key credentials: one configured header, optional scheme.
pub struct TokenAuthFactory {
    pub header: HeaderName,
    pub scheme: Option<String>,
}

pub struct TokenUpstreamAuth {
    header: HeaderName,
    value: HeaderValue,
    /// Every form this credential's secret can appear in upstream-sourced
    /// text: the raw token and the full header value when a scheme prefixes
    /// it.
    secrets: Vec<String>,
}

impl TokenAuthFactory {
    fn header_value(material: &CredentialMaterial) -> Result<HeaderValue> {
        let harnx_credentials::CredentialMaterial::Token(token) = material else {
            anyhow::bail!("credential is not a token; OAuth material needs the OAuth auth factory");
        };
        let raw = match &token.scheme {
            Some(scheme) => format!("{scheme} {}", token.token.expose()),
            None => token.token.expose().clone(),
        };
        HeaderValue::from_str(&raw).context("token is not a valid header value")
    }

    fn secret_forms(material: &CredentialMaterial) -> Vec<String> {
        let harnx_credentials::CredentialMaterial::Token(token) = material else {
            return Vec::new();
        };
        let mut secrets = vec![token.token.expose().clone()];
        if let Some(scheme) = &token.scheme {
            secrets.push(format!("{scheme} {}", token.token.expose()));
        }
        secrets
    }
}

impl UpstreamAuthFactory for TokenAuthFactory {
    fn build(&self, record: &Versioned<CredentialRecord>) -> Result<Arc<dyn UpstreamAuth>> {
        let mut value = Self::header_value(&record.record.material)?;
        value.set_sensitive(true);
        Ok(Arc::new(TokenUpstreamAuth {
            header: self.header.clone(),
            value,
            secrets: Self::secret_forms(&record.record.material),
        }))
    }
}

impl UpstreamAuth for TokenUpstreamAuth {
    fn apply(&self, config: &mut StreamableHttpClientTransportConfig) {
        config
            .custom_headers
            .insert(self.header.clone(), self.value.clone());
    }

    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        redact_secrets(text, &self.secrets)
    }
}

/// Process-wide static credentials for shared NATS mode: the `--bearer-token`
/// and every `--header`. Each value is treated as secret, since custom
/// headers often carry API keys, and redacted from upstream-sourced text.
pub(crate) struct StaticHeaderAuth {
    headers: Vec<(HeaderName, HeaderValue)>,
    secrets: Vec<String>,
}

/// Startup usage error for a `--bearer-token` that can't be sent as a header
/// value. It never quotes the token.
pub(crate) const INVALID_BEARER_MESSAGE: &str =
    "invalid --bearer-token: the value can't be sent in an HTTP Authorization header";

impl StaticHeaderAuth {
    /// A custom `Authorization` header replaces the bearer token, matching
    /// the header map the stdio proxy builds. A bearer token that isn't a
    /// valid header value is a usage error rather than being dropped, which
    /// would send every request unauthenticated.
    pub(crate) fn new(
        bearer: Option<&str>,
        custom: std::collections::HashMap<HeaderName, HeaderValue>,
    ) -> Result<Self> {
        let bearer_header = bearer.map(Self::bearer_header).transpose()?;
        let bearer_secrets = bearer.map(|token| [token.to_string(), format!("Bearer {token}")]);
        let secrets = bearer_secrets
            .into_iter()
            .flatten()
            .chain(
                custom
                    .values()
                    .filter_map(|value| std::str::from_utf8(value.as_bytes()).ok())
                    .flat_map(Self::secret_forms),
            )
            .collect();
        Ok(Self {
            headers: Self::sensitive_headers(bearer_header, custom),
            secrets,
        })
    }

    /// Every form of the configured credentials that [`Self::redact`] removes.
    pub(crate) fn into_secrets(self) -> Vec<String> {
        self.secrets
    }

    fn bearer_header(token: &str) -> Result<HeaderValue> {
        HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow::anyhow!(INVALID_BEARER_MESSAGE))
    }

    /// The headers to stamp on every request, all marked sensitive. A custom
    /// `Authorization` header wins over the bearer token.
    fn sensitive_headers(
        bearer: Option<HeaderValue>,
        custom: std::collections::HashMap<HeaderName, HeaderValue>,
    ) -> Vec<(HeaderName, HeaderValue)> {
        let bearer = bearer
            .filter(|_| !custom.contains_key(&reqwest::header::AUTHORIZATION))
            .map(|value| (reqwest::header::AUTHORIZATION, value));
        bearer
            .into_iter()
            .chain(custom)
            .map(|(name, mut value)| {
                value.set_sensitive(true);
                (name, value)
            })
            .collect()
    }

    /// The full value and, for `scheme token` values (space- or
    /// tab-separated), the token alone.
    fn secret_forms(text: &str) -> Vec<String> {
        let text = text.trim();
        let mut forms = Vec::new();
        if text.is_empty() {
            return forms;
        }
        forms.push(text.to_owned());
        if let Some((_, token)) = text.split_once([' ', '\t']) {
            let token = token.trim();
            if !token.is_empty() {
                forms.push(token.to_owned());
            }
        }
        forms
    }
}

impl UpstreamAuth for StaticHeaderAuth {
    fn apply(&self, config: &mut StreamableHttpClientTransportConfig) {
        for (name, value) in &self.headers {
            config.custom_headers.insert(name.clone(), value.clone());
        }
    }

    fn reconnect_message(&self) -> String {
        "upstream credential rejected".into()
    }

    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        redact_secrets(text, &self.secrets)
    }
}

#[cfg(test)]
mod static_header_tests {
    use super::*;

    #[test]
    fn redacts_bearer_and_every_header_value() {
        harnx_core::require_nextest();
        let mut custom = std::collections::HashMap::new();
        custom.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_static("key-123456"),
        );
        let auth = StaticHeaderAuth::new(Some("tok-abcdef"), custom).expect("valid bearer");
        let text = auth.redact("echo tok-abcdef and key-123456");
        assert!(!text.contains("tok-abcdef"), "{text}");
        assert!(!text.contains("key-123456"), "{text}");
        let mut config = StreamableHttpClientTransportConfig::with_uri("");
        auth.apply(&mut config);
        assert_eq!(config.custom_headers.len(), 2);
    }

    #[test]
    fn custom_authorization_header_replaces_bearer() {
        harnx_core::require_nextest();
        let mut custom = std::collections::HashMap::new();
        custom.insert(
            reqwest::header::AUTHORIZATION,
            HeaderValue::from_static("Token custom-secret"),
        );
        let auth = StaticHeaderAuth::new(Some("tok-abcdef"), custom).expect("valid bearer");
        let mut config = StreamableHttpClientTransportConfig::with_uri("");
        auth.apply(&mut config);
        assert_eq!(
            config.custom_headers.get(&reqwest::header::AUTHORIZATION),
            Some(&HeaderValue::from_static("Token custom-secret"))
        );
        assert!(!auth.redact("custom-secret").contains("custom-secret"));
    }

    #[test]
    fn invalid_bearer_is_a_usage_error_that_does_not_echo_it() {
        harnx_core::require_nextest();
        let error = StaticHeaderAuth::new(Some("bad\ntoken-77f1"), Default::default())
            .err()
            .expect("invalid bearer rejected");
        assert_eq!(error.to_string(), INVALID_BEARER_MESSAGE);
        assert!(!format!("{error:#}").contains("token-77f1"));
    }

    #[test]
    fn redacts_utf8_header_values_and_tab_separated_tokens() {
        harnx_core::require_nextest();
        let mut custom = std::collections::HashMap::new();
        custom.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_bytes("clé-secrète-41".as_bytes()).unwrap(),
        );
        custom.insert(
            HeaderName::from_static("x-auth"),
            HeaderValue::from_static("Token\ttab-token-93"),
        );
        let auth = StaticHeaderAuth::new(None, custom).expect("no bearer");
        let text = auth.redact("echo clé-secrète-41 and tab-token-93");
        assert!(!text.contains("clé-secrète-41"), "{text}");
        assert!(!text.contains("tab-token-93"), "{text}");
    }
}
