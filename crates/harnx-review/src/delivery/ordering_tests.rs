// SPDX-License-Identifier: MIT OR Apache-2.0

//! Delivery ordering through [`Delivery::deliver`], with the sessions faked: an older
//! revision that reaches admission after a newer one is dropped, deliveries to one review go
//! out one at a time, a delivery that reached no session doesn't block an older one, and a
//! task still reading plan items keeps its review's record through fence pruning. Also what
//! each session is sent: the feedback text, and nothing for a session that polls instead.

use super::{
    admission_id, feedback_text, fence::PRUNE_AT, outbox::Outbox, plan::plan_admission_id,
    Delivery, News,
};
use crate::{
    error::Result,
    model::ReviewTarget,
    plan_source::{
        AttachmentBytes, AttachmentInfo, ItemContent, PlanContent, PlanItemKind, PlanSource,
        PlanSourceError, PlanUrl,
    },
    reviews::{
        model::{test_support::doc, AnchorLocation, ReviewVersion},
        registrations::{Registration, Route},
    },
};
use async_trait::async_trait;
use harnx_core::cid_url::CidUrl;
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, Semaphore};

pub(super) const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
pub(super) const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/abcDEF/review-me";

/// The sessions in `rows`. Records each prompt that reached one; when `gate` is set, each prompt
/// announces itself on `entered` and then waits for a permit.
pub(super) struct Fake {
    rows: Vec<Registration>,
    sent: Mutex<Vec<String>>,
    pub(super) texts: Mutex<Vec<String>>,
    pub(super) fail: AtomicBool,
    gate: Option<(Semaphore, mpsc::UnboundedSender<String>)>,
}

impl Fake {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self::with_rows(vec![row(KEY, Route::Cluster)]))
    }

    fn with_rows(rows: Vec<Registration>) -> Self {
        Self {
            rows,
            sent: Mutex::new(Vec::new()),
            texts: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
            gate: None,
        }
    }

    /// Each prompt announces its id on the receiver and waits for [`Self::let_one_through`].
    pub(super) fn gated() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (entered_tx, entered) = mpsc::unbounded_channel();
        let fake = Self {
            gate: Some((Semaphore::new(0), entered_tx)),
            ..Self::with_rows(vec![row(KEY, Route::Cluster)])
        };
        (Arc::new(fake), entered)
    }

    pub(super) fn let_one_through(&self) {
        self.gate.as_ref().unwrap().0.add_permits(1);
    }

    pub(super) fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

pub(super) fn row(storage_key: &str, route: Route) -> Registration {
    Registration {
        v: 1,
        storage_key: storage_key.into(),
        session_id: "s1".into(),
        agent: None,
        cluster: "c".into(),
        route,
        generation: "g".into(),
        session_created_at: chrono::DateTime::UNIX_EPOCH,
        registered_at: "2026-12-11T00:00:00Z".into(),
    }
}

#[async_trait]
impl Outbox for Arc<Fake> {
    async fn linked(&self, _: &ReviewTarget) -> Result<Vec<Registration>> {
        Ok(self.rows.clone())
    }

    async fn linked_keys(&self, _: &ReviewTarget) -> Result<Vec<String>> {
        Ok(self
            .rows
            .iter()
            .map(|row| row.storage_key.clone())
            .collect())
    }

    async fn link(&self, _: &ReviewTarget, storage_key: &str) -> Result<Option<Registration>> {
        let mut rows = self.rows.iter();
        Ok(rows.find(|row| row.storage_key == storage_key).cloned())
    }

    async fn deliver_text(
        &self,
        _: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        if let Some((gate, entered)) = &self.gate {
            entered.send(admission_id.to_owned()).unwrap();
            gate.acquire().await.unwrap().forget();
        }
        if self.fail.load(Ordering::SeqCst) {
            anyhow::bail!("session store unavailable");
        }
        self.sent.lock().unwrap().push(admission_id.to_owned());
        self.texts.lock().unwrap().push(text.to_owned());
        Ok(DeliveryOutcome::Enqueued {
            seq: 1,
            activation_error: None,
        })
    }
}

pub(super) fn delivery(fake: &Arc<Fake>) -> Arc<Delivery> {
    let base = "http://localhost/".parse().unwrap();
    Arc::new(Delivery::with_outbox(
        Box::new(Arc::clone(fake)),
        base,
        None,
    ))
}

