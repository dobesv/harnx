// SPDX-License-Identifier: MIT OR Apache-2.0

//! Assemble the toolset (and, over NATS, the poller) from the environment.

use crate::{
    config::WatchSettings,
    credentials::{self, SelectedBackend},
    poller::{leader, Poller, PollerDeps},
    tools::{
        download::{GithubWeb, DEFAULT_WEB_ORIGIN},
        GithubAccess, GithubPrTools, ToolDeps,
    },
    watch::{watch_client_options, Clock, Fetcher, RateLimitPolicy, SystemClock},
    webhook::{BoundWebhook, WebhookSettings},
};
use anyhow::{Context, Result};
use harnx_blob_store::pr_watches::PrWatches;
use harnx_github::{ApiBase, Backend, Github};
use harnx_session_delivery::SessionDelivery;
use std::{net::SocketAddr, sync::Arc};
use tokio_util::sync::CancellationToken;
use url::Url;

pub const DEFAULT_API_URL: &str = "https://api.github.com";
pub const API_URL_ENV: &str = "HARNX_GITHUB_API_URL";
pub const WEB_URL_ENV: &str = "HARNX_GITHUB_WEB_URL";

/// Server options from the command line and environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerOptions {
    pub session_cluster: Option<String>,
    pub api_url: Option<String>,
    /// The GitHub web origin (`--github-web-url`), for artifact attachments.
    pub web_url: Option<String>,
    /// `HOST:PORT` for the GitHub webhook receiver (`--webhook-addr`); `None` runs none.
    pub webhook_addr: Option<String>,
}

/// What startup reads besides the command line: environment variables, the `gh` CLI
/// and the shutdown signal that stops the poller and the webhook receiver.
pub struct Startup<'a> {
    /// Variable lookup; empty values count as unset.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `gh auth token` output.
    pub gh_cli: &'a dyn Fn() -> Option<String>,
    pub shutdown: CancellationToken,
    /// Told the webhook receiver's bound address once it listens.
    pub webhook_bound: &'a dyn Fn(SocketAddr),
}

/// The GitHub side shared by the tools and the poller, or `None` without credentials.
pub fn github_access(
    selected: Option<SelectedBackend>,
    api: ApiBase,
    clock: Arc<dyn Clock>,
    min_remaining: u64,
) -> Result<Option<GithubAccess>> {
    let Some(selected) = selected else {
        log::warn!("github_pr: no GitHub credentials configured; the tools will report that");
        return Ok(None);
    };
    log::info!("github_pr: using {:?} credentials", selected.source);
    let app_id = match &selected.backend {
        Backend::App { app_id, .. } => app_id.parse().ok(),
        _ => None,
    };
    let policy = Arc::new(RateLimitPolicy::new(clock, min_remaining));
    let github = Arc::new(Github::new(
        selected.backend,
        watch_client_options(api, policy.clone()),
    )?);
    Ok(Some(GithubAccess {
        fetcher: Arc::new(Fetcher::new(github.clone(), policy.clone()).with_app(app_id)),
        github,
        policy,
    }))
}

/// The API base from `--github-api-url` / `HARNX_GITHUB_API_URL`. The error leaves the
/// value out: it can carry credentials (`https://user:token@host`).
pub fn api_base(options: &ServerOptions) -> Result<ApiBase> {
    let url = options.api_url.as_deref().unwrap_or(DEFAULT_API_URL);
    ApiBase::from_url_str(url).with_context(|| {
        format!("the GitHub API URL (--github-api-url or {API_URL_ENV}) is not a valid http(s) URL")
    })
}

/// The GitHub web origin: `--github-web-url` / `HARNX_GITHUB_WEB_URL` when set (HTTPS,
/// origin only), else `https://github.com` for the default API, else none (attachment
/// reads are then refused). Errors leave the value out, like `api_base`.
pub fn web_origin(options: &ServerOptions) -> Result<Option<Url>> {
    let configured = match options.web_url.as_deref() {
        Some(url) => url,
        None if api_base(options)?.base_url().as_str()
            == ApiBase::default().base_url().as_str() =>
        {
            DEFAULT_WEB_ORIGIN
        }
        None => return Ok(None),
    };
    let url = Url::parse(configured).ok().filter(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
    });
    url.map(Some).with_context(|| {
        format!("the GitHub web URL (--github-web-url or {WEB_URL_ENV}) must be an https:// origin with no path")
    })
}

/// The toolset for the runner's factory, configured from the process environment.
pub fn build(client: Option<async_nats::Client>, options: ServerOptions) -> Result<GithubPrTools> {
    let Some(client) = client else {
        return Ok(GithubPrTools::new(None));
    };
    let startup = Startup {
        env: &credentials::process_env,
        gh_cli: &credentials::gh_auth_token,
        shutdown: harnx_nats_common::shutdown::cancel_token_on_shutdown_signal(),
        webhook_bound: &|_| {},
    };
    build_with(client, options, startup)
}

