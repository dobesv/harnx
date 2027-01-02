// SPDX-License-Identifier: MIT OR Apache-2.0

//! Telling the linked sessions about one submission to a review with a ledger.
//!
//! No later prompt repeats what a submission sent, so what fails is tried again. A step has up to
//! five tries with [`PAUSES`] between them, 197 s in all. The steps are listing the linked sessions,
//! where a try may take 30 s, and then telling each session, where it may take 2 minutes. A step
//! whose tries all fail at once therefore gives up after a bit over 3 minutes. If they all hang, that
//! takes about 6 minutes for the listing and 13 for a session.
//!
//! Every try has the same admission id, so a session that already has the prompt doesn't get
//! another. That also holds if a try was cut off and landed after all. A session that is gone is not
//! tried again.
//!
//! Each session is told on its own, but only [`TRIES_AT_ONCE`] tries run at the same time, over all
//! reviews. A session that pauses or waits for its turn takes none of that room, so one that can't
//! be reached holds up others by a try at a time at most. Waiting for room comes on top of the
//! times above. For one session, submissions to a review go out in the order this process was told
//! of them: a later one waits until the earlier one has arrived or was given up.
//!
//! All of this is in memory. What isn't done when the server stops is logged and lost.

use super::{
    admission::{submission_admission_id, target_fields},
    gone,
    line::Place,
    outbox::Outbox,
    submissions_text, target, target_label, Delivery,
};
use crate::{
    model::ReviewTarget,
    reviews::{ledger::range::SubmissionRange, model::ReviewVersion},
};
use futures_util::future::join_all;
use harnx_session_delivery::DeliveryOutcome;
use std::{
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::time::{sleep, timeout};

/// How long to wait before each further try. The first is soon, for a broker that was away for a
/// moment. The last ones are long, because some refusals come at once and last a while, such as that
/// of a session in a turn started over A2A.
const PAUSES: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
/// How long one try to list the linked sessions may take.
const LISTING: Duration = Duration::from_secs(30);
/// How long one try to tell a session may take. It reads the session's whole log three to six times,
/// which can be over 100 MB and come from a broker elsewhere.
const TELLING: Duration = Duration::from_secs(120);
/// How many sessions are told at the same time. Each try holds the session's log in memory.
pub(super) const TRIES_AT_ONCE: usize = 4;

/// A submission waiting for its turn among those to its review.
pub(super) struct Submission {
    number: u64,
    place: Place,
    /// Made before the delivery's task, so that a task that never ran is logged too.
    pending: Pending,
}

impl Submission {
    /// `label` names the review, and `place` is the submission's in the line for it.
    pub(super) fn new(number: u64, label: &str, place: Place, outbox: Arc<dyn Outbox>) -> Self {
        Self {
            number,
            place,
            pending: Pending::new(outbox, format!("submission {number} to {label}")),
        }
    }
}

/// What every session linked to a review is told about one submission.
struct Told<'a> {
    target: &'a ReviewTarget,
    generation: &'a str,
    text: &'a str,
}

/// One submission on its way to one session.
struct Notice<'a> {
    news: &'a Told<'a>,
    storage_key: String,
    admission_id: String,
    place: Place,
    pending: Pending,
}

impl Delivery {
    /// Sends what this submission sent, however many later ones there are: each prompt has only its
    /// own.
    pub(super) async fn deliver_submission(
        &self,
        committed: ReviewVersion,
        submission: Submission,
    ) {
        let Submission {
            number,
            mut place,
            pending,
        } = submission;
        let target = committed.review.target.clone();
        let generation = committed.review.generation.clone();
        let (Some(fields), Some(label)) = (target_fields(&target), target_label(&target)) else {
            return pending.settled();
        };
        let range = SubmissionRange::only(number);
        let plans = self.plans.as_deref();
        let text = submissions_text(&committed, &self.url_base, plans, range).await;
        // The wait can be long, and the review isn't needed any more.
        drop(committed);
        place.turn().await;
        let Some(text) = text else {
            return pending.failed("it can't be described");
        };
        let list = || async {
            let keys = self.outbox.linked_keys(&target).await;
            keys.map_err(|error| format!("list linked sessions: {}", error.message))
        };
        let keys = match persist(&pending, || within(LISTING, list())).await {
            Ok(keys) => keys,
            Err(error) => return pending.failed(&error),
        };
        let news = Told {
            target: &target,
            generation: &generation,
            text: &text,
        };
        let notice = |storage_key: String| Notice {
            news: &news,
            admission_id: submission_admission_id(&fields, &generation, number, &storage_key),
            place: self.sessions.take_place(&format!("{storage_key} {label}")),
            pending: pending.to_session(&storage_key),
            storage_key,
        };
        let notices: Vec<_> = keys.into_iter().map(notice).collect();
        pending.settled();
        // Each session has this submission in its line now, so the next submission may join.
        drop(place);
        join_all(notices.into_iter().map(|notice| self.tell(notice))).await;
    }

