//! Images a successful `bash` run shows the model (#3200).
//!
//! An inner call's image reaches the model only when its marker line, as the
//! run registered it, is a complete line of the script's final stdout. The
//! line is the opt-in: redirecting or capturing the output keeps the image
//! away. Matches are resolved to `cid:media:` links that are known to hydrate,
//! then admitted under fixed limits. Failed runs forward nothing.

use harnx_script::fs_attachments::AttachmentFetcher;
use serde_json::{json, Value};
use std::future::Future;
use tokio::time::Instant;

use crate::bash_inner::{
    is_image_mime, media::MediaStore, ImageCandidate, ImageCandidates, ImageSource,
};

/// Most images one run forwards.
pub(super) const MAX_FORWARDED_IMAGES: usize = 8;
/// Largest single image forwarded, matching `fs_read`'s image limit.
pub(super) const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// Largest total of forwarded image bytes per run.
pub(super) const MAX_TOTAL_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
/// Most pass-through links fetched per run, so rejects can't cost unbounded
/// work.
pub(super) const MAX_LINK_RESOLUTIONS: usize = 16;
/// One deadline for all of a run's link fetches and re-stores: the fetcher
/// bounds bytes, not time, and per-link waits would add up over 16 links.
/// Matches the blob store's leader-read budget.
pub(super) const LINK_RESOLUTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Registered candidates whose marker is a complete stdout line, distinct by
/// marker in first-occurrence order. When capture cut stdout short, its
/// unterminated last fragment may be a partial marker and never counts.
pub(super) fn match_markers(
    stdout: &str,
    stdout_truncated: bool,
    registry: &ImageCandidates,
) -> Vec<ImageCandidate> {
    let mut seen = std::collections::HashSet::new();
    complete_lines(stdout, stdout_truncated)
        .filter_map(|line| registry.get(line).map(|candidate| (line, candidate)))
        .filter(|(line, _)| seen.insert(*line))
        .map(|(_, candidate)| candidate.clone())
        .collect()
}

/// The lines of `stdout`, without the trailing piece after its last newline
/// when that piece is empty or an unterminated fragment capture cut short.
fn complete_lines(stdout: &str, stdout_truncated: bool) -> impl Iterator<Item = &str> {
    let complete = if stdout_truncated || stdout.ends_with('\n') {
        stdout.rfind('\n').map(|end| &stdout[..end])
    } else {
        Some(stdout)
    };
    complete.into_iter().flat_map(|text| text.split('\n'))
}

/// One image appended to the result as a `resource_link`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ForwardedImage {
    pub(super) cid: String,
    pub(super) mime: String,
    pub(super) size: u64,
}

impl ForwardedImage {
    /// The block `harnx_engine::media` turns into a provider image part.
    pub(super) fn link(&self) -> Value {
        json!({"type": "resource_link", "uri": self.cid, "mimeType": self.mime})
    }
}

/// Matched images that weren't forwarded, by reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drops {
    /// Over the count, per-image or total size limit.
    pub(super) limit: usize,
    /// Missing, not an image, unreadable, or storage unavailable.
    pub(super) invalid: usize,
    /// Past the per-run cap on pass-through link fetches.
    pub(super) resolution_cap: usize,
    /// Cut off or never fetched because the link deadline passed.
    pub(super) deadline: usize,
}

/// The images one run's stdout selected, and what became of them.
#[derive(Debug, Default)]
pub(super) struct StdoutImages {
    matched: Vec<ImageCandidate>,
    forwarded: Vec<ForwardedImage>,
    drops: Drops,
}

impl StdoutImages {
    pub(super) fn new(matched: Vec<ImageCandidate>) -> Self {
        Self {
            matched,
            ..Self::default()
        }
    }

    /// Resolve and admit the matches; pass-through links are fetched and
    /// re-stored here. A failed run resolves nothing, so its links are never
    /// fetched.
    pub(super) async fn resolve(
        &mut self,
        succeeded: bool,
        store: Option<&dyn MediaStore>,
        fetcher: Option<&dyn AttachmentFetcher>,
    ) {
        if !succeeded {
            return;
        }
        let mut admission = Admission::new(Instant::now() + LINK_RESOLUTION_TIMEOUT);
        for candidate in &self.matched {
            match candidate.source {
                ImageSource::Stored => {
                    admission.admit(stored_image(candidate));
                }
                ImageSource::PassThrough => {
                    admission.admit_link(candidate, store, fetcher).await;
                }
            }
        }
        if admission.drops.deadline > 0 {
            log::warn!(
                "bash image links: {} not shown, link resolution passed its {}s deadline",
                admission.drops.deadline,
                LINK_RESOLUTION_TIMEOUT.as_secs()
            );
        }
        self.forwarded = admission.forwarded;
        self.drops = admission.drops;
    }