/// The toolset over NATS. Without a NATS client (MCP modes, `--list-tools`) `build`
/// reads and connects nothing and every call is refused. With one, the watch bucket is
/// ensured and, when credentials are configured, the lease-gated poller is spawned
/// until `startup.shutdown`. With `webhook_addr` set, the webhook receiver is bound
/// first (a bad address fails startup before anything is spawned) and serves until
/// the same shutdown.
// qual:allow(iosp) — startup wiring: each step feeds the next, and the poller only starts with credentials.
pub fn build_with(
    client: async_nats::Client,
    options: ServerOptions,
    startup: Startup<'_>,
) -> Result<GithubPrTools> {
    let settings = WatchSettings::from_env(startup.env)?;
    let api = api_base(&options)?;
    let origin = web_origin(&options)?;
    let replicas = harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1);
    let jetstream = async_nats::jetstream::new(client.clone());
    // The runner calls the factory inside its multi-threaded runtime.
    let handle = tokio::runtime::Handle::current();
    let tool_watches =
        tokio::task::block_in_place(|| handle.block_on(PrWatches::ensure(&jetstream, replicas)))
            .context("create the PR watches bucket")?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let selected = credentials::select_backend(startup.env, startup.gh_cli)?;
    let github = github_access(selected, api, clock.clone(), settings.min_remaining)?;
    // Everything fallible runs before anything is spawned, so a failed startup leaves
    // no receiver or poller behind.
    let web = GithubWeb::new(origin, replicas)?;
    let webhook = bind_webhook(options.webhook_addr.as_deref(), &startup, github.is_some())?;
    if let Some(webhook) = webhook {
        webhook.spawn(
            PrWatches::new(&jetstream),
            clock.clone(),
            startup.shutdown.clone(),
        );
    }
    if let Some(access) = &github {
        let poller = Arc::new(Poller::new(PollerDeps {
            watches: PrWatches::new(&jetstream),
            delivery: Arc::new(SessionDelivery::new(client, replicas)),
            fetcher: access.fetcher.clone(),
            policy: access.policy.clone(),
            clock: clock.clone(),
            settings,
        }));
        let leader = leader::Leader {
            jetstream: jetstream.clone(),
            poller,
            lease: leader::lease_config(replicas),
            interval: leader::WAKE_INTERVAL,
            standby_retry: leader::STANDBY_RETRY,
        };
        tokio::spawn(leader::supervise(leader, startup.shutdown));
    }
    Ok(GithubPrTools::new(Some(ToolDeps {
        watches: tool_watches,
        jetstream,
        github,
        clock,
        settings,
        session_cluster: options.session_cluster,
        web,
    })))
}

/// The webhook receiver for `addr`, bound, or `None` when no address is set. Its
/// secret and settle delay are only read (and checked) when it is.
fn bind_webhook(
    addr: Option<&str>,
    startup: &Startup<'_>,
    has_credentials: bool,
) -> Result<Option<BoundWebhook>> {
    let Some(addr) = addr else {
        return Ok(None);
    };
    let settings = WebhookSettings::from_env(startup.env, has_credentials)?;
    let handle = tokio::runtime::Handle::current();
    let bound =
        tokio::task::block_in_place(|| handle.block_on(BoundWebhook::bind(addr, settings)))?;
    let local = bound.local_addr()?;
    log::info!("github_pr: webhook receiver listening on {local}");
    (startup.webhook_bound)(local);
    Ok(Some(bound))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_api_url_is_reported_without_its_value() {
        let options = ServerOptions {
            api_url: Some("ftp://user:hunter2@example.com".into()),
            ..ServerOptions::default()
        };
        let error = format!("{:#}", api_base(&options).expect_err("ftp is refused"));
        assert!(!error.contains("hunter2"), "{error}");
        assert!(error.contains("HARNX_GITHUB_API_URL"), "{error}");
        assert!(api_base(&ServerOptions::default()).is_ok());
    }

    #[test]
    fn the_web_origin_follows_the_api_or_the_setting() {
        let origin = |api: Option<&str>, web: Option<&str>| {
            web_origin(&ServerOptions {
                api_url: api.map(str::to_owned),
                web_url: web.map(str::to_owned),
                ..ServerOptions::default()
            })
            .map(|url| url.map(String::from))
        };
        assert_eq!(
            origin(None, None).unwrap().as_deref(),
            Some("https://github.com/")
        );
        assert_eq!(
            origin(Some("https://api.github.com/"), None)
                .unwrap()
                .as_deref(),
            Some("https://github.com/")
        );
        assert_eq!(
            origin(Some("https://ghe.example/api/v3"), None).unwrap(),
            None
        );
        assert_eq!(
            origin(
                Some("https://ghe.example/api/v3"),
                Some("https://ghe.example")
            )
            .unwrap()
            .as_deref(),
            Some("https://ghe.example/")
        );
        for bad in [
            "http://ghe.example",
            "https://u:secret@ghe.example",
            "https://ghe.example/x",
        ] {
            let error = format!("{:#}", origin(None, Some(bad)).unwrap_err());
            assert!(
                error.contains(WEB_URL_ENV) && !error.contains("secret"),
                "{error}"
            );
        }
    }
}
