//! The process-wide upstream session for shared NATS mode, with the startup
//! catalog fetch and single-flight reconnect.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use harnx_toolset::ToolSpec;
use tokio::sync::Mutex;

use crate::client_handler::RemoteClientHandler;
use crate::message_patches::MessagePatches;
use crate::native::registrations::map_upstream_tool;
use crate::native::upstream_connector::{connect_upstream, list_all_tools, UpstreamConnection};
use crate::server::{oauth_connect_error_text, SAFE_UPSTREAM_FAILURE};
use crate::transport::SharedUpstreamParts;
use crate::UpstreamAuth;

/// Upper bound for opening one upstream session (token exchange included).
/// Startup connect plus listing stays inside [`STARTUP_BUDGET`], so a typical
/// launch registers well within the worker's 15s supervisor window.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

/// Upper bound for one startup connect-and-list attempt. Startup retries
/// failed attempts with backoff (`super::retry`), each within this budget.
const STARTUP_BUDGET: Duration = Duration::from_secs(10);

/// The timeout error of one connect attempt.
const CONNECT_TIMED_OUT: &str = "timed out connecting to the remote MCP server";

/// Static startup diagnostic for client-credentials mode: no URL, no
/// upstream text.
const OAUTH_STARTUP_FAILURE: &str =
    "could not connect to the remote MCP server in client-credentials mode";

/// What startup learned from the upstream: the mapped tools and the
/// instructions template from its server info.
pub(super) struct Catalog {
    pub(super) tools: Vec<ToolSpec>,
    pub(super) instructions_template: Option<String>,
}

/// One live upstream session, tagged with the generation that opened it so
/// a stale failure report can't evict a newer session.
pub(super) struct Lease {
    pub(super) connection: Arc<UpstreamConnection>,
    pub(super) generation: u64,
}

/// A failed connect. Shared so every caller that queued behind the attempt
/// gets the same failure instead of retrying it one after another.
pub(super) type ConnectError = Arc<anyhow::Error>;

#[derive(Default)]
struct SessionSlot {
    current: Option<Arc<UpstreamConnection>>,
    generation: u64,
    /// The latest failed connect, numbered by the count of finished attempts
    /// once it ended.
    last_failure: Option<(u64, ConnectError)>,
}

impl SessionSlot {
    /// The live session, if there is one and its transport is open.
    fn live(&self) -> Option<Lease> {
        let connection = self.current.as_ref()?;
        (!connection.peer.is_transport_closed()).then(|| Lease {
            connection: connection.clone(),
            generation: self.generation,
        })
    }

    /// The failure of an attempt that finished after the caller started
    /// waiting (`finished_before` attempts had finished then).
    fn failure_since(&self, finished_before: u64) -> Option<ConnectError> {
        self.last_failure
            .as_ref()
            .filter(|(attempt, _)| *attempt > finished_before)
            .map(|(_, error)| error.clone())
    }

    /// Store the outcome of connect attempt number `attempt`.
    fn record(
        &mut self,
        attempt: u64,
        outcome: Result<Arc<UpstreamConnection>, ConnectError>,
    ) -> Result<Lease, ConnectError> {
        self.current = None;
        match outcome {
            Ok(connection) => {
                self.last_failure = None;
                self.generation += 1;
                self.current = Some(connection.clone());
                Ok(Lease {
                    connection,
                    generation: self.generation,
                })
            }
            Err(error) => {
                self.last_failure = Some((attempt, error.clone()));
                Err(error)
            }
        }
    }
}

/// Logged by whichever of `invalidate` and `lease` drops a lost session
/// first; the other finds the slot empty, so each loss is logged once.
fn log_session_lost() {
    log::warn!("harnx-mcp-remote: the remote MCP session was lost; reconnecting when next needed");
}

/// The process-wide upstream client with single-flight reconnect. Holding the
/// slot lock across a connect makes concurrent callers wait for that one
/// attempt instead of opening sessions of their own; if it fails, they all
/// get its error.
pub(super) struct SharedUpstream {
    parts: SharedUpstreamParts,
    slot: Mutex<SessionSlot>,
    /// Connect attempts finished and recorded so far. Read before taking
    /// the slot lock, it tells a caller whether a failure it finds there
    /// happened while it waited.
    finished_attempts: AtomicU64,
}

impl SharedUpstream {
    pub(super) fn new(parts: SharedUpstreamParts) -> Self {
        Self {
            parts,
            slot: Mutex::new(SessionSlot::default()),
            finished_attempts: AtomicU64::new(0),
        }
    }

    pub(super) fn auth(&self) -> &dyn UpstreamAuth {
        self.parts.http.auth.as_ref()
    }

