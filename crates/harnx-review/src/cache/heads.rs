// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Cache;
use crate::git::Supervision;
use crate::{
    error::{Error, Result},
    model::Repository,
};
use std::{collections::BTreeMap, path::Path};

use super::publication::{PUBLISHED, TRACKING};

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

    /// Publishes a fetched inventory: tracking refs, and for a managed clone (`supervision`
    /// set) the proof roots, which only ever grow. Objects must already be fetched.
    pub(super) async fn publish_heads(
        &self,
        path: &Path,
        heads: &BTreeMap<String, String>,
        tips: &[&str],
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
        self.prune_tracking(path, heads, supervision).await?;
        let mut updates = String::new();
        for (branch, oid) in heads {
            updates.push_str(&format!("update {TRACKING}{branch}\0{oid}\0\0"));
        }
        // Publish tracking refs and proofs together. An extra object in a pack or an
        // interrupted fetch cannot by itself make a SHA readable as a pushed commit.
        let roots = if supervision.is_some() { tips } else { &[] };
        self.publish_roots(path, updates, roots, supervision).await
    }

    async fn prune_tracking(
        &self,
        path: &Path,
        heads: &BTreeMap<String, String>,
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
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
            self.update_refs(path, &deletes, supervision).await?;
        }
        Ok(())
    }

    pub(super) async fn publish_roots(
        &self,
        path: &Path,
        mut updates: String,
        tips: &[&str],
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
        for oid in tips {
            updates.push_str(&format!("update {PUBLISHED}{oid}\0{oid}\0\0"));
        }
        if updates.is_empty() {
            return Ok(());
        }
        self.update_refs(path, &updates, supervision).await
    }

    async fn update_refs(
        &self,
        path: &Path,
        transaction: &str,
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
        // Keep publication growth bounded by publication_size, independent of repo config.
        // `committer.*` outranks `user.*`, so only the former fixes the reflog identity.
        let args = [
            "-c",
            "core.logAllRefUpdates=false",
            "-c",
            "committer.name=harnx-review",
            "-c",
            "committer.email=cache@localhost",
            "update-ref",
            "--no-deref",
            "--stdin",
            "-z",
        ];
        let input = Some(transaction.as_bytes());
        match supervision {
            Some(supervision) => {
                self.git
                    .run_held(Some(path), &args, None, None, input, supervision)
                    .await
            }
            None => {
                self.git
                    .run_with_input(Some(path), &args, None, None, input)
                    .await
            }
        }?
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

/// Distinct tip OIDs of an inventory, sorted.
pub(super) fn tips(heads: &BTreeMap<String, String>) -> Vec<&str> {
    let mut tips: Vec<_> = heads.values().map(String::as_str).collect();
    tips.sort_unstable();
    tips.dedup();
    tips
}
