//! What a promptless remote attach reads when the actor's subscription
//! already holds an observer of the session.

use super::*;
use futures_util::StreamExt;

fn reply(text: &str) -> SessionLogEntry {
    serde_json::from_value(json!({"type":"message","role":"assistant","content":text})).unwrap()
}

/// The entry numbers of the log reads by number that `operation` makes,
/// besides the tail lookup a cut's capture makes.
async fn entries_read_by_number<T>(
    fixture: &Fixture,
    operation: impl std::future::Future<Output = T>,
) -> (T, Vec<u64>) {
    let location =
        crate::test_support::recorded_log_location(&fixture.js, &fixture.run.key.storage_key())
            .await
            .unwrap()
            .expect("a cohort session");
    let client = fixture.js.client();
    let subject = format!("$JS.API.STREAM.MSG.GET.{}", location.stream);
    let mut gets = client.subscribe(subject.clone()).await.unwrap();
    client.flush().await.unwrap();
    let output = operation.await;
    // The same connection orders this marker after every request above.
    client.publish(subject, "finished".into()).await.unwrap();
    client.flush().await.unwrap();
    let mut numbers = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), gets.next())
            .await
            .unwrap()
            .unwrap();
        if message.payload.as_ref() == b"finished" {
            break;
        }
        let request: Value = serde_json::from_slice(&message.payload).unwrap();
        let wanted = request["last_by_subj"].as_str().unwrap_or_default();
        numbers.extend(
            wanted
                .rsplit('.')
                .next()
                .and_then(|last| last.parse::<u64>().ok()),
        );
    }
    (output, numbers)
}

/// An idle session whose subscription was read before the last turn was
/// appended: the attach reads only that turn, not the log from the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_attach_reads_only_entries_after_the_subscriptions_cut() {
    let fixture = Fixture::new().await;
    fixture.append(reply("first answer")).await;
    fixture.append(end(1)).await;
    let subscription = subscription(&fixture).await;
    let prompt = fixture.append(message("user", "B", "second prompt")).await;
    fixture.append(reply("second answer")).await;
    fixture.append(end(prompt)).await;

    let (resolved, numbers) =
        entries_read_by_number(&fixture, resolve(&fixture, &subscription)).await;

    assert!(
        resolved.unwrap().is_none(),
        "an idle session is not followed"
    );
    assert!(
        numbers.iter().all(|number| *number >= prompt),
        "read entries before the subscription's cut: {numbers:?}"
    );
}

/// The plan an attach builds on the subscription's observer is the one a
/// fresh read of the same cut makes, generated message IDs included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_attach_plan_matches_a_fresh_read_of_its_cut() {
    let fixture = Fixture::new().await;
    let subscription = subscription(&fixture).await;
    fixture.append(reply("partial answer")).await;

    let prepared = prepare_for(&fixture, &subscription)
        .await
        .unwrap()
        .expect("a pending prompt is followed");

    let attached = &prepared.initial.replay;
    let fresh = LocalObserver::load_cut(
        None,
        &fixture.run.config,
        &fixture.run.key,
        attached.cut().clone(),
    )
    .await
    .unwrap();
    assert_eq!(attached.raw().len(), 2);
    assert_eq!(attached.raw(), fresh.replay.raw());
    assert_eq!(attached.effective(), fresh.replay.effective());
}

/// How many requests `operation` makes on `subject`, counted on the
/// fixture's own connection.
async fn requests_on<T>(
    fixture: &Fixture,
    subject: &str,
    operation: impl std::future::Future<Output = T>,
) -> (T, usize) {
    let client = fixture.js.client();
    let mut requests = client.subscribe(subject.to_string()).await.unwrap();
    client.flush().await.unwrap();
    let output = operation.await;
    // The same connection orders this marker after every request above.
    client
        .publish(subject.to_string(), "finished".into())
        .await
        .unwrap();
    client.flush().await.unwrap();
    let mut count = 0;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), requests.next())
            .await
            .unwrap()
            .unwrap();
        if message.payload.as_ref() == b"finished" {
            break;
        }
        count += 1;
    }
    (output, count)
}

