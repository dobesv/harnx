//! Network and TLS policy for one remote spec fetch: URL shape checks and
//! destination classification, decided before any network I/O.
//!
//! The address rules match the plan's startup contract: HTTPS required
//! except for loopback; URL user information and fragments rejected;
//! metadata hosts and special-purpose ranges never allowed; loopback and
//! private destinations only with an explicit
//! [`SpecFetchPolicy::allow_destination`] permission, which never lifts the
//! metadata refusals. Hostnames are not resolved here — the shared guarded
//! resolver re-verifies every DNS answer at connect time against the class
//! set this module decides (rebinding guard).

use std::{collections::HashSet, net::IpAddr};

use harnx_http_auth::net::{self, AddressClass};
use url::Url;

use crate::{
    destination::{address_allowed, normalize_host},
    error::{SpecError, SpecResult},
};

/// Network and TLS policy for fetching a remote specification.
///
/// Defaults to the strictest mode: HTTPS public destinations only. Loopback
/// and private destinations — self-hosted spec servers, local test
/// fixtures — require an explicit [`SpecFetchPolicy::allow_destination`]
/// permission. Metadata hosts and special-purpose address ranges are never
/// allowed, not even by a permission.
#[derive(Clone, Debug, Default)]
pub struct SpecFetchPolicy {
    destinations: Vec<PermittedDestination>,
    ca: Option<std::path::PathBuf>,
    identity: Option<(std::path::PathBuf, std::path::PathBuf)>,
    allow_plain_http: bool,
}

/// One operator-granted destination. `port: None` matches any port on the
/// host.
#[derive(Clone, Debug)]
struct PermittedDestination {
    host: String,
    port: Option<u16>,
}

// qual:allow(dry, boilerplate) reason: "Keep the small explicit policy builder API; client identity must set certificate and key together."
impl SpecFetchPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    // qual:api — the explicit destination permission is the operator control
    // the tool server CLI (T4) wires to its spec-URL flag; tests exercise it
    // until then.
    /// Grant fetching from `host` (with `Some(port)` for one port, `None`
    /// for any port) when its literal or resolved addresses are loopback
    /// or private. This is the only way a non-public spec destination can
    /// be fetched; it never lifts the metadata or special-range refusals.
    ///
    /// The host is normalized like a URL host (lowercased, IPv6 brackets
    /// stripped), and `Some(port)` names the URL's effective port — `443`
    /// matches an `https` URL whether or not the port is spelled out.
    pub fn allow_destination(mut self, host: &str, port: Option<u16>) -> Self {
        self.destinations.push(PermittedDestination {
            host: normalize_host(host),
            port,
        });
        self
    }

    /// Trust an additional CA PEM file for spec fetches.
    pub fn with_ca(mut self, ca: impl Into<std::path::PathBuf>) -> Self {
        self.ca = Some(ca.into());
        self
    }

    /// Present this PEM client certificate and private key to the configured
    /// spec URL. Identity is opt-in and independent of API/token credentials.
    /// Files are read only when fetching a remote specification; redirects
    /// are never followed.
    pub fn with_identity(
        mut self,
        cert: impl Into<std::path::PathBuf>,
        key: impl Into<std::path::PathBuf>,
    ) -> Self {
        self.identity = Some((cert.into(), key.into()));
        self
    }

    /// Permit plaintext spec fetches outside loopback. This never relaxes TLS
    /// verification or private-destination permission.
    pub fn with_insecure_http(mut self, allow: bool) -> Self {
        self.allow_plain_http = allow;
        self
    }

    pub(super) fn ca(&self) -> Option<&std::path::Path> {
        self.ca.as_deref()
    }

    pub(super) fn identity(&self) -> Option<(&std::path::Path, &std::path::Path)> {
        self.identity
            .as_ref()
            .map(|(cert, key)| (cert.as_path(), key.as_path()))
    }
}

/// The fetch decision for one URL: a sanitized origin plus the address
/// classes the guarded resolver may connect to.
#[derive(Debug)]
pub(super) struct FetchDestination {
    pub(super) origin: String,
    pub(super) allowed_classes: HashSet<AddressClass>,
}

