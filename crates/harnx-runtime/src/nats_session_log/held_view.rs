//! A copy of a session's whole log, shared by the reads one worker
//! activation makes.
//!
//! An activation reads its session's whole log at many independent points:
//! its preflight, each recovery check, the turn's input and the agent loop.
//! Each of those reads would otherwise walk and decode every entry again.
//! While something holds a view of a session, a whole-log read of its
//! cohort log reads the tail, walks only the entries written since the last
//! read, and hands back a copy of the whole log.
//!
//! A copy answers only for the server and location it was read from, and
//! only while its newest entry is still stored where it was. A read through
//! another server, at another location or incarnation, a tail that hasn't
//! moved past the copy's newest entry but is another message, or a newest
//! entry now stored at another stream sequence (the prefix purged and written
//! again) reads the whole log again. A copy is kept only from a stream that
//! refuses to delete single messages (`deny_delete`), where entries leave only
//! by purging the whole prefix: there an entry below a newest entry that is
//! still in place is still in place too.
//!
//! A view lives only while something holds it, so a copy never outlives
//! the activation that read it.

use super::cohort::{self, CohortEntry};
use super::location::{server_id, ServerId};
use crate::session_log_layout::CohortLocation;
use anyhow::Result;
use async_nats::jetstream::Context;
use harnx_core::session::SessionLogEntry;
use std::collections::hash_map::{Entry, HashMap};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

type Entries = Vec<(u64, SessionLogEntry)>;
type SharedCopy = Arc<tokio::sync::Mutex<Option<Copy>>>;

/// The views held now, by storage key.
static VIEWS: LazyLock<Mutex<HashMap<String, Held>>> = LazyLock::new(Default::default);

struct Held {
    holders: usize,
    copy: SharedCopy,
}

/// What a view's last read found.
struct Copy {
    server: ServerId,
    location: CohortLocation,
    entries: Entries,
    /// The newest entry's number and stream sequence.
    newest: (u64, u64),
}

/// Keeps a view of one session's log while it lives. Holds of the same
/// session share one view, which goes when the last of them is dropped.
#[must_use = "the view goes as soon as the hold is dropped"]
pub struct HeldLogView {
    storage_key: String,
}

/// Hold a view of the log of the session stored under `storage_key`.
pub fn hold_log_view(storage_key: &str) -> HeldLogView {
    let mut views = VIEWS.lock().unwrap_or_else(PoisonError::into_inner);
    views
        .entry(storage_key.to_owned())
        .or_insert_with(|| Held {
            holders: 0,
            copy: SharedCopy::default(),
        })
        .holders += 1;
    HeldLogView {
        storage_key: storage_key.to_owned(),
    }
}

impl Drop for HeldLogView {
    fn drop(&mut self) {
        let mut views = VIEWS.lock().unwrap_or_else(PoisonError::into_inner);
        let Entry::Occupied(mut held) = views.entry(std::mem::take(&mut self.storage_key)) else {
            return;
        };
        held.get_mut().holders -= 1;
        if held.get().holders > 0 {
            return;
        }
        let gone = held.remove();
        // Free the copy, which can be a long transcript, after other
        // sessions' holds and reads can have the registry again.
        drop(views);
        drop(gone);
    }
}

fn held_copy(storage_key: &str) -> Option<SharedCopy> {
    let views = VIEWS.lock().unwrap_or_else(PoisonError::into_inner);
    views.get(storage_key).map(|held| Arc::clone(&held.copy))
}

#[cfg(test)]
pub(super) fn is_held(storage_key: &str) -> bool {
    held_copy(storage_key).is_some()
}

/// Every entry of the cohort log at `loc`, as
/// [`cohort::entries_after`]`(js, loc, 0)` reads it, from the session's
/// view when one is held.
pub(super) async fn whole_log(
    js: &Context,
    storage_key: &str,
    loc: &CohortLocation,
) -> Result<Option<Entries>> {
    let (Some(shared), Some(server)) = (held_copy(storage_key), server_id(js)) else {
        return cohort::entries_after(js, loc, 0).await;
    };
    let mut copy = shared.lock().await;
    let Some(tail) = cohort::tail(js, loc).await? else {
        *copy = None;
        return Ok(None);
    };
    if let Some(copy) = copy
        .as_mut()
        .filter(|copy| copy.server == server && copy.location == *loc)
    {
        if catch_up(js, copy, &tail).await? {
            return Ok(Some(copy.entries.clone()));
        }
    }
    *copy = None;
    let Some(entries) = cohort::decoded(js, loc, 1, &tail).await? else {
        return Ok(None);
    };
    if refuses_single_deletes(js, loc).await {
        *copy = Some(Copy {
            server,
            location: loc.clone(),
            entries: entries.clone(),
            newest: (tail.number, tail.stream_seq),
        });
    }
    Ok(Some(entries))
}

/// Whether `loc`'s stream refuses to delete single messages. A stream
/// made by hand or by an old development build may not; a copy from one
/// could keep an entry a full read no longer finds. `deny_delete` can be
/// turned on but never off, so a stream that refuses once always will.
async fn refuses_single_deletes(js: &Context, loc: &CohortLocation) -> bool {
    js.get_stream(&loc.stream)
        .await
        .is_ok_and(|stream| stream.cached_info().config.deny_delete)
}

/// Bring `copy` up to `tail`, reading only the entries after its newest;
/// false when the log no longer starts with the copy and has to be read
/// whole.
async fn catch_up(js: &Context, copy: &mut Copy, tail: &CohortEntry) -> Result<bool> {
    let (number, stream_seq) = copy.newest;
    if (tail.number, tail.stream_seq) == copy.newest {
        return Ok(true);
    }
    if tail.number <= number {
        return Ok(false);
    }
    let still_there = cohort::entry(js, &copy.location, number)
        .await?
        .is_some_and(|newest| newest.stream_seq == stream_seq);
    if !still_there {
        return Ok(false);
    }
    let Some(added) = cohort::decoded(js, &copy.location, number + 1, tail).await? else {
        return Ok(false);
    };
    copy.entries.extend(added);
    copy.newest = (tail.number, tail.stream_seq);
    Ok(true)
}
