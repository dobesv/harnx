// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    bucket::{
        files::FileStore,
        nats::{BucketPolicy, NatsBucket},
        Entry, KvBucket,
    },
    conflict, gone, ledger,
    model::{PlanToken, ReviewDoc, ReviewVersion},
    random_id,
    storage::{ReviewBucket, BUCKET_BYTES, REVIEW_BYTES, VIEWED_BYTES},
    validation::target_key,
};
use super::{config::CAS_ATTEMPTS, ReviewEvents, ReviewPolicy};
use crate::{
    error::{Error, Result},
    model::{Repository, ReviewTarget},
};
use chrono::Utc;
use std::sync::{Arc, OnceLock};

/// Submissions are never dropped from a ledger to make room, so this says what the reviewer can do.
const LEDGER_REVIEW_FULL: Error = Error::limit(
    "the review has reached its 512 KiB limit; nothing was saved, so shorten the text or delete comments and retry",
);

pub struct ReviewStore {
    pub(super) docs: ReviewBucket,
    pub(super) viewed: ReviewBucket,
    pub(super) policy: ReviewPolicy,
    pub events: ReviewEvents,
    /// Set once the `reviews` toolset is open: submits then prompt the linked sessions.
    pub(super) delivery: OnceLock<Arc<crate::delivery::Delivery>>,
}
impl ReviewStore {
    pub async fn open(
        js: &async_nats::jetstream::Context,
        replicas: usize,
        policy: ReviewPolicy,
    ) -> anyhow::Result<Arc<Self>> {
        // Checked again in `with_buckets`; an invalid policy must not create any bucket.
        policy.validate()?;
        let open = |name, record_bytes| {
            NatsBucket::open(
                js,
                name,
                BucketPolicy {
                    ttl: policy.retention,
                    record_bytes,
                    bucket_bytes: BUCKET_BYTES,
                    replicas,
                },
            )
        };
        let docs = open("harnx_review_documents", REVIEW_BYTES).await?;
        let viewed = open("harnx_review_viewed", VIEWED_BYTES).await?;
        Self::with_buckets(Arc::new(docs), Arc::new(viewed), policy)
    }
    /// Review documents and viewed state in `store`'s `documents` and `viewed` buckets.
    pub fn open_files(store: &FileStore, policy: ReviewPolicy) -> anyhow::Result<Arc<Self>> {
        // Checked again in `with_buckets`; an invalid policy must not create any bucket.
        policy.validate()?;
        let docs = store.bucket("documents", REVIEW_BYTES)?;
        let viewed = store.bucket("viewed", VIEWED_BYTES)?;
        Self::with_buckets(docs, viewed, policy)
    }
    /// A store over already open buckets, whatever implements them. Both must expire records
    /// after `policy.retention`.
    pub fn with_buckets(
        docs: Arc<dyn KvBucket>,
        viewed: Arc<dyn KvBucket>,
        policy: ReviewPolicy,
    ) -> anyhow::Result<Arc<Self>> {
        policy.validate()?;
        Ok(Arc::new(Self {
            docs: ReviewBucket::new(docs, REVIEW_BYTES),
            viewed: ReviewBucket::new(viewed, VIEWED_BYTES),
            events: ReviewEvents::new(policy.max_streams),
            policy,
            delivery: OnceLock::new(),
        }))
    }
    pub(super) fn expired(&self, doc: &ReviewDoc) -> bool {
        (Utc::now() - doc.updated_at)
            .to_std()
            .is_ok_and(|age| age >= self.policy.retention)
    }
    /// Decodes a stored review, upgraded in memory if its kind uses the submission rules. The
    /// next write saves the upgrade. Every read of a stored review goes through here.
    fn decode_doc(&self, entry: &Entry) -> Result<ReviewDoc> {
        let doc: ReviewDoc = self.docs.decode(entry)?;
        ledger::check_format(&doc)?;
        if self.policy.submission_reviews.covers_target(&doc.target) {
            return Ok(ledger::upgrade::upgrade(doc));
        }
        Ok(doc)
    }
    pub async fn read(&self, target: &ReviewTarget) -> Result<Option<ReviewVersion>> {
        let Some(entry) = self
            .docs
            .entry(&target_key(target)?)
            .await?
            .filter(|e| e.is_live())
        else {
            return Ok(None);
        };
        let doc = self.decode_doc(&entry)?;
        if doc.target != *target {
            return Err(super::unavailable());
        }
        if self.expired(&doc) {
            return Ok(None);
        }
        Ok(Some(ReviewVersion {
            revision: entry.revision,
            review: doc,
        }))
    }
    /// Every first open uses absent-key CAS then rereads the leader, including after losing the create race.
    pub async fn open_review(
        &self,
        target: &ReviewTarget,
        repository: &Repository,
        url: &str,
    ) -> Result<ReviewVersion> {
        if super::validation::target_parts(target)?.0 != repository.id {
            return Err(Error::forbidden());
        }
        self.open_document(target, Some(repository), url).await
    }
    /// Opens (or reuses) the review document of a plan. Only [`ReviewTarget::Plan`] targets are
    /// accepted; the caller checks the plan exists before linking it.
    pub async fn open_plan_review(
        &self,
        target: &ReviewTarget,
        url: &str,
    ) -> Result<ReviewVersion> {
        if !matches!(target, ReviewTarget::Plan { .. }) {
            return Err(Error::invalid("expected a plan review target"));
        }
        let opened = self.open_document(target, None, url).await?;
        if opened.review.access_token.is_some() {
            return Ok(opened);
        }
        // Documents written before plan tokens existed get one on their next link. The write is
        // fenced on the generation, and a writer that loses the race rereads and keeps the
        // winner's token, so concurrent links on two replicas hand out the same URL.
        let candidate = PlanToken::new(crate::auth::random_secret()?);
        let (version, _) = self
            .mutate_changed(target, &opened.review.generation, |doc, _| {
                if doc.access_token.is_some() {
                    return Ok(false);
                }
                doc.access_token = Some(candidate.clone());
                Ok(true)
            })
            .await?;
        Ok(version)
    }
    async fn open_document(
        &self,
        target: &ReviewTarget,
        repository: Option<&Repository>,
        url: &str,
    ) -> Result<ReviewVersion> {
        let key = target_key(target)?;
        for _ in 0..CAS_ATTEMPTS {
            let entry = self.docs.entry(&key).await?;
            if let Some(entry) = entry.as_ref().filter(|e| e.is_live()) {
                let doc = self.decode_doc(entry)?;
                if !self.expired(&doc) {
                    if doc.target != *target {
                        return Err(super::unavailable());
                    }
                    return Ok(ReviewVersion {
                        revision: entry.revision,
                        review: doc,
                    });
                }
                self.docs.delete(&key, entry.revision).await?;
                continue;
            }
            let now = Utc::now();
            let uses_ledger = self.policy.submission_reviews.covers_target(target);
            let doc = ReviewDoc {
                repository: repository.cloned(),
                target: target.clone(),
                generation: random_id()?,
                url: url.into(),
                comments: Vec::new(),
                reviewers: (!uses_ledger).then(Default::default),
                created_at: now,
                updated_at: now,
                submits: 0,
                idempotency: Vec::new(),
                access_token: match target {
                    ReviewTarget::Plan { .. } => {
                        Some(PlanToken::new(crate::auth::random_secret()?))
                    }
                    _ => None,
                },
                ledger: uses_ledger.then(Default::default),
            };
            match self
                .docs
                .write(&key, &doc, entry.map_or(0, |e| e.revision))
                .await
            {
                Ok(_) => (), // Do not return our candidate: a concurrent mutation/deletion may already have won.
                Err(error) if error.code == "review_conflict" => (),
                Err(error) => return Err(error),
            }
        }
        Err(conflict())
    }
    pub(super) async fn require(
        &self,
        target: &ReviewTarget,
        generation: &str,
    ) -> Result<ReviewVersion> {
        super::validation::generation_id(generation)?;
        let version = self.read(target).await?.ok_or_else(gone)?;
        if version.review.generation != generation {
            return Err(gone());
        }
        Ok(version)
    }
    pub(super) async fn mutate<F>(
        &self,
        target: &ReviewTarget,
        generation: &str,
        apply: F,
    ) -> Result<ReviewVersion>
    where
        F: Fn(&mut ReviewDoc, u64) -> Result<bool>,
    {
        Ok(self.mutate_changed(target, generation, apply).await?.0)
    }
    /// [`Self::mutate`], also saying whether `apply` changed the document. The version is the
    /// committed snapshot either way.
    pub(super) async fn mutate_changed<F>(
        &self,
        target: &ReviewTarget,
        generation: &str,
        apply: F,
    ) -> Result<(ReviewVersion, bool)>
    where
        F: Fn(&mut ReviewDoc, u64) -> Result<bool>,
    {
        let key = target_key(target)?;
        for _ in 0..CAS_ATTEMPTS {
            let mut version = self.require(target, generation).await?;
            let expires = version
                .review
                .updated_at
                .checked_add_signed(
                    chrono::Duration::from_std(self.policy.retention)
                        .map_err(|_| super::unavailable())?,
                )
                .ok_or_else(super::unavailable)?;
            if !apply(&mut version.review, version.revision)? {
                return Ok((version, false));
            }
            version.review.updated_at = Utc::now();
            super::idempotency::fit(&mut version.review, self.docs.max_bytes())?;
            match self
                .docs
                .write_before(&key, &version.review, version.revision, Some(expires))
                .await
            {
                Ok(revision) => {
                    version.revision = revision;
                    return Ok((version, true));
                }
                Err(error) if error.code == "review_conflict" => (),
                Err(error) if error.code == "resource_limit" && version.review.ledger.is_some() => {
                    return Err(LEDGER_REVIEW_FULL);
                }
                Err(error) => return Err(error),
            }
        }
        Err(conflict())
    }
    /// Maintenance only deletes the revision it inspected; reads/heartbeats never renew retention.
    pub async fn sweep(&self) -> Result<()> {
        for key in self.docs.keys("").await? {
            let Some(entry) = self.docs.entry(&key).await?.filter(|e| e.is_live()) else {
                continue;
            };
            match self.decode_doc(&entry) {
                Ok(doc) if self.expired(&doc) => {
                    self.docs.delete(&key, entry.revision).await?;
                }
                Ok(_) => (),
                Err(error) => eprintln!(
                    "harnx-review cleanup skipped invalid annotation record: {}",
                    error.message
                ),
            }
        }
        Ok(())
    }
}
