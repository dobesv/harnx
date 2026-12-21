// SPDX-License-Identifier: MIT OR Apache-2.0

//! The stored watches registration reads and writes.

use super::Registrant;
use crate::tools::{fail, ToolDeps};
use harnx_blob_store::pr_watches::{PrWatch, Registered, Registration, StoredPrWatch, WriteError};
use harnx_toolset::ToolInvokeError;

impl ToolDeps {
    /// This session incarnation's live record under `registration`'s key, if any.
    /// An expired record that the poller hasn't swept yet counts as absent, the
    /// same as in [`Self::other_watch_of_pull`]; storing over it replaces it.
    pub(super) async fn own_record(
        &self,
        who: &Registrant,
        registration: &Registration,
    ) -> Result<Option<StoredPrWatch>, ToolInvokeError> {
        let key = PrWatch::from(registration.clone()).key();
        let stored = self
            .watches
            .get(&key)
            .await
            .map_err(|error| fail(format!("unavailable: reading the watch: {error:#}")))?;
        Ok(stored.filter(|stored| who.owns(&stored.watch)))
    }

    /// Another live watch of this session bound to `registration`'s pull request,
    /// unless one already lives under `registration`'s own key.
    pub(super) async fn other_watch_of_pull(
        &self,
        who: &Registrant,
        registration: &Registration,
    ) -> Result<Option<StoredPrWatch>, ToolInvokeError> {
        let Some(number) = registration.number else {
            return Ok(None);
        };
        let key = PrWatch::from(registration.clone()).key();
        let watches = self
            .watches
            .list_for_session(&who.caller.storage_key)
            .await
            .map_err(|error| fail(format!("unavailable: listing watches: {error:#}")))?;
        let same_pull: Vec<StoredPrWatch> = watches
            .into_iter()
            .filter(|stored| {
                let watch = &stored.watch;
                who.owns(watch)
                    && watch.number == Some(number)
                    && watch.owner.eq_ignore_ascii_case(&registration.owner)
                    && watch.repo.eq_ignore_ascii_case(&registration.repo)
            })
            .collect();
        if same_pull.iter().any(|stored| stored.watch.key() == key) {
            return Ok(None);
        }
        Ok(same_pull.into_iter().next())
    }

    /// Upsert `registration`, mapping store failures to tool errors.
    pub(super) async fn store(
        &self,
        registration: &Registration,
    ) -> Result<Registered, ToolInvokeError> {
        self.watches
            .upsert_registration(registration)
            .await
            .map_err(|error| match error {
                WriteError::Conflict => {
                    fail("conflict: the watch changed while registering; try again")
                }
                WriteError::Unavailable(error) => {
                    fail(format!("unavailable: storing the watch: {error:#}"))
                }
            })
    }
}
