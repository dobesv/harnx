//! Process-wide cache of NATS clients for named clusters.
//!
//! Off by default: workers, the CLI and the TUI connect per call. The serve
//! process turns it on, because one Web UI attach resolves the same cluster
//! many times and each connect opens a socket and reloads the platform trust
//! store. Clients are built with unlimited reconnects, so a cached client
//! survives broker outages and is never evicted.
//!
//! A cached client keeps the settings it was built with. Its TLS config is
//! read once, so `tls_cert`, `tls_key` and `tls_ca` files rotated in place
//! take effect only after a restart. A config that names a different `url`
//! or login for the cluster is a different key: the next connect opens a new
//! client, and the old one stays open, reconnecting, until the process
//! exits. The managed local broker is not shared.
use super::NatsServerConfig;
use anyhow::Result;
use async_nats::connection::State;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use harnx_nats_common::recovery::{RecoveryDeadlineExceeded, RECOVERY_TIMEOUT};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

static SHARING: AtomicBool = AtomicBool::new(false);

/// How often a cache hit on a reconnecting client looks at it again.
const RECONNECT_POLL: Duration = Duration::from_millis(50);

type AttemptOutcome = Result<async_nats::Client, Arc<anyhow::Error>>;
type Attempt = Shared<BoxFuture<'static, AttemptOutcome>>;

enum Slot {
    Ready(async_nats::Client),
    /// A connect in progress, on a task of its own. Every caller that
    /// arrives meanwhile awaits the same attempt and gets its result, error
    /// included. `id` lets the task tell its own slot from a newer one.
    Connecting {
        id: u64,
        attempt: Attempt,
    },
}

/// A failed attempt shared by every caller that waited on it. It layers over
/// the original error like an `anyhow` context: Display is the top-level
/// message and `source()` continues with that error's own source, so chain
/// walking sees the same causes. The original `anyhow::Error` is not
/// downcastable through this wrapper, only its source chain is.
#[derive(Debug)]
struct SharedAttemptError(Arc<anyhow::Error>);

// qual:allow(dry, boilerplate) reason: "The shared error must show the original error's top-level message; a derive dependency for one write is more boilerplate than the impl."
impl std::fmt::Display for SharedAttemptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SharedAttemptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let inner: &(dyn std::error::Error + 'static) = self.0.as_ref().as_ref();
        inner.source()
    }
}

/// The settings that decide what a connection is, as one comparable value.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ClientKey(String);

impl From<&NatsServerConfig> for ClientKey {
    fn from(server: &NatsServerConfig) -> Self {
        // Every field is named so a new one has to be sorted into one side.
        let NatsServerConfig {
            // Only in the connector's error messages.
            name: _,
            url,
            token,
            user,
            password,
            // Session identity and bucket replicas: not the socket.
            user_id: _,
            replicas: _,
            tls,
            tls_cert,
            tls_key,
            tls_ca,
            ignore_discovered_servers,
            // Agents reached over the connection, not how it is made.
            agents: _,
        } = server;
        Self(format!(
            "{:?}",
            (
                url,
                token,
                user,
                password,
                tls,
                tls_cert,
                tls_key,
                tls_ca,
                ignore_discovered_servers,
            )
        ))
    }
}

fn slots() -> MutexGuard<'static, HashMap<ClientKey, Slot>> {
    static SLOTS: OnceLock<Mutex<HashMap<ClientKey, Slot>>> = OnceLock::new();
    SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Share one client per distinct server for the rest of the process.
/// Idempotent. Call before anything connects.
pub fn share_nats_clients() {
    SHARING.store(true, Ordering::Release);
}

pub(crate) fn nats_clients_shared() -> bool {
    SHARING.load(Ordering::Acquire)
}

