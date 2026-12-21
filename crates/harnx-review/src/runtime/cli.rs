// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`RuntimeSettings`] from the command line.

use super::{AttachmentSettings, ModeSettings, OAuthSettings, RuntimeSettings, PROBE_TIMEOUT};
use crate::{
    auth::{config::AuthConfig, AuthOptions},
    config::{Cli, LOCAL_ADDR},
    listener::Bounds,
};
use anyhow::{bail, Context};
use harnx_nats_common::connect::NatsEndpoint;
use std::{net::SocketAddr, path::PathBuf};
use url::Url;

/// Startup settings from the command line. `--auth-config` selects OAuth mode; without it,
/// local mode refuses the options that only make sense with GitHub OAuth.
pub async fn settings_from_cli(mut cli: Cli) -> anyhow::Result<RuntimeSettings> {
    let policy = cli.review.policy();
    let public_base = cli.public_base.take();
    let attachments = AttachmentSettings {
        base: cli.attachment_base.take(),
        addr: cli.attachment_addr.take(),
    };
    let chosen = match cli.auth_config.take() {
        None => local_mode(&mut cli, public_base.is_some(), &attachments)?,
        Some(path) => oauth_mode(&mut cli, &path, public_base.as_ref()).await?,
    };
    Ok(RuntimeSettings {
        addr: chosen.addr,
        public_base,
        service: cli.service_config()?,
        nats: chosen.nats,
        policy,
        bounds: Bounds::default(),
        endpoints: None,
        mode: chosen.mode,
        attachments,
    })
}

/// The per-mode part of [`RuntimeSettings`].
struct ChosenMode {
    addr: SocketAddr,
    nats: NatsEndpoint,
    mode: ModeSettings,
}

fn local_mode(
    cli: &mut Cli,
    public_base: bool,
    attachments: &AttachmentSettings,
) -> anyhow::Result<ChosenMode> {
    if attachments.base.is_some() {
        bail!("local mode (no --auth-config) serves plan attachments from a second loopback port; remove --attachment-base (HARNX_REVIEW_ATTACHMENT_BASE)");
    }
    let token_file = local_token_file(cli, public_base)?;
    let nats = crate::nats::endpoint_from_env()
        .context("local mode stores reviews in the harnx NATS server")?;
    Ok(ChosenMode {
        addr: LOCAL_ADDR,
        nats,
        mode: ModeSettings::Local {
            token_file,
            probe_timeout: PROBE_TIMEOUT,
        },
    })
}

async fn oauth_mode(
    cli: &mut Cli,
    auth_config: &std::path::Path,
    public_base: Option<&Url>,
) -> anyhow::Result<ChosenMode> {
    // The auth config first, so a config with the removed NATS keys gets its targeted error
    // even when `HARNX_NATS_URL` isn't set yet.
    let config = AuthConfig::load(auth_config).await?;
    let nats = crate::nats::endpoint_from_env()
        .context("OAuth mode (--auth-config) takes its NATS server from HARNX_NATS_*")?;
    let backend = std::mem::take(&mut cli.github).into_backend()?;
    public_base
        .map(crate::config::validate_public_base)
        .transpose()?;
    Ok(ChosenMode {
        addr: crate::config::oauth_addr(cli),
        nats,
        mode: ModeSettings::OAuth(Box::new(OAuthSettings {
            config,
            backend,
            options: AuthOptions::default(),
        })),
    })
}

fn local_token_file(cli: &mut Cli, public_base: bool) -> anyhow::Result<Option<PathBuf>> {
    // Argument parsing already refuses --addr without --auth-config.
    if cli.addr.is_some() {
        bail!("local mode runs without --auth-config and --addr");
    }
    if public_base {
        bail!("local mode (no --auth-config) derives its public base from the bound address; remove --public-base (HARNX_REVIEW_PUBLIC_BASE)");
    }
    let github = &cli.github;
    if github.github_app_id.is_some()
        || github.github_installation_id.is_some()
        || github.github_private_key_file.is_some()
    {
        bail!("local mode (no --auth-config) authenticates with a personal access token (HARNX_REVIEW_GITHUB_TOKEN_FILE), not GitHub App credentials");
    }
    Ok(cli.github.github_token_file.take())
}
