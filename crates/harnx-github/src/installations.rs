// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-repository GitHub App installation lookup.
//!
//! Without a configured installation id, each repository's installation is looked up
//! with the App JWT. Bindings are positive-only and expire; a miss is never cached, so
//! a newly installed repository works on the next request.

use crate::{policy::Bucket, secret::Secret};

mod bindings;
mod lookup;
mod slots;

pub(crate) use bindings::InstallationBindings;
pub(crate) use slots::{CachedToken, TokenSlots};

/// The repository a backend credential is for. A supplied token, a PAT backend and an
/// App with a configured installation id ignore it.
#[derive(Clone, Copy, Debug)]
pub enum RepoContext<'a> {
    /// Name-first flows. Resolved with the documented `/repos/{owner}/{repo}/installation`.
    ByName { owner: &'a str, name: &'a str },
    /// Immutable-id flows. Served from the binding cache, else `/repositories/{id}/installation`.
    ById(u64),
    /// A repository already verified by id and name; resolved like `ById`.
    Repository {
        id: u64,
        owner: &'a str,
        name: &'a str,
    },
}

/// A backend or supplied credential, and where it came from.
#[derive(Clone, Debug)]
pub struct Credential {
    secret: Secret,
    installation: Option<u64>,
    source: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// The token backend: nothing to evict or re-resolve.
    Token,
    /// A token the caller passed in, such as a browser user's.
    Supplied,
    /// Configured installation id.
    Fixed,
    /// Looked up for this repository; `cached` when the binding came from the cache.
    Resolved { cached: bool },
}

impl Credential {
    /// Wrap a caller's own token. It is used as-is: never evicted, never retried.
    pub fn supplied(secret: Secret) -> Self {
        Self {
            secret,
            installation: None,
            source: Source::Supplied,
        }
    }
    pub(crate) fn token(secret: Secret) -> Self {
        Self {
            secret,
            installation: None,
            source: Source::Token,
        }
    }
    pub(crate) fn fixed(secret: Secret, installation: u64) -> Self {
        Self {
            secret,
            installation: Some(installation),
            source: Source::Fixed,
        }
    }
    pub(crate) fn resolved(secret: Secret, installation: u64, cached: bool) -> Self {
        Self {
            secret,
            installation: Some(installation),
            source: Source::Resolved { cached },
        }
    }
    pub fn secret(&self) -> &Secret {
        &self.secret
    }
    /// The App installation whose token this is.
    pub fn installation(&self) -> Option<u64> {
        self.installation
    }
    /// The rate-limit bucket requests with this credential draw from.
    pub fn bucket(&self) -> Bucket {
        match (self.source, self.installation) {
            (Source::Supplied, _) => Bucket::Supplied,
            (_, Some(installation)) => Bucket::Installation(installation),
            (_, None) => Bucket::Token,
        }
    }
    /// Installation looked up for this repository, which the caller may bind to a verified
    /// repository with `Github::confirm_installation`.
    pub fn resolved_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { .. } => self.installation,
            _ => None,
        }
    }
    /// Installation just looked up (not from the cache) for this repository.
    pub(crate) fn fresh_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { cached: false } => self.installation,
            _ => None,
        }
    }
    /// Installation from a cached binding, which may be stale (transfer, uninstall); a
    /// fresh lookup is not retried.
    pub(crate) fn cached_installation(&self) -> Option<u64> {
        match self.source {
            Source::Resolved { cached: true } => self.installation,
            _ => None,
        }
    }
}
