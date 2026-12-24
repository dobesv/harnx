//! `submit_surface_action` against an observer-backed session, end to end over
//! real NATS: the idle fallback, recorded-outcome retries, worker replies that
//! carry `turn_text`, and the `ToolResults { has_surfaces: true }` lookup.

use super::observed_tests::{observer_fixture, user_texts};
use super::*;
use harnx_core::interaction::InteractionResponse;
use harnx_core::session::ToolOutput;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Idle-fallback budget for these tests. Nextest gives each test its own
/// process, so the process-wide variable cannot leak into another test.
pub(super) fn shorten_recovery_budget() {
    harnx_core::require_nextest();
    unsafe { std::env::set_var("HARNX_SURFACE_ACTION_RECOVERY_TIMEOUT_MS", "300") };
}

fn surface_payload(id: &str, visibility: &str) -> Value {
    json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": id,
            "components": [
                { "id": "go", "component": "Button", "text": "Go",
                  "action": { "event": { "name": "deploy", "context": { "env": "" } } },
                  "metadata": { "extensions": { "harnx": { "visibility": visibility } } } }
            ]
        }
    })
}

fn tool_results(surfaces: Vec<Value>) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        results: vec![ToolOutput {
            id: Some("call-1".into()),
            name: "deployer".into(),
            output: json!({}),
            markdown: None,
            content: Vec::new(),
            user_surfaces: surfaces,
            switch_agent: None,
            coalesce_key: None,
        }],
        handoff_selection: None,
        timestamp: None,
    }
}

/// Publish `surface_id` and return its `publish_seq`.
pub(super) async fn publish(log: &NatsSessionLog, surface_id: &str, visibility: &str) -> u64 {
    log.append_event_async(&tool_results(vec![surface_payload(surface_id, visibility)]))
        .await
        .unwrap()
}

pub(super) fn submission(
    surface_id: &str,
    publish_seq: u64,
    data: serde_json::Map<String, Value>,
) -> SurfaceActionSubmission {
    SurfaceActionSubmission {
        surface_id: surface_id.into(),
        publish_seq,
        response: InteractionResponse {
            action: "deploy".into(),
            data,
            note: None,
        },
        user_message: Some("ship it".into()),
    }
}

pub(super) fn plain(surface_id: &str, publish_seq: u64) -> SurfaceActionSubmission {
    submission(surface_id, publish_seq, serde_json::Map::new())
}

pub(super) fn with_env(env: &str) -> serde_json::Map<String, Value> {
    let mut data = serde_json::Map::new();
    data.insert("env".into(), json!(env));
    data
}

pub(super) fn action_rows(entries: &[(u64, SessionLogEntry)]) -> Vec<&SessionLogEntry> {
    entries
        .iter()
        .map(|(_, entry)| entry)
        .filter(|entry| matches!(entry, SessionLogEntry::SurfaceAction { .. }))
        .collect()
}

/// Answers every control command with `replies`, in order, and counts the
/// commands it saw. The subscription exists before this returns.
///
/// Don't combine it with [`shorten_recovery_budget`]: a short stall is then
/// enough for the client to give up on the worker and apply the action through
/// the idle fallback.
pub(super) async fn fake_worker(
    session: &NatsSession,
    replies: Vec<SurfaceActionReply>,
) -> (tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
    let mut commands = session
        .client
        .subscribe(control_subject(&session.storage_key))
        .await
        .unwrap();
    session.client.flush().await.unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    let client = session.client.clone();
    let task = tokio::spawn(async move {
        while let Some(message) = commands.next().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let Some(reply_to) = message.reply else {
                continue;
            };
            for reply in &replies {
                let payload = serde_json::to_vec(reply).unwrap();
                client.publish(reply_to.clone(), payload.into()).await.ok();
            }
            client.flush().await.ok();
        }
    });
    (task, seen)
}

/// Submit an action that a [`fake_worker`] acknowledges and applies, and check
/// that the client did not resend it for no reason. The client sends one more
/// command for each ack window that passes without an acknowledgement, so only a
/// stalled worker may see more than one.
pub(super) async fn submit_acknowledged(
    session: &NatsSession,
    submission: &SurfaceActionSubmission,
    seen: &AtomicUsize,
) {
    let started = tokio::time::Instant::now();
    let outcome = session.submit_surface_action(submission).await.unwrap();
    let windows = started.elapsed().as_millis() / CONTROL_ACK_ATTEMPT_TIMEOUT.as_millis();
    assert_eq!(outcome, SurfaceActionOutcome::Applied);
    let seen = seen.load(Ordering::SeqCst);
    assert!(seen >= 1, "the worker answered, not the idle fallback");
    assert!(
        seen as u128 <= 1 + windows,
        "acknowledged: no resend, but the worker saw {seen} commands in {windows} ack windows"
    );
}

