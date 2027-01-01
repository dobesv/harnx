// SPDX-License-Identifier: MIT OR Apache-2.0

//! What happens to a submission's notification when a session can't be reached. The clock is
//! paused, so the pauses between tries take no time.

use super::{
    admission::{submission_admission_id, target_fields},
    notify::TRIES_AT_ONCE,
    ordering_tests::{commit, row},
    outbox::Outbox,
    spawn, Delivery, News,
};
use crate::{
    error::{Error, Result},
    model::ReviewTarget,
    reviews::{
        ledger::tests::{ledger, submission},
        model::ReviewVersion,
        registrations::{Registration, Route},
    },
};
use async_trait::async_trait;
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{sleep, Instant};

const A: &str = "session-a";
const B: &str = "session-b";

#[derive(Clone, Copy)]
enum Answer {
    Delivered,
    Fails,
    NotWoken,
    Missing,
    Recreated,
    Hangs,
    /// Its link can't be read, so it isn't sent anything.
    Unread,
}
use Answer::*;

/// Each session answers its tries as listed, and then takes the prompt.
#[derive(Default)]
struct Sessions {
    answers: Mutex<HashMap<&'static str, Vec<Answer>>>,
    /// Sessions that aren't to be told.
    others: Vec<Registration>,
    /// How many times listing the sessions fails.
    unlisted: Mutex<usize>,
    tries: Mutex<Vec<(String, String)>>,
    log: Mutex<Vec<String>>,
}

