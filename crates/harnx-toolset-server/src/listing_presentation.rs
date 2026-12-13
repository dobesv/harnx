//! One-use, in-process model listing presentation after transport attestation.
//!
//! The slot is scoped to the handler future, never serialized or used on replay.
use harnx_toolset::ToolProgressPatch;
use rmcp::model::{CallToolResult, ContentBlock};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

/// An impossible listing envelope is a delivery failure, not an empty listing.
pub const DELIVERY_FAILURE: &str = "Cannot deliver filesystem listing: required result metadata and minimum response exceed 131072 bytes.";

/// A presenter can replace content only; dispatch owns status and metadata.
pub struct ListingContent {
    pub content: Vec<ContentBlock>,
    pub progress: Option<ToolProgressPatch>,
}

pub type ListingPresenter =
    Box<dyn FnOnce(&CallToolResult) -> Result<ListingContent, &'static str> + Send>;

/// Dispatch retains this slot independently of the handler's selected outcome.
#[derive(Clone, Default)]
pub struct PresentationSlot(Arc<Mutex<Option<ListingPresenter>>>);

tokio::task_local! {
    static CURRENT: PresentationSlot;
}

impl PresentationSlot {
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        CURRENT.scope(self.clone(), future).await
    }

    pub fn take(&self) -> Option<ListingPresenter> {
        self.0
            .lock()
            .expect("listing presentation slot poisoned")
            .take()
    }
}

pub fn decorate(decorator: impl FnOnce(ListingPresenter) -> ListingPresenter) -> bool {
    CURRENT
        .try_with(|slot| {
            let mut pending = slot.0.lock().expect("listing presentation slot poisoned");
            if let Some(presenter) = pending.take() {
                *pending = Some(decorator(presenter));
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

pub fn is_scoped() -> bool {
    CURRENT.try_with(|_| ()).is_ok()
}

/// Register once, or return the presenter to a raw caller for local completion.
// qual:allow(complexity, error_handling) reason: "Poisoned slot and missing owned callback are invariant failures, not caller input errors."
pub fn register(presenter: ListingPresenter) -> Option<ListingPresenter> {
    let mut presenter = Some(presenter);
    let registered = CURRENT
        .try_with(|slot| {
            let mut pending = slot.0.lock().expect("listing presentation slot poisoned");
            assert!(pending.is_none(), "one listing presenter per invocation");
            *pending = presenter.take();
        })
        .is_ok();
    if registered {
        None
    } else {
        presenter
    }
}

/// Apply after attestation. No callback can replace provenance or error status.
pub fn present(
    presenter: ListingPresenter,
    result: &mut CallToolResult,
) -> Result<Option<ToolProgressPatch>, &'static str> {
    let chosen = presenter(result)?;
    result.content = chosen.content;
    let bytes = serde_json::to_vec(result).map_err(|_| DELIVERY_FAILURE)?;
    if bytes.len() > harnx_core::safety::DEFAULT_MAX_BYTES {
        return Err(DELIVERY_FAILURE);
    }
    Ok(chosen.progress.map(ToolProgressPatch::bounded))
}

pub(crate) fn present_value(
    presenter: ListingPresenter,
    value: &mut serde_json::Value,
) -> Result<Option<ToolProgressPatch>, &'static str> {
    let result = serde_json::from_value(value.clone()).map_err(|_| DELIVERY_FAILURE)?;
    let chosen = presenter(&result)?;
    value.as_object_mut().ok_or(DELIVERY_FAILURE)?.insert(
        "content".to_owned(),
        serde_json::to_value(chosen.content).map_err(|_| DELIVERY_FAILURE)?,
    );
    if serde_json::to_vec(value)
        .map_err(|_| DELIVERY_FAILURE)?
        .len()
        > harnx_core::safety::DEFAULT_MAX_BYTES
    {
        return Err(DELIVERY_FAILURE);
    }
    Ok(chosen.progress.map(ToolProgressPatch::bounded))
}
