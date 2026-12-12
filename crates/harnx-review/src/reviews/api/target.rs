// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    error::{Error, Result},
    model::{ReviewTarget, Source},
};
use axum::{
    extract::{FromRequestParts, Path, Query},
    http::request::Parts,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ReviewPath {
    repo_id: u64,
    head: String,
    comment_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewQuery {
    source: Option<Source>,
    mapping: Option<String>,
    fingerprint: Option<String>,
    pub generation: Option<String>,
}
pub(crate) struct ReviewRoute {
    pub target: ReviewTarget,
    pub comment_id: Option<String>,
    pub generation: Option<String>,
}
impl ReviewRoute {
    pub fn comment(&self) -> Result<&str> {
        self.comment_id
            .as_deref()
            .ok_or_else(|| Error::invalid("comment id required"))
    }
    pub fn generation(&self) -> Result<&str> {
        self.generation
            .as_deref()
            .ok_or_else(|| Error::invalid("generation query required"))
    }
}
impl<S: Send + Sync> FromRequestParts<S> for ReviewRoute {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let Path(path) = Path::<ReviewPath>::from_request_parts(parts, state)
            .await
            .map_err(|_| Error::invalid("invalid review path"))?;
        let Query(query) = Query::<ReviewQuery>::from_request_parts(parts, state)
            .await
            .map_err(|_| Error::invalid("invalid review query"))?;
        let target = match (query.source, query.mapping, query.fingerprint) {
            (None | Some(Source::Github), None, None) => ReviewTarget::Commit {
                repo_id: path.repo_id,
                head_sha: path.head,
            },
            (Some(Source::Local), None, None) => ReviewTarget::LocalCommit {
                repo_id: path.repo_id,
                head_sha: path.head,
            },
            (None | Some(Source::Local), Some(mapping), Some(fingerprint)) => {
                ReviewTarget::Worktree {
                    repo_id: path.repo_id,
                    head_sha: path.head,
                    mapping,
                    fingerprint,
                }
            }
            _ => {
                return Err(Error::invalid(
                    "invalid review source, mapping or fingerprint",
                ))
            }
        };
        super::super::validation::target_parts(&target)?;
        if let Some(id) = &path.comment_id {
            super::super::validation::generation_id(id)?;
        }
        if let Some(generation) = &query.generation {
            super::super::validation::generation_id(generation)?;
        }
        Ok(Self {
            target,
            comment_id: path.comment_id,
            generation: query.generation,
        })
    }
}
