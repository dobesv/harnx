// SPDX-License-Identifier: MIT OR Apache-2.0

//! What holds an instance's reviews and plans: the NATS server, or a directory.

use super::{probe_plan_stores, StoreSettings};
use crate::{
    plan_source::{FilePlanSource, FilePlans, NatsPlanSource, PlanRoots, PlanSource},
    reviews::{bucket::files::FileStore, ReviewPolicy, ReviewStore},
};
use anyhow::Context;
use std::{path::Path, sync::Arc};

/// Where plan reviews read plans from.
pub(super) struct Plans {
    pub source: Arc<dyn PlanSource>,
    /// Registers the plans `source` reads, when they are local files.
    pub files: Option<Arc<FilePlans>>,
}

/// What [`StoreSettings`] opened.
pub(super) enum Backing {
    Nats {
        client: async_nats::Client,
        js: Box<async_nats::jetstream::Context>,
        replicas: usize,
    },
    Files {
        store: Arc<FileStore>,
        plan_roots: PlanRoots,
    },
}

impl Backing {
    pub(super) async fn open(
        settings: StoreSettings,
        policy: &ReviewPolicy,
    ) -> anyhow::Result<Self> {
        match settings {
            StoreSettings::Nats(endpoint) => {
                let client = crate::nats::connect(&endpoint).await?;
                Ok(Self::Nats {
                    js: Box::new(async_nats::jetstream::new(client.clone())),
                    client,
                    replicas: endpoint.resolved_replicas(),
                })
            }
            StoreSettings::Files { dir, plan_roots } => {
                // First, so that a bad policy creates no directory and isn't reported as a
                // problem with it.
                policy.validate()?;
                let store = FileStore::open(&dir, policy.retention)
                    .with_context(|| store_dir_error(&dir))?;
                Ok(Self::Files { store, plan_roots })
            }
        }
    }

    pub(super) fn client(&self) -> Option<async_nats::Client> {
        match self {
            Self::Nats { client, .. } => Some(client.clone()),
            Self::Files { .. } => None,
        }
    }

    pub(super) fn files(&self) -> Option<Arc<FileStore>> {
        match self {
            Self::Nats { .. } => None,
            Self::Files { store, .. } => Some(store.clone()),
        }
    }

    pub(super) fn plan_roots(&self) -> Option<PlanRoots> {
        match self {
            Self::Nats { .. } => None,
            Self::Files { plan_roots, .. } => Some(plan_roots.clone()),
        }
    }

    pub(super) fn replicas(&self) -> usize {
        match self {
            Self::Nats { replicas, .. } => *replicas,
            Self::Files { .. } => 1,
        }
    }

    pub(super) async fn reviews(&self, policy: ReviewPolicy) -> anyhow::Result<Arc<ReviewStore>> {
        match self {
            Self::Nats { js, replicas, .. } => ReviewStore::open(js, *replicas, policy).await,
            Self::Files { store, .. } => ReviewStore::open_files(store, policy)
                .with_context(|| store_dir_error(store.root())),
        }
    }

    /// Also starts the background check of the NATS plan stores. `max_file_bytes` bounds each
    /// file of a file plan.
    pub(super) fn plans(&self, max_file_bytes: usize) -> anyhow::Result<Plans> {
        match self {
            Self::Nats { js, .. } => {
                tokio::spawn(probe_plan_stores((**js).clone()));
                Ok(Plans {
                    source: Arc::new(NatsPlanSource::new((**js).clone())),
                    files: None,
                })
            }
            Self::Files { store, plan_roots } => {
                let files = FilePlans::open(store, max_file_bytes)
                    .with_context(|| store_dir_error(store.root()))?;
                let files = Arc::new(files);
                Ok(Plans {
                    source: Arc::new(FilePlanSource::within(files.clone(), plan_roots.clone())),
                    files: Some(files),
                })
            }
        }
    }
}

/// The context for a failure to open `dir` or anything in it.
fn store_dir_error(dir: &Path) -> String {
    format!(
        "open review store directory {} (--store-dir, HARNX_REVIEW_STORE_DIR)",
        dir.display()
    )
}
