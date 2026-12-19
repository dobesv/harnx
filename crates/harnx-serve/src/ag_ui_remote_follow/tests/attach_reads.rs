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
    let params = EventStreamParams {
        config: &fixture.run.config,
        key: &fixture.run.key,
        run_id: &fixture.run.run_id,
        thread_id: &fixture.run.thread_id,
        subscription: &subscription,
        features: fixture.run.features,
        eligible: true,
    };

    let prepared = prepare(&params)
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
