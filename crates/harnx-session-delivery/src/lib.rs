// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prompt delivery into existing harnx sessions, for tool servers that act on a session later.
//!
//! A tool server that wants to prompt the session that called it, after that call has returned,
//! does it in two steps:
//!
//! 1. While the session is calling, [`capture_route`] reads the session's worker lease and
//!    returns the [`DeliveryRoute`] that wakes it, and [`session_metadata`] gives the session's
//!    `created_at`, which identifies this incarnation of the session. The server stores both in a
//!    [`DeliveryTarget`].
//! 2. Later, [`SessionDelivery::deliver_text`] appends a user message to that session's log under
//!    an admission id the server chooses, then wakes the session's worker. The session is
//!    prompted the way any external harnx client prompts one: a session whose worker is gone keeps
//!    the prompt in its log until a worker next picks it up, and a running turn takes the prompt
//!    as steering input. Delivering the same admission id again replays the existing row.
//!
//! Neither step creates a session. A target whose session is gone, or was deleted and created
//! again under the same id, is reported as [`DeliveryOutcome::Missing`] or
//! [`DeliveryOutcome::Recreated`] and left alone. [`SessionDelivery::row_exists`] checks whether a
//! delivery already landed, without opening or creating anything.

mod delivery;
mod route;

pub use delivery::{session_metadata, DeliveryOutcome, DeliveryTarget, SessionDelivery};
pub use route::{capture_route, DeliveryRoute, RouteError, LOCAL_WORKER_PREFIX};
