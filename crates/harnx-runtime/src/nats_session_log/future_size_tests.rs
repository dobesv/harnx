//! A caller holds a session-log operation as a pointer and the operation's
//! arguments, not as the operation's whole state. In an unoptimized build
//! every caller's stack frame grows with the futures it awaits, and the
//! server's deepest call chains have little of a worker's stack to spare.

use super::*;
use std::future::Future;

/// More than any operation's arguments, and far less than the state of a
/// read or an append, which is several kilobytes.
const LIMIT: usize = 512;

fn size<F: Future>(
    _start: impl FnOnce(&'static NatsSessionLog, &'static SessionLogEntry) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

/// [`size`] for an operation that takes a client rather than an entry.
fn size_with_client<F: Future>(
    _start: impl FnOnce(&'static NatsSessionLog, &'static async_nats::Client) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

#[test]
fn a_caller_holds_an_operation_by_pointer() {
    let operations = [
        ("load_events", size(|log, _| log.load_events_async())),
        (
            "load_events_after",
            size(|log, _| log.load_events_after_async(0)),
        ),
        (
            "load_events_at_least",
            size(|log, _| log.load_events_at_least_async(0)),
        ),
        ("replay_from", size(|log, _| log.replay_from_async(0))),
        ("last_entry", size(|log, _| log.last_entry_async())),
        (
            "load_events_latest",
            size(|log, _| log.load_events_latest_async()),
        ),
        (
            "load_events_latest_required",
            size(|log, _| log.load_events_latest_required_async()),
        ),
        (
            "load_window",
            size(|log, _| log.load_window_async(None, None)),
        ),
        ("load_entry", size(|log, _| log.load_entry_async(1))),
        ("tail_number", size(|log, _| log.tail_number_async())),
        (
            "tail_number_of",
            size(|log, _| log.tail_number_of(&FollowedLog::Legacy)),
        ),
        ("ensure_log", size(|log, _| log.ensure_log_async())),
        ("own_stream_exists", size(|log, _| log.own_stream_exists())),
        (
            "own_stream_holds_entries",
            size(|log, _| log.own_stream_holds_entries()),
        ),
        (
            "follow_after",
            size_with_client(|log, client| log.follow_after(client, 0, None)),
        ),
        (
            "append_event",
            size(|log, entry| log.append_event_async(entry)),
        ),
        (
            "append_event_with_message_id",
            size(|log, entry| log.append_event_with_message_id_async(entry, String::new())),
        ),
        (
            "append_event_with_expected_last_sequence",
            size(|log, entry| log.append_event_with_expected_last_sequence_async(entry, 0)),
        ),
        (
            "append_event_with_expected_last_sequence_and_message_id",
            size(|log, entry| {
                log.append_event_with_expected_last_sequence_and_message_id_async(
                    entry,
                    0,
                    String::new(),
                )
            }),
        ),
        (
            "append_fenced",
            size(|log, entry| log.append_fenced(entry, 0, "id")),
        ),
    ];
    for (operation, bytes) in operations {
        assert!(bytes <= LIMIT, "{operation}'s future is {bytes} bytes");
    }
}
