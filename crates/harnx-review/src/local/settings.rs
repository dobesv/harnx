// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{CacheLocation, LocalSettings, PROBE_TIMEOUT};
use crate::config::Cli;
use anyhow::{bail, Context};
use harnx_nats_common::connect::NatsEndpoint;

/// Settings for `--local-mode`, rejecting options that only make sense for a hosted service.
pub fn settings_from_cli(mut cli: Cli) -> anyhow::Result<LocalSettings> {
    if !cli.addr.ip().is_loopback() {
        bail!("--local-mode only listens on loopback addresses");
    }
    if cli.auth_config.is_some() {
        bail!("--local-mode does not use --auth-config (HARNX_REVIEW_AUTH_CONFIG)");
    }
    if cli.public_base.is_some() {
        bail!("--local-mode derives its public base from the bound address; remove --public-base (HARNX_REVIEW_PUBLIC_BASE)");
    }
    let github = &cli.github;
    if github.github_app_id.is_some()
        || github.github_installation_id.is_some()
        || github.github_private_key_file.is_some()
    {
        bail!("--local-mode authenticates with a personal access token (HARNX_REVIEW_GITHUB_TOKEN_FILE), not GitHub App credentials");
    }
    let cache = match (cli.cache_root.take(), cli.local_cache_base.take()) {
        (Some(root), _) => CacheLocation::Root(root),
        (None, Some(base)) => CacheLocation::Instances(base),
        (None, None) => CacheLocation::default_instances(),
    };
    let nats =
        NatsEndpoint::from_env().context("--local-mode stores reviews in the harnx NATS server")?;
    Ok(LocalSettings {
        addr: cli.addr,
        token_file: cli.github.github_token_file.take(),
        policy: cli.review.policy(),
        cache,
        nats,
        probe_timeout: PROBE_TIMEOUT,
        endpoints: None,
        service: cli.service_config()?,
    })
}
