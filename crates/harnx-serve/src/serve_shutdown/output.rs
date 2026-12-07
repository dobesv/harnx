//! Shutdown owns event boundaries, never transport chunk boundaries.

use super::{frame_run_error_event, frame_terminal_after_lifecycle_closes, ServeShutdown};
use crate::{
    ag_ui::SharedLiveStreamGuard,
    sse_output::{ByteStream, OutputStream},
};
use bytes::Bytes;
use futures_util::StreamExt;
use std::io;

struct State {
    stream: OutputStream,
    guard: SharedLiveStreamGuard,
    shutdown: ServeShutdown,
    thread_id: String,
    run_id: String,
    unit_open: bool,
    done: bool,
    reconnect_at: Option<tokio::time::Instant>,
}

/// Finish a started snapshot and its negotiated reasoning companion within the
/// drain deadline. If that isn't possible, fail the HTTP body without appending
/// JSON to a partial SSE event. A completed real terminal always owns the stream.
pub(crate) fn close_output_on_shutdown(
    stream: OutputStream,
    guard: SharedLiveStreamGuard,
    shutdown: ServeShutdown,
    thread_id: &str,
    run_id: &str,
) -> ByteStream {
    let state = State {
        stream,
        guard,
        shutdown,
        thread_id: thread_id.into(),
        run_id: run_id.into(),
        unit_open: false,
        done: false,
        reconnect_at: None,
    };
    Box::pin(futures_util::stream::unfold(
        state,
        |mut state| async move {
            if state.done {
                return None;
            }
            loop {
                if let Some(reconnect_at) = state.reconnect_at {
                    if !state.unit_open {
                        tokio::time::sleep_until(reconnect_at).await;
                        let terminal = Bytes::from(frame_run_error_event(
                            &state.thread_id,
                            &state.run_id,
                            "Server is shutting down; reconnect to continue the run.",
                        ));
                        let frame = frame_terminal_after_lifecycle_closes(
                            &mut state.guard.lock().expect("live stream guard"),
                            terminal,
                        );
                        state.done = true;
                        return Some((Ok(frame), state));
                    }
                    let deadline = state
                        .shutdown
                        .deadline
                        .get()
                        .copied()
                        .unwrap_or_else(std::time::Instant::now);
                    // Tokio timers have tick granularity; an already-expired
                    // deadline must also beat a continuously ready byte stream.
                    if std::time::Instant::now() >= deadline {
                        return abort_unfinished(state);
                    }
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep_until(deadline.into()) => {
                            return abort_unfinished(state);
                        }
                        chunk = state.stream.next() => return accept(chunk, state),
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = state.shutdown.cancelled() => {
                            state.reconnect_at = Some(tokio::time::Instant::now() + state.shutdown.sample_stream_delay());
                        }
                        chunk = state.stream.next() => return accept(chunk, state),
                    }
                }
            }
        },
    ))
}

fn abort_unfinished(mut state: State) -> Option<(io::Result<Bytes>, State)> {
    state.done = true;
    state.stream = Box::pin(futures_util::stream::empty());
    Some((
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Shutdown interrupted an unfinished SSE output unit",
        )),
        state,
    ))
}

// qual:allow(complexity, max_cyclomatic=11) reason: "Delivery owner arbitrates admission, event/unit boundaries and terminal completion before forwarding bytes."
fn accept(
    chunk: Option<io::Result<crate::sse_output::OutputChunk>>,
    mut state: State,
) -> Option<(io::Result<Bytes>, State)> {
    match chunk {
        Some(Ok(mut chunk)) => {
            if let Some(admission) = chunk.admission.take() {
                let allow = (admission.allow)();
                let _ = admission.result.send(allow);
                if !allow {
                    return Some((Ok(Bytes::new()), state));
                }
            }
            if let Some(delivered) = chunk.delivered.take() {
                delivered();
            }
            if let Some(accepted) = chunk.accepted.take() {
                let _ = accepted.send(());
            }
            // A delivery barrier acknowledges prior output without opening a
            // new semantic unit. Empty end-unit chunks still close hydration.
            if !chunk.bytes.is_empty() || chunk.end {
                state.unit_open = !chunk.unit_end;
            }
            state.done = chunk.end && chunk.terminal;
            if state.done {
                state.stream = Box::pin(futures_util::stream::empty());
            }
            Some((Ok(chunk.bytes), state))
        }
        Some(Err(error)) => {
            state.done = true;
            state.stream = Box::pin(futures_util::stream::empty());
            Some((Err(error), state))
        }
        None if state.unit_open => {
            state.done = true;
            Some((
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "SSE producer ended inside an output unit",
                )),
                state,
            ))
        }
        None => None,
    }
}

#[cfg(test)]
mod tests;
