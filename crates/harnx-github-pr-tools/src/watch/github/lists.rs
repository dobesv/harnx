// SPDX-License-Identifier: MIT OR Apache-2.0

//! Paged list reads: `page=1,2,…` until the first short page, every page conditional.
//! `Link` headers are never followed. A page over the body cap restarts the list with
//! `per_page` halved (100 → 50 → 25 → 10).

use super::{
    cache::{Body, Tick},
    read::{ReadError, Reader},
};
use crate::pr_ref::PrRef;
use harnx_github::Credential;
use serde::de::DeserializeOwned;
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};
use url::Url;

const PAGE_SIZES: [u32; 4] = [100, 50, 25, 10];
/// Pages read before a list is treated as broken (10,000 items at 100 per page).
const MAX_PAGES: u32 = 100;

/// The five lists a snapshot reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ListKind {
    CheckRuns,
    Statuses,
    IssueComments,
    ReviewComments,
    Reviews,
}

impl ListKind {
    fn url(self, reader: &Reader, pr: &PrRef, sha: &str) -> Url {
        let number = pr.number.to_string();
        let (parent, id, leaf) = match self {
            Self::CheckRuns => ("commits", sha, "check-runs"),
            Self::Statuses => ("commits", sha, "statuses"),
            Self::IssueComments => ("issues", number.as_str(), "comments"),
            Self::ReviewComments => ("pulls", number.as_str(), "comments"),
            Self::Reviews => ("pulls", number.as_str(), "reviews"),
        };
        let mut url = reader
            .github
            .api_url(&["repos", &pr.owner, &pr.repo, parent, id, leaf]);
        if self == Self::CheckRuns {
            url.query_pairs_mut().append_pair("filter", "all");
        }
        url
    }
}

/// Page sizes in use, per pull request and list. A list only ever shrinks (for the
/// life of the process) after a page over the cap.
#[derive(Debug, Default)]
pub(super) struct PageSizes {
    sizes: Mutex<HashMap<(PrRef, ListKind), u32>>,
}

impl PageSizes {
    fn current(&self, pr: &PrRef, kind: ListKind) -> u32 {
        let sizes = self.sizes.lock().unwrap_or_else(PoisonError::into_inner);
        sizes
            .get(&(pr.clone(), kind))
            .copied()
            .unwrap_or(PAGE_SIZES[0])
    }

    /// The next smaller size after `size`, remembered; `None` at the smallest. Fetches
    /// share these sizes, so a fetch that read a stale larger size never regrows one
    /// another fetch already shrank: the stored size only goes down.
    fn halve(&self, pr: &PrRef, kind: ListKind, size: u32) -> Option<u32> {
        let smaller = PAGE_SIZES.into_iter().find(|s| *s < size)?;
        let mut sizes = self.sizes.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = sizes.entry((pr.clone(), kind)).or_insert(smaller);
        *stored = (*stored).min(smaller);
        Some(*stored)
    }
}

/// What one list read needs.
pub(super) struct ListRead<'a> {
    pub reader: &'a Reader,
    pub sizes: &'a PageSizes,
    pub tick: &'a Tick,
    pub credential: &'a Credential,
    pub pr: &'a PrRef,
    pub sha: &'a str,
}

impl ListRead<'_> {
    /// Every item of `kind`, decoded with `decode` page by page.
    pub(super) async fn all<T>(
        &self,
        kind: ListKind,
        decode: fn(&[u8]) -> serde_json::Result<Vec<T>>,
    ) -> Result<Vec<T>, ReadError> {
        let mut per_page = self.sizes.current(self.pr, kind);
        loop {
            match self.pages(kind, per_page, decode).await {
                Err(ReadError::TooLarge(url)) => {
                    per_page = self.sizes.halve(self.pr, kind, per_page).ok_or_else(|| {
                        log::warn!("PR watch: a {per_page}-item page is over the cap: {url}");
                        ReadError::TooLarge(url)
                    })?;
                }
                result => return result,
            }
        }
    }

    async fn pages<T>(
        &self,
        kind: ListKind,
        per_page: u32,
        decode: fn(&[u8]) -> serde_json::Result<Vec<T>>,
    ) -> Result<Vec<T>, ReadError> {
        let base = kind.url(self.reader, self.pr, self.sha);
        let mut items = Vec::new();
        for page in 1..=MAX_PAGES {
            let url = page_url(&base, per_page, page);
            let shown = url.to_string();
            let body: Body = self.reader.read(self.tick, self.credential, url).await?;
            let batch = decode(&body)
                .map_err(|e| ReadError::Permanent(format!("malformed body from {shown}: {e}")))?;
            let full = batch.len() >= per_page as usize;
            items.extend(batch);
            if !full {
                return Ok(items);
            }
        }
        Err(ReadError::Permanent(format!(
            "{base} has more than {MAX_PAGES} pages"
        )))
    }
}

fn page_url(base: &Url, per_page: u32, page: u32) -> Url {
    let mut url = base.clone();
    url.query_pairs_mut()
        .append_pair("per_page", &per_page.to_string())
        .append_pair("page", &page.to_string());
    url
}

/// Decode a plain JSON array.
pub(super) fn array<T: DeserializeOwned>(body: &[u8]) -> serde_json::Result<Vec<T>> {
    serde_json::from_slice(body)
}

/// Decode the check-runs envelope `{"total_count": …, "check_runs": […]}`.
pub(super) fn check_runs<T: DeserializeOwned>(body: &[u8]) -> serde_json::Result<Vec<T>> {
    #[derive(serde::Deserialize)]
    struct Envelope<T> {
        check_runs: Vec<T>,
    }
    serde_json::from_slice::<Envelope<T>>(body).map(|envelope| envelope.check_runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_halving_never_regrows_the_size() {
        let sizes = PageSizes::default();
        let pr = PrRef::new("o", "r", 7).expect("valid");
        let kind = ListKind::Reviews;
        // Two fetches both read 100; one shrinks to 50, then 25.
        assert_eq!(sizes.halve(&pr, kind, 100), Some(50));
        assert_eq!(sizes.halve(&pr, kind, 50), Some(25));
        // The other fetch's page at 100 was over the cap too: it gets 25, not 50.
        assert_eq!(sizes.halve(&pr, kind, 100), Some(25));
        assert_eq!(sizes.current(&pr, kind), 25);
        assert_eq!(sizes.halve(&pr, kind, 10), None);
        assert_eq!(sizes.current(&pr, ListKind::Statuses), 100);
    }
}
