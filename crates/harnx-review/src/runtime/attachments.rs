// SPDX-License-Identifier: MIT OR Apache-2.0

//! The plan attachment listener: its settings, binding and routes.
//!
//! Local mode binds a second port on the review address and answers only to that exact `Host`.
//! OAuth mode binds `--attachment-addr` for `--attachment-base`, or serves no attachments (with
//! a warning) without a base.

use super::bind;
use crate::{
    listener::{Bounds, HostCheck},
    reviews::api::plan::{
        attachment::{self, AttachmentState},
        AttachmentOrigin, PlanAccess,
    },
};
use std::net::SocketAddr;
use tokio::net::TcpListener;
use url::Url;

/// OAuth mode's `--attachment-base` and `--attachment-addr`. Local mode takes neither: it
/// derives both from the review listener.
#[derive(Clone, Debug, Default)]
pub struct AttachmentSettings {
    pub base: Option<Url>,
    /// Default [`crate::config::DEFAULT_ATTACHMENT_ADDR`].
    pub addr: Option<SocketAddr>,
}

/// How the attachment listener serves.
#[derive(Clone)]
pub struct AttachmentServing {
    pub addr: SocketAddr,
    /// Local mode only: attachments answer to the bound address, never another `Host`.
    host: Option<HostCheck>,
    /// The attachment listener's own limits.
    bounds: Bounds,
}

impl AttachmentServing {
    /// The attachment listener's routes over `state`.
    pub(super) fn router(&self, state: AttachmentState) -> Option<axum::Router> {
        Some(attachment::router(state, &self.bounds, self.host.clone()))
    }
}

/// A bound attachment listener and the base its URLs use.
pub(super) struct BoundAttachments {
    listener: TcpListener,
    base: Url,
    serving: AttachmentServing,
}

impl BoundAttachments {
    /// The plan access rules for this base, how the listener serves, and the listener itself;
    /// without a bound listener, attachments are disabled.
    pub(super) fn split(
        bound: Option<Self>,
    ) -> (PlanAccess, Option<AttachmentServing>, Option<TcpListener>) {
        match bound {
            Some(bound) => (
                PlanAccess::new(AttachmentOrigin {
                    base: Some(bound.base),
                }),
                Some(bound.serving),
                Some(bound.listener),
            ),
            None => (PlanAccess::default(), None, None),
        }
    }
}

/// Local mode listens on loopback only and derives its public base and attachment listener
/// from the bound address.
pub(super) fn check_mode(
    local: bool,
    addr: SocketAddr,
    public_base: bool,
    attachments: &AttachmentSettings,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !local || addr.ip().is_loopback(),
        "local mode only listens on loopback addresses"
    );
    anyhow::ensure!(
        !local || !public_base,
        "local mode derives its public base from the bound address"
    );
    anyhow::ensure!(
        !local || (attachments.base.is_none() && attachments.addr.is_none()),
        "local mode serves plan attachments from a second loopback port; remove --attachment-base and --attachment-addr"
    );
    anyhow::ensure!(
        attachments.addr.is_none() || attachments.base.is_some(),
        "--attachment-addr needs --attachment-base"
    );
    Ok(())
}

/// Printed once when OAuth mode starts without `--attachment-base`.
const ATTACHMENTS_DISABLED: &str =
    "plan attachments are disabled: set --attachment-base to a host other than the public base";

/// Local mode: a second port on the review listener's address, its base derived after the bind.
/// OAuth mode: `--attachment-addr` for `--attachment-base`, or nothing (with a warning) without
/// a base.
pub(super) async fn bind_attachments(
    local: bool,
    settings: AttachmentSettings,
    review_addr: SocketAddr,
    public_base: &Url,
) -> anyhow::Result<Option<BoundAttachments>> {
    let (listener, addr, base, host) = if local {
        let (listener, addr) = bind(SocketAddr::new(review_addr.ip(), 0), "attachment").await?;
        let base = format!("http://{addr}/").parse()?;
        (listener, addr, base, Some(HostCheck::new(addr)))
    } else {
        let Some(base) = settings.base else {
            eprintln!("{ATTACHMENTS_DISABLED}");
            return Ok(None);
        };
        let base = crate::config::attachment_base(base, public_base)?;
        let bind_addr = settings
            .addr
            .unwrap_or(crate::config::DEFAULT_ATTACHMENT_ADDR);
        let (listener, addr) = bind(bind_addr, "attachment").await?;
        (listener, addr, base, None)
    };
    Ok(Some(BoundAttachments {
        listener,
        base,
        serving: AttachmentServing {
            addr,
            host,
            bounds: Bounds::default(),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_mode_refuses_attachment_settings() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let configured = AttachmentSettings {
            base: Some("https://attachments.example/".parse().unwrap()),
            addr: None,
        };
        let error = check_mode(true, loopback, false, &configured).unwrap_err();
        assert!(error.to_string().contains("--attachment-base"), "{error}");
        check_mode(false, loopback, false, &configured).unwrap();
        check_mode(true, loopback, false, &AttachmentSettings::default()).unwrap();
    }
}