    async fn tell(&self, mut notice: Notice<'_>) {
        notice.place.turn().await;
        let attempt = || async {
            // Waiting for room doesn't count towards the try's time. The semaphore is never closed.
            let _room = self.tries.acquire().await;
            within(TELLING, self.try_to_tell(&notice)).await
        };
        match persist(&notice.pending, attempt).await {
            Ok(outcome) => match outcome.as_ref().and_then(gone) {
                Some(reason) => notice.pending.skipped(reason),
                None => notice.pending.settled(),
            },
            Err(error) => notice.pending.failed(&error),
        }
    }

    /// `None` if the session isn't to be told.
    async fn try_to_tell(&self, notice: &Notice<'_>) -> Result<Option<DeliveryOutcome>, String> {
        let news = notice.news;
        let link = self.outbox.link(news.target, &notice.storage_key).await;
        let link = link.map_err(|error| format!("read its link: {}", error.message))?;
        // A link from an earlier generation belongs to a review that expired and was reopened; its
        // session must link again before it hears about this one.
        let current = link.filter(|link| link.generation == news.generation);
        let Some(session) = current.and_then(target) else {
            return Ok(None);
        };
        notice.pending.names(&session.session_id);
        let sent = self
            .outbox
            .deliver_text(&session, &notice.admission_id, news.text)
            .await;
        match sent {
            // Sent again, the prompt isn't added again, but the worker is woken again.
            Ok(DeliveryOutcome::Enqueued {
                activation_error: Some(error),
                ..
            }) => {
                notice.pending.stored();
                Err(format!("its worker was not woken: {error:#}"))
            }
            Ok(outcome) => Ok(Some(outcome)),
            Err(error) => Err(format!("{error:#}")),
        }
    }
}

/// Runs `attempt` up to five times, with [`PAUSES`] in between, until it succeeds. Returns the last
/// error.
async fn persist<T, F>(pending: &Pending, attempt: impl Fn() -> F) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    for pause in PAUSES {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => pending.delayed(&error, pause),
        }
        sleep(pause).await;
    }
    attempt().await
}

async fn within<T>(
    limit: Duration,
    attempt: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let late = |_| Err(format!("no answer within {} s", limit.as_secs()));
    timeout(limit, attempt).await.unwrap_or_else(late)
}

/// A delivery that isn't finished, for the log. If it's dropped before it has an outcome, which
/// happens when the server stops, that is logged too.
struct Pending {
    outbox: Arc<dyn Outbox>,
    what: String,
    learned: Mutex<Learned>,
    ended: bool,
}

/// What tries have found out about the session.
#[derive(Default)]
struct Learned {
    session_id: Option<String>,
    /// The prompt is in its log, whatever later tries report.
    stored: bool,
}

impl Pending {
    fn new(outbox: Arc<dyn Outbox>, what: String) -> Self {
        Self {
            outbox,
            what,
            learned: Mutex::default(),
            ended: false,
        }
    }

    fn to_session(&self, storage_key: &str) -> Self {
        let what = format!("{} to session {storage_key}", self.what);
        Self::new(Arc::clone(&self.outbox), what)
    }

    fn names(&self, session_id: &str) {
        self.learned().session_id = Some(session_id.to_owned());
    }

    fn stored(&self) {
        self.learned().stored = true;
    }

    fn learned(&self) -> MutexGuard<'_, Learned> {
        self.learned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn delayed(&self, error: &str, pause: Duration) {
        let pause = pause.as_secs();
        self.report("delayed", &format!("{error}; trying again in {pause} s"));
    }

    fn failed(mut self, reason: &str) {
        self.end("failed", reason);
    }

    fn skipped(mut self, reason: &str) {
        self.end("warning", &format!("skipped, {reason}"));
    }

    fn settled(mut self) {
        self.ended = true;
    }

    fn end(&mut self, outcome: &str, reason: &str) {
        self.ended = true;
        self.report(outcome, reason);
    }

    fn report(&self, outcome: &str, reason: &str) {
        let mut what = self.what.clone();
        let learned = self.learned();
        if let Some(id) = &learned.session_id {
            what.push_str(&format!(" ({id})"));
        }
        if learned.stored {
            what.push_str(", which has it in its log");
        }
        self.outbox.report(&format!("{outcome}: {what}: {reason}"));
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.ended {
            self.end("failed", "stopped before it was confirmed");
        }
    }
}
