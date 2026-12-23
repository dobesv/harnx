//! What a [`NatsEndpoint`] logs in with: its own settings, and the
//! credentials an operator wrote in its URL.
//!
//! async-nats takes credentials only from its connect options. It parses the
//! ones in a `nats://user:password@host` URL and then never sends them, so
//! harnx has to take them out of the URL itself.

use anyhow::{bail, Context, Result};
use async_nats::{ConnectOptions, ServerAddr};
use percent_encoding::percent_decode_str;

use super::NatsEndpoint;

/// Env var carrying the user name for a broker that names its users.
pub const HARNX_NATS_USER_ENV: &str = "HARNX_NATS_USER";
/// Env var carrying the password that goes with [`HARNX_NATS_USER_ENV`].
pub const HARNX_NATS_PASSWORD_ENV: &str = "HARNX_NATS_PASSWORD";

/// `url` with any credentials in it replaced by `***`, for logs and errors.
///
/// Cuts at the last `@` anywhere rather than parsing the URL: a password with
/// an unescaped `/`, `?` or `#` ends the parsed host part early, and the rest
/// of the password would be printed. The scheme is optional, as it is in a
/// NATS URL.
pub fn redacted_url(url: &str) -> String {
    let Some((credentials, host)) = url.rsplit_once('@') else {
        return url.to_owned();
    };
    // A credential can contain `://` too, so only a scheme NATS uses is kept.
    match credentials.split_once("://") {
        Some((scheme, _)) if matches!(scheme, "nats" | "tls" | "ws" | "wss") => {
            format!("{scheme}://***@{host}")
        }
        _ => format!("***@{host}"),
    }
}

/// The credentials a connection sends.
#[derive(Default)]
struct Login {
    token: Option<String>,
    user: Option<(String, String)>,
}

impl Login {
    /// The credentials in `url`. As in other NATS clients, a name with no
    /// password is a token. A URL that doesn't parse has none, and the connect
    /// reports what is wrong with it, unless that could quote a credential.
    fn in_url(url: &str) -> Result<Self> {
        let Ok(address) = url.parse::<ServerAddr>() else {
            if url.contains('@') {
                bail!("the URL is not valid: percent-encode the credentials in it");
            }
            return Ok(Self::default());
        };
        // An unescaped `/`, `?` or `#` in a credential ends the host part
        // there, and the start of the credential would be dialled as the host.
        let parsed = address.clone().into_inner();
        let after_host = [Some(parsed.path()), parsed.query(), parsed.fragment()];
        if after_host
            .into_iter()
            .flatten()
            .any(|part| part.contains('@'))
        {
            bail!("the URL has an `@` after its host: percent-encode its credentials");
        }
        let name = address.username().map(decoded).transpose()?;
        let password = address.password().map(decoded).transpose()?;
        Ok(match (name, password) {
            (Some(name), Some(password)) => Self {
                user: Some((name, password)),
                ..Self::default()
            },
            (Some(token), None) => Self {
                token: Some(token),
                ..Self::default()
            },
            (None, Some(_)) => bail!("the URL has a password but no user name"),
            (None, None) => Self::default(),
        })
    }
}

/// The error names no value: it would be part of a credential.
fn decoded(value: &str) -> Result<String> {
    percent_decode_str(value)
        .decode_utf8()
        .map(|value| value.into_owned())
        .context("the credentials in the URL are not valid UTF-8 once percent-decoded")
}

impl NatsEndpoint {
    /// Whether this endpoint says how to log in, by a setting or in its URL.
    /// An empty `token` counts: it's how a process is told that its broker
    /// needs no login.
    pub fn has_login(&self) -> bool {
        self.token.is_some()
            || self.user.as_deref().is_some_and(|user| !user.is_empty())
            || self
                .url
                .parse::<ServerAddr>()
                .is_ok_and(|address| address.has_user_pass())
    }

