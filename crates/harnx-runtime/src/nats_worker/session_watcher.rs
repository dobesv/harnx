//! Follows a session's log for the duration of a turn.
//!
//! The session's log is the only interrupt authority: a client-issued
//! `Cancel` control command (`nats_worker::control`) is merely a latency hint
//! that is re-verified against the log before it acts. This watcher is what
//! actually reacts to the durable entry, concurrently with whatever the turn
//! is awaiting — it does not wait for the turn to poll anything.
//!
//! A `Cancel` entry this worker did not just append itself (a frontend, a
//! parent session, or a previous worker instance) interrupts: it records an
//! `InterruptNotice`, fires the abort signal, and publishes a tool cancel for
//! every call currently in flight for the session. A `Message` from a user
//! only flags that input is waiting; it never touches the abort signal. An
//! executable one also tells the session's calls that opted in to stop on a
//! new message (waits), so the model sees it without waiting out the limit.
//!
//! The cursor is an entry number, as the log numbers entries in either
//! layout, and it survives reconnects: it advances as each entry is seen,
//! not only when the follower runs dry (which an ordered push consumer
//! essentially never does on its own), so a broker hiccup resumes just past
//! the last entry actually delivered instead of replaying the whole turn's
//! history. An entry that fails to deserialize is skipped and logged, not
//! treated as a reason to reconnect. The log the cursor numbers entries of
//! is carried with it: a session deleted, or deleted and created again,
//! while the watcher reconnects ends the watcher, as no entry of another
//! log can interrupt this turn.
//!
//! The Cancel path awaits only the in-flight snapshot before firing the
//! abort signal; the actual publish fan-out runs on its own detached task so
//! it keeps going even if this watcher is aborted moments later — which is
//! exactly what `execute_session` does as soon as the abort signal wakes it.
//!
//! Manual compaction requests are also detected here. A `CompactRequest`
//! without a matching `CompactResult` sets a pending compaction flag that
//! triggers execution at the post-turn safe boundary. This mirrors the Cancel
//! detection but without firing the abort signal.

use crate::nats_session_log::{log_ended, Followed, FollowedLog, NatsSessionLog};
use crate::nats_tool_provider::{publish_tool_cancel, NatsInFlightCalls};
use harnx_core::session::SessionLogEntry;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Everything one session execution's watcher task needs. Built once at
/// activation and moved into the spawned task.
pub(super) struct SessionWatcherCtx {
    pub jetstream: async_nats::jetstream::Context,
    pub client: async_nats::Client,
    /// Storage key, not necessarily the bare frontend-facing session id.
    pub session_id: String,
    /// Number of the log's newest entry at activation; watching starts just
    /// after it.
    pub start_after: u64,
    pub abort_signal: crate::utils::AbortSignal,
    /// Held for the whole session execution: a strong handle keeps the
    /// process-wide per-instance map alive, so tool/hook registrations made
    /// during the turn land where this watcher's snapshot can find them.
    pub in_flight: NatsInFlightCalls,
    /// The `after_seq_observer` high-water mark shared with the log backend:
    /// entries numbered <= this were written by this worker, not a foreign
    /// writer.
    pub own_appends: Arc<AtomicU64>,
    pub pending_input: Arc<AtomicBool>,
    pub interrupted: Arc<Mutex<Option<InterruptNotice>>>,
    /// Pending manual compaction request. Set when a `CompactRequest` is
    /// detected; cleared when worker handles it at safe boundary.
    pub pending_compaction: Arc<Mutex<Option<String>>>,
}

/// Recorded when a foreign `Cancel` interrupts the turn: the number of the
/// entry that ended it, and the cancellation id threaded through to the tool
/// cancels.
#[derive(Debug, Clone)]
pub(super) struct InterruptNotice {
    pub cancel_seq: u64,
    pub cancellation_id: Option<String>,
}