    /// One connect attempt.
    async fn open(&self) -> Result<Arc<UpstreamConnection>, ConnectError> {
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            connect_upstream(
                RemoteClientHandler,
                self.parts.http.clone(),
                self.parts.config.clone(),
            ),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow!(CONNECT_TIMED_OUT)))
        .map(Arc::new)
        .map_err(Arc::new)
    }

    /// The live session, reconnecting first when there is none or its
    /// transport has closed. A caller that waited on a failed reconnect
    /// gets that failure.
    pub(super) async fn lease(&self) -> Result<Lease, ConnectError> {
        let finished_before = self.finished_attempts.load(Ordering::SeqCst);
        let mut slot = match self.slot.try_lock() {
            Ok(slot) => slot,
            Err(_) => {
                log::debug!("harnx-mcp-remote: waiting for another call's upstream session check or reconnect");
                self.slot.lock().await
            }
        };
        if let Some(lease) = slot.live() {
            return Ok(lease);
        }
        if let Some(error) = slot.failure_since(finished_before) {
            return Err(error);
        }
        // A session whose transport closed before any call reported it to
        // `invalidate`: log its loss here, since `record` drops it.
        if slot.current.take().is_some() {
            log_session_lost();
        }
        let outcome = self.open().await;
        // Only the slot holder writes the counter, and it publishes the new
        // count after recording the outcome: a caller that read the old count
        // is guaranteed to find this failure once it gets the lock, and one
        // that reads the new count arrived after it and tries afresh.
        let attempt = self.finished_attempts.load(Ordering::SeqCst) + 1;
        let lease = slot.record(attempt, outcome);
        self.finished_attempts.store(attempt, Ordering::SeqCst);
        // Logged once per attempt, here rather than per waiting caller.
        // Startup doesn't come through here (it installs its session only
        // once the catalog is listed), so this is always a reconnect. The
        // text is a fixed classification: the error chain can quote
        // upstream-controlled data.
        if let Err(error) = &lease {
            log::warn!(
                "harnx-mcp-remote: reconnect to the remote MCP server failed ({}); the next call tries again",
                connect_failure_kind(error)
            );
        }
        lease
    }

    /// Drop the session a call saw fail, unless a newer one replaced it.
    /// Logged once per lost session, however many calls saw it go.
    pub(super) async fn invalidate(&self, generation: u64) {
        let mut slot = self.slot.lock().await;
        if slot.generation == generation && slot.current.take().is_some() {
            log_session_lost();
        }
    }

    /// Make `connection` the live session, for unit tests that drive calls
    /// against a fake upstream.
    #[cfg(test)]
    pub(super) async fn install(&self, connection: UpstreamConnection) {
        self.install_session(Arc::new(connection)).await;
    }

    /// Make `connection` the live session, generation 1 for the first.
    async fn install_session(&self, connection: Arc<UpstreamConnection>) {
        let mut slot = self.slot.lock().await;
        let _ = slot.record(0, Ok(connection));
    }

    /// One startup attempt: connect and list the upstream's tools within
    /// [`STARTUP_BUDGET`], turning any failure into the safe diagnostic the
    /// retry warning logs. The session becomes the serving one only once the
    /// catalog is listed; a failed attempt drops its session, so the next
    /// attempt opens a fresh one.
    pub(super) async fn startup(
        &self,
        client_credentials: bool,
        patches: &MessagePatches,
    ) -> anyhow::Result<Catalog> {
        let outcome = tokio::time::timeout(
            STARTUP_BUDGET,
            self.startup_catalog(client_credentials, patches),
        )
        .await
        .unwrap_or_else(|_| Err(Arc::new(anyhow!(CONNECT_TIMED_OUT))));
        let (connection, catalog) =
            outcome.map_err(|error| self.startup_error(&error, client_credentials))?;
        self.install_session(connection).await;
        Ok(catalog)
    }

    /// Client-credentials mode never presents upstream input requests (see
    /// `SharedToolset::input_required`), so its tools aren't stamped as
    /// able to challenge. `--tools-list-patch` rewrites each listed page.
    async fn startup_catalog(
        &self,
        client_credentials: bool,
        patches: &MessagePatches,
    ) -> Result<(Arc<UpstreamConnection>, Catalog), ConnectError> {
        let connection = self.open().await?;
        let peer = &connection.peer;
        let mrtr_capable = !client_credentials
            && connection
                .negotiated
                .as_ref()
                .is_some_and(|version| *version >= rmcp::model::ProtocolVersion::V_2026_07_28);
        let tools = list_all_tools(peer, patches)
            .await
            .map_err(Arc::new)?
            .iter()
            .map(|tool| map_upstream_tool(tool, mrtr_capable))
            .collect();
        let instructions_template = peer.peer_info().and_then(|info| {
            info.meta
                .as_ref()?
                .get(harnx_toolset::INSTRUCTIONS_TEMPLATE_META_KEY)?
                .as_str()
                .map(str::to_owned)
        });
        let catalog = Catalog {
            tools,
            instructions_template,
        };
        Ok((connection, catalog))
    }

    /// The startup failure the retry warning logs. Client-credentials mode
    /// keeps only positively identified safe diagnostics; other modes redact
    /// the configured credentials from the error chain.
    pub(super) fn startup_error(
        &self,
        error: &anyhow::Error,
        client_credentials: bool,
    ) -> anyhow::Error {
        if client_credentials {
            return anyhow!("{OAUTH_STARTUP_FAILURE}: {}", oauth_connect_detail(error));
        }
        anyhow!(
            "{}",
            self.auth()
                .redact(&format!("start shared NATS mode: {error:#}"))
        )
    }
}

