//! Observed prompt admission on a cohort-layout session, over real NATS. The
//! prompt's fence and receipt are entry numbers of the session's own prefix;
//! rows another session writes to the shared stream are not part of it.

use super::*;
use crate::nats_session::cohort_layout_support::{
    cohort_fixture, location_of_session, re_create, Injection, TailGate, Watch,
};

fn texts(entries: &[(u64, SessionLogEntry)]) -> Vec<(u64, String)> {
    entries
        .iter()
        .filter_map(|(seq, entry)| match entry {
            SessionLogEntry::Message { content, .. } => Some((*seq, content.to_text())),
            _ => None,
        })
        .collect()
}

/// A finished turn, so the next admission starts a new one.
async fn seed_idle(log: &NatsSessionLog) {
    log.append_event_async(&message("old", MessageRole::User, "old"))
        .await
        .unwrap();
    log.append_event_async(&terminal(1)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_admission_numbers_the_prompt_by_entry_not_stream_sequence() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-admit-number").await;
    seed_idle(&log).await;
    for index in 0..5 {
        neighbor
            .append_event_async(&message(
                &format!("n{index}"),
                MessageRole::User,
                "next door",
            ))
            .await
            .unwrap();
    }
    let receipt = session
        .admit_observed_input(&input("new"), None)
        .await
        .unwrap();
    assert_eq!(receipt.user_msg_seq(), 3);
    assert_eq!(receipt.initial_cut().upper_sequence(), 3);
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(
        texts(&entries),
        [(1, "old".into()), (3, "new".into())],
        "own entries only, numbered without gaps"
    );
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 5);

    // A neighbor's later append leaves the receipt's cut valid.
    neighbor
        .append_event_async(&message("late", MessageRole::User, "later"))
        .await
        .unwrap();
    receipt.initial_cut().validate().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_admission_lands_once_behind_competing_session_and_neighbor_appends() {
    let (_server, mut session, log, neighbor) = cohort_fixture("cohort-admit-race").await;
    seed_idle(&log).await;
    let location = location_of_session(&session).await;
    // Each time the prompt's append has read the tail and before it
    // publishes, a row lands behind it: the session's own twice, so the
    // fenced publish loses and the admission plans again, then a
    // neighbor's, which shares the stream but not the session's tail.
    let gate = TailGate::watching(
        &mut session,
        location,
        2,
        vec![
            Injection::Append {
                log: log.clone(),
                entry: message("c1", MessageRole::Assistant, "competitor one"),
                advances_tail: true,
            },
            Injection::Append {
                log: log.clone(),
                entry: message("c2", MessageRole::Assistant, "competitor two"),
                advances_tail: true,
            },
            Injection::Append {
                log: neighbor.clone(),
                entry: message("n1", MessageRole::User, "next door"),
                advances_tail: false,
            },
        ],
        // The admission reads the turn before its append loop plans.
        Watch::AppendTail { skip: 1 },
    )
    .await;
    let receipt = session
        .admit_observed_input(&input("new"), None)
        .await
        .unwrap();
    assert_eq!(
        gate.fired(),
        3,
        "three appends: two lost to the session's own rows, one beside a neighbor's"
    );
    assert_eq!(gate.misfired(), 0, "every row landed behind an append");

    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(
        texts(&entries),
        [
            (1, "old".into()),
            (3, "competitor one".into()),
            (4, "competitor two".into()),
            (5, "new".into()),
        ],
        "the prompt lands once, after both competitors, numbered without gaps"
    );
    assert_eq!(receipt.user_msg_seq(), 5);
    assert_eq!(receipt.initial_cut().upper_sequence(), 5);
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_admission_refuses_a_new_incarnation_for_an_explicit_pin() {
    let (_server, session, log, _neighbor) = cohort_fixture("cohort-admit-recreated").await;
    seed_idle(&log).await;
    let expected = crate::nats_session_log::DurableObserver::new(
        NatsSessionLog::new(session.jetstream.clone(), session.storage_key.clone()),
        session.metadata_store.clone(),
        crate::nats_session::cohort_layout_support::session_metadata(&session)
            .await
            .created_at,
    )
    .capture_cut()
    .await
    .unwrap();
    let new = re_create(&session).await;
    log.append_event_async(&message("replacement", MessageRole::User, "another life"))
        .await
        .unwrap();

    let result = session
        .admit_observed_input_pinned(&input("stale"), None, Some(&expected))
        .await;
    let error = result.expect_err("a stale incarnation must not admit");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(
        texts(&entries),
        [(1, "another life".into())],
        "the new incarnation gained nothing"
    );
    assert_eq!(location_of_session(&session).await, new);
}

/// A session deleted before admission reads its record is a lost identity a
/// caller can classify, not a bare message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_to_a_deleted_session_reports_a_lost_identity() {
    use crate::nats_session_log::ObserverIdentityLost;
    let (_server, session, _log, _neighbor) = cohort_fixture("cohort-admit-deleted").await;
    session
        .metadata_store
        .purge_session_prefix(&session.storage_key)
        .await
        .unwrap();
    let result = session.admit_observed_input(&input("late"), None).await;
    let error = result.expect_err("a deleted session must not admit");
    assert!(
        matches!(
            error.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::SessionMissing)
        ),
        "unexpected refusal: {error:#}"
    );
}

/// The first receipt pins the incarnation its prompt was written under. A
/// session created again since has its own prefix, so a follow of the old
/// prompt is refused rather than reading the new incarnation's entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_first_receipt_pins_the_incarnation_and_follow_refuses_a_new_one() {
    let (_server, session, log, _neighbor) = cohort_fixture("cohort-first-pin").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    let pinned = crate::nats_session_log::ObservedLog::from(location_of_session(&session).await);
    assert_eq!(receipt.initial_cut().identity().log, Some(pinned));
    assert_eq!(receipt.user_msg_seq(), 1);
    assert_eq!(receipt.initial_cut().upper_sequence(), 1);
    let new = re_create(&session).await;
    log.append_event_async(&message("new", MessageRole::User, "new incarnation"))
        .await
        .unwrap();

    let validated = receipt.initial_cut().validate().await;
    let error = validated.expect_err("the old cut must not validate");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
    let followed = session
        .follow_observed_prompt(receipt, Arc::new(Sink::default()), None, Default::default())
        .await;
    let error = followed.expect_err("an old prompt must not follow the new incarnation");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(texts(&entries), [(1, "new incarnation".into())]);
    assert_eq!(location_of_session(&session).await, new);
}

/// Reconnecting with a cut from before the session was created again must
/// not hand back a receipt that would read the new incarnation's entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_reconnect_refuses_a_cut_from_an_earlier_incarnation() {
    let (_server, session, log, _neighbor) = cohort_fixture("cohort-reconnect-recreated").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    let cut = crate::observer_replay::ReplayPlan::discover(receipt.initial_cut().clone())
        .await
        .unwrap();
    let new = re_create(&session).await;
    log.append_event_async(&message("new", MessageRole::User, "new incarnation"))
        .await
        .unwrap();

    for sequence in [receipt.user_msg_seq(), 0] {
        let reconnected = session.observe_existing_prompt_pinned(&cut, sequence).await;
        let error = reconnected.expect_err("a stale cut must not reconnect");
        assert!(
            format!("{error:#}").contains("incarnation changed"),
            "unexpected refusal: {error:#}"
        );
    }
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(texts(&entries), [(1, "new incarnation".into())]);
    assert_eq!(location_of_session(&session).await, new);
}
