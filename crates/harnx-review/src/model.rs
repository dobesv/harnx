// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoName {
    pub owner: String,
    pub name: String,
}

impl RepoName {
    pub fn new(owner: &str, name: &str) -> Result<Self> {
        for value in [owner, name] {
            if value.is_empty()
                || value.len() > policy::REPO_COMPONENT_BYTES
                || value.starts_with('.')
                || value.ends_with(".git")
                || !value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            {
                return Err(Error::invalid("invalid GitHub owner/repository"));
            }
        }
        Ok(Self {
            owner: owner.into(),
            name: name.into(),
        })
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    pub fn validate(&self) -> Result<()> {
        Self::new(&self.owner, &self.name).map(|_| ())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Repository {
    pub id: u64,
    pub name: RepoName,
    pub default_branch: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Github,
    Local,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareRequest {
    pub repo: RepoName,
    #[serde(default)]
    pub repo_id: Option<u64>,
    pub base: Option<String>,
    #[serde(default)]
    pub merge_base_sha: Option<String>,
    pub head: String,
    #[serde(default)]
    pub source: Source,
    /// Optional original branch labels when reopening an immutable compare URL.
    #[serde(default)]
    pub base_label: Option<String>,
    #[serde(default)]
    pub head_label: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreePin {
    pub mapping: String,
    pub fingerprint: String,
}

/// Untrusted locator: every read rechecks repository identity, commits, merge base and file ids.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub repo: Repository,
    pub source: Source,
    pub base_sha: String,
    pub head_sha: String,
    pub merge_base_sha: String,
    pub worktree: Option<WorktreePin>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    pub status: String,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub old_id: Option<String>,
    pub new_id: Option<String>,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub binary: bool,
    pub large: bool,
}

impl FileEntry {
    pub fn same_anchor(&self, other: &Self) -> bool {
        self.old_path == other.old_path
            && self.new_path == other.new_path
            && self.old_id == other.old_id
            && self.new_id == other.new_id
            && self.old_mode == other.old_mode
            && self.new_mode == other.new_mode
    }

    pub fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BranchContext {
    pub base: Option<String>,
    pub head: Option<String>,
    pub remote_head_matches_pin: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PrLinks {
    pub pull_request: Option<PullRequest>,
    pub open_url: Option<String>,
    pub unavailable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    /// GitHub-sourced comparison; only this namespace is visible to machines.
    Commit {
        repo_id: u64,
        head_sha: String,
    },
    LocalCommit {
        repo_id: u64,
        head_sha: String,
    },
    Worktree {
        repo_id: u64,
        mapping: String,
        head_sha: String,
        fingerprint: String,
    },
    /// A harnx plan, reviewed through a tokenized link in either mode. `plan_url` is the
    /// canonical plan index URL (`cid:plan:<agent>/<session>/<slug>`, no `/tasks/` or
    /// `/notes/` suffix).
    Plan {
        plan_url: String,
    },
}

impl Snapshot {
    pub fn review_target(&self) -> ReviewTarget {
        match (&self.worktree, self.source) {
            (Some(pin), _) => ReviewTarget::Worktree {
                repo_id: self.repo.id,
                mapping: pin.mapping.clone(),
                head_sha: self.head_sha.clone(),
                fingerprint: pin.fingerprint.clone(),
            },
            (None, Source::Local) => ReviewTarget::LocalCommit {
                repo_id: self.repo.id,
                head_sha: self.head_sha.clone(),
            },
            (None, Source::Github) => ReviewTarget::Commit {
                repo_id: self.repo.id,
                head_sha: self.head_sha.clone(),
            },
        }
    }
}

/// A comparison pinned from the GitHub API alone, enough to open a review and link to it.
#[derive(Clone, Debug)]
pub struct LinkedComparison {
    pub snapshot: Snapshot,
    pub target: ReviewTarget,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comparison {
    pub snapshot: Snapshot,
    pub target: ReviewTarget,
    pub files: Vec<FileEntry>,
    pub url: String,
    pub branches: BranchContext,
    pub pr: PrLinks,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRequest {
    pub snapshot: Snapshot,
    pub file: FileEntry,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileContent {
    pub file: FileEntry,
    pub old_content: Option<String>,
    pub new_content: Option<String>,
    pub patch: Option<String>,
    pub placeholder: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Old,
    New,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quote {
    pub side: Side,
    pub start: u32,
    pub end: u32,
    pub text: String,
    pub blob_id: String,
}

mod validation;
pub use validation::{is_oid, validate_branch_label, validate_path, validate_ref};