impl Sessions {
    fn new(answers: &[(&'static str, &[Answer])]) -> Arc<Self> {
        let answers = answers
            .iter()
            .map(|(key, answers)| (*key, answers.to_vec()));
        Arc::new(Self {
            answers: Mutex::new(answers.collect()),
            ..Self::default()
        })
    }

    /// The admission ids tried on a session, in order.
    fn tries(&self, key: &str) -> Vec<String> {
        let tries = self.tries.lock().unwrap();
        let of_session = tries.iter().filter(|(tried, _)| tried == key);
        of_session.map(|(_, id)| id.clone()).collect()
    }
}

fn delivery(sessions: &Arc<Sessions>) -> Arc<Delivery> {
    let base = "http://localhost/".parse().unwrap();
    Arc::new(Delivery::with_outbox(
        Box::new(Arc::clone(sessions)),
        base,
        None,
    ))
}

fn logged(sessions: &Sessions, kind: &str) -> Vec<String> {
    let log = sessions.log.lock().unwrap();
    let lines = log.iter().filter(|line| line.starts_with(kind));
    lines.cloned().collect()
}

#[async_trait]
impl Outbox for Arc<Sessions> {
    async fn linked(&self, _: &ReviewTarget) -> Result<Vec<Registration>> {
        unreachable!("it leaves out links it can't read")
    }

    async fn linked_keys(&self, _: &ReviewTarget) -> Result<Vec<String>> {
        let mut unlisted = self.unlisted.lock().unwrap();
        if *unlisted > 0 {
            *unlisted -= 1;
            return Err(Error::internal());
        }
        let answers = self.answers.lock().unwrap();
        let told = answers.keys().map(|key| key.to_string());
        let others = self.others.iter().map(|other| other.storage_key.clone());
        Ok(told.chain(others).collect())
    }

    async fn link(&self, _: &ReviewTarget, storage_key: &str) -> Result<Option<Registration>> {
        let mut others = self.others.iter();
        if let Some(other) = others.find(|other| other.storage_key == storage_key) {
            return Ok(Some(other.clone()));
        }
        let mut answers = self.answers.lock().unwrap();
        let answers = answers.get_mut(storage_key).unwrap();
        if matches!(answers.first(), Some(Unread)) {
            answers.remove(0);
            return Err(Error::internal());
        }
        Ok(Some(row(storage_key, Route::Cluster)))
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        _: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        let key = target.storage_key.as_str();
        let tried = (key.to_owned(), admission_id.to_owned());
        self.tries.lock().unwrap().push(tried);
        let answer = {
            let mut answers = self.answers.lock().unwrap();
            let answers = answers.get_mut(key).unwrap();
            if answers.is_empty() {
                Delivered
            } else {
                answers.remove(0)
            }
        };
        let activation_error = match answer {
            Delivered => None,
            NotWoken => Some(anyhow::anyhow!("no such subject")),
            Fails => anyhow::bail!("broker is away"),
            Missing => return Ok(DeliveryOutcome::Missing),
            Recreated => return Ok(DeliveryOutcome::Recreated),
            Hangs => std::future::pending().await,
            Unread => unreachable!(),
        };
        Ok(DeliveryOutcome::Enqueued {
            seq: 1,
            activation_error,
        })
    }

    fn report(&self, line: &str) {
        self.log.lock().unwrap().push(line.to_owned());
    }
}

fn version() -> ReviewVersion {
    let mut version = commit(1);
    let made = [submission(7, 5, "comment"), submission(8, 5, "comment")];
    version.review.reviewers = None;
    version.review.ledger = Some(ledger(made.to_vec().into(), serde_json::json!([])));
    version
}

async fn deliver(sessions: &Arc<Sessions>) -> Duration {
    let started = Instant::now();
    let delivery = delivery(sessions);
    delivery.deliver(version(), News::Submission(7)).await;
    started.elapsed()
}

#[tokio::test(start_paused = true)]
async fn a_failed_send_is_tried_again_for_that_session_only() {
    let sessions = Sessions::new(&[(A, &[Fails, Hangs, NotWoken]), (B, &[])]);
    deliver(&sessions).await;
    let tries = sessions.tries(A);
    assert_eq!(tries.len(), 4);
    assert!(tries.iter().all(|id| *id == tries[0]), "{tries:?}");
    assert_eq!(sessions.tries(B).len(), 1);
    assert_eq!(logged(&sessions, "delayed").len(), 3);
    assert!(logged(&sessions, "failed").is_empty());
}

#[tokio::test(start_paused = true)]
async fn it_gives_up_and_logs_the_submission() {
    // However quickly it's refused, it isn't given up at once.
    let pauses = 197;
    for (answer, tries, seconds) in [
        (Fails, 5, pauses),
        (NotWoken, 5, pauses),
        (Hangs, 5, pauses + 5 * 120),
        (Unread, 0, pauses),
    ] {
        let sessions = Sessions::new(&[(A, &[answer; 9]), (B, &[])]);
        let took = deliver(&sessions).await;
        assert_eq!(sessions.tries(A).len(), tries);
        assert_eq!(took.as_secs(), seconds);
        let failed = logged(&sessions, "failed");
        assert_eq!(failed.len(), 1, "{failed:?}");
        for fact in ["submission 7 to repo 42 @", A] {
            assert!(failed[0].contains(fact), "{failed:?}");
        }
        assert_eq!(logged(&sessions, "delayed").len(), 4);
        assert_eq!(sessions.tries(B).len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_link_that_could_not_be_read_is_tried_again() {
    let sessions = Sessions::new(&[(A, &[Unread, Unread]), (B, &[])]);
    let took = deliver(&sessions).await;
    assert_eq!(sessions.tries(A).len(), 1);
    assert_eq!(took.as_secs(), 2 + 15);
    assert_eq!(logged(&sessions, "delayed").len(), 2);
    assert!(logged(&sessions, "failed").is_empty());
}

/// The last try says nothing about the prompt, but an earlier one put it there.
#[tokio::test(start_paused = true)]
async fn giving_up_still_says_that_the_prompt_is_stored() {
    for (answers, stored) in [
        ([Fails, NotWoken, Fails, Fails, Hangs], true),
        ([Fails, Fails, Fails, Fails, Hangs], false),
    ] {
        let sessions = Sessions::new(&[(A, &answers)]);
        deliver(&sessions).await;
        let failed = logged(&sessions, "failed");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].contains("in its log"), stored, "{failed:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn links_of_an_earlier_generation_and_of_waiting_sessions_are_left_alone() {
    let mut stale = row("stale", Route::Cluster);
    stale.generation = "an earlier one".into();
    let sessions = Arc::new(Sessions {
        answers: Mutex::new(HashMap::from([(A, vec![])])),
        others: vec![stale, row("waiting", Route::Wait)],
        ..Sessions::default()
    });
    deliver(&sessions).await;
    let tries = sessions.tries.lock().unwrap();
    assert_eq!(tries.len(), 1, "{tries:?}");
    assert_eq!(tries[0].0, A);
    assert!(sessions.log.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_session_that_is_gone_is_not_tried_again() {
    let sessions = Sessions::new(&[(A, &[Missing]), (B, &[Fails, Recreated])]);
    deliver(&sessions).await;
    assert_eq!(sessions.tries(A).len(), 1);
    assert_eq!(sessions.tries(B).len(), 2);
    assert_eq!(logged(&sessions, "warning").len(), 2);
    assert!(logged(&sessions, "failed").is_empty());
}

#[tokio::test(start_paused = true)]
async fn listing_the_sessions_is_tried_again() {
    let sessions = Sessions::new(&[(A, &[])]);
    *sessions.unlisted.lock().unwrap() = 2;
    deliver(&sessions).await;
    assert_eq!(sessions.tries(A).len(), 1);
    assert_eq!(logged(&sessions, "delayed").len(), 2);

    *sessions.unlisted.lock().unwrap() = 9;
    deliver(&sessions).await;
    assert_eq!(sessions.tries(A).len(), 1);
    // Five tries fail, and the four before the last one are followed by another.
    assert_eq!(*sessions.unlisted.lock().unwrap(), 4);
    assert_eq!(logged(&sessions, "delayed").len(), 2 + 4);
    let failed = logged(&sessions, "failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("submission 7 to"), "{failed:?}");
}

/// Submission 8 goes to the other session at once and waits for 7 at the stuck one.
#[tokio::test(start_paused = true)]
async fn a_stuck_session_holds_up_only_its_own_later_submissions() {
    let sessions = Sessions::new(&[(A, &[Hangs, Fails]), (B, &[])]);
    let delivery = delivery(&sessions);
    for number in [7, 8] {
        spawn(&delivery, version(), News::Submission(number));
    }
    let id = |key, number| {
        let target = target_fields(&version().review.target).unwrap();
        submission_admission_id(&target, "g", number, key)
    };
    sleep(Duration::from_millis(1)).await;
    assert_eq!(sessions.tries(B), [id(B, 7), id(B, 8)]);
    assert_eq!(sessions.tries(A), [id(A, 7)]);

    sleep(Duration::from_secs(150)).await;
    assert_eq!(sessions.tries(A), [7, 7, 7, 8].map(|number| id(A, number)));
    assert_eq!(sessions.tries(B).len(), 2);
}

/// Dropping the task is what the runtime does when the server stops.
#[tokio::test(start_paused = true)]
async fn a_delivery_cut_off_by_shutdown_is_logged() {
    let sessions = Sessions::new(&[(A, &[Fails; 9]), (B, &[])]);
    let delivery = delivery(&sessions);
    let task = tokio::spawn(async move {
        delivery.deliver(version(), News::Submission(7)).await;
    });
    sleep(Duration::from_millis(1)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let failed = logged(&sessions, "failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("submission 7 to") && failed[0].contains(A));
}

/// Two reviews have the same three sessions, and each of the six first tries hangs.
#[tokio::test(start_paused = true)]
async fn only_some_tries_run_at_once_and_a_pause_makes_room() {
    let hangs_once_per_review: &[Answer] = &[Hangs, Hangs];
    let sessions = Sessions::new(&[
        (A, hangs_once_per_review),
        (B, hangs_once_per_review),
        ("session-c", hangs_once_per_review),
    ]);
    let delivery = delivery(&sessions);
    let mut other = version();
    other.review.target = ReviewTarget::Commit {
        repo_id: 42,
        head_sha: "b".repeat(40),
    };
    for version in [version(), other] {
        spawn(&delivery, version, News::Submission(7));
    }
    let tries = || sessions.tries.lock().unwrap().len();
    sleep(Duration::from_secs(119)).await;
    assert_eq!(tries(), TRIES_AT_ONCE);

    // The first four pause for 2 s, and the others take their room.
    sleep(Duration::from_secs(2)).await;
    assert_eq!(tries(), 6);
    assert_eq!(logged(&sessions, "delayed").len(), 4);

    // Those four get through while the other two hang, whose 120 s began when they got room.
    sleep(Duration::from_secs(2)).await;
    assert_eq!(tries(), 10);
    sleep(Duration::from_secs(116)).await;
    assert_eq!(logged(&sessions, "delayed").len(), 4);
    sleep(Duration::from_secs(5)).await;
    assert_eq!(logged(&sessions, "delayed").len(), 6);
    assert_eq!(tries(), 12);
    assert!(logged(&sessions, "failed").is_empty());
}

#[test]
fn a_delivery_that_never_ran_is_logged() {
    let sessions = Sessions::new(&[(A, &[])]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let entered = runtime.enter();
    spawn(&delivery(&sessions), version(), News::Submission(7));
    drop(entered);
    drop(runtime);
    assert!(sessions.tries(A).is_empty());
    let failed = logged(&sessions, "failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("submission 7 to"), "{failed:?}");
}