/// With the subscription read at the current tail and nothing pending, the
/// attach keeps only its fresh cut: it doesn't load the observer again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_remote_attach_does_not_load_the_observer_again() {
    let fixture = Fixture::new().await;
    fixture.append(reply("answer")).await;
    fixture.append(end(1)).await;
    let subscription = subscription(&fixture).await;

    let (resolved, gets) = requests_on(
        &fixture,
        "$JS.API.STREAM.MSG.GET.KV_harnx_sessions",
        resolve(&fixture, &subscription),
    )
    .await;

    assert!(
        resolved.unwrap().is_none(),
        "an idle session is not followed"
    );
    // The authorization read, plus the two record reads that bracket the
    // fresh cut's capture. Loading the observer again reads it many more times.
    assert!(gets <= 3, "{gets} session metadata reads");
}

/// A worker that took the lease after the subscription was read, without
/// appending yet, makes the subscription's idle observer stale: the attach
/// loads the cut again instead of reusing it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_taken_after_the_subscription_forces_a_fresh_load() {
    use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
    let fixture = Fixture::new().await;
    fixture.append(reply("answer")).await;
    fixture.append(end(1)).await;
    let subscription = subscription(&fixture).await;
    assert!(!subscription.observer.as_ref().unwrap().worker_active);
    let worker = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: fixture.js.clone(),
        session_id: &fixture.run.key.storage_key(),
        worker_id: "attach-reads-lease".into(),
        generation: 1,
        config: NatsLeaseConfig {
            replicas: 1,
            ..Default::default()
        },
        session_metadata: None,
    })
    .await
    .unwrap()
    .expect("worker lease");

    let (prepared, gets) = requests_on(
        &fixture,
        "$JS.API.STREAM.MSG.GET.KV_harnx_sessions",
        prepare_for(&fixture, &subscription),
    )
    .await;

    prepared.unwrap();
    // Reuse makes at most 3 record reads; loading the cut again makes more.
    assert!(gets > 3, "{gets} session metadata reads: observer reused");
    worker.release().await.unwrap();
}

/// A worker that let go of the lease after the subscription was read
/// leaves the subscription's observer claiming a worker that is gone: the
/// attach loads the cut again and, with nothing pending, declines to follow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_released_after_the_subscription_forces_a_fresh_load() {
    use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
    let fixture = Fixture::new().await;
    fixture.append(reply("answer")).await;
    fixture.append(end(1)).await;
    let worker = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: fixture.js.clone(),
        session_id: &fixture.run.key.storage_key(),
        worker_id: "attach-reads-release".into(),
        generation: 1,
        config: NatsLeaseConfig {
            replicas: 1,
            ..Default::default()
        },
        session_metadata: None,
    })
    .await
    .unwrap()
    .expect("worker lease");
    let subscription = subscription(&fixture).await;
    assert!(subscription.observer.as_ref().unwrap().worker_active);
    worker.release().await.unwrap();

    let prepared = prepare_for(&fixture, &subscription).await.unwrap();

    assert!(
        prepared.is_none(),
        "an idle session whose worker let go is not followed"
    );
}

/// A prompt admitted after the subscription was read moves the log, so the
/// attach reads it and follows its run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_after_the_subscription_is_still_followed() {
    let fixture = Fixture::new().await;
    fixture.append(reply("answer")).await;
    fixture.append(end(1)).await;
    let subscription = subscription(&fixture).await;
    let prompt = fixture.append(message("user", "B", "new prompt")).await;

    let prepared = prepare_for(&fixture, &subscription)
        .await
        .unwrap()
        .expect("a pending prompt is followed");

    assert_eq!(prepared.watched, prompt);
}

/// With the log unmoved since the subscription, a pending prompt is still
/// followed from the reused observer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reuse_still_follows_a_pending_prompt() {
    let fixture = Fixture::new().await;
    fixture.append(reply("partial answer")).await;
    let subscription = subscription(&fixture).await;

    let prepared = prepare_for(&fixture, &subscription)
        .await
        .unwrap()
        .expect("a pending prompt is followed");

    assert_eq!(prepared.watched, 1);
}

async fn prepare_for(
    fixture: &Fixture,
    subscription: &SubscribeResult,
) -> Result<Option<Prepared>> {
    prepare(&EventStreamParams {
        config: &fixture.run.config,
        key: &fixture.run.key,
        run_id: &fixture.run.run_id,
        thread_id: &fixture.run.thread_id,
        subscription,
        features: fixture.run.features,
        eligible: true,
    })
    .await
}