/// Spawn the per-session watcher task. Runs until aborted by the caller
/// alongside the session's other per-execution tasks (lease-loss watch,
/// control listener), or until reopening its log finds the session deleted
/// or created again.
pub(super) fn spawn_session_watcher(ctx: SessionWatcherCtx) -> tokio::task::JoinHandle<()> {
    // Created before the task starts, so even a watcher aborted before its
    // first poll forgets the session's message marks.
    let messages = ctx.in_flight.follow_session_messages(&ctx.session_id);
    tokio::spawn(async move {
        let _messages = messages;
        let mut cursor = ctx.start_after;
        let mut followed_log: Option<FollowedLog> = None;
        loop {
            match watch_from(&ctx, &mut cursor, &mut followed_log).await {
                Err(error) if log_ended(&error) => {
                    log::info!(
                        "session watcher stopped: session_id={} error={error:#}",
                        ctx.session_id
                    );
                    return;
                }
                Err(error) => log::debug!(
                    "session watcher reconnecting: session_id={} error={error:#}",
                    ctx.session_id
                ),
                // An ordered push consumer essentially never runs dry on its
                // own, so a clean end is as much of a surprise as an error and
                // gets the same back-off: reopening it the instant it happened
                // would spin this task against the broker at full speed for as
                // long as whatever ended it lasts.
                Ok(()) => log::debug!(
                    "session watcher stream ended; reopening: session_id={}",
                    ctx.session_id
                ),
            }
            tokio::time::sleep(WATCH_REOPEN_DELAY).await;
        }
    })
}

/// How long the watcher waits before opening a new consumer, however the last
/// one ended.
const WATCH_REOPEN_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// Follow the log from just after entry `*cursor` until the follower errors
/// (broker hiccup, missed heartbeat, connection loss, an entry numbered no
/// higher than the last one delivered). `*followed_log` is the log the cursor
/// numbers entries of, set by the first follower opened; every later one
/// opens only that log.
/// `*cursor` advances as every entry is seen, independent of the `Result`
/// this returns — a stack local that only escaped via a successful return
/// would be lost on every real exit here, since those are all `?`, and the
/// caller would then reconnect from the start of this call and replay
/// everything already processed (re-snapshotting and re-cancelling a
/// possibly different in-flight set for a `Cancel` seen twice).
async fn watch_from(
    ctx: &SessionWatcherCtx,
    cursor: &mut u64,
    followed_log: &mut Option<FollowedLog>,
) -> anyhow::Result<()> {
    let log = NatsSessionLog::new(ctx.jetstream.clone(), &ctx.session_id);
    let mut follower = log
        .follow_after(&ctx.client, *cursor, followed_log.as_ref())
        .await?;
    followed_log.get_or_insert_with(|| follower.log());
    while let Some(followed) = follower.next().await {
        let Followed { number, payload } = followed?;
        *cursor = number;
        // A frontend's Cancel always lands at a higher entry number than
        // this worker's last append at the moment it is observed here: the
        // worker's own next append would have conflicted first.
        if number <= ctx.own_appends.load(Ordering::Relaxed) {
            continue; // our own append, not a foreign interrupt
        }
        match crate::nats_session_log::deserialize_entry(&payload) {
            Ok(entry) => handle_watcher_entry(ctx, number, entry).await,
            Err(error) => {
                // Cursor already moved past this row. Restarting would replay
                // earlier Cancel entries, so skip only the undecodable entry.
                log::warn!(
                    "session watcher skipping undecodable entry: session_id={} entry={number} error={error:#}",
                    ctx.session_id
                );
            }
        }
    }
    Ok(())
}

async fn handle_cancel_entry(ctx: &SessionWatcherCtx, seq: u64, cancellation_id: Option<String>) {
    ctx.interrupted.lock().replace(InterruptNotice {
        cancel_seq: seq,
        cancellation_id: cancellation_id.clone(),
    });
    let id = cancellation_id.unwrap_or_else(|| format!("cancel-{seq}"));
    // Snapshot and publish fan-out must happen before ctrl-c can abort this task.
    let sent = cancel_in_flight_calls(&ctx.client, &ctx.in_flight, &ctx.session_id, &id).await;
    ctx.abort_signal.set_ctrlc();
    log::info!(
        "session interrupted: session_id={} cancel_seq={seq} tool_cancels={sent}",
        ctx.session_id
    );
}

