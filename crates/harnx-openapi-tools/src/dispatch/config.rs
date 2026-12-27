use std::{collections::HashSet, path::PathBuf};

use harnx_http_auth::net::AddressClass;
use harnx_toolset_server::output_policy::OutputPolicies;
use url::Url;

use crate::destination::{classify_endpoint, parse_endpoint, DestinationPermissions};

use super::{error::DispatchConfigError, headers::HeaderPolicy, limits::DispatchLimits};

/// Raw operator configuration. Keep this separate from model tool arguments.
/// `None` for `base_url` supports offline listing only.
#[derive(Clone, Default)]
pub struct DispatchConfig {
    pub base_url: Option<String>,
    pub bearer_token: Option<String>,
    /// Repeatable HTTP header `name: value` strings.
    pub headers: Vec<String>,
    pub allow_headers: Vec<String>,
    /// Opt-in trusted identity headers. The session header carries the
    /// invoking session's local id
    /// (`ToolInvocationContext.invoking_session.session_id`), a correlation
    /// label — not proof of identity; the user header carries
    /// `ToolInvocationContext.user_id`, the user the transport attests for
    /// the session (an owner or operator, not necessarily the prompt's
    /// sender). Values come from the transport-attested invocation context,
    /// never from model arguments, and are omitted when the context has no
    /// value.
    pub session_id_header: Option<String>,
    pub user_id_header: Option<String>,
    pub oauth_token_url: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret_file: Option<PathBuf>,
    pub oauth_scopes: Vec<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub tls_ca: Option<PathBuf>,
    /// Opt in to HTTP for non-loopback destinations; TLS verification stays on.
    pub insecure: bool,
    pub limits: DispatchLimits,
    pub destinations: DestinationPermissions,
    /// How results too large for one reply are bounded. Every `max_bytes`
    /// is clamped to [`DispatchLimits::reply_limit`], which is also the
    /// effective default.
    pub output_policies: OutputPolicies,
    /// Ordered, trusted jaq expressions applied to every call's arguments
    /// before they're validated and encoded.
    pub call_patches: Vec<String>,
    /// Ordered, trusted jaq expressions applied to every decoded 2xx/3xx
    /// response before it is sized, previewed or retained. While any is
    /// configured, HTTP error bodies are withheld for every operation.
    pub result_patches: Vec<String>,
}

impl DispatchConfig {
    /// Permit the named destination (optionally restricted to its effective
    /// port) to resolve to private or loopback addresses. This is independent
    /// of the HTTPS requirement and does not allow metadata addresses.
    // qual:api — operator policy seam for CLI and embedders.
    pub fn allow_destination(&mut self, host: &str, port: Option<u16>) {
        self.destinations.permit(host, port);
    }

    /// Validate without DNS, secret/identity reads, or building HTTP clients.
    pub(super) fn endpoints(
        &self,
        headers: &HeaderPolicy,
    ) -> Result<Endpoints, DispatchConfigError> {
        if self.tls_cert.is_some() != self.tls_key.is_some() {
            return Err(DispatchConfigError::new(
                "TLS cert and key must be configured together",
            ));
        }
        let api = self
            .base_url
            .as_deref()
            .map(|raw| self.endpoint(raw, "API base URL"))
            .transpose()?;
        if api
            .as_ref()
            .is_some_and(|endpoint| endpoint.url.query().is_some())
        {
            return Err(DispatchConfigError::new(
                "API base URL must not contain a query",
            ));
        }
        Ok(Endpoints {
            api,
            oauth: self.oauth_endpoint(headers)?,
        })
    }

    fn oauth_endpoint(
        &self,
        headers: &HeaderPolicy,
    ) -> Result<Option<OAuthEndpoint>, DispatchConfigError> {
        match (
            &self.oauth_token_url,
            &self.oauth_client_id,
            &self.oauth_client_secret_file,
        ) {
            (Some(raw), Some(id), Some(file))
                if !id.trim().is_empty() && !file.as_os_str().is_empty() =>
            {
                if headers.has_authorization() {
                    return Err(DispatchConfigError::new(
                        "client-credentials OAuth conflicts with fixed Authorization or bearer token",
                    ));
                }
                Ok(Some(OAuthEndpoint {
                    endpoint: self.endpoint(raw, "OAuth token URL")?,
                    client_id: id.clone(),
                    secret_file: file.clone(),
                    scopes: self.oauth_scopes.clone(),
                }))
            }
            (None, None, None) if self.oauth_scopes.is_empty() => Ok(None),
            _ => Err(DispatchConfigError::new(
                "OAuth requires token URL, client ID, and client secret file",
            )),
        }
    }

    fn endpoint(&self, raw: &str, label: &str) -> Result<Endpoint, DispatchConfigError> {
        let url = parse_endpoint(raw).ok_or_else(|| {
            DispatchConfigError::new(format!(
                "{label} must be an absolute HTTP(S) URL without user information or a fragment"
            ))
        })?;
        let classes = classify_endpoint(&url, self.insecure, &self.destinations)
            .map_err(|reason| DispatchConfigError::new(format!("{label}: {reason}")))?;
        Ok(Endpoint { url, classes })
    }
}

#[derive(Clone)]
pub(super) struct Endpoint {
    pub(super) url: Url,
    pub(super) classes: HashSet<AddressClass>,
}

#[derive(Clone)]
pub(super) struct OAuthEndpoint {
    pub(super) endpoint: Endpoint,
    pub(super) client_id: String,
    pub(super) secret_file: PathBuf,
    pub(super) scopes: Vec<String>,
}

pub(super) struct Endpoints {
    pub(super) api: Option<Endpoint>,
    pub(super) oauth: Option<OAuthEndpoint>,
}