    /// Send this endpoint's credentials.
    ///
    /// The token and the user are settled separately, and for each a setting
    /// wins over the URL. With both, both are sent, and the broker reads the
    /// one it is configured for: a worker has long had to set
    /// `HARNX_NATS_TOKEN` whatever its broker checks, so a token must not
    /// suppress a user.
    pub(super) fn apply_login(&self, mut options: ConnectOptions) -> Result<ConnectOptions> {
        let in_url =
            Login::in_url(&self.url).with_context(|| format!("NATS cluster '{}'", self.name))?;
        let token = self.token.clone().filter(|token| !token.is_empty());
        if let Some(token) = token.or(in_url.token) {
            options = options.token(token);
        }
        if let Some((user, password)) = self.configured_user()?.or(in_url.user) {
            options = options.user_and_password(user, password);
        }
        Ok(options)
    }

    /// The `user` and `password` settings, which only work as a pair. An
    /// empty user is no user, as an unset one is.
    fn configured_user(&self) -> Result<Option<(String, String)>> {
        let user = self.user.clone().filter(|user| !user.is_empty());
        let password = self.password.clone();
        match (user, password) {
            (Some(user), Some(password)) => Ok(Some((user, password))),
            (Some(_), None) => bail!(
                "NATS cluster '{}' sets user but missing password",
                self.name
            ),
            (None, Some(password)) if !password.is_empty() => bail!(
                "NATS cluster '{}' sets password but missing user",
                self.name
            ),
            (None, _) => Ok(None),
        }
    }

    /// The URL to hand to async-nats: without its credentials, which
    /// [`Self::apply_login`] has taken, so nothing downstream can log them.
    /// One that doesn't parse goes through as written, for async-nats to
    /// refuse.
    pub(super) fn address(&self) -> String {
        let Ok(address) = self.url.parse::<ServerAddr>() else {
            return self.url.clone();
        };
        let mut url = address.into_inner();
        // These fail only on a URL with no host, which has no credentials.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_hides_every_form_of_credentials() {
        for (url, shown) in [
            ("nats://user:hunter2@host:4222", "nats://***@host:4222"),
            ("wss://hunter2@host", "wss://***@host"),
            ("user:hunter2@host:4222", "***@host:4222"),
            ("nats://user:hunter2/@x#y?z@host", "nats://***@host"),
            ("user:hunter2://x@host", "***@host"),
            ("hunter2://x@host", "***@host"),
        ] {
            assert_eq!(redacted_url(url), shown);
        }
    }

    #[test]
    fn redaction_leaves_a_url_without_credentials_alone() {
        for url in ["nats://host:4222", "host:4222", "ws://host/path?a=b"] {
            assert_eq!(redacted_url(url), url);
        }
    }

    #[test]
    fn async_nats_is_given_the_url_without_its_credentials() {
        let address = |url: &str| {
            NatsEndpoint {
                url: url.into(),
                ..Default::default()
            }
            .address()
        };
        assert_eq!(address("nats://user:pa%40ss@host:4333"), "nats://host:4333");
        assert_eq!(address("token@host:4333"), "nats://host:4333");
        assert_eq!(address("tls://host:4333"), "tls://host:4333");
    }

    #[test]
    fn half_a_login_is_refused() {
        let error = |endpoint: NatsEndpoint| match endpoint.apply_login(ConnectOptions::new()) {
            Ok(_) => panic!("accepted half a login"),
            Err(error) => format!("{error:#}"),
        };
        let only_user = error(NatsEndpoint {
            user: Some("app".into()),
            ..Default::default()
        });
        assert!(only_user.contains("missing password"), "{only_user}");
        let only_password = error(NatsEndpoint {
            password: Some("hunter2".into()),
            ..Default::default()
        });
        assert!(only_password.contains("missing user"), "{only_password}");
        let in_url = error(NatsEndpoint {
            url: "nats://:hunter2@host".into(),
            ..Default::default()
        });
        assert!(in_url.contains("no user name"), "{in_url}");
        assert!(!only_password.contains("hunter2") && !in_url.contains("hunter2"));
    }

    #[test]
    fn credentials_that_need_encoding_are_refused_without_quoting_them() {
        for url in [
            "nats://hunter2/x@host",
            "hunter2?x@host",
            "ws://hunter2#x@host",
            "nats://user:hunter2/x@host",
            "hunter2://x@host",
        ] {
            let endpoint = NatsEndpoint {
                url: url.into(),
                ..Default::default()
            };
            let Err(error) = endpoint.apply_login(ConnectOptions::new()) else {
                panic!("accepted {url}");
            };
            let error = format!("{error:#}");
            assert!(error.contains("percent-encode"), "{error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
    }
}
