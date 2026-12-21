//! Remote observation: bounded durable discovery and whole-envelope intake are
//! independent of the single backpressured, event-aware HTTP writer.

mod intake;
mod output;
mod poll;
mod queue;

use crate::{
    ag_ui::{AgUiError, SharedLiveStreamGuard},
    local_observer::LocalObserver,
    session_actor_types::{SessionKey, SubscribeResult},
    sse_output::{self, OutputBudget, OutputStream},
    transcript_snapshot::SnapshotFeatures,
    Config,
};
use anyhow::Result;
use harnx_runtime::{
    nats_event_sink::{LiveEventState, SessionObserver},
    nats_session_metadata::SessionMetadataStore,
};
use std::sync::{Arc, Mutex};

const LEASE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
pub(crate) const LEASE_ABSENT_THRESHOLD: usize = 5;
pub(crate) const WORKER_LOST_MESSAGE: &str =
    "The worker handling this session stopped without answering. Check the worker log for the underlying failure.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RemoteFollowTerminal {
    Finished,
    Error(String),
}

pub(crate) fn remote_terminal_frame(
    terminal: RemoteFollowTerminal,
    thread_id: &str,
    run_id: &str,
) -> bytes::Bytes {
    match terminal {
        RemoteFollowTerminal::Finished => {
            crate::ag_ui_sync::frame_run_boundary_event("RUN_FINISHED", thread_id, run_id).into()
        }
        RemoteFollowTerminal::Error(message) => {
            crate::ag_ui_sync::frame_run_error_event(thread_id, run_id, &message).into()
        }
    }
}

pub(crate) struct EventStreamParams<'a> {
    pub config: &'a Config,
    pub key: &'a SessionKey,
    pub run_id: &'a str,
    pub thread_id: &'a str,
    pub subscription: &'a SubscribeResult,
    pub features: SnapshotFeatures,
    pub eligible: bool,
}

struct Run {
    config: Config,
    key: SessionKey,
    run_id: String,
    thread_id: String,
    features: SnapshotFeatures,
}

/// Terminal is outside the payload FIFO. The arbiter freezes its committed
/// ordinal and physical live fence in one lock before it can wait on output.
#[derive(Clone)]
struct Settlement {
    terminal: RemoteFollowTerminal,
    physical_terminal: Option<u64>,
    committed_ordinal: u64,
    hydration: Option<Arc<harnx_runtime::observer_replay::ReplayPlan>>,
}

#[derive(Default)]
struct Delivery {
    settlement: Option<Settlement>,
    committed_ordinal: u64,
    delivered_sequence: u64,
    discovered_sequence: u64,
}

impl Delivery {
    fn eligible(&self, live: &LiveEventState, after: u64, ordinal: u64) -> bool {
        live.should_render_after(after, self.delivered_sequence)
            && self.settlement.as_ref().is_none_or(|end| {
                ordinal <= end.committed_ordinal
                    && end
                        .physical_terminal
                        .is_none_or(|terminal| after < terminal)
            })
    }
}

pub(crate) async fn resolve_event_stream(
    params: EventStreamParams<'_>,
) -> Result<Option<(OutputStream, SharedLiveStreamGuard)>, AgUiError> {
    if !params.eligible {
        return Ok(None);
    }
    let result = build(params).await;
    result.map_err(|error| AgUiError::Internal(format!("Remote follow failed: {error:#}")))
}

// qual:allow(complexity, error_handling) reason: "Poisoned delivery or credit state is fatal; never continue with a partially changed output fence."
// qual:allow(complexity, max_function_lines=73) reason: "One response owns writer, intake lifetime and already-settled branch; preflight is factored separately."
// qual:allow(iosp) — Response assembly chooses exactly one settlement owner before spawning the writer.
async fn build(
    params: EventStreamParams<'_>,
) -> Result<Option<(OutputStream, SharedLiveStreamGuard)>> {
    let Some(Prepared {
        observer,
        initial,
        watched,
        settled,
        js,
    }) = Box::pin(prepare(&params)).await?
    else {
        return Ok(None);
    };
    let live = observer.live_state().clone();
    let delivery = Arc::new(Mutex::new(Delivery {
        discovered_sequence: initial.replay.cut().upper_sequence(),
        delivered_sequence: 0,
        ..Default::default()
    }));
    let guard = Arc::new(Mutex::new(
        crate::ag_ui_lifecycle::LiveStreamGuard::default(),
    ));
    let run = Arc::new(Run {
        config: params.config.clone(),
        key: params.key.clone(),
        run_id: params.run_id.to_owned(),
        thread_id: params.thread_id.to_owned(),
        features: params.features,
    });
    let (tx, rx) = tokio::sync::mpsc::channel(queue::ENVELOPE_COUNT);
    let credits = queue::Credits::default();
    let already_settled = settled.is_some();
    let arbiter = if let Some((terminal, physical_terminal)) = settled {
        delivery.lock().expect("remote delivery").settlement = Some(Settlement {
            terminal,
            physical_terminal,
            committed_ordinal: 0,
            hydration: Some(initial.replay.clone()),
        });
        drop(tx);
        None
    } else {
        Some(intake::spawn(intake::Intake {
            observer,
            replay: (*initial.replay).clone(),
            initial: initial.clone(),
            run: run.clone(),
            watched,
            js,
            tx,
            credits,
            delivery: delivery.clone(),
            live: live.clone(),
        }))
    };
    let arbiter = intake::AbortOnDrop(arbiter);
    let delivery_guard = guard.clone();
    let stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        // Own task cancellation with the response, including before first poll.
        let _arbiter = arbiter;
        output::Output {
            writer,
            rx,
            initial,
            run,
            delivery,
            live,
            guard: delivery_guard,
            already_settled,
        }
        .write()
        .await
    });
    Ok(Some((stream, guard)))
}

