// SPDX-License-Identifier: MIT OR Apache-2.0

//! What `watch_pull_request` answers.

use crate::{
    tools::manage,
    watch::{render, Batch, Event},
};
use harnx_blob_store::pr_watches::{Registered, RegistrationKind};
use serde_json::{json, Value};

/// The tool result for a stored registration whose pull request currently shows
/// `current`. `state` says whether the watch is bound to a pull request yet.
pub(super) fn reply(registered: &Registered, current: &[Event]) -> Value {
    let watch = &registered.stored.watch;
    let label = manage::watch_label(watch);
    let summary = (!current.is_empty()).then(|| {
        render(Batch {
            label: &label,
            pr_url: watch.pr_url.as_deref().unwrap_or_default(),
            events: current,
            incomplete: false,
            opened: None,
        })
    });
    let state = manage::state(watch);
    let status = match registered.kind {
        RegistrationKind::Renewed => "renewed",
        RegistrationKind::Created | RegistrationKind::Replaced => state,
    };
    let mut reply = json!({
        "status": status,
        "state": state,
        "pull_request": watch.number.map(|_| label),
        "pr_url": watch.pr_url,
        "expires_at": watch.expires_at,
        "next_poll_at": watch.next_poll_at,
        "current_summary": summary,
    });
    manage::add_branch(&mut reply, watch);
    reply
}
