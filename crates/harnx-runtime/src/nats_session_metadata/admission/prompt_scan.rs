//! Finding the newest prompt in a session's log that an invocation owns.
//!
//! A prompt belongs to invocation X when its id is X, or when its binding
//! names X and X's admission record exists. That is all
//! [`SessionMetadataStore::prompt_admission`] can resolve to: `admission`
//! refuses a record whose invocation differs from its key, and a binding
//! never changes once its prompt has a row. So the scan reads each prompt's
//! binding and X's own record once, rather than every prompt's binding and the
//! record it names. A corrupt record of some other invocation therefore no longer
//! fails the scan, since the scan never reads it.
//!
//! A fresh invocation owns no earlier prompt, so its scan reads every binding
//! in the log. The reads go out newest first, in batches that double from one
//! up to [`MAX_PARALLEL_BINDING_READS`]: a scan whose newest prompt matches,
//! the usual case for a running invocation, still costs one read, and a full
//! scan costs a few round trips instead of one per prompt. Results are judged
//! in order as they arrive, so a read after the first match, or its failure,
//! never changes the answer, and a match doesn't wait for older reads.
use super::{AdmissionView, InvocationAdmission};
use crate::nats_session_metadata::SessionMetadataStore;
use anyhow::Result;
use futures_util::stream::{FuturesOrdered, StreamExt};

const MAX_PARALLEL_BINDING_READS: usize = 32;

impl SessionMetadataStore {
    pub(crate) async fn invocation_prompt_seq_view(
        &self,
        storage: &str,
        id: &str,
        view: AdmissionView<'_>,
    ) -> Result<Option<u64>> {
        let candidates = view.candidates()?;
        let mut owner = OwnerRecord {
            store: self,
            storage,
            id,
            read: None,
        };
        let mut rest = candidates.as_slice();
        let mut batch = 1;
        while !rest.is_empty() {
            let (now, later) = rest.split_at(batch_len(rest, id, batch));
            if let Some(seq) = self.first_owned(storage, now, &mut owner).await? {
                return Ok(Some(seq));
            }
            rest = later;
            batch = (batch * 2).min(MAX_PARALLEL_BINDING_READS);
        }
        // Removing or editing the root prompt does not remove its admission or
        // mint a fresh run. Keep the immutable raw root binding as a fallback.
        let fixed = owner
            .owner_admission()
            .await?
            .and_then(|a| a.fixed_ticket.as_ref());
        Ok(view.root(id, fixed.map(|ticket| ticket.prompt_id())))
    }

    /// The first of `batch`, in order, that `owner`'s invocation owns.
    async fn first_owned(
        &self,
        storage: &str,
        batch: &[(u64, String)],
        owner: &mut OwnerRecord<'_>,
    ) -> Result<Option<u64>> {
        let id = owner.id;
        let mut bindings: FuturesOrdered<_> = batch
            .iter()
            .map(|(_, prompt)| async move {
                if prompt == id {
                    Ok(None)
                } else {
                    self.prompt_admission_binding(storage, prompt).await
                }
            })
            .collect();
        for (seq, prompt) in batch {
            let Some(binding) = bindings.next().await else {
                break;
            };
            let binding = binding?;
            if prompt == id
                || (binding.as_deref() == Some(id) && owner.owner_admission().await?.is_some())
            {
                return Ok(Some(*seq));
            }
        }
        Ok(None)
    }
}

/// How many of `rest` the next batch reads: up to `size`, ending at the
/// first prompt whose id is the invocation's, which matches without a read.
fn batch_len(rest: &[(u64, String)], id: &str, size: usize) -> usize {
    let size = size.min(rest.len());
    rest[..size]
        .iter()
        .position(|(_, prompt)| prompt == id)
        .map_or(size, |own| own + 1)
}

/// The scanned invocation's admission record, read the first time it's needed.
struct OwnerRecord<'a> {
    store: &'a SessionMetadataStore,
    storage: &'a str,
    id: &'a str,
    read: Option<Option<InvocationAdmission>>,
}

impl<'a> OwnerRecord<'a> {
    async fn owner_admission(&mut self) -> Result<Option<&InvocationAdmission>> {
        if self.read.is_none() {
            self.read = Some(self.store.admission(self.storage, self.id).await?);
        }
        Ok(self.read.as_ref().and_then(Option::as_ref))
    }
}

#[cfg(test)]
#[path = "prompt_scan_tests.rs"]
mod tests;
