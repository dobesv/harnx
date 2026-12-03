//! The process-wide capture configuration and its test overrides.

use std::cell::RefCell;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use super::TraceContentCapture;

static PROCESS: OnceLock<Arc<TraceContentCapture>> = OnceLock::new();

thread_local! {
    static THREAD_OVERRIDE: RefCell<Option<Arc<TraceContentCapture>>> = const { RefCell::new(None) };
}

tokio::task_local! {
    static TASK_OVERRIDE: Arc<TraceContentCapture>;
}

impl TraceContentCapture {
    /// The configuration in effect here: a [`scope`](Self::scope) override
    /// for the current task, else an
    /// [`override_for_thread`](Self::override_for_thread) override, else the
    /// process environment, parsed on first use and cached for the life of
    /// the process. Binaries load their `.env` file before anything records
    /// a span, so the first use sees it.
    pub fn current() -> Arc<Self> {
        if let Ok(config) = TASK_OVERRIDE.try_with(Arc::clone) {
            return config;
        }
        if let Some(config) = THREAD_OVERRIDE.with(|cell| cell.borrow().clone()) {
            return config;
        }
        PROCESS.get_or_init(|| Arc::new(Self::from_env())).clone()
    }

    /// Use this configuration on the current thread until the returned guard
    /// is dropped, without touching the environment or the cached process
    /// configuration. Meant for tests; a task [`scope`](Self::scope) still
    /// wins.
    // qual:api
    pub fn override_for_thread(self) -> ThreadCaptureOverride {
        let previous = THREAD_OVERRIDE.with(|cell| cell.replace(Some(Arc::new(self))));
        ThreadCaptureOverride {
            previous,
            _not_send: PhantomData,
        }
    }

    /// Run `future` with this configuration as [`current`](Self::current),
    /// across `.await` points and thread hops of that task. Tasks it spawns
    /// don't inherit it. Meant for tests.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        TASK_OVERRIDE.scope(Arc::new(self), future).await
    }
}

/// Restores the previous thread override when dropped; see
/// [`TraceContentCapture::override_for_thread`].
#[must_use = "the override ends when this guard is dropped"]
pub struct ThreadCaptureOverride {
    previous: Option<Arc<TraceContentCapture>>,
    // The override lives in a thread-local, so the guard must drop on the
    // thread that made it.
    _not_send: PhantomData<*const ()>,
}

impl Drop for ThreadCaptureOverride {
    fn drop(&mut self) {
        let previous = self.previous.take();
        THREAD_OVERRIDE.with(|cell| *cell.borrow_mut() = previous);
    }
}
