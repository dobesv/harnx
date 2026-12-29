// SPDX-License-Identifier: MIT OR Apache-2.0

//! Serves registered file plans.

use super::{
    super::{
        AttachmentBytes, AttachmentInfo, ItemContent, PlanContent, PlanItemKind, PlanOrigin,
        PlanSource, PlanSourceError, PlanUrl,
    },
    disk::{Access, Denied, PlanFile},
    record::json,
    FilePlans, PlanRoots,
};
use async_trait::async_trait;
use harnx_core::cid_url::CidUrl;
use std::sync::Arc;

/// [`PlanSource`] over registered file plans. Knows no other plan.
pub struct FilePlanSource {
    plans: Arc<FilePlans>,
    roots: Option<PlanRoots>,
}

impl FilePlanSource {
    /// Serves only files inside `roots`. Registration checked them against the roots of the server
    /// that linked the plan, but others share the store, and an agent may be able to write it.
    pub fn within(plans: Arc<FilePlans>, roots: PlanRoots) -> Self {
        Self {
            plans,
            roots: Some(roots),
        }
    }

    /// Reads any registered file. Only for a process that runs with the agent's own access.
    pub fn unrestricted(plans: Arc<FilePlans>) -> Self {
        Self { plans, roots: None }
    }

    /// Reads `file`. One outside the roots is a missing one, whether or not it exists. Without
    /// roots, one that this process has no permission to reach is an error instead, so that an agent
    /// in a sandbox isn't told that an existing file is gone.
    async fn read(&self, file: PlanFile) -> Result<ItemContent, PlanSourceError> {
        let access = match &self.roots {
            None => Access {
                root: None,
                denied: Denied::Unreadable,
            },
            Some(roots) => {
                let Some(root) = roots.holding(&file.path) else {
                    eprintln!(
                        "harnx-review plan file {}: outside the directories plans may come from, so it is not read",
                        file.url
                    );
                    return Err(PlanSourceError::NotFound(file.url));
                };
                Access {
                    root: Some(root.clone()),
                    denied: Denied::Missing,
                }
            }
        };
        self.plans.read(file, access).await
    }
}

#[async_trait]
impl PlanSource for FilePlanSource {
    async fn load(&self, plan: &PlanUrl) -> Result<PlanContent, PlanSourceError> {
        let mut items = Vec::new();
        let mut size = 0;
        for file in self.plans.files(plan.as_cid()).await? {
            let kind = file.kind;
            let source = format!("{} ({})", file.url, file.path.display());
            let item = match self.read(file).await {
                Ok(item) => item,
                // The rest of the plan can still be reviewed without this note.
                Err(PlanSourceError::NotFound(_)) if kind == PlanItemKind::Note => continue,
                Err(error) => {
                    eprintln!("harnx-review plan file {source} failed: {error}");
                    return Err(error);
                }
            };
            // As JSON, which is how the page gets it and how registration counted it.
            size += json(&item.content)?.len();
            self.plans.check_response(size)?;
            items.push(item);
        }
        self.plans.renew(plan.as_cid()).await;
        Ok(PlanContent {
            plan_url: plan.to_string(),
            origin: PlanOrigin::File,
            items,
            attachments: Vec::new(),
        })
    }

    /// File plans have no attachments.
    async fn linked_attachment(
        &self,
        _: &PlanUrl,
        _: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError> {
        Ok(None)
    }

    async fn item(&self, url: &CidUrl) -> Result<ItemContent, PlanSourceError> {
        let text = url.to_string();
        let files = self.plans.files(url).await?;
        match files.into_iter().find(|file| file.url == text) {
            Some(file) => {
                let item = self.read(file).await?;
                // Comments are written against items, by a reviewer who may not load the plan again.
                self.plans.renew(url).await;
                Ok(item)
            }
            None => Err(PlanSourceError::NotFound(text)),
        }
    }

    async fn attachment(&self, url: &CidUrl, _: u64) -> Result<AttachmentBytes, PlanSourceError> {
        Err(PlanSourceError::NotFound(url.to_string()))
    }
}