pub(crate) fn terminal_after_lease_poll(
    absent: &mut usize,
    active: bool,
) -> Option<RemoteFollowTerminal> {
    if active {
        *absent = 0;
        None
    } else {
        *absent += 1;
        (*absent >= LEASE_ABSENT_THRESHOLD)
            .then(|| RemoteFollowTerminal::Error(WORKER_LOST_MESSAGE.into()))
    }
}

#[cfg(test)]
pub(crate) mod reference;

#[cfg(test)]
mod fault_proxy;

#[cfg(test)]
mod tests;

struct Prepared {
    observer: SessionObserver,
    initial: Arc<LocalObserver>,
    watched: u64,
    settled: Option<(RemoteFollowTerminal, Option<u64>)>,
    js: harnx_runtime::nats_event_sink::JetstreamContext,
}

/// Whether `read` observes exactly what `cut` holds: the same pinned log,
/// the same bound, and the same retained entries, as a plan advanced to
/// `cut` would require. An unpinned log doesn't stand in for a pinned one,
/// and a legacy stream that lost records under the bound reads again.
fn observes_cut(read: &LocalObserver, cut: &harnx_runtime::nats_session_log::ObserverCut) -> bool {
    let held = read.replay.cut();
    held.identity() == cut.identity()
        && held.upper_sequence() == cut.upper_sequence()
        && held.retained_tail() == cut.retained_tail()
        && read.replay.raw().len() as u64 == cut.retained_entries()
}

// qual:allow(iosp) — Authorization, preflight and prompt pinning must finish before response construction.
async fn prepare(params: &EventStreamParams<'_>) -> Result<Option<Prepared>> {
    if let Some(error) = &params.subscription.observer_error {
        anyhow::bail!("{error}");
    }
    let js = crate::serve_nats_jetstream(params.config, params.key.cluster()).await?;
    let Some(store) =
        crate::session_access::open_session_metadata_readonly(params.config, params.key.cluster())
            .await?
    else {
        return Ok(None);
    };
    let storage_key = params.key.storage_key();
    let Some(metadata) = store.get(&storage_key).await? else {
        return Ok(None);
    };
    // `store.get` already rejects a record whose agent doesn't hash to this storage key.
    let metadata = metadata.metadata;
    let observer =
        SessionObserver::attach_to_record(js.clone(), &storage_key, store, &metadata).await?;
    // The fresh cut catches a prompt admitted since the actor's subscribe. When
    // the log hasn't moved past the subscription's cut, that observer already
    // describes it, so loading the cut again would only repeat its reads.
    let previous = params.subscription.observer.as_ref();
    let reusable = match previous {
        // A worker may have taken or let go of the lease since the
        // subscription's read without appending; only a fresh sample can
        // tell. A projection that failed is prepared again.
        Some(read) if read.source().is_ok() && observes_cut(read, observer.cut()) => {
            let lease = crate::worker_lease_sample(&js, &storage_key, params.key.session()).await?;
            (read.worker_active == lease).then(|| read.clone())
        }
        _ => None,
    };
    let reused = reusable.is_some();
    let initial = match reusable {
        Some(read) => read,
        None => {
            let previous = previous.map(|read| &**read);
            let initial = Arc::new(
                LocalObserver::load_cut(
                    previous,
                    params.config,
                    params.key,
                    observer.cut().clone(),
                )
                .await?,
            );
            crate::ag_ui_local::same_incarnation(previous, &initial)?;
            if let Ok(source) = initial.source() {
                source.preflight().await?;
            }
            initial
        }
    };
    // Subscription selected a pending remote run before this fresh cut. Keep
    // its already-settled branch if completion raced attachment construction.
    let subscribed_pending = params
        .subscription
        .observer
        .as_ref()
        .is_some_and(|read| read.pending_prompt_seq.is_some());
    if !subscribed_pending && initial.pending_prompt_seq.is_none() && !initial.worker_active {
        return Ok(None);
    }
    // A reused observer's source was checked when the subscription read
    // it, not since. Remote follow answers from here, so check it before
    // the response starts.
    if reused {
        initial.source()?.preflight().await?;
    }
    let watched = params
        .subscription
        .observer
        .as_ref()
        .and_then(|read| read.pending_prompt_seq)
        .or(initial.pending_prompt_seq)
        .or_else(|| initial.replay.latest_prompt_sequence())
        .unwrap_or(0);
    let settled = poll::terminal(&initial.replay, watched).await?;
    if settled.is_some() {
        initial.source()?;
    }
    Ok(Some(Prepared {
        observer,
        initial,
        watched,
        settled,
        js,
    }))
}