    /// Forget any resolution, as when a parent abort ends the run.
    pub(super) fn discard_resolution(&mut self) {
        self.forwarded.clear();
        self.drops = Drops::default();
    }

    pub(super) fn links(&self) -> Vec<Value> {
        self.forwarded.iter().map(ForwardedImage::link).collect()
    }

    /// Bytes the links add to the serialized result: each block plus the
    /// comma that separates it from the block before.
    pub(super) fn link_bytes(&self) -> usize {
        self.links()
            .iter()
            .map(|link| serde_json::to_vec(link).map_or(0, |bytes| bytes.len()) + 1)
            .sum()
    }

    /// Report lines about matched images that weren't forwarded.
    pub(super) fn notes(&self, succeeded: bool) -> Vec<String> {
        if !succeeded {
            return match self.matched.len() {
                0 => Vec::new(),
                count => vec![format!(
                    "[{count} image marker(s) on stdout not shown to the model because the script failed]"
                )],
            };
        }
        let Drops {
            limit,
            invalid,
            resolution_cap,
            deadline,
        } = self.drops;
        [
            (limit, format!(
                "over the limit of {MAX_FORWARDED_IMAGES} images, 5 MiB each, 20 MiB in total"
            )),
            (invalid, "missing, not an image, unreadable or too large, or attachment storage is unavailable".to_string()),
            (resolution_cap, format!(
                "over the limit of {MAX_LINK_RESOLUTIONS} attachment-link lookups per run"
            )),
            (deadline, format!(
                "attachment-link lookups ran past their {}-second limit",
                LINK_RESOLUTION_TIMEOUT.as_secs()
            )),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, reason)| format!("[{count} image(s) not shown to the model: {reason}]"))
        .collect()
    }
}

struct Admission {
    /// Shared by every link fetch and re-store in the run.
    deadline: Instant,
    forwarded: Vec<ForwardedImage>,
    /// Source CIDs of links already shown (directly or as a repeat), so a
    /// later marker for the same link is skipped before it is fetched.
    shown_links: Vec<String>,
    total: u64,
    lookups: usize,
    drops: Drops,
}

