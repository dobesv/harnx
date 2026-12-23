// SPDX-License-Identifier: MIT OR Apache-2.0

//! The NATS connection for both access modes, configured from `HARNX_NATS_*` like every other
//! harnx NATS client.

use harnx_nats_common::connect::{
    NatsEndpoint, HARNX_NATS_IGNORE_DISCOVERED_SERVERS_ENV, HARNX_NATS_PASSWORD_ENV,
    HARNX_NATS_REPLICAS_ENV, HARNX_NATS_TLS_CA_ENV, HARNX_NATS_TLS_CERT_ENV, HARNX_NATS_TLS_ENV,
    HARNX_NATS_TLS_KEY_ENV, HARNX_NATS_USER_ENV,
};
use std::ffi::OsString;

/// Every variable [`NatsEndpoint::from_env`] reads.
const NATS_ENV: &[&str] = &[
    "HARNX_NATS_URL",
    "HARNX_NATS_TOKEN",
    HARNX_NATS_USER_ENV,
    HARNX_NATS_PASSWORD_ENV,
    HARNX_NATS_TLS_ENV,
    HARNX_NATS_TLS_CERT_ENV,
    HARNX_NATS_TLS_KEY_ENV,
    HARNX_NATS_TLS_CA_ENV,
    HARNX_NATS_REPLICAS_ENV,
    HARNX_NATS_IGNORE_DISCOVERED_SERVERS_ENV,
];

/// Reads the endpoint from `HARNX_NATS_*`.
///
/// `NatsEndpoint::from_env` keeps `VarError::NotUnicode` as an error source, and its text
/// holds the raw value, which for `HARNX_NATS_URL` can carry userinfo and which `main` prints.
/// So a variable that isn't valid unicode is rejected here with fixed text that names it,
/// before that error can exist.
pub fn endpoint_from_env() -> anyhow::Result<NatsEndpoint> {
    ensure_unicode(|name| std::env::var_os(name))?;
    NatsEndpoint::from_env()
}

fn ensure_unicode(read: impl Fn(&str) -> Option<OsString>) -> anyhow::Result<()> {
    match NATS_ENV
        .iter()
        .find(|name| read(name).is_some_and(|value| value.to_str().is_none()))
    {
        Some(name) => anyhow::bail!("{name} is not valid unicode"),
        None => Ok(()),
    }
}

/// Connects to `endpoint`, replacing any failure with [`connect_error`].
pub async fn connect(endpoint: &NatsEndpoint) -> anyhow::Result<async_nats::Client> {
    endpoint.connect().await.map_err(|_| connect_error())
}

/// `main` prints startup errors, and both the shared connect error and the client's own error
/// text can repeat `HARNX_NATS_URL`, whose userinfo may hold credentials. So the printed error
/// is fixed text naming the variables to check, never the URL, the token or the underlying cause.
pub fn connect_error() -> anyhow::Error {
    anyhow::anyhow!(
        "could not connect to NATS from HARNX_NATS_URL; check HARNX_NATS_URL, HARNX_NATS_TOKEN, HARNX_NATS_USER, HARNX_NATS_PASSWORD and HARNX_NATS_TLS_* and that the server is reachable"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_non_unicode_variable_is_named_without_its_value() {
        use std::os::unix::ffi::OsStringExt;
        let secret = b"nats://user:hunter2@host\xff".to_vec();
        let read =
            |name: &str| (name == "HARNX_NATS_URL").then(|| OsString::from_vec(secret.clone()));
        let error = ensure_unicode(read).unwrap_err();
        let printed = format!("{error:#} {error:?}");
        assert!(
            printed.contains("HARNX_NATS_URL is not valid unicode"),
            "{printed}"
        );
        assert!(
            !printed.contains("hunter2") && !printed.contains("user"),
            "{printed}"
        );
        assert!(error.source().is_none());
    }

    #[test]
    fn unicode_variables_pass() {
        assert!(ensure_unicode(|_| Some("nats://host".into())).is_ok());
        assert!(ensure_unicode(|_| None).is_ok());
    }

    #[test]
    fn connect_errors_name_the_variable_without_the_url() {
        let printed = format!("{:#}", connect_error());
        assert!(printed.contains("HARNX_NATS_URL"), "{printed}");
        assert!(!printed.contains("://"), "{printed}");
    }
}
