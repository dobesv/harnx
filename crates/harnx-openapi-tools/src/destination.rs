//! Fixed-endpoint policy for spec, API and token HTTP. MCP keeps its own policy.

use std::{collections::HashSet, net::IpAddr, sync::Arc};

use harnx_http_auth::net::{self, AddressClass, GuardedResolver};
use reqwest::ClientBuilder;
use url::Url;

/// Check the URL literals before building a client; DNS uses the same address
/// exclusions on the actual answers handed to the connection pool.
pub(crate) fn address_allowed(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        IpAddr::V4(_) => ip,
    };
    match ip {
        IpAddr::V4(v4) => !matches!(v4.octets(), [100, 100, 100, 200] | [168, 63, 129, 16]),
        IpAddr::V6(v6) => !matches!(
            v6.segments(),
            [0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254] | [0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254]
        ),
    }
}

pub(crate) fn guarded_client(
    builder: ClientBuilder,
    classes: HashSet<AddressClass>,
) -> ClientBuilder {
    builder
        .dns_resolver(Arc::new(
            GuardedResolver::new(classes).with_address_filter(address_allowed),
        ))
        .retry(reqwest::retry::never())
        // Hyper can retry a canceled, unstarted request on a reused connection
        // below reqwest's retry policy. Disable reuse at this boundary as well.
        .pool_max_idle_per_host(0)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
}

pub(crate) fn normalize_host(host: &str) -> String {
    host.trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub(crate) fn parse_endpoint(text: &str) -> Option<Url> {
    let (scheme, rest) = text.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || authority.is_empty()
        || authority.contains('@')
        || text
            .bytes()
            .any(|byte| byte.is_ascii_control() || matches!(byte, b' ' | b'\\'))
    {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (net::is_http_endpoint(&url)
        && !net::has_embedded_credentials(&url)
        && url.fragment().is_none())
    .then_some(url)
}

#[derive(Clone, Default)]
pub struct DestinationPermissions(Vec<(String, Option<u16>)>);

impl DestinationPermissions {
    pub(crate) fn permit(&mut self, host: &str, port: Option<u16>) {
        self.0.push((normalize_host(host), port));
    }

    pub(crate) fn permits(&self, url: &Url) -> bool {
        let host = normalize_host(url.host_str().unwrap_or_default());
        let port = url.port_or_known_default();
        self.0.iter().any(|(name, allowed_port)| {
            *name == host && allowed_port.is_none_or(|p| Some(p) == port)
        })
    }
}

pub(crate) fn classify_endpoint(
    url: &Url,
    allow_plain_http: bool,
    destinations: &DestinationPermissions,
) -> Result<HashSet<AddressClass>, &'static str> {
    let host = normalize_host(url.host_str().unwrap_or_default());
    if net::is_cloud_metadata_host(&host) {
        return Err("metadata hosts are not allowed");
    }
    let private = destinations.permits(url);
    let classes = endpoint_classes(url, &host, private, allow_plain_http)?;
    if let Some(ip) = net::literal_ip(url) {
        if !classes.contains(&AddressClass::classify(ip)) || !address_allowed(ip) {
            return Err(
                "literal destination is blocked or requires explicit private-destination permission",
            );
        }
    }
    Ok(classes)
}

fn endpoint_classes(
    url: &Url,
    host: &str,
    private: bool,
    allow_plain_http: bool,
) -> Result<HashSet<AddressClass>, &'static str> {
    let loopback = host == "localhost"
        || net::literal_ip(url)
            .is_some_and(|ip| AddressClass::classify(ip) == AddressClass::Loopback);
    if loopback && !private {
        return Err("loopback requires explicit private-destination permission");
    }
    if url.scheme() == "http" && !allow_plain_http {
        // Even if localhost is misconfigured or changes DNS answers, do not
        // let the loopback plaintext exception send credentials elsewhere.
        return if loopback {
            Ok(HashSet::from([AddressClass::Loopback]))
        } else {
            Err("HTTPS is required (except explicitly permitted loopback)")
        };
    }
    let mut classes = HashSet::from([AddressClass::Public]);
    if private {
        classes.extend([AddressClass::Private, AddressClass::Loopback]);
    }
    Ok(classes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn literal_exclusion_is_not_lifted_by_destination_permission() {
        harnx_core::require_nextest();
        let excluded = url("https://168.63.129.16/api");
        let ip = net::literal_ip(&excluded).unwrap();
        assert_eq!(AddressClass::classify(ip), AddressClass::Public);
        assert!(!address_allowed(ip));

        for destinations in [DestinationPermissions::default(), {
            let mut permitted = DestinationPermissions::default();
            permitted.permit("168.63.129.16", None);
            permitted
        }] {
            assert!(classify_endpoint(&excluded, false, &destinations).is_err());
        }

        let ordinary = url("https://8.8.8.8/api");
        assert_eq!(
            classify_endpoint(&ordinary, false, &DestinationPermissions::default()).unwrap(),
            HashSet::from([AddressClass::Public])
        );
    }
}