pub(super) fn commit(revision: u64) -> ReviewVersion {
    ReviewVersion {
        revision,
        review: doc(),
    }
}

fn commit_id(revision: u64) -> String {
    admission_id(42, &"a".repeat(40), "g", revision, KEY)
}

fn plan(revision: u64) -> ReviewVersion {
    let mut review = doc();
    review.repository = None;
    review.target = ReviewTarget::Plan {
        plan_url: PLAN.into(),
    };
    ReviewVersion { revision, review }
}

fn plan_id(revision: u64) -> String {
    plan_admission_id(PLAN, "g", revision, KEY)
}

#[tokio::test]
async fn an_older_commit_review_revision_after_a_newer_one_is_dropped() {
    let fake = Fake::new();
    let delivery = delivery(&fake);
    for revision in [6, 5, 6, 7] {
        delivery.deliver(commit(revision), News::Selections).await;
    }
    assert_eq!(fake.sent(), vec![commit_id(6), commit_id(7)]);
}

#[tokio::test]
async fn an_older_plan_review_revision_after_a_newer_one_is_dropped() {
    let fake = Fake::new();
    let delivery = delivery(&fake);
    for revision in [6, 5, 6, 7] {
        delivery.deliver(plan(revision), News::Selections).await;
    }
    assert_eq!(fake.sent(), vec![plan_id(6), plan_id(7)]);
}

#[tokio::test]
async fn a_delivery_that_reached_no_session_does_not_block_an_older_one() {
    let fake = Fake::new();
    let delivery = delivery(&fake);
    fake.fail.store(true, Ordering::SeqCst);
    delivery.deliver(plan(7), News::Selections).await;
    fake.fail.store(false, Ordering::SeqCst);
    delivery.deliver(plan(6), News::Selections).await;
    assert_eq!(fake.sent(), vec![plan_id(6)]);
}

#[tokio::test]
async fn deliveries_to_one_review_go_out_one_at_a_time() {
    let (fake, mut entered) = Fake::gated();
    let delivery = delivery(&fake);
    let first = tokio::spawn({
        let delivery = Arc::clone(&delivery);
        async move { delivery.deliver(plan(6), News::Selections).await }
    });
    assert_eq!(entered.recv().await, Some(plan_id(6)));
    let second = tokio::spawn({
        let delivery = Arc::clone(&delivery);
        async move { delivery.deliver(plan(7), News::Selections).await }
    });

    // Revision 7 waits while revision 6 is still sending.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        entered.try_recv().is_err(),
        "revision 7 started sending early"
    );
    fake.let_one_through();
    first.await.unwrap();
    assert_eq!(entered.recv().await, Some(plan_id(7)));
    fake.let_one_through();
    second.await.unwrap();
    assert_eq!(fake.sent(), vec![plan_id(6), plan_id(7)]);
}

/// A plan store whose item reads announce themselves on `entered` and then wait for a permit.
struct SlowItems {
    gate: Semaphore,
    entered: mpsc::UnboundedSender<()>,
}

#[async_trait]
impl PlanSource for SlowItems {
    async fn load(&self, _: &PlanUrl) -> std::result::Result<PlanContent, PlanSourceError> {
        unreachable!()
    }
    async fn linked_attachment(
        &self,
        _: &PlanUrl,
        _: &CidUrl,
    ) -> std::result::Result<Option<AttachmentInfo>, PlanSourceError> {
        unreachable!()
    }
    async fn item(&self, url: &CidUrl) -> std::result::Result<ItemContent, PlanSourceError> {
        self.entered.send(()).unwrap();
        self.gate.acquire().await.unwrap().forget();
        Ok(ItemContent {
            url: url.to_string(),
            kind: PlanItemKind::Task,
            title: String::new(),
            content: String::new(),
            revision: 3,
        })
    }
    async fn attachment(
        &self,
        _: &CidUrl,
        _: u64,
    ) -> std::result::Result<AttachmentBytes, PlanSourceError> {
        unreachable!()
    }
}

