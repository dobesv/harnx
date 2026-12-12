// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Cache;
use crate::{
    error::{Error, Result},
    model::Repository,
};
use std::{collections::BTreeMap, path::Path};

const TRACKING: &str = "refs/remotes/origin/";
const PUBLISHED: &str = "refs/harnx-review/published/";

impl Cache {
    pub(super) async fn head_inventory(
        &self,
        repo: &Repository,
    ) -> Result<BTreeMap<String, String>> {
        let heads = self.github.published_heads(repo).await?;
        if heads.is_empty() {
            return Err(Error::unavailable());
        }
        Ok(heads)
    }

    pub(super) async fn fetch_heads(
        &self,
        path: &Path,
        repo: &Repository,
        heads: &BTreeMap<String, String>,
        managed: bool,
    ) -> Result<()> {
        let mut tips: Vec<_> = heads.values().map(String::as_str).collect();
        tips.sort_unstable();
        tips.dedup();
        self.fetch(path, repo, &tips, managed).await?;
        self.prune_tracking(path, heads).await?;
        let mut updates = String::new();
        for (branch, oid) in heads {
            updates.push_str(&format!("update {TRACKING}{branch}\0{oid}\0\0"));
        }
        // Publish tracking refs and proofs together. An extra object in a pack or an
        // interrupted fetch cannot by itself make a SHA readable as a pushed commit.
        self.publish_roots(path, updates, if managed { &tips } else { &[] })
            .await
    }

    async fn prune_tracking(&self, path: &Path, heads: &BTreeMap<String, String>) -> Result<()> {
        let previous = self
            .git
            .run(
                Some(path),
                &["for-each-ref", "--format=%(refname)%09%(symref)", TRACKING],
                None,
                None,
            )
            .await?
            .checked()?;
        let mut deletes = String::new();
        for line in previous.text()?.lines() {
            let (reference, symbolic) = line.split_once('\t').ok_or_else(Error::internal)?;
            let branch = reference
                .strip_prefix(TRACKING)
                .ok_or_else(Error::internal)?;
            if symbolic.is_empty() && !heads.contains_key(branch) {
                deletes.push_str(&format!("delete {reference}\0\0"));
            }
        }
        // Git's files backend cannot delete `topic` and create `topic/new` in
        // one transaction. Removing stale labels doesn't remove their published roots.
        if !deletes.is_empty() {
            self.update_refs(path, &deletes).await?;
        }
        Ok(())
    }

    pub(super) async fn publish_roots(
        &self,
        path: &Path,
        mut updates: String,
        tips: &[&str],
    ) -> Result<()> {
        for oid in tips {
            updates.push_str(&format!("update {PUBLISHED}{oid}\0{oid}\0\0"));
        }
        self.update_refs(path, &updates).await
    }

    async fn update_refs(&self, path: &Path, transaction: &str) -> Result<()> {
        self.git
            .run_with_input(
                Some(path),
                &["update-ref", "--no-deref", "--stdin", "-z"],
                None,
                None,
                Some(transaction.as_bytes()),
            )
            .await?
            .checked()?;
        Ok(())
    }

    pub(super) async fn was_published(&self, path: &Path, oid: &str) -> Result<bool> {
        let refs = self
            .git
            .run(
                Some(path),
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "--count=1",
                    &format!("--contains={oid}"),
                    PUBLISHED,
                ],
                None,
                None,
            )
            .await?
            .checked()?;
        Ok(!refs.stdout.is_empty())
    }
}
