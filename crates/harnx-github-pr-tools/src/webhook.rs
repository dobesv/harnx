// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub webhook receiver: a delivery for a watched pull request only pulls that
//! watch's next poll forward. The leader's poller still fetches, diffs and delivers, so
//! payload content is never trusted or rendered.
//!
//! - `signature` checks `X-Hub-Signature-256` over the raw body in constant time.
//! - `events` reads the identifiers a handled event carries and turns them into
//!   [`Target`]s.
//! - `mark` matches targets against stored watches and moves each matching watch's
//!   `next_poll_at` to `now + settle`, never later.
//! - `http` is the `POST /github/webhook` route; `listener` binds and serves it.

mod events;
mod http;
mod listener;
mod mark;
mod signature;
mod target;

pub use events::targets;
pub use http::{router, WebhookState, MAX_BODY_BYTES, WEBHOOK_PATH};
pub use listener::{BoundWebhook, WebhookSettings};
pub use mark::{mark_due, mark_listed, MarkOutcome};
pub use signature::verify_signature;
pub use target::Target;
