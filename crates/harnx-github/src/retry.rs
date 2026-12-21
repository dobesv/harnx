// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    client::Github,
    error::Error,
    installations::{Credential, RepoContext},
};
use std::future::Future;

/// What `with_credential` needs to know about an operation's error. Callers that decode
/// responses into their own error type implement it; `Error` implements it for callers
/// that use this crate's errors directly.
pub trait RetryableError: From<Error> {
    /// The credential was rejected (HTTP 401).
    fn is_unauthorized(&self) -> bool;
    /// GitHub's plain 404 for the repository: the credential can't see it.
    fn is_repository_not_found(&self) -> bool;
}

impl RetryableError for Error {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }

    fn is_repository_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }
}

// qual:allow(coupling, oi) reason: "The credential retry loop extends Github by concern, the way harnx-review split its client; client.rs holds the struct."
impl Github {
    /// Run `operation` with a credential for `repo`. A supplied credential (for example
    /// `Credential::supplied`) is used once and never falls back to the backend. A backend
    /// 401 evicts that installation's token and retries the entire operation once, so a
    /// multi-request operation can't span credentials; a second 401 is `Error::Forbidden`.
    /// A plain 404 with a cached repository → installation binding re-resolves the
    /// installation and retries once. On success, an installation looked up by id for a
    /// verified repository is bound (`confirm_credential`).
    pub async fn with_credential<T, E, F>(
        &self,
        supplied: Option<&Credential>,
        repo: RepoContext<'_>,
        operation: impl Fn(Credential) -> F,
    ) -> Result<T, E>
    where
        E: RetryableError,
        F: Future<Output = Result<T, E>>,
    {
        if let Some(credential) = supplied {
            return operation(credential.clone()).await;
        }
        let (mut refreshed, mut re_resolved) = (false, false);
        loop {
            let credential = self.scoped_credential(repo).await?;
            let error = match operation(credential.clone()).await {
                Err(error) => error,
                result => {
                    self.confirm_credential(&credential, repo);
                    return result;
                }
            };
            if error.is_unauthorized() {
                if refreshed {
                    return Err(Error::Forbidden.into());
                }
                refreshed = true;
                self.evict_token(&credential).await;
            } else if let Some(installation) = credential
                .cached_installation()
                .filter(|_| !re_resolved && error.is_repository_not_found())
            {
                re_resolved = true;
                self.installations.forget(repo, installation);
            } else {
                return Err(error);
            }
        }
    }
}
