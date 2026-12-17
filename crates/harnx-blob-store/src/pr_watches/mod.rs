//! Durable storage for GitHub pull request watches.
//!
//! A watch ties one harnx session to one pull request: the poller reads the
//! due ones, diffs the pull request against the stored cursors and delivers
//! the new events to the session. One record per (session, pull request)
//! lives in the `harnx_pr_watches` KV bucket under
//! `w.<storage_key>.<hex16(sha256("owner/repo#number"))>`. A watch registered
//! by branch is keyed by its [`BranchTarget`] instead ([`branch_watch_key`])
//! and may wait there for a pull request; binding it later rewrites the same
//! key, so every reader rereads and deletes a watch by its own
//! [`PrWatch::key`]. The dot-separated
//! key lets a subject filter list one session's watches (`w.<storage_key>.*`)
//! without matching a storage key that merely starts with the same characters.
//!
//! This module only stores. It holds no GitHub or session-runtime logic, so
//! `route` (how to wake the session) and `cursors` (what was already
//! reported) are opaque JSON owned by the poller, and `harnx-blob-store`
//! stays free of `harnx-runtime`. Cursor and route shapes are versioned by the
//! caller inside their own JSON; [`PrWatch::version`] versions only the
//! envelope.
//!
//! Every write is revision-checked. A stale revision fails with
//! [`WriteError::Conflict`] and the caller skips the watch until its next
//! wake. Reads are leader-authoritative, so a write acknowledged to one
//! process is visible to the next reader on a replicated bucket. Reads on a
//! bucket nobody created yet answer empty rather than failing.

mod record;
mod registration;
mod store;
#[cfg(test)]
mod tests;

pub use record::{
    branch_watch_key, watch_key, Binding, BranchTarget, PendingBatch, PrWatch, StoredPrWatch,
    WriteError, MAX_RECORD_BYTES, RECORD_VERSION,
};
pub use registration::{Registered, Registration, RegistrationKind};
pub use store::{PrWatches, PR_WATCHES_BUCKET};
