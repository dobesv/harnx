// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{credentials, Github, RepoContext, Secret};
use crate::{
    error::{Error, Result},
    model::{is_oid, validate_ref, Repository},
    policy,
};
use harnx_github::Credential;
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const VERIFY_COMMIT: &str = "query VerifyCommit($id: ID!) { node(id: $id) { ... on Commit { oid repository { fullDatabaseId } } } }";
const LIST_HEADS: &str =
    "query ListHeads($owner: String!, $name: String!, $first: Int!, $after: String) {
  repository(owner: $owner, name: $name) { fullDatabaseId
    refs(refPrefix: \"refs/heads/\", first: $first, after: $after) {
      nodes { name target { ... on Commit { oid } } } pageInfo { hasNextPage endCursor }
    }
  }
}";

#[derive(Deserialize)]
pub(super) struct RestCommit {
    sha: String,
    node_id: String,
}

#[derive(Deserialize)]
struct RepositoryId {
    #[serde(rename = "fullDatabaseId")]
    id: DatabaseId,
}

// GraphQL BigInt can arrive as a decimal string. Never round a repository id through f64.
#[derive(Deserialize)]
#[serde(untagged)]
enum DatabaseId {
    Number(u64),
    Decimal(String),
}
impl RepositoryId {
    fn require(&self, expected: u64) -> Result<()> {
        let id = match &self.id {
            DatabaseId::Number(id) => *id,
            DatabaseId::Decimal(s) => s.parse::<u64>().map_err(|_| Error::upstream())?,
        };
        if id != expected {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Lookup {
    node: Option<Commit>,
}
#[derive(Deserialize)]
struct Commit {
    oid: String,
    repository: RepositoryId,
}
#[derive(Deserialize)]
struct Reply<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<Value>,
}

impl Github {
    async fn graphql<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: Value,
        repo: RepoContext<'_>,
        token: Option<&Credential>,
    ) -> Result<T> {
        let result: Reply<T> = self
            .request(
                Method::POST,
                self.api_url(&["graphql"]),
                repo,
                token,
                Some(&json!({"query": query, "variables": variables})),
            )
            .await
            .map_err(|e| {
                if e.code == "ref_unavailable" {
                    Error::upstream()
                } else {
                    e
                }
            })?;
        // Partial data doesn't prove access. In particular a failed node lookup must
        // never take the missing-REST-ref fallback in authorize_with_token.
        if !result.errors.is_empty() {
            return Err(Error::upstream());
        }
        result.data.ok_or_else(Error::upstream)
    }

    /// Get a commit requires Contents:read. Resolve the *returned node*, not another
    /// lookup of the name or SHA: two repositories can have the same Git objects.
    pub(crate) async fn verified_commit(
        &self,
        repo: &Repository,
        reference: &str,
        token: Option<&Secret>,
    ) -> Result<String> {
        self.with_credential(
            credentials::supplied(token).as_ref(),
            RepoContext::Repository(repo),
            |credential| async move { self.commit_proof(repo, reference, &credential).await },
        )
        .await
    }

    async fn commit_proof(
        &self,
        repo: &Repository,
        reference: &str,
        credential: &Credential,
    ) -> Result<String> {
        let url = self.api_url(&[
            "repos",
            &repo.name.owner,
            &repo.name.name,
            "commits",
            reference,
        ]);
        let commit: RestCommit = self.get_with(url, credential).await?;
        if is_oid(reference) && commit.sha != reference {
            return Err(Error::upstream());
        }
        self.verify_node(repo, commit, credential).await
    }

    pub(super) async fn verify_node(
        &self,
        repo: &Repository,
        commit: RestCommit,
        credential: &Credential,
    ) -> Result<String> {
        if !is_oid(&commit.sha) || commit.node_id.is_empty() {
            return Err(Error::upstream());
        }
        let found: Lookup = self
            .graphql(
                VERIFY_COMMIT,
                json!({"id": commit.node_id}),
                RepoContext::Repository(repo),
                Some(credential),
            )
            .await?;
        let node = found.node.ok_or_else(Error::forbidden)?;
        node.repository.require(repo.id)?;
        if node.oid != commit.sha {
            return Err(Error::forbidden());
        }
        Ok(commit.sha)
    }

    /// Each page carries its repository's immutable id alongside its branch tips.
    pub(crate) async fn published_heads(
        &self,
        repo: &Repository,
    ) -> Result<BTreeMap<String, String>> {
        let mut heads = BTreeMap::new();
        let mut after = None;
        for _ in 0..policy::GITHUB_HEAD_PAGES {
            let page: HeadsLookup = self
                .graphql(
                    LIST_HEADS,
                    json!({"owner": repo.name.owner, "name": repo.name.name, "first": policy::GITHUB_HEADS_PER_PAGE, "after": after}),
                    RepoContext::Repository(repo),
                    None,
                )
                .await?;
            let repository = page.repository.ok_or_else(Error::forbidden)?;
            repository.identity.require(repo.id)?;
            match repository.refs.collect_into(&mut heads)? {
                None => return Ok(heads),
                next if next == after => return Err(Error::upstream()),
                next => after = next,
            }
        }
        Err(Error::limit("repository branch inventory exceeds limit"))
    }
}

#[derive(Deserialize)]
struct HeadsLookup {
    repository: Option<HeadsRepository>,
}
#[derive(Deserialize)]
struct HeadsRepository {
    #[serde(flatten)]
    identity: RepositoryId,
    refs: HeadsPage,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadsPage {
    nodes: Vec<BranchRef>,
    page_info: PageInfo,
}
#[derive(Deserialize)]
struct BranchRef {
    name: String,
    target: Target,
}
#[derive(Deserialize)]
struct Target {
    oid: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}
impl HeadsPage {
    fn collect_into(self, heads: &mut BTreeMap<String, String>) -> Result<Option<String>> {
        if self.nodes.len() > policy::GITHUB_HEADS_PER_PAGE {
            return Err(Error::upstream());
        }
        for branch in self.nodes {
            validate_ref(&branch.name).map_err(|_| Error::upstream())?;
            if !is_oid(&branch.target.oid) || heads.insert(branch.name, branch.target.oid).is_some()
            {
                return Err(Error::upstream());
            }
        }
        if self.page_info.has_next_page {
            self.page_info
                .end_cursor
                .filter(|c| !c.is_empty())
                .map(Some)
                .ok_or_else(Error::upstream)
        } else {
            Ok(None)
        }
    }
}
