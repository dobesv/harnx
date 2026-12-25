//! The stdio proxy's upstream connection: which session is current, and when
//! it is dropped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rmcp::service::{RoleClient, RunningService, ServiceError};
use rmcp::Peer;

use crate::client_handler::RemoteClientHandler;
use crate::session_loss::proxy_session_lost;

/// One established upstream session.
///
/// Every request holds an `Arc` of the session it runs on. Dropping a
/// `RunningService` cancels all requests on it, so a session dropped after
/// one request's failure closes only when the others on it have finished.
pub(super) struct UpstreamSession {
    peer: Peer<RoleClient>,
    service: Mutex<Option<RunningService<RoleClient, RemoteClientHandler>>>,
}

impl UpstreamSession {
    pub(super) fn new(service: RunningService<RoleClient, RemoteClientHandler>) -> Arc<Self> {
        Arc::new(Self {
            peer: service.peer().clone(),
            service: Mutex::new(Some(service)),
        })
    }

    pub(super) fn peer(&self) -> &Peer<RoleClient> {
        &self.peer
    }

    /// Close the session and wait for its transport to finish.
    pub(super) async fn close(&self) -> Result<(), tokio::task::JoinError> {
        let service = lock(&self.service).take();
        if let Some(service) = service {
            service.cancel().await?;
        }
        Ok(())
    }
}

/// The session new requests use, if there is one.
///
/// The lock is only held to read or swap the slot, so a request that failed
/// on an old session can report that while a reconnect is still handshaking.
#[derive(Default)]
pub(super) struct CurrentSession {
    slot: Mutex<Option<Arc<UpstreamSession>>>,
    /// Whether there has ever been a session.
    established: AtomicBool,
}

impl CurrentSession {
    /// The current session. One whose transport has closed since the last
    /// request is dropped instead.
    pub(super) fn live(&self) -> Option<Arc<UpstreamSession>> {
        let session = lock(&self.slot).clone()?;
        if session.peer.is_transport_closed() {
            self.forget(&session);
            return None;
        }
        Some(session)
    }

    pub(super) fn set(&self, session: Arc<UpstreamSession>) {
        self.established.store(true, Ordering::Release);
        *lock(&self.slot) = Some(session);
    }

    /// Whether opening a session now would replace an earlier one.
    pub(super) fn is_reconnect(&self) -> bool {
        self.established.load(Ordering::Acquire)
    }

    pub(super) fn take(&self) -> Option<Arc<UpstreamSession>> {
        lock(&self.slot).take()
    }

    /// Drop `session` if `error` shows it is gone. Upstream JSON-RPC errors
    /// are answers from a working session and leave it in place.
    pub(super) fn note_failure(&self, session: &Arc<UpstreamSession>, error: &ServiceError) {
        if proxy_session_lost(error) || session.peer.is_transport_closed() {
            self.forget(session);
        }
    }

    /// Drop `session` unless it was already replaced or dropped. Requests
    /// that ran on one session can fail long after a newer one took its
    /// place; only the first failure removes it, and only that one logs.
    fn forget(&self, session: &Arc<UpstreamSession>) {
        let lost = lock(&self.slot).take_if(|current| Arc::ptr_eq(current, session));
        if lost.is_some() {
            log::warn!(
                "remote MCP proxy: the upstream connection was lost; the next request reconnects"
            );
        }
    }
}

/// Neither lock is held across code that can panic halfway through an update.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ErrorData;

    /// A session over an in-memory pipe, and the upstream end of that pipe.
    fn session() -> (Arc<UpstreamSession>, tokio::io::DuplexStream) {
        let (client_io, upstream_io) = tokio::io::duplex(4096);
        let service = rmcp::service::serve_directly(RemoteClientHandler, client_io, None);
        (UpstreamSession::new(service), upstream_io)
    }

    fn is_current(current: &CurrentSession, session: &Arc<UpstreamSession>) -> bool {
        current
            .live()
            .is_some_and(|live| Arc::ptr_eq(&live, session))
    }

    #[tokio::test]
    async fn late_failure_on_an_old_session_keeps_its_replacement() {
        let current = CurrentSession::default();
        let (old, _old_upstream) = session();
        current.set(old.clone());
        current.note_failure(&old, &ServiceError::TransportClosed);
        assert!(current.live().is_none());

        let (new, _new_upstream) = session();
        current.set(new.clone());
        current.note_failure(&old, &ServiceError::TransportClosed);
        assert!(is_current(&current, &new));
    }

    #[tokio::test]
    async fn upstream_errors_keep_the_session() {
        let current = CurrentSession::default();
        let (session, _upstream) = session();
        current.set(session.clone());
        let error = ServiceError::McpError(ErrorData::internal_error("boom", None));
        current.note_failure(&session, &error);
        assert!(is_current(&current, &session));
    }

    /// Any failure drops a session whose transport has closed, even one that
    /// is an ordinary answer.
    #[tokio::test]
    async fn any_failure_drops_a_session_with_a_closed_transport() {
        let current = CurrentSession::default();
        let (session, _upstream) = session();
        current.set(session.clone());
        session.close().await.unwrap();
        let error = ServiceError::McpError(ErrorData::internal_error("boom", None));
        current.note_failure(&session, &error);
        assert!(lock(&current.slot).is_none());
    }

    /// Requests still running on a dropped session keep it open.
    #[tokio::test]
    async fn dropped_session_stays_open_for_its_other_requests() {
        let current = CurrentSession::default();
        let (failed, _upstream) = session();
        current.set(failed.clone());
        let still_running = failed.clone();
        current.note_failure(&failed, &ServiceError::TransportClosed);
        drop(failed);
        tokio::task::yield_now().await;
        assert!(!still_running.peer().is_transport_closed());
    }
}