async fn handle_watcher_entry(ctx: &SessionWatcherCtx, seq: u64, entry: SessionLogEntry) {
    if is_new_prompt(&entry) {
        signal_new_message(ctx, seq);
    }
    match entry {
        SessionLogEntry::Cancel {
            cancellation_id, ..
        } => {
            handle_cancel_entry(ctx, seq, cancellation_id).await;
        }
        SessionLogEntry::CompactRequest { compaction_id, .. } => {
            handle_compact_request(ctx, compaction_id);
        }
        SessionLogEntry::CompactResult { compaction_id, .. } => {
            handle_compact_result(ctx, compaction_id);
        }
        // Runtime context (timing and context-size notes, hook context)
        // isn't input waiting for the model.
        SessionLogEntry::Message {
            id, role, content, ..
        } if harnx_core::runtime_note::is_executable_user_prompt(
            id.as_deref(),
            &role,
            &content,
        ) =>
        {
            ctx.pending_input.store(true, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// An executable user message some other writer added. Everything a worker
/// appends under its lease carries a fence token, and nothing a frontend or
/// another session's dispatch writes does, so this worker's own compaction
/// copy of a prompt doesn't count even when it is seen here before
/// `own_appends` has caught up with it.
fn is_new_prompt(entry: &SessionLogEntry) -> bool {
    entry.fence_token().is_none() && super::agent_loop::executable_user_message_id(entry).is_some()
}

/// End the opted-in waits in flight for the session, so the model sees the
/// message without waiting out a wait's limit. A spurious signal would be
/// harmless anyway: the wait returns a still-running result and the model
/// waits again.
fn signal_new_message(ctx: &SessionWatcherCtx, seq: u64) {
    let signalled = ctx
        .in_flight
        .note_pending_message(&ctx.client, &ctx.session_id, seq);
    if signalled > 0 {
        log::debug!(
            "session watcher signalled waits of a new message: session_id={} seq={seq} calls={signalled}",
            ctx.session_id
        );
    }
}

fn handle_compact_request(ctx: &SessionWatcherCtx, compaction_id: String) {
    // Compaction runs at a safe turn boundary and doesn't abort active work.
    let mut pending = ctx.pending_compaction.lock();
    if pending.is_none() {
        log::info!(
            "session watcher detected pending compaction: session_id={} compaction_id={compaction_id}",
            ctx.session_id
        );
        *pending = Some(compaction_id);
    } else {
        log::debug!(
            "session watcher ignoring duplicate compaction request: session_id={} compaction_id={compaction_id}",
            ctx.session_id
        );
    }
}

fn handle_compact_result(ctx: &SessionWatcherCtx, compaction_id: String) {
    let mut pending = ctx.pending_compaction.lock();
    if pending.as_deref() == Some(compaction_id.as_str()) {
        log::debug!(
            "session watcher clearing resolved compaction: session_id={} compaction_id={compaction_id}",
            ctx.session_id
        );
        *pending = None;
    }
}

/// Snapshot the calls in flight for this session, then hand the actual
/// publish fan-out to a detached task that owns its own clones of
/// everything it needs. The snapshot is awaited to completion before this
/// returns, so it survives the caller's watcher task being aborted right
/// after (an abort only cancels the watcher's own task, never a task it
/// previously spawned); the detached fan-out then survives that same abort
/// landing mid-publish, since it is no longer running inside the watcher at
/// all. Returns the number of targets addressed. A per-target publish
/// failure is logged and does not stop the rest: an orphaned call still has
/// its own journal-driven cancel path, and a retried interrupt would try
/// again.
pub(super) async fn cancel_in_flight_calls(
    client: &async_nats::Client,
    in_flight: &NatsInFlightCalls,
    session_id: &str,
    cancellation_id: &str,
) -> usize {
    let targets = in_flight.snapshot_for_session(session_id).await;
    let count = targets.len();
    let client = client.clone();
    let session_id = session_id.to_string();
    let cancellation_id = cancellation_id.to_string();
    tokio::spawn(async move {
        for target in &targets {
            if let Err(error) =
                publish_tool_cancel(&client, target, &session_id, &cancellation_id).await
            {
                log::debug!(
                    "tool cancel not published: call_id={} error={error:#}",
                    target.call_id
                );
            }
        }
    });
    count
}
