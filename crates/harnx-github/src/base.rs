// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::error::{Error, Result};
use url::Url;

/// The REST API root every request URL is built from. Defaults to
/// `https://api.github.com/`; a proxy such as Prow's ghproxy can be used instead, and a
/// path prefix (`http://ghproxy/api/`) is kept for every request, including installation
/// lookup and token minting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiBase(Url);

impl Default for ApiBase {
    fn default() -> Self {
        Self(Url::parse("https://api.github.com/").expect("static URL"))
    }
}

impl ApiBase {
    /// Accepts an `http`/`https` URL with a host and no credentials, query or fragment.
    /// A missing trailing slash is added so the path is treated as a prefix.
    pub fn new(mut url: Url) -> Result<Self> {
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none_or(str::is_empty)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Invalid("invalid GitHub API base URL"));
        }
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        Ok(Self(url))
    }

    pub fn from_url_str(url: &str) -> Result<Self> {
        Self::new(Url::parse(url).map_err(|_| Error::Invalid("invalid GitHub API base URL"))?)
    }

    pub fn base_url(&self) -> &Url {
        &self.0
    }

    /// `segments` appended to the base path, each percent-encoded as one segment.
    pub fn endpoint(&self, segments: &[&str]) -> Url {
        let mut url = self.0.clone();
        url.path_segments_mut()
            .expect("http(s) base URL")
            .pop_if_empty()
            .extend(segments);
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_base_is_github_dot_com() {
        let base = ApiBase::default();
        assert_eq!(
            base.endpoint(&["repos", "o", "r"]).as_str(),
            "https://api.github.com/repos/o/r"
        );
    }

    #[test]
    fn a_path_prefix_is_kept() {
        let base = ApiBase::from_url_str("http://127.0.0.1:9/prefix").unwrap();
        assert_eq!(base.base_url().as_str(), "http://127.0.0.1:9/prefix/");
        assert_eq!(
            base.endpoint(&["app", "installations", "1", "access_tokens"])
                .as_str(),
            "http://127.0.0.1:9/prefix/app/installations/1/access_tokens"
        );
        assert_eq!(
            base.endpoint(&["repos", "a/b"]).as_str(),
            "http://127.0.0.1:9/prefix/repos/a%2Fb"
        );
    }

    #[test]
    fn rejects_unsafe_bases() {
        for bad in [
            "ftp://example.com/",
            "https://user:pw@example.com/",
            "https://example.com/?q=1",
            "https://example.com/#f",
        ] {
            assert!(ApiBase::from_url_str(bad).is_err(), "{bad}");
        }
    }
}
