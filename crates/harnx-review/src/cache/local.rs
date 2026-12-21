// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Cache, CacheHandle, Entry};
use crate::{
    error::{Error, Result},
    model::{RepoName, Repository},
};
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

impl Cache {
    pub(super) async fn local_handle(
        &self,
        repo: &Repository,
        entry: Arc<Entry>,
        guard: OwnedMutexGuard<()>,
    ) -> Result<CacheHandle> {
        let local = self
            .config
            .local_repos
            .iter()
            .find(|local| local.repo == repo.name)
            .ok_or_else(|| Error::invalid("repository has no configured local mapping"))?;
        if local.expected_id != repo.id {
            return Err(Error::forbidden());
        }
        let path = if local.path.is_absolute() {
            local.path.clone()
        } else {
            self.config
                .local_root
                .as_ref()
                .ok_or_else(|| Error::invalid("relative local mapping requires local-root"))?
                .join(&local.path)
        };
        let path = tokio::fs::canonicalize(path)
            .await
            .map_err(|_| Error::internal())?;
        if let Some(root) = &self.config.local_root {
            let root = tokio::fs::canonicalize(root)
                .await
                .map_err(|_| Error::internal())?;
            if !path.starts_with(root) {
                return Err(Error::forbidden());
            }
        }
        let top = self
            .git
            .run(Some(&path), &["rev-parse", "--show-toplevel"], None, None)
            .await?
            .checked()?;
        let actual = tokio::fs::canonicalize(top.text()?.trim())
            .await
            .map_err(|_| Error::internal())?;
        if actual != path {
            return Err(Error::invalid("local mapping must be checkout root"));
        }
        let origin = self
            .git
            .run(Some(&path), &["remote", "get-url", "origin"], None, None)
            .await?
            .checked()?;
        if normalize_origin(origin.text()?.trim()).as_ref() != Some(&repo.name) {
            return Err(Error::forbidden());
        }
        Ok(CacheHandle {
            entry,
            lease: None,
            _local_guard: Some(guard),
            path,
            local: true,
            mapping: Some(format!("{}@{}", local.repo.full_name(), local.expected_id)),
            repo_id: repo.id,
        })
    }
}

pub fn normalize_origin(value: &str) -> Option<RepoName> {
    let path = if let Some(path) = value.strip_prefix("git@github.com:") {
        path
    } else {
        let url = url::Url::parse(value).ok()?;
        if url.host_str()? != "github.com"
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.scheme(), "https" | "ssh")
            || url.password().is_some()
            || !valid_origin_user(&url)
        {
            return None;
        }
        return normalize_path(url.path().trim_start_matches('/'));
    };
    normalize_path(path)
}
fn normalize_path(path: &str) -> Option<RepoName> {
    let (owner, repo) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    RepoName::new(owner, repo).ok()
}

fn valid_origin_user(url: &url::Url) -> bool {
    url.username().is_empty() || url.scheme() == "ssh" && url.username() == "git"
}