pub(super) fn reply(outcome: SurfaceActionOutcome, turn_text: Option<&str>) -> SurfaceActionReply {
    SurfaceActionReply {
        outcome,
        turn_text: turn_text.map(str::to_string),
    }
}

// ---- submit_surface_action_idle ----

/// Submit one `visibility` action with no worker listening: the idle
/// fallback applies it. Returns the publication's seq and the final log.
async fn apply_idle(name: &str, visibility: &str) -> (u64, Vec<(u64, SessionLogEntry)>) {
    shorten_recovery_budget();
    let (_server, session, log) = observer_fixture(name).await;
    let seq = publish(&log, "s-1", visibility).await;
    let outcome = session
        .submit_surface_action(&plain("s-1", seq))
        .await
        .unwrap();
    assert_eq!(outcome, SurfaceActionOutcome::Applied);
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(action_rows(&entries).len(), 1, "one durable action record");
    (seq, entries)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_idle_turn_action_records_once_and_enqueues_the_turn_text() {
    let (seq, entries) = apply_idle("idle-turn", "turn").await;
    match action_rows(&entries)[0] {
        SessionLogEntry::SurfaceAction {
            surface_id,
            publish_seq,
            action,
            visibility,
            note_text,
            ..
        } => {
            assert_eq!(surface_id, "s-1");
            assert_eq!(*publish_seq, seq);
            assert_eq!(action, "deploy");
            assert_eq!(visibility, "turn");
            assert_eq!(note_text.as_deref(), Some("ship it"));
        }
        other => panic!("expected a surface action row, got {other:?}"),
    }
    assert_eq!(user_texts(&entries), ["ship it"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_idle_note_action_records_without_a_user_turn() {
    let (_seq, entries) = apply_idle("idle-note", "note").await;
    assert!(matches!(
        action_rows(&entries)[0],
        SessionLogEntry::SurfaceAction { visibility, note_text, .. }
            if visibility == "note" && note_text.as_deref() == Some("ship it")
    ));
    assert!(user_texts(&entries).is_empty(), "note never starts a turn");
}

// ---- recorded_outcome ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_retry_reuses_the_recorded_outcome_without_rerecording() {
    shorten_recovery_budget();
    let (_server, session, log) = observer_fixture("retry-reuse").await;
    let seq = publish(&log, "s-1", "turn").await;
    let first = submission("s-1", seq, with_env("prod"));
    assert_eq!(
        session.submit_surface_action(&first).await.unwrap(),
        SurfaceActionOutcome::Applied
    );
    let before = log.load_events_latest_async().await.unwrap();

    // Same action and data: classified from the raw action row.
    assert_eq!(
        session.submit_surface_action(&first).await.unwrap(),
        SurfaceActionOutcome::AlreadyApplied
    );
    // Same action, different data: first-wins identity differs.
    assert_eq!(
        session
            .submit_surface_action(&submission("s-1", seq, with_env("dev")))
            .await
            .unwrap(),
        SurfaceActionOutcome::Conflicting
    );

    let after = log.load_events_latest_async().await.unwrap();
    assert_eq!(after.len(), before.len(), "retries append nothing");
    assert_eq!(action_rows(&after).len(), 1);
    assert_eq!(user_texts(&after), ["ship it"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_retry_recovers_a_turn_whose_reply_was_lost() {
    shorten_recovery_budget();
    let (_server, session, log) = observer_fixture("retry-recover").await;
    let seq = publish(&log, "s-1", "turn").await;
    let accepted = submission("s-1", seq, with_env("prod"));
    // The worker appended the record and died before the turn text landed.
    let declaration = harnx_core::interaction::non_modal::SurfaceActionDeclaration {
        visibility: SurfaceVisibility::Turn,
        tool: None,
    };
    log.append_event_async(&surfaces::surface_action_entry(
        &accepted,
        &declaration,
        Some("ship it"),
        1,
    ))
    .await
    .unwrap();

    // A conflicting retry recovers nothing.
    assert_eq!(
        session
            .submit_surface_action(&submission("s-1", seq, with_env("dev")))
            .await
            .unwrap(),
        SurfaceActionOutcome::Conflicting
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert!(user_texts(&entries).is_empty());

    // The matching retry delivers the turn once, however often it repeats.
    for _ in 0..2 {
        assert_eq!(
            session.submit_surface_action(&accepted).await.unwrap(),
            SurfaceActionOutcome::AlreadyApplied
        );
    }
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["ship it"]);
    assert_eq!(action_rows(&entries).len(), 1);
}

// ---- finish_surface_action ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_worker_reply_with_turn_text_enqueues_it_once() {
    let (_server, session, log) = observer_fixture("finish-turn-text").await;
    let seq = publish(&log, "s-1", "turn").await;
    let (worker, seen) = fake_worker(
        &session,
        vec![
            reply(SurfaceActionOutcome::Pending, None),
            reply(SurfaceActionOutcome::Applied, Some("go ahead")),
        ],
    )
    .await;

    submit_acknowledged(&session, &plain("s-1", seq), &seen).await;
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["go ahead"]);

    // A retry answered `already_applied` with the same text finds the row.
    // The first worker must stop answering or its reply races the second's.
    worker.abort();
    let _ = worker.await;
    let (worker2, _) = fake_worker(
        &session,
        vec![reply(
            SurfaceActionOutcome::AlreadyApplied,
            Some("go ahead"),
        )],
    )
    .await;
    let outcome = session
        .submit_surface_action(&plain("s-1", seq))
        .await
        .unwrap();
    assert_eq!(outcome, SurfaceActionOutcome::AlreadyApplied);
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["go ahead"], "turn started once");
    worker2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_worker_reply_delivers_no_turn_for_rejections_or_empty_text() {
    let (_server, session, log) = observer_fixture("finish-no-turn").await;
    let seq = publish(&log, "s-1", "turn").await;
    for (outcome, turn_text) in [
        (SurfaceActionOutcome::UnknownSurface, Some("must not run")),
        (SurfaceActionOutcome::Conflicting, Some("must not run")),
        (SurfaceActionOutcome::Applied, None),
        (SurfaceActionOutcome::Applied, Some("   ")),
    ] {
        let (worker, _) = fake_worker(&session, vec![reply(outcome.clone(), turn_text)]).await;
        let got = session
            .submit_surface_action(&plain("s-1", seq))
            .await
            .unwrap();
        assert_eq!(got, outcome);
        // Until it has stopped, its reply can race the next worker's.
        worker.abort();
        let _ = worker.await;
    }
    let entries = log.load_events_latest_async().await.unwrap();
    assert!(user_texts(&entries).is_empty());
    assert!(action_rows(&entries).is_empty());
}

// ---- observer ToolResults { has_surfaces: true } lookup ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_lookup_selects_the_surface_by_publish_seq_and_id() {
    shorten_recovery_budget();
    let (_server, session, log) = observer_fixture("surface-lookup").await;
    let no_surfaces = log
        .append_event_async(&tool_results(Vec::new()))
        .await
        .unwrap();
    let other = publish(&log, "s-other", "turn").await;
    let wanted = publish(&log, "s-1", "turn").await;
    let tail = log.load_events_latest_async().await.unwrap().len();

    // A `ToolResults` without surfaces, a publication with another id, and
    // an id at the wrong sequence all read as unknown and record nothing.
    for (surface_id, publish_seq) in [
        ("s-1", no_surfaces),
        ("s-1", other),
        ("s-other", wanted),
        ("s-1", wanted + 100),
    ] {
        let outcome = session
            .submit_surface_action(&plain(surface_id, publish_seq))
            .await
            .unwrap();
        assert_eq!(
            outcome,
            SurfaceActionOutcome::UnknownSurface,
            "{surface_id}@{publish_seq}"
        );
    }
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), tail);

    // The matching row is found among the decoys and is accepted.
    assert_eq!(
        session
            .submit_surface_action(&plain("s-1", wanted))
            .await
            .unwrap(),
        SurfaceActionOutcome::Applied
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert!(matches!(
        action_rows(&entries)[0],
        SessionLogEntry::SurfaceAction { surface_id, publish_seq, .. }
            if surface_id == "s-1" && *publish_seq == wanted
    ));
}