/// Classify one spec URL against the policy: shape checks first, then the
/// literal or hostname destination rules. Returns before any network I/O.
pub(super) fn classify_destination(
    url: &Url,
    policy: &SpecFetchPolicy,
) -> SpecResult<FetchDestination> {
    let origin = sanitized_origin(url);
    check_url_shape(url, &origin, policy.allow_plain_http)?;
    let host = destination_host(url);
    // `Url::port` is None for default ports even when spelled out
    // explicitly (`https://host:443`); `port_or_known_default` restores
    // 80/443 so a scoped permission can name the effective port.
    let port = url.port_or_known_default();
    if let Some(ip) = net::literal_ip(url) {
        return classify_literal(&origin, &host, port, ip, policy);
    }
    let mut destination = classify_domain(&origin, &host, port, policy)?;
    if url.scheme() == "http" && !policy.allow_plain_http {
        destination.allowed_classes = HashSet::from([AddressClass::Loopback]);
    }
    Ok(destination)
}

fn check_url_shape(url: &Url, origin: &str, allow_plain_http: bool) -> SpecResult<()> {
    if !has_host(url) {
        return Err(SpecError::load(
            "spec URL must use the http or https scheme and name a host",
        ));
    }
    if net::has_embedded_credentials(url) {
        return Err(SpecError::load(format!(
            "spec URL {origin} must not embed user information (user:password@); remove it"
        )));
    }
    if url.fragment().is_some() {
        return Err(SpecError::load(format!(
            "spec URL {origin} must not contain a fragment"
        )));
    }
    if url.scheme() == "http" && !allow_plain_http && !loopback_host(url) {
        return Err(SpecError::load(format!(
            "plain http is only accepted for loopback spec destinations; use https for {origin}"
        )));
    }
    Ok(())
}

/// `url` accepts an empty-string host, which is no destination at all.
pub(super) fn has_host(url: &Url) -> bool {
    net::is_http_endpoint(url) && !url.host_str().unwrap_or_default().is_empty()
}

/// Literal-IP destinations are classified directly; the DNS resolver is not
/// consulted for them, so there is nothing to re-check at connect time.
fn classify_literal(
    origin: &str,
    host: &str,
    port: Option<u16>,
    ip: IpAddr,
    policy: &SpecFetchPolicy,
) -> SpecResult<FetchDestination> {
    let destination = FetchDestination {
        origin: origin.to_string(),
        allowed_classes: HashSet::from([AddressClass::Public]),
    };
    let class = if address_allowed(ip) {
        AddressClass::classify(ip)
    } else {
        AddressClass::Disallowed
    };
    match class {
        AddressClass::Disallowed => Err(SpecError::load(format!(
            "spec destination {origin} is in a blocked special-purpose or metadata address range and is never allowed"
        ))),
        AddressClass::Loopback | AddressClass::Private => {
            if is_permitted(policy, host, port) {
                Ok(destination)
            } else {
                Err(refused_private_destination(origin))
            }
        }
        AddressClass::Public => Ok(destination),
    }
}

/// Hostname destinations defer to the shared guarded resolver, which
/// verifies every DNS answer at connect time (rebinding guard) against the
/// class set decided here.
fn classify_domain(
    origin: &str,
    host: &str,
    port: Option<u16>,
    policy: &SpecFetchPolicy,
) -> SpecResult<FetchDestination> {
    if net::is_cloud_metadata_host(host) {
        return Err(SpecError::load(format!(
            "spec host {host} is a cloud metadata host and is never allowed"
        )));
    }
    // Loopback by name is refused before DNS when not permitted: no lookup
    // happens, and no resolver answer can soften the refusal.
    if host == "localhost" && !is_permitted(policy, host, port) {
        return Err(refused_private_destination(origin));
    }
    let mut allowed_classes = HashSet::from([AddressClass::Public]);
    if is_permitted(policy, host, port) {
        // Metadata/special ranges stay excluded inside the resolver, so a
        // private-network permission can never reach them as a side effect.
        allowed_classes.insert(AddressClass::Loopback);
        allowed_classes.insert(AddressClass::Private);
    }
    Ok(FetchDestination {
        origin: origin.to_string(),
        allowed_classes,
    })
}

fn is_permitted(policy: &SpecFetchPolicy, host: &str, port: Option<u16>) -> bool {
    policy.destinations.iter().any(|destination| {
        destination.host == host && destination.port.is_none_or(|p| Some(p) == port)
    })
}