/// The cached client for `server`, or the result of `connect()`, cached.
/// `connect` is called only when nothing is cached or connecting.
/// Callers racing a first connect share one attempt and its outcome, so a
/// broker that is down fails them all together instead of one after another.
/// The attempt runs on its own task: callers that give up don't stop it,
/// and a later caller never inherits a stalled one. A failed attempt is
/// forgotten: the next caller connects afresh.
///
/// A cached client that is reconnecting is handed out once it is back, with
/// the recovery budget a fresh connect would have had. One that never comes
/// back, because the broker stays down or now refuses its credentials, costs
/// every caller that whole budget before it fails, as a fresh connect would,
/// until the process restarts.
pub(crate) async fn shared_nats_client<F, Fut>(
    server: &NatsServerConfig,
    connect: F,
) -> Result<async_nats::Client>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<async_nats::Client>> + Send + 'static,
{
    let key = ClientKey::from(server);
    let found = {
        let mut slots = slots();
        match slots.get(&key) {
            Some(Slot::Ready(client)) => Found::Ready(client.clone()),
            Some(Slot::Connecting { attempt, .. }) => Found::Joined(attempt.clone()),
            None => {
                let (attempt, pending) = new_attempt(&key);
                slots.insert(
                    key,
                    Slot::Connecting {
                        id: pending.id,
                        attempt: attempt.clone(),
                    },
                );
                Found::Started(attempt, pending)
            }
        }
    };
    // Nothing below runs under the lock: the slot guard takes it when it is
    // dropped, which a panicking `connect` or a refused spawn does here.
    let attempt = match found {
        Found::Ready(client) => {
            return reconnected(client, Instant::now() + RECOVERY_TIMEOUT).await;
        }
        Found::Joined(attempt) => attempt,
        Found::Started(attempt, pending) => {
            tokio::spawn(settle(pending, connect()));
            attempt
        }
    };
    attempt
        .await
        .map_err(|error| anyhow::Error::new(SharedAttemptError(error)))
}

/// What the cache held for a key, or the attempt this caller started.
enum Found {
    Ready(async_nats::Client),
    Joined(Attempt),
    Started(Attempt, PendingSlot),
}

/// A new attempt for `key`: what its callers await, and the guard its task
/// settles the attempt through. The task can be dropped before it is first
/// polled, as on a runtime shutting down; the guard goes with it, so the
/// slot clears and the callers fail rather than wait on an attempt that will
/// never run.
fn new_attempt(key: &ClientKey) -> (Attempt, PendingSlot) {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let (outcome, received) = oneshot::channel();
    let attempt: Attempt = async move {
        received.await.unwrap_or_else(|_| {
            Err(Arc::new(anyhow::anyhow!(
                "NATS connect task ended without connecting"
            )))
        })
    }
    .boxed()
    .shared();
    let pending = PendingSlot {
        key: Some(key.clone()),
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        outcome: Some(outcome),
    };
    (attempt, pending)
}

/// Run one connect attempt and settle it.
async fn settle(pending: PendingSlot, connect: impl Future<Output = Result<async_nats::Client>>) {
    let result = connect.await.map_err(Arc::new);
    pending.finish(result);
}

/// An attempt that hasn't finished: its slot, and its callers. Dropped
/// unfinished, by a panic or with its task, it clears the slot, so the next
/// caller connects afresh, and only then fails its callers.
struct PendingSlot {
    key: Option<ClientKey>,
    id: u64,
    outcome: Option<oneshot::Sender<AttemptOutcome>>,
}

impl PendingSlot {
    /// Leave `result` in the slot (the client, or no slot at all), then
    /// hand it to the callers.
    fn finish(mut self, result: AttemptOutcome) {
        if let Some(key) = self.key.take() {
            leave_outcome(key, self.id, result.as_ref().ok());
        }
        if let Some(outcome) = self.outcome.take() {
            let _ = outcome.send(result);
        }
    }
}

impl Drop for PendingSlot {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            leave_outcome(key, self.id, None);
        }
        // The sender drops after this, failing the callers.
    }
}

/// Put attempt `id`'s client in its slot, or clear the slot without one,
/// unless a newer attempt holds it.
fn leave_outcome(key: ClientKey, id: u64, client: Option<&async_nats::Client>) {
    let mut slots = slots();
    if !matches!(slots.get(&key), Some(Slot::Connecting { id: current, .. }) if *current == id) {
        return;
    }
    match client {
        Some(client) => {
            slots.insert(key, Slot::Ready(client.clone()));
        }
        None => {
            slots.remove(&key);
        }
    }
}

