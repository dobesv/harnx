// SPDX-License-Identifier: MIT OR Apache-2.0

//! Slack frontend for harnx agents.

mod causes;
pub mod cli;
pub mod harnx;
pub mod inbox;
mod metrics;
mod nats;
pub mod passage;
pub mod person;
pub mod prompt;
pub mod records;
pub mod render;
pub mod reply;
pub mod route;
pub mod rows;
mod service;
pub mod sign;
pub mod slack;
pub mod sweep;
pub mod sync;

use crate::{
    cli::{Settings, TokenSource, BOT_TOKEN},
    harnx::Harnx,
    person::People,
    service::Service,
    slack::Slack,
};
use anyhow::{bail, Result};
use harnx_core::{
    abort::{create_abort_signal, AbortSignal},
    access_rules::AccessRules,
};
use harnx_healthz::Readiness;
use harnx_runtime::{access::load_access_rules, users::load_user_aliases};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Run the gateway until `shutdown` is cancelled. An error means that it couldn't start, or that a
/// part of it stopped working for good.
///
/// Settings that can't work are refused before it connects to harnx or starts a worker.
pub async fn run(
    settings: Settings,
    readiness: Readiness,
    shutdown: CancellationToken,
) -> Result<()> {
    let rules = access_rules(&settings)?;
    let abort = create_abort_signal();
    let opening = open(settings, rules, abort.clone());
    let ended = match shutdown.run_until_cancelled(opening).await {
        Some(Ok(service)) => service.run(&readiness, &shutdown).await,
        Some(Err(error)) => Err(error),
        None => Ok(()),
    };
    abort.set_ctrlc();
    ended
}

async fn open(
    settings: Settings,
    rules: Option<Arc<AccessRules>>,
    abort: AbortSignal,
) -> Result<Service> {
    let aliases = load_user_aliases()?;
    let slack = Slack::new(&settings)?;
    check_bot_token(&slack).await?;
    let harnx = Harnx::connect(&settings, abort).await?;
    log::info!("connected to harnx cluster {}", harnx.cluster);
    let people = People::new(rules, aliases, harnx.metadata.clone());
    Service::open(settings, slack, harnx, people).await
}

/// Refuse a bot token that Slack doesn't take. The connections to Slack need only the app-level
/// token, so such a gateway would be ready, and take the place of one that can answer.
async fn check_bot_token(slack: &Slack) -> Result<()> {
    match slack.check_token().await {
        Err(failure) if failure.is_about_the_token() => {
            let TokenSource { flag, variable } = BOT_TOKEN;
            bail!("Slack doesn't take the bot token from {flag} or {variable}: {failure}")
        }
        // That says nothing about the token, and Slack may work again before anyone needs it.
        Err(failure) => log::warn!("starting without a check of the bot token: {failure}"),
        Ok(()) => {}
    }
    Ok(())
}

/// `None` lets everyone in the Slack workspace use every agent, so that has to be asked for.
fn access_rules(settings: &Settings) -> Result<Option<Arc<AccessRules>>> {
    let rules = load_access_rules(settings.access_rules.clone())?;
    if rules.is_none() && !settings.open_access {
        bail!(
            "there are no access rules: add access.yaml to the harnx config directory, \
             name another file with --access-rules, or pass --allow-everyone \
             to let everyone in the Slack workspace use every agent"
        );
    }
    Ok(rules)
}
