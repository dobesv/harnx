//! What the plain-mode proxy says when it can't open the upstream
//! connection. The reason stays; the credentials in `--url`,
//! `--bearer-token` and `--header` don't.

use std::borrow::Cow;

use harnx_http_auth::redact::SecretRedactor;
use percent_encoding::percent_decode_str;
use rmcp::service::ClientInitializeError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use url::Url;

use super::SAFE_UPSTREAM_FAILURE;
use crate::cli::Cli;
use crate::transport::static_credential_secrets;

/// Query parts and usernames shorter than this aren't redacted on their own:
/// removing the `1` of `?v=1` would garble status codes and ports.
const MIN_SECRET_BYTES: usize = 4;

/// The handshake error to return and log. An upstream can echo the
/// credentials it was sent, including the ones in the URL.
pub(super) fn handshake_error_text(cli: &Cli, err: ClientInitializeError) -> String {
    redact_configured_secrets(cli, &without_request_url(err).to_string())
        .unwrap_or_else(|_| SAFE_UPSTREAM_FAILURE.to_owned())
}

/// The error from building the transport, before anything was sent. It can
/// quote `--url` whole.
pub(super) fn build_error_text(cli: &Cli, err: &anyhow::Error) -> String {
    let text = format!("{err:#}");
    match Url::parse(&cli.url) {
        Ok(url) => {
            let shown = without_url_secrets(&url);
            let text = text.replace(url.as_str(), &shown);
            // `http://host` is part of its own `http://host/`; replacing it
            // there would double the slash, and it has nothing to hide.
            if shown.contains(&cli.url) {
                return text;
            }
            text.replace(&cli.url, &shown)
        }
        // Unparsed, a `?` or `@` is the only sign of a query or userinfo.
        Err(_) if cli.url.contains(['?', '@']) => text.replace(&cli.url, "[redacted]"),
        Err(_) => text,
    }
}

fn without_url_secrets(url: &Url) -> String {
    let mut shown = url.clone();
    // Both setters refuse only URLs that can't have userinfo.
    let _ = shown.set_username("");
    let _ = shown.set_password(None);
    shown.set_query(None);
    shown.set_fragment(None);
    shown.into()
}

/// Drop the request URL that reqwest appends to its errors. Its own message
/// is only "error sending request", so the causes (refused, DNS, TLS) are
/// written out in its place.
fn without_request_url(err: ClientInitializeError) -> ClientInitializeError {
    let ClientInitializeError::TransportError { mut error, context } = err else {
        return err;
    };
    // qual:allow(coupling, deh) reason: "rmcp boxes the HTTP client's error; only the concrete reqwest error can drop its URL."
    error.error = match error
        .error
        .downcast::<StreamableHttpError<reqwest::Error>>()
    {
        Ok(http) => match *http {
            StreamableHttpError::Client(err) => {
                let reason = anyhow::Error::new(err.without_url());
                format!("Client error: {reason:#}").into()
            }
            other => other.into(),
        },
        Err(other) => other,
    };
    ClientInitializeError::TransportError { error, context }
}

/// All secrets go through one longest-match pass. With a pass each, a
/// `--header` value that starts a longer URL secret would be cut out of it
/// first and leave the rest showing.
fn redact_configured_secrets(cli: &Cli, text: &str) -> anyhow::Result<String> {
    let mut secrets = static_credential_secrets(cli)?;
    secrets.extend(url_secrets(&Url::parse(&cli.url)?));
    let redactor = SecretRedactor::new(secrets.iter().map(String::as_str))?;
    Ok(redactor.text(text).into_owned())
}

/// Everything in the URL's userinfo and query an upstream could echo:
/// reqwest sends the userinfo as Basic authentication. The redactor adds the
/// percent- and form-encoded spellings of each, and the base64 ones of those
/// with at least 8 bytes.
fn url_secrets(url: &Url) -> Vec<String> {
    let username = decoded(url.username());
    let password = decoded(url.password().unwrap_or_default());
    let mut secrets = query_secrets(url);
    secrets.push(username.to_string());
    secrets.retain(|secret| secret.len() >= MIN_SECRET_BYTES);
    if harnx_http_auth::net::has_embedded_credentials(url) {
        secrets.push(format!("{username}:{password}"));
        secrets.push(password.into_owned());
    }
    secrets
}