/// A fixed label for a failed connect attempt, safe to log in every mode.
fn connect_failure_kind(error: &anyhow::Error) -> &'static str {
    if error.to_string() == CONNECT_TIMED_OUT {
        "timed out"
    } else {
        "connect error"
    }
}

/// The part of a failed client-credentials connect that may be shown: the
/// safe text of an rmcp initialize error, or the static fallback for
/// anything else (timeouts, listing failures, unidentified errors).
// qual:allow(coupling, deh) reason: "connect_upstream is shared with the native pool and returns anyhow, so the typed ClientInitializeError survives only inside the chain; recovering it is the only way to keep the stdio proxy's safe connect diagnostics instead of discarding them all."
pub(super) fn oauth_connect_detail(error: &anyhow::Error) -> String {
    error
        .downcast_ref::<rmcp::service::ClientInitializeError>()
        .map(oauth_connect_error_text)
        .unwrap_or_else(|| SAFE_UPSTREAM_FAILURE.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticated_http::AuthenticatedHttp;
    use crate::native::upstream_auth::StaticHeaderAuth;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use std::sync::Mutex as StdMutex;

    /// Collects this crate's warnings. nextest runs each test in its own
    /// process, so installing it as the global logger is safe.
    struct Warnings(StdMutex<Vec<String>>);

    impl log::Log for Warnings {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
                && metadata.target().starts_with("harnx_mcp_remote")
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                self.0.lock().unwrap().push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    static WARNINGS: Warnings = Warnings(StdMutex::new(Vec::new()));

    fn warnings_containing(needle: &str) -> usize {
        WARNINGS
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(needle))
            .count()
    }

    /// An upstream whose reconnects fail fast: nothing listens on port 9.
    fn unreachable_upstream() -> SharedUpstream {
        let auth = StaticHeaderAuth::new(None, Default::default()).expect("no credentials");
        SharedUpstream::new(SharedUpstreamParts {
            http: AuthenticatedHttp {
                http: reqwest::Client::new(),
                auth: Arc::new(auth),
            },
            config: StreamableHttpClientTransportConfig::with_uri("http://127.0.0.1:9/mcp"),
        })
    }

    /// A session that closed without any call reporting it is dropped, and
    /// its loss logged, by the next `lease`, which then tries to reconnect
    /// (failing here, since nothing listens). A late `invalidate` for that
    /// session finds nothing left to log.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lease_logs_a_session_that_closed_unreported_once() {
        harnx_core::require_nextest();
        log::set_logger(&WARNINGS).expect("nextest isolates the logger per test");
        log::set_max_level(log::LevelFilter::Warn);

        let upstream = unreachable_upstream();
        upstream
            .install(
                crate::fake_mrtr_upstream::connect(crate::fake_mrtr_upstream::confirm_request(
                    "Proceed?",
                ))
                .await,
            )
            .await;
        let lease = upstream.lease().await.expect("the installed session");
        let generation = lease.generation;
        lease.connection.close();
        drop(lease);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while upstream.slot.lock().await.live().is_some() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the client never saw its transport close"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(warnings_containing("session was lost"), 0);

        let error = upstream
            .lease()
            .await
            .err()
            .expect("the reconnect to an unreachable upstream fails");
        assert_eq!(connect_failure_kind(&error), "connect error");
        assert_eq!(warnings_containing("session was lost"), 1);
        assert_eq!(
            warnings_containing("reconnect to the remote MCP server failed"),
            1
        );

        upstream.invalidate(generation).await;
        assert_eq!(warnings_containing("session was lost"), 1);
    }
}