/// A plan review at `revision` with one submitted comment on a task revision, so delivering
/// it reads that task first.
fn plan_with_comment(revision: u64) -> ReviewVersion {
    let mut version = plan(revision);
    let author = serde_json::json!({"kind": "github", "github_user_id": 5, "login": "alice"});
    version.review.comments.push(
        serde_json::from_value(serde_json::json!({
            "id": "c0",
            "author": author,
            "content_version": 1,
            "version": 2,
            "body": "Clarify.",
            "anchor": {
                "plan": {"item_url": format!("{PLAN}/tasks/t1"), "revision": 3},
                "url": "http://localhost/plans/p#c0",
            },
            "replies": [],
            "completed": false,
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": "2026-12-11T00:00:00Z",
        }))
        .unwrap(),
    );
    version.review.reviewers.as_mut().unwrap().insert(
        5,
        serde_json::from_value(serde_json::json!({
            "author": author,
            "selected": [{"id": "c0", "content_version": 1}],
        }))
        .unwrap(),
    );
    version
}

#[tokio::test]
async fn a_task_reading_plan_items_keeps_its_review_through_pruning() {
    let fake = Fake::new();
    let (entered_tx, mut entered) = mpsc::unbounded_channel();
    let items = Arc::new(SlowItems {
        gate: Semaphore::new(0),
        entered: entered_tx,
    });
    let delivery = Arc::new(Delivery::with_outbox(
        Box::new(Arc::clone(&fake)),
        "http://localhost/".parse().unwrap(),
        Some(Arc::clone(&items) as Arc<dyn PlanSource>),
    ));

    // Revision 6 is still reading its task when revision 7 goes out, and then enough other
    // reviews are delivered that the fence prunes every target no task holds.
    let older = tokio::spawn({
        let delivery = Arc::clone(&delivery);
        async move {
            delivery
                .deliver(plan_with_comment(6), News::Selections)
                .await
        }
    });
    entered.recv().await.unwrap();
    delivery.deliver(plan(7), News::Selections).await;
    for n in 0..PRUNE_AT {
        let mut other = commit(1);
        other.review.target = ReviewTarget::Commit {
            repo_id: 42,
            head_sha: format!("{n:040}"),
        };
        delivery.deliver(other, News::Selections).await;
    }
    items.gate.add_permits(1);
    older.await.unwrap();

    let sent = fake.sent();
    assert!(sent.contains(&plan_id(7)));
    assert!(!sent.contains(&plan_id(6)), "revision 6 went out after 7");
}

#[tokio::test]
async fn a_waiting_session_is_not_prompted() {
    let local = Route::Local {
        worker_id: "w1".into(),
    };
    let fake = Arc::new(Fake::with_rows(vec![
        row(&"2".repeat(64), Route::Wait),
        row(KEY, local),
    ]));
    delivery(&fake).deliver(commit(6), News::Selections).await;
    assert_eq!(fake.sent(), vec![commit_id(6)]);
}

#[tokio::test]
async fn feedback_text_matches_the_delivered_prompt() {
    let fake = Fake::new();
    let (entered, _entered_rx) = mpsc::unbounded_channel();
    let items: Arc<dyn PlanSource> = Arc::new(SlowItems {
        gate: Semaphore::new(2),
        entered,
    });
    // Another base than the stored URLs have, so the text must be rebased.
    let base: url::Url = "http://127.0.0.1:5000/".parse().unwrap();
    let delivery = Delivery::with_outbox(
        Box::new(Arc::clone(&fake)),
        base.clone(),
        Some(Arc::clone(&items)),
    );
    // The item moved on since the comment, so the text depends on the plan store.
    let mut plan = plan_with_comment(6);
    let AnchorLocation::Plan { plan: anchor } = &mut plan.review.comments[0].anchor.location else {
        unreachable!()
    };
    anchor.revision = Some(2);

    let mut expected = Vec::new();
    for review in [commit(6), plan] {
        let text = feedback_text(&review, &base, Some(items.as_ref())).await;
        expected.push(text.unwrap());
        delivery.deliver(review, News::Selections).await;
    }
    assert_eq!(*fake.texts.lock().unwrap(), expected);
    assert!(expected.iter().all(|text| text.contains(base.as_str())));
    assert!(
        expected[1].contains("current revision 3"),
        "{}",
        expected[1]
    );
}
