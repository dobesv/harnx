// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    conflict, digest,
    model::{PutViewed, ViewedState, ViewedVersion, ViewedWithReview},
    storage::ReviewBucket,
    validation, ReviewStore,
};
use crate::{
    error::{Error, Result},
    model::ReviewTarget,
};
use async_nats::jetstream::kv;

impl ReviewStore {
    pub(super) fn viewed_key(target: &ReviewTarget, generation: &str, user: u64) -> Result<String> {
        validation::generation_id(generation)?;
        Ok(format!(
            "v.{}.{}.{}",
            validation::target_key(target)?,
            generation,
            digest(&user)?
        ))
    }
    /// Viewed state with the review version from the final generation fence of the same read.
    pub async fn read_viewed(
        &self,
        target: &ReviewTarget,
        generation: &str,
        user: u64,
    ) -> Result<ViewedWithReview> {
        let (review, viewed) = self
            .read_viewed_with_review(target, generation, user)
            .await?;
        Ok(ViewedWithReview { viewed, review })
    }
    pub(super) async fn read_viewed_with_review(
        &self,
        target: &ReviewTarget,
        generation: &str,
        user: u64,
    ) -> Result<(super::model::ReviewVersion, ViewedVersion)> {
        self.require(target, generation).await?;
        let key = Self::viewed_key(target, generation, user)?;
        let entry = self.viewed.entry(&key).await?;
        let version = decode_viewed(&self.viewed, entry.as_ref(), generation, user)?;
        // Return the final generation fence, not a review read from before the viewed lookup.
        let review = self.require(target, generation).await?;
        Ok((review, version))
    }
    pub async fn put_viewed(
        &self,
        target: &ReviewTarget,
        user: u64,
        request: &PutViewed,
    ) -> Result<ViewedVersion> {
        self.require(target, &request.generation).await?;
        let file_key = validation::viewed_file(&request.file)?;
        let key = Self::viewed_key(target, &request.generation, user)?;
        let entry = self.viewed.entry(&key).await?;
        let mut version = decode_viewed(&self.viewed, entry.as_ref(), &request.generation, user)?;
        update_viewed(&mut version, request, file_key)?;
        self.require(target, &request.generation).await?;
        version.revision = self
            .viewed
            .write(&key, &version.viewed, entry.map_or(0, |e| e.revision))
            .await?;
        // No cross-key transaction is claimed. A late write can only reach the old generation's key.
        self.require(target, &request.generation).await?;
        Ok(version)
    }
}
fn decode_viewed(
    bucket: &ReviewBucket,
    entry: Option<&kv::Entry>,
    generation: &str,
    user: u64,
) -> Result<ViewedVersion> {
    if let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) {
        let viewed: ViewedState = bucket.decode(entry)?;
        if viewed.generation != generation || viewed.github_user_id != user {
            return Err(super::unavailable());
        }
        Ok(ViewedVersion {
            revision: entry.revision,
            viewed,
        })
    } else {
        Ok(ViewedVersion {
            revision: 0,
            viewed: ViewedState {
                generation: generation.into(),
                github_user_id: user,
                files: Default::default(),
            },
        })
    }
}
fn update_viewed(version: &mut ViewedVersion, request: &PutViewed, key: String) -> Result<()> {
    if version.revision != request.expected_revision {
        return Err(conflict());
    }
    if request.file.viewed || request.file.collapsed {
        version.viewed.files.insert(key, request.file.clone());
    } else {
        version.viewed.files.remove(&key);
    }
    if version.viewed.files.len() > validation::VIEWED_FILES {
        return Err(Error::limit(
            "viewed state has 2000 files; clear old viewed/collapsed entries",
        ));
    }
    Ok(())
}