fn refused_private_destination(origin: &str) -> SpecError {
    SpecError::load(format!(
        "spec destination {origin} is loopback or private; add it to the configured spec destinations to fetch it"
    ))
}

fn loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => normalize_host(host) == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => AddressClass::classify(ip.into()) == AddressClass::Loopback,
        None => false,
    }
}

/// The host as permission entries and the resolver see it: lowercased,
/// IPv6 brackets stripped. Both sides must normalize identically or a
/// `[::1]` permission never matches the `[::1]` a URL parses to.
fn destination_host(url: &Url) -> String {
    normalize_host(url.host_str().unwrap_or_default())
}

/// Only scheme://host[:port] — the path, query and fragment of a spec URL
/// never appear in diagnostics.
fn sanitized_origin(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<no host>");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn classify(text: &str, policy: &SpecFetchPolicy) -> SpecResult<FetchDestination> {
        classify_destination(&url(text), policy)
    }

    #[test]
    fn shape_policy_rejects_credentials_fragments_and_plain_http() {
        harnx_core::require_nextest();
        let policy = SpecFetchPolicy::new();
        let credentialed = classify("https://user:secret@example.com/spec.json", &policy);
        assert!(credentialed.is_err());
        let fragment = classify("https://example.com/spec.json#frag", &policy);
        assert!(fragment.is_err());
        let plain_http = classify("http://example.com/spec.json", &policy)
            .unwrap_err()
            .to_string();
        assert!(plain_http.contains("https"), "{plain_http}");
    }

    #[test]
    fn loopback_literal_requires_explicit_destination_permission() {
        harnx_core::require_nextest();
        let refused = classify("http://127.0.0.1:8080/spec.json", &SpecFetchPolicy::new())
            .unwrap_err()
            .to_string();
        assert!(refused.contains("spec destinations"), "{refused}");
        let permitted = classify(
            "http://127.0.0.1:8080/spec.json",
            &SpecFetchPolicy::new().allow_destination("127.0.0.1", Some(8080)),
        )
        .unwrap();
        assert_eq!(permitted.origin, "http://127.0.0.1:8080");
    }

    #[test]
    fn destination_permission_is_port_scoped() {
        harnx_core::require_nextest();
        let policy = SpecFetchPolicy::new().allow_destination("127.0.0.1", Some(9999));
        assert!(classify("http://127.0.0.1:8080/spec.json", &policy).is_err());
        let any_port = SpecFetchPolicy::new().allow_destination("127.0.0.1", None);
        assert!(
            classify("http://127.0.0.1:8080/spec.json", &any_port).is_ok(),
            "a permission without a port matches any port"
        );
    }

    #[test]
    fn default_ports_match_scoped_permissions() {
        harnx_core::require_nextest();
        // For a hostname, the visible effect of a permission is the resolver
        // class set, so the port scoping shows up there.
        let https_443 = SpecFetchPolicy::new().allow_destination("spec.internal", Some(443));
        for url in [
            "https://spec.internal/spec.json",
            "https://spec.internal:443/spec.json",
        ] {
            let permitted = classify(url, &https_443)
                .unwrap_or_else(|error| panic!("implicit/explicit 443 must match: {error}"));
            assert!(
                permitted.allowed_classes.contains(&AddressClass::Private),
                "an implicit 443 must match a Some(443) permission"
            );
        }
        let wrong_port = SpecFetchPolicy::new().allow_destination("spec.internal", Some(8443));
        let refused = classify("https://spec.internal/spec.json", &wrong_port).unwrap();
        assert_eq!(
            refused.allowed_classes,
            HashSet::from([AddressClass::Public]),
            "a permission for a different port must not widen the class set"
        );
        // For a private literal, the port scoping decides permission itself.
        let literal_443 = SpecFetchPolicy::new().allow_destination("10.1.2.3", Some(443));
        assert!(classify("https://10.1.2.3/spec.json", &literal_443).is_ok());
        assert!(classify("https://10.1.2.3:443/spec.json", &literal_443).is_ok());
        assert!(classify("https://10.1.2.3:8443/spec.json", &literal_443).is_err());
        let http_80 = SpecFetchPolicy::new().allow_destination("127.0.0.1", Some(80));
        assert!(classify("http://127.0.0.1/spec.json", &http_80).is_ok());
        assert!(classify("http://127.0.0.1:80/spec.json", &http_80).is_ok());
        assert!(classify("http://127.0.0.1:8080/spec.json", &http_80).is_err());
    }

    #[test]
    fn bracketed_ipv6_permissions_normalize_like_url_hosts() {
        harnx_core::require_nextest();
        let bracketed = SpecFetchPolicy::new().allow_destination("[::1]", Some(8443));
        assert!(classify("https://[::1]:8443/spec.json", &bracketed).is_ok());
        let bare = SpecFetchPolicy::new().allow_destination("::1", None);
        assert!(classify("https://[::1]:8443/spec.json", &bare).is_ok());
        assert!(
            classify("https://[::1]:8443/spec.json", &SpecFetchPolicy::new()).is_err(),
            "loopback by name still requires an explicit destination permission"
        );
    }

    #[test]
    fn unpermitted_localhost_is_refused_before_resolution() {
        harnx_core::require_nextest();
        let refused = classify("http://localhost:8080/spec.json", &SpecFetchPolicy::new())
            .unwrap_err()
            .to_string();
        assert!(refused.contains("spec destinations"), "{refused}");
        let permitted = SpecFetchPolicy::new().allow_destination("localhost", Some(8080));
        assert!(classify("http://localhost:8080/spec.json", &permitted).is_ok());
    }

    #[test]
    fn private_literal_requires_explicit_destination_permission() {
        harnx_core::require_nextest();
        assert!(classify("https://10.1.2.3/spec.json", &SpecFetchPolicy::new()).is_err());
        let permitted = SpecFetchPolicy::new().allow_destination("10.1.2.3", None);
        assert!(classify("https://10.1.2.3/spec.json", &permitted).is_ok());
    }

    #[test]
    fn metadata_and_special_ranges_are_never_allowed() {
        harnx_core::require_nextest();
        let metadata = SpecFetchPolicy::new().allow_destination("169.254.169.254", None);
        let refused = classify("https://169.254.169.254/spec.json", &metadata)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("never allowed"), "{refused}");
        let special = SpecFetchPolicy::new().allow_destination("240.0.0.1", None);
        assert!(classify("https://240.0.0.1/spec.json", &special).is_err());
        let cloud_host = SpecFetchPolicy::new().allow_destination("metadata.google.internal", None);
        let refused = classify("https://metadata.google.internal/spec.json", &cloud_host)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("metadata host"), "{refused}");
    }

    #[test]
    fn special_public_literal_stays_blocked_with_destination_permission() {
        harnx_core::require_nextest();
        let excluded = url("https://168.63.129.16/spec.json");
        let ip = net::literal_ip(&excluded).unwrap();
        assert_eq!(AddressClass::classify(ip), AddressClass::Public);

        for policy in [
            SpecFetchPolicy::new(),
            SpecFetchPolicy::new().allow_destination("168.63.129.16", None),
        ] {
            let refused = classify_destination(&excluded, &policy)
                .unwrap_err()
                .to_string();
            assert!(refused.contains("never allowed"), "{refused}");
        }

        assert!(classify("https://8.8.8.8/spec.json", &SpecFetchPolicy::new()).is_ok());
    }

    #[test]
    fn public_domain_allows_only_public_answers_until_permitted() {
        harnx_core::require_nextest();
        let public = classify("https://example.com/spec.json", &SpecFetchPolicy::new()).unwrap();
        assert_eq!(
            public.allowed_classes,
            HashSet::from([AddressClass::Public])
        );
        let permitted = SpecFetchPolicy::new().allow_destination("spec.internal", None);
        let private = classify("https://spec.internal/spec.json", &permitted).unwrap();
        assert_eq!(
            private.allowed_classes,
            HashSet::from([
                AddressClass::Public,
                AddressClass::Loopback,
                AddressClass::Private
            ])
        );
    }

    #[test]
    fn origins_are_sanitized_scheme_host_port_only() {
        harnx_core::require_nextest();
        let origin = sanitized_origin(&url("https://example.com/a/b?query=1#frag"));
        assert_eq!(origin, "https://example.com");
        let port = sanitized_origin(&url("http://127.0.0.1:8080/x?y"));
        assert_eq!(port, "http://127.0.0.1:8080");
    }
}