/// `client` once it is connected, waiting until `deadline` for a reconnect.
/// A client that never reconnects makes every call wait until `deadline`.
async fn reconnected(client: async_nats::Client, deadline: Instant) -> Result<async_nats::Client> {
    while client.connection_state() != State::Connected {
        anyhow::ensure!(Instant::now() < deadline, RecoveryDeadlineExceeded);
        tokio::time::sleep(RECONNECT_POLL).await;
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_test_common::spawn_nats_server;
    use std::sync::atomic::AtomicUsize;

    fn server(url: &str, token: Option<&str>) -> NatsServerConfig {
        NatsServerConfig {
            name: "test".into(),
            url: url.into(),
            token: token.map(str::to_owned),
            user: None,
            password: None,
            user_id: None,
            replicas: None,
            tls: None,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: Vec::new(),
        }
    }

    /// The cache's answer for `config`, connecting with `connect` on a miss.
    async fn lookup<Fut>(
        config: &NatsServerConfig,
        connect: impl FnOnce() -> Fut,
    ) -> Result<async_nats::Client>
    where
        Fut: Future<Output = Result<async_nats::Client>> + Send + 'static,
    {
        shared_nats_client(config, connect).await
    }

    fn counted_connect(
        url: &str,
        count: &Arc<AtomicUsize>,
    ) -> impl FnOnce() -> BoxFuture<'static, Result<async_nats::Client>> {
        let (url, count) = (url.to_owned(), count.clone());
        move || {
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(async_nats::connect(url).await?)
            }
            .boxed()
        }
    }

    fn failing_connect(
        count: &Arc<AtomicUsize>,
    ) -> impl FnOnce() -> BoxFuture<'static, Result<async_nats::Client>> {
        let count = count.clone();
        move || {
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(50)).await;
                anyhow::bail!("refused")
            }
            .boxed()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_same_server_shares_one_connection() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let count = Arc::new(AtomicUsize::new(0));
        let first = lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        let second = lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        assert_eq!(
            first.server_info().client_id,
            second.server_info().client_id
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// A hit doesn't build a connect it won't use.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cache_hit_builds_no_connect() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let built = Arc::new(AtomicUsize::new(0));
        let count = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let connect = counted_connect(broker.url(), &count);
            let built = built.clone();
            lookup(&config, move || {
                built.fetch_add(1, Ordering::SeqCst);
                connect()
            })
            .await
            .unwrap();
        }
        assert_eq!(built.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_first_calls_connect_once() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let count = Arc::new(AtomicUsize::new(0));
        let calls = (0..8).map(|_| lookup(&config, counted_connect(broker.url(), &count)));
        for client in futures_util::future::join_all(calls).await {
            client.unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_connect_is_not_cached() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let failures = Arc::new(AtomicUsize::new(0));
        assert!(lookup(&config, failing_connect(&failures)).await.is_err());
        let count = Arc::new(AtomicUsize::new(0));
        lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_callers_share_one_failed_attempt() {
        harnx_core::require_nextest();
        let config = server("nats://127.0.0.1:1", None);
        let count = Arc::new(AtomicUsize::new(0));
        let calls = (0..8).map(|_| lookup(&config, failing_connect(&count)));
        let results = futures_util::future::join_all(calls).await;
        assert!(results.iter().all(Result::is_err));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // The failure is forgotten once its callers have it.
        assert!(lookup(&config, failing_connect(&count)).await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    /// Every caller gives up on a slow first connect, as a browser that
    /// disconnects mid-attach does. The attempt still finishes, so the next
    /// caller gets its client rather than resuming a stalled attempt whose
    /// recovery deadline kept running.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_attempt_every_caller_gave_up_on_still_finishes() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let finished = Arc::new(AtomicBool::new(false));
        let slow = {
            let (url, finished) = (broker.url().to_owned(), finished.clone());
            move || async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let client = async_nats::connect(url).await?;
                finished.store(true, Ordering::SeqCst);
                Ok(client)
            }
        };
        let gave_up = tokio::time::timeout(Duration::from_millis(20), lookup(&config, slow)).await;
        assert!(gave_up.is_err(), "the caller gave up first");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !finished.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the attempt stalled when its callers gave up"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let count = Arc::new(AtomicUsize::new(0));
        lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        assert_eq!(
            count.load(Ordering::SeqCst),
            0,
            "the finished attempt's client"
        );
    }

    /// A connect that panics fails its callers and leaves no slot behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_connect_leaves_the_slot_free() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let panicking = || async { panic!("connect panicked") };
        let failed = tokio::spawn({
            let config = config.clone();
            async move { lookup(&config, panicking).await.map(|_| ()) }
        })
        .await;
        assert!(
            matches!(failed, Ok(Err(_))),
            "the caller gets an error, not the panic"
        );
        let count = Arc::new(AtomicUsize::new(0));
        lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// A connect task dropped before it first runs, as a runtime shutting
    /// down drops the tasks it holds, leaves no slot behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connect_task_dropped_before_it_runs_leaves_the_slot_free() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let config = server(broker.url(), None);
        let dropped = Arc::new(AtomicUsize::new(0));
        std::thread::spawn({
            let (config, connect) = (config.clone(), counted_connect(broker.url(), &dropped));
            move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                // One poll spawns the connect task. The runtime runs it only
                // once this future yields to it, and it never does.
                runtime.block_on(async {
                    let lookup = std::pin::pin!(lookup(&config, connect));
                    assert!(futures_util::poll!(lookup).is_pending());
                });
            }
        })
        .join()
        .unwrap();
        assert_eq!(dropped.load(Ordering::SeqCst), 0, "the task never ran");

        let count = Arc::new(AtomicUsize::new(0));
        let client = tokio::time::timeout(
            Duration::from_secs(10),
            lookup(&config, counted_connect(broker.url(), &count)),
        )
        .await
        .expect("the lookup doesn't wait on the dropped task");
        client.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    /// A cached client whose broker restarted is handed out once it has
    /// reconnected, as a fresh connect would have waited for the broker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cache_hit_waits_for_its_client_to_reconnect() {
        harnx_core::require_nextest();
        let Some(mut broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let port: u16 = broker
            .url()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .expect("a port in the broker's URL");
        let config = server(broker.url(), None);
        let count = Arc::new(AtomicUsize::new(0));
        let cached = lookup(&config, counted_connect(broker.url(), &count))
            .await
            .unwrap();
        broker.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        while cached.connection_state() == State::Connected {
            assert!(Instant::now() < deadline, "the client noticed the restart");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let revived = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            harnx_test_bins::spawn_nats_server_on_port(port).await
        });

        let client = lookup(&config, counted_connect("nats://127.0.0.1:1", &count))
            .await
            .unwrap();

        assert_eq!(client.connection_state(), State::Connected);
        assert_eq!(count.load(Ordering::SeqCst), 1, "no second connect");
        let _revived = revived.await.unwrap().unwrap();
    }

    /// A client still reconnecting when the budget runs out is an error,
    /// as a fresh connect that ran out of budget would be.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_client_that_does_not_reconnect_in_time_is_an_error() {
        harnx_core::require_nextest();
        let Some(mut broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let client = async_nats::ConnectOptions::new()
            .max_reconnects(None)
            .connect(broker.url())
            .await
            .unwrap();
        broker.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        while client.connection_state() == State::Connected {
            assert!(
                Instant::now() < deadline,
                "the client noticed the broker go"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let error = reconnected(client, Instant::now() + Duration::from_millis(200))
            .await
            .expect_err("the broker is gone");
        assert!(error.is::<RecoveryDeadlineExceeded>(), "{error:#}");
    }

    /// Sharing across users would run one user's requests with another's
    /// permissions.
    #[test]
    fn different_users_and_passwords_are_different_keys() {
        let key = |user: &str, password: &str| {
            ClientKey::from(&NatsServerConfig {
                user: Some(user.into()),
                password: Some(password.into()),
                ..server("nats://127.0.0.1:1", None)
            })
        };
        assert!(key("a", "x") == key("a", "x"));
        assert!(key("a", "x") != key("b", "x"));
        assert!(key("a", "x") != key("a", "y"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn different_tokens_do_not_share() {
        harnx_core::require_nextest();
        let Some(broker) = spawn_nats_server().await.unwrap() else {
            return;
        };
        let count = Arc::new(AtomicUsize::new(0));
        for token in ["one", "two"] {
            let config = server(broker.url(), Some(token));
            lookup(&config, counted_connect(broker.url(), &count))
                .await
                .unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
