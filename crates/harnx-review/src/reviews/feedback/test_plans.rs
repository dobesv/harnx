// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::plan_source::{
    AttachmentBytes, AttachmentInfo, ItemContent, PlanContent, PlanItemKind, PlanOrigin,
    PlanSource, PlanSourceError, PlanUrl,
};
use harnx_core::cid_url::CidUrl;

/// How a test's plan store answers when feedback asks for the plan.
pub(crate) enum TestPlans {
    /// The plan has this text.
    Holding(&'static str),
    Failing,
    /// Never answers.
    Hanging,
    /// Reading the plan fails the test.
    Forbidden,
}

impl TestPlans {
    fn plan(text: &str) -> PlanContent {
        PlanContent {
            plan_url: "cid:plan:a/b/c".into(),
            origin: PlanOrigin::Nats,
            items: vec![ItemContent {
                url: "cid:plan:a/b/c".into(),
                kind: PlanItemKind::Index,
                title: "Plan".into(),
                content: format!("---\ntitle: Plan\n---\n{text}"),
                revision: 1,
            }],
            attachments: Vec::new(),
        }
    }

    /// The version of a plan with this text.
    pub fn version_of(text: &str) -> String {
        Self::plan(text).version()
    }
}

#[async_trait::async_trait]
impl PlanSource for TestPlans {
    async fn load(&self, _: &PlanUrl) -> Result<PlanContent, PlanSourceError> {
        match self {
            Self::Holding(text) => Ok(Self::plan(text)),
            Self::Failing => Err(PlanSourceError::Unavailable),
            Self::Hanging => std::future::pending().await,
            Self::Forbidden => panic!("feedback read the plan"),
        }
    }
    async fn linked_attachment(
        &self,
        _: &PlanUrl,
        _: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError> {
        Err(PlanSourceError::Unavailable)
    }
    async fn item(&self, _: &CidUrl) -> Result<ItemContent, PlanSourceError> {
        Err(PlanSourceError::Unavailable)
    }
    async fn attachment(&self, _: &CidUrl, _: u64) -> Result<AttachmentBytes, PlanSourceError> {
        Err(PlanSourceError::Unavailable)
    }
}