/// The query as a whole, each parameter and each value, as written and
/// decoded.
fn query_secrets(url: &Url) -> Vec<String> {
    let query = url.query().unwrap_or_default();
    let written = query.split('&').flat_map(|parameter| {
        let value = parameter.split_once('=').map_or("", |(_, value)| value);
        [parameter.to_owned(), value.to_owned()]
    });
    let decoded = url
        .query_pairs()
        .flat_map(|(name, value)| [format!("{name}={value}"), value.into_owned()]);
    std::iter::once(query.to_owned())
        .chain(written)
        .chain(decoded)
        .collect()
}

fn decoded(text: &str) -> Cow<'_, str> {
    percent_decode_str(text).decode_utf8_lossy()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use rmcp::model::ErrorData;

    fn cli(url: &str, extra: &[&str]) -> Cli {
        Cli::parse_from(["harnx-mcp-remote", "--url", url].iter().chain(extra))
    }

    /// The text for an upstream that refused the handshake with `message`.
    fn refused(cli: &Cli, message: &str) -> String {
        let error = ErrorData::internal_error(message.to_owned(), None);
        handshake_error_text(cli, ClientInitializeError::JsonRpcError(error))
    }

    #[test]
    fn bearer_and_every_header_value_are_redacted() {
        let cli = cli(
            "http://127.0.0.1:1/mcp",
            &[
                "--bearer-token",
                "bearer-1101",
                "--header",
                "X-Api-Key: api-key-2202",
                "--header",
                "X-Auth: Token scheme-key-3303",
            ],
        );
        let text = refused(&cli, "saw bearer-1101, api-key-2202 and scheme-key-3303");
        assert!(
            text.ends_with("saw [redacted], [redacted] and [redacted]"),
            "{text}"
        );
    }

    /// The connection fails before it starts with a bearer that can't be a
    /// header value, but nothing else may show it either.
    #[test]
    fn unredactable_text_is_withheld() {
        let cli = cli("http://127.0.0.1:1/mcp", &["--bearer-token", "two\nlines"]);
        assert_eq!(refused(&cli, "saw two\nlines"), SAFE_UPSTREAM_FAILURE);
    }

    #[test]
    fn echoed_url_secrets_are_redacted_in_every_spelling() {
        let cli = cli(
            "http://us%40er:p%2Fw@127.0.0.1:1/mcp?key=a%2Bb%20c&v=1&bare-key-44",
            &[],
        );
        // base64 of `us@er:p/w`, as in the Basic header reqwest builds.
        for echo in [
            "key=a%2Bb%20c&v=1&bare-key-44",
            "a%2Bb%20c",
            "a%2bb%20c",
            "a+b c",
            "bare-key-44",
            "us@er",
            "p/w",
            "p%2Fw",
            "Basic dXNAZXI6cC93",
        ] {
            let text = refused(&cli, &format!("HTTP 401 for <{echo}>"));
            assert!(!text.contains(echo), "{echo}: {text}");
            assert!(text.contains("HTTP 401 for <"), "{echo}: {text}");
            assert!(text.contains("[redacted]>"), "{echo}: {text}");
        }
    }

    /// A secret that starts or sits inside a longer one, from either source,
    /// doesn't leave the rest of the longer one behind.
    #[test]
    fn overlapping_secrets_are_redacted_whole() {
        let cli = cli(
            "http://127.0.0.1:1/mcp?key=prod-url-1101&mode=redacted&zone=west",
            &[
                "--header",
                "X-Env: prod",
                "--bearer-token",
                "west-bearer-2202",
            ],
        );
        let text = refused(&cli, "saw <prod-url-1101>, <prod> and <west-bearer-2202>");
        assert!(
            text.ends_with("saw <[redacted]>, <[redacted]> and <[redacted]>"),
            "{text}"
        );
    }

    #[test]
    fn build_errors_show_the_url_without_its_secrets() {
        let quoting = |cli: &Cli| {
            let url = Url::parse(&cli.url).map_or(cli.url.clone(), String::from);
            build_error_text(cli, &anyhow::anyhow!("{} and {url}: bad port", cli.url))
        };
        assert_eq!(
            quoting(&cli("http://user:pw@example.com?key=abcd#frag", &[])),
            "http://example.com/ and http://example.com/: bad port"
        );
        assert_eq!(
            quoting(&cli("http://user:pw@example.com:port/?key=abcd", &[])),
            "[redacted] and [redacted]: bad port"
        );
        assert_eq!(
            quoting(&cli("http://example.com", &[])),
            "http://example.com and http://example.com/: bad port"
        );
        assert_eq!(
            quoting(&cli("example.com/mcp", &[])),
            "example.com/mcp and example.com/mcp: bad port"
        );
    }
}
