// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    auth::RepoAccess,
    error::{Error, Result},
    model::{RepoName, Repository},
    Service,
};

impl Service {
    /// Backend-authorized repository for `locator` at `reference`.
    ///
    /// With only an id, this is the backend authorization the service always ran. With the
    /// gate's proof, the proof must be for the id the caller expects and the exact ref the
    /// service would have probed; a mismatch is rejected like an id mismatch, never repaired by
    /// a backend-only probe, because that wouldn't show the user or machine side authorized the
    /// other target. A locator name other than the proof's canonical name (GitHub compares
    /// names case-insensitively) is re-authorized by name as before and must resolve to the
    /// proof's id, so a redirecting rename passes and a reused old name doesn't.
    ///
    /// No current route can send a proof for another ref: each one hands its gate the same ref
    /// it later passes here (the file, snapshot and open routes use the snapshot's head, compare
    /// and machine url use the request's head, and comment create first requires the locator's
    /// target, head included, to equal the route's). The ref check stays so a future route that
    /// gets this wrong fails closed; `review_proof::proof_for_another_ref_is_refused_at_the_http_boundary`
    /// drives it over HTTP with a gate that asks `Auth` about another ref.
    pub(super) async fn backend_repository(
        &self,
        access: RepoAccess<'_>,
        locator: &RepoName,
        reference: &str,
    ) -> Result<Repository> {
        let proof = match access {
            RepoAccess::Checked(_) => return self.github.authorize(locator, Some(reference)).await,
            RepoAccess::Proven(proof) => proof,
        };
        if let Some(repo) = proof.covers(locator, reference)? {
            return Ok(repo);
        }
        let repo = self.github.authorize(locator, Some(reference)).await?;
        if repo.id != proof.repository().id {
            return Err(Error::forbidden());
        }
        Ok(repo)
    }
}
