// SPDX-License-Identifier: MIT OR Apache-2.0

//! A plan whose text, and whether it can be read at all, a test changes at will.

use async_trait::async_trait;
use harnx_core::cid_url::CidUrl;
use harnx_review::plan_source::{
    AttachmentBytes, AttachmentInfo, ItemContent, PlanContent, PlanItemKind, PlanOrigin,
    PlanSource, PlanSourceError, PlanUrl,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
};

pub const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/abcDEF/submit-me";

type DuringLoad = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Default)]
pub struct LoosePlan {
    unreadable: AtomicBool,
    text: Mutex<String>,
    during_load: Mutex<Option<DuringLoad>>,
    loads: AtomicUsize,
}

impl LoosePlan {
    pub fn set_text(&self, text: &str) {
        *self.text.lock().unwrap() = text.into();
    }

    pub fn set_unreadable(&self, unreadable: bool) {
        self.unreadable.store(unreadable, Ordering::SeqCst);
    }

    /// How often the plan was loaded.
    pub fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }

    /// Runs `future` while the next load is in progress.
    pub fn during_next_load(&self, future: impl Future<Output = ()> + Send + 'static) {
        *self.during_load.lock().unwrap() = Some(Box::pin(future));
    }

    fn index(&self) -> Result<ItemContent, PlanSourceError> {
        if self.unreadable.load(Ordering::SeqCst) {
            return Err(PlanSourceError::Unavailable);
        }
        Ok(ItemContent {
            url: PLAN.into(),
            kind: PlanItemKind::Index,
            title: "Submit me".into(),
            content: format!("---\ntitle: Submit me\n---\n{}", self.text.lock().unwrap()),
            revision: 1,
        })
    }
}

#[async_trait]
impl PlanSource for LoosePlan {
    async fn load(&self, _: &PlanUrl) -> Result<PlanContent, PlanSourceError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        let during = self.during_load.lock().unwrap().take();
        if let Some(during) = during {
            during.await;
        }
        Ok(PlanContent {
            plan_url: PLAN.into(),
            origin: PlanOrigin::Nats,
            items: vec![self.index()?],
            attachments: Vec::new(),
        })
    }

    async fn linked_attachment(
        &self,
        _: &PlanUrl,
        _: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError> {
        Ok(None)
    }

    async fn item(&self, _: &CidUrl) -> Result<ItemContent, PlanSourceError> {
        self.index()
    }

    async fn attachment(&self, _: &CidUrl, _: u64) -> Result<AttachmentBytes, PlanSourceError> {
        Err(PlanSourceError::Unavailable)
    }
}
