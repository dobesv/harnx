// SPDX-License-Identifier: MIT OR Apache-2.0

//! PR watching, GitHub side: read a pull request's state with conditional REST requests
//! (`github`), work out what is new since the last poll (`diff`), render it as one prompt
//! (`message`) and pace requests per credential bucket (`ratelimit`).
//!
//! Fetching and diffing are pure apart from GitHub I/O: the clock and API base are
//! injected, so a poller (or a future webhook) can run them per watch.

pub mod clock;
pub mod diff;
pub mod event;
pub mod github;
pub mod message;
pub mod ratelimit;

pub use clock::{Clock, ManualClock, SystemClock};
pub use diff::{
    baseline, diff, Baseline, CursorError, Cursors, Diff, PrClosed, SelfAuthor, WatchingSession,
    CURSOR_VERSION,
};
pub use event::Event;
pub use github::{
    head_filter, watch_client_options, FetchOutcome, Fetched, Fetcher, LookupOutcome, OpenPull,
    RepoName, Snapshot, Tick, LIST_BODY_CAP_BYTES,
};
pub use message::{render, several_open, Batch};
pub use ratelimit::{ignoring_low_remaining_pauses, RateLimitPolicy, DEFAULT_MIN_REMAINING};
