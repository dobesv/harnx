// SPDX-License-Identifier: MIT OR Apache-2.0

//! Checks on the URLs the service is reached at: the public base and the attachment base.

use anyhow::bail;
use url::Url;

pub(crate) fn validate_public_base(base: &Url) -> anyhow::Result<()> {
    validate_base(base, "public base")
}

/// `base`, which must be a valid public base, with the trailing slash that URLs are appended to.
pub(crate) fn public_base(mut base: Url) -> anyhow::Result<Url> {
    validate_public_base(&base)?;
    add_trailing_slash(&mut base);
    Ok(base)
}

fn add_trailing_slash(base: &mut Url) {
    let path = format!("{}/", base.path().trim_end_matches('/'));
    base.set_path(&path);
}

/// Checks `--attachment-base` like the public base, adds the trailing slash, and refuses a host
/// the public base also uses: the port doesn't make a separate site for cookies.
pub(crate) fn attachment_base(mut base: Url, public_base: &Url) -> anyhow::Result<Url> {
    validate_base(&base, "attachment base")?;
    if base.host() == public_base.host() {
        bail!("attachment base must use a host other than the public base's, so attachments never run on the review UI's site");
    }
    add_trailing_slash(&mut base);
    Ok(base)
}

fn validate_base(base: &Url, what: &str) -> anyhow::Result<()> {
    // Any loopback IP, so every address `resolve_public_base` derives from a loopback bind
    // passes too.
    let loopback = match base.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !(base.scheme() == "https" || base.scheme() == "http" && loopback)
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
        // The path becomes part of axum route patterns, which treat `{…}`, `*` and a leading
        // `:` as captures (a `:` segment panics at router build), so none of them may appear.
        || base.path().contains(['{', '}', '*', ':', '\\'])
        || base
            .path_segments()
            .is_some_and(|mut s| s.any(|p| p.contains('%')))
    {
        bail!("{what} must be HTTPS (or loopback HTTP), without credentials, query, fragment, or any of `{{ }} * : \\ %` in its path");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_base_needs_another_host_and_a_safe_scheme() {
        let public: Url = "https://review.example/r/".parse().unwrap();
        let base = |value: &str| attachment_base(value.parse().unwrap(), &public);
        assert_eq!(
            base("https://files.example/r").unwrap().as_str(),
            "https://files.example/r/"
        );
        assert_eq!(
            base("https://files.example").unwrap().as_str(),
            "https://files.example/"
        );
        for refused in [
            // Same host, another port or path: still the review UI's site.
            "https://review.example:8443/files/",
            "https://review.example/files/",
            "http://files.example/",
            "https://user:pw@files.example/",
            "https://files.example/?q=1",
            "https://files.example/:x/",
            "https://files.example/a:b/",
        ] {
            assert!(base(refused).is_err(), "{refused}");
        }
        let local: Url = "http://127.0.0.1:8086/".parse().unwrap();
        assert!(attachment_base("http://127.0.0.2:8087/".parse().unwrap(), &local).is_ok());
        assert!(attachment_base("http://127.0.0.1:8087/".parse().unwrap(), &local).is_err());
    }

    #[test]
    fn route_pattern_characters_are_refused_in_either_base() {
        for refused in [
            "https://review.example/:x/",
            "https://review.example/{x}/",
            "https://review.example/*x/",
        ] {
            assert!(
                validate_public_base(&refused.parse().unwrap()).is_err(),
                "{refused}"
            );
        }
        assert!(validate_public_base(&"https://review.example/review/".parse().unwrap()).is_ok());
    }
}