impl Admission {
    fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            forwarded: Vec::new(),
            shown_links: Vec::new(),
            total: 0,
            lookups: 0,
            drops: Drops::default(),
        }
    }

    /// Forward `image` if it is new and fits the limits.
    fn admit(&mut self, image: ForwardedImage) {
        if self.is_forwarded(&image.cid) {
            // Already shown; a repeat costs nothing.
            return;
        }
        if !self.fits(image.size) {
            self.drops.limit += 1;
            return;
        }
        self.total += image.size;
        self.forwarded.push(image);
    }

    fn is_forwarded(&self, cid: &str) -> bool {
        self.forwarded.iter().any(|image| image.cid == cid)
    }

    fn fits(&self, size: u64) -> bool {
        size <= MAX_IMAGE_BYTES
            && self.forwarded.len() < MAX_FORWARDED_IMAGES
            && self.total.saturating_add(size) <= MAX_TOTAL_IMAGE_BYTES
    }

    /// Fetch a pass-through link, check it against the limits with its real
    /// size, and only then store the copy, so nothing is written for an image
    /// that can't be shown.
    async fn admit_link(
        &mut self,
        candidate: &ImageCandidate,
        store: Option<&dyn MediaStore>,
        fetcher: Option<&dyn AttachmentFetcher>,
    ) -> Option<()> {
        let source = &candidate.source_cid;
        if self.shown_links.contains(source) || self.is_forwarded(source) {
            return None;
        }
        let (store, fetcher) = self.services(store, fetcher)?;
        self.before_deadline()?;
        self.open_lookup()?;
        let fetched = self.within_deadline(fetch_link(source, fetcher)).await?;
        let fetched = self.valid(fetched)?;
        // The store names a blob by the digest of this data URL, so an
        // already forwarded image with that digest is the CID the copy
        // would get, whether it was stored by this run or re-stored.
        let data_url = fetched.data_url();
        let digest = harnx_core::crypto::sha256(&data_url);
        if self.forwards_digest(&digest) {
            self.shown_links.push(source.clone());
            return None;
        }
        self.room_for(fetched.bytes.len() as u64)?;
        let image = self
            .within_deadline(store_link(source, store, &data_url))
            .await?;
        let image = self.valid(image)?;
        self.shown_links.push(source.clone());
        self.admit(image);
        Some(())
    }

    /// Once the deadline has passed, a link is dropped without a lookup.
    fn before_deadline(&mut self) -> Option<()> {
        let open = Instant::now() < self.deadline;
        self.drops.deadline += usize::from(!open);
        open.then_some(())
    }

    /// Run `work` unless the shared deadline passes first, which counts a
    /// deadline drop.
    async fn within_deadline<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        let done = tokio::time::timeout_at(self.deadline, work).await.ok();
        self.drops.deadline += usize::from(done.is_none());
        done
    }

    /// Spend one of the run's link lookups, or count a drop when none is
    /// left.
    fn open_lookup(&mut self) -> Option<()> {
        if self.lookups == MAX_LINK_RESOLUTIONS {
            self.drops.resolution_cap += 1;
            return None;
        }
        self.lookups += 1;
        Some(())
    }

    /// Without a fetcher and store no link can be shown; that is an invalid
    /// drop and spends no lookup.
    fn services<'a>(
        &mut self,
        store: Option<&'a dyn MediaStore>,
        fetcher: Option<&'a dyn AttachmentFetcher>,
    ) -> Option<(&'a dyn MediaStore, &'a dyn AttachmentFetcher)> {
        let services = store.zip(fetcher);
        self.drops.invalid += usize::from(services.is_none());
        services
    }

    fn valid<T>(&mut self, resolved: Option<T>) -> Option<T> {
        self.drops.invalid += usize::from(resolved.is_none());
        resolved
    }

    fn room_for(&mut self, size: u64) -> Option<()> {
        let fits = self.fits(size);
        self.drops.limit += usize::from(!fits);
        fits.then_some(())
    }

    fn forwards_digest(&self, digest: &str) -> bool {
        self.forwarded
            .iter()
            .any(|image| media_digest(&image.cid).as_deref() == Some(digest))
    }
}

/// The content digest a `cid:media:` URL names.
fn media_digest(cid: &str) -> Option<String> {
    match harnx_core::cid_url::CidUrl::parse(cid).ok()? {
        harnx_core::cid_url::CidUrl::Media { hash, .. } => Some(hash),
        _ => None,
    }
}

/// A stored candidate as forwarded: written by this run, so its CID, MIME
/// and size are used as they are.
fn stored_image(candidate: &ImageCandidate) -> ForwardedImage {
    ForwardedImage {
        cid: candidate.source_cid.clone(),
        mime: candidate.mime.clone(),
        size: candidate.size.unwrap_or_default(),
    }
}

/// A link's blob, with the MIME type its store recorded.
struct FetchedImage {
    bytes: Vec<u8>,
    mime: String,
}

impl FetchedImage {
    /// The data URL a re-store writes, in the form the store hashes.
    fn data_url(&self) -> String {
        format!(
            "data:{};base64,{}",
            self.mime,
            harnx_core::crypto::base64_encode(&self.bytes)
        )
    }
}

/// Fetch a pass-through link's blob and check the type the store recorded
/// (not the link's claim) and its real size.
async fn fetch_link(cid: &str, fetcher: &dyn AttachmentFetcher) -> Option<FetchedImage> {
    let (bytes, mime) = match fetcher.fetch_with_type(cid, MAX_IMAGE_BYTES).await {
        Ok(fetched) => fetched,
        Err(error) => {
            log::debug!("bash image link {cid} not forwarded: {error}");
            return None;
        }
    };
    let mime = mime.filter(|mime| is_image_mime(mime))?;
    (bytes.len() as u64 <= MAX_IMAGE_BYTES).then_some(FetchedImage { bytes, mime })
}

/// Re-store a fetched link so the emitted CID is one hydration accepts. A
/// link's CID may hash raw bytes or belong to another session.
async fn store_link(cid: &str, store: &dyn MediaStore, data_url: &str) -> Option<ForwardedImage> {
    match store.store(data_url).await {
        Ok(stored) => Some(ForwardedImage {
            cid: stored.cid,
            mime: stored.mime_type,
            size: stored.size as u64,
        }),
        Err(error) => {
            log::debug!("bash image link {cid} not re-stored: {error:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests;
