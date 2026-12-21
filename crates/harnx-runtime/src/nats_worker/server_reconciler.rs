//! Keep exactly the tool servers the active sessions need running.
//!
//! Sessions come and go, and different agents want different servers.
//! Starting every configured server up front costs a process per server for a
//! session that may use only one or two of them; stopping one the instant its
//! session ends restarts it moments later when the next session wants it. So:
//! reference count servers by [`ToolServerConfig::name`] across active
//! sessions, and let a server linger after its count hits zero before it is
//! actually stopped.

use super::daemon::WorkerDaemonConfig;
use super::daemon_background::should_start_tool_servers;
use super::tool_supervisor::ToolServerStartConfig;
use crate::config::{resolve_local_nats_server_config, GlobalConfig, ToolServerConfig};
use anyhow::Context;
use async_trait::async_trait;
use harnx_core::instance::ServerScope;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Mutex};
// tokio's clock, not std's, so tests can pause and advance time.
use tokio::time::Instant;

mod supervisor_launcher;
pub use supervisor_launcher::SupervisorLauncher;

/// Starting and stopping the actual processes, behind a trait so the
/// reference-counting rules can be tested without a broker or child
/// processes.
#[async_trait]
pub trait ServerLauncher: Send + Sync {
    async fn start(&self, server: &ToolServerConfig) -> anyhow::Result<()>;
    async fn stop(&self, config_name: &str);
}

/// One server's status in `ServerReconciler::state`.
enum Slot {
    /// Believed to be a live, registered process. `idle_since` is set the
    /// moment `users` drops to empty and cleared the moment a new user
    /// joins.
    Running {
        users: HashSet<String>,
        idle_since: Option<Instant>,
        /// How long after `idle_since` the server is stopped, resolved from
        /// the server's own `linger` setting when its entry was created.
        /// `None` means never stop it for idleness.
        linger: Option<Duration>,
        /// Turns `true` once the session that claimed this entry first has
        /// started the process. If that start fails or is abandoned, the
        /// sender is dropped instead; either way, waiters stop waiting. The
        /// next claim on an abandoned slot starts it (see `start_abandoned`).
        started: watch::Receiver<bool>,
    },
    /// `sweep` has begun tearing this name down and is awaiting
    /// `ServerLauncher::stop` outside the lock. Nothing may turn this back
    /// into `Running` in place — the process really is on its way out — so a
    /// session that wants this name while it's `Stopping` waits for `done`
    /// to resolve and then starts fresh (see `claim_or_wait`). `sweep`
    /// guarantees the entry is removed under the same lock before it lets
    /// `done` resolve, so a waiter that wakes and re-checks always finds
    /// `None`, never a second `Stopping`.
    ///
    /// This variant is what closes the race a same-tick `stop` used to hide:
    /// once `stop` started actually awaiting process exit and KV
    /// deregistration instead of dropping a `HashMap` entry, the window
    /// between "teardown begins" and "entry removed" stopped being
    /// negligible, and a session arriving in that window would join an
    /// entry `sweep` was about to delete out from under it — ending up with
    /// no server and no error.
    Stopping { done: watch::Receiver<()> },
}

/// What [`ServerReconciler::claim_users`] registered: the servers this
/// session must start itself, and those another session is still starting,
/// which [`ServerReconciler::start_claimed`] waits for instead.
#[derive(Default)]
pub struct Claimed {
    to_start: Vec<(ToolServerConfig, watch::Sender<bool>)>,
    starting: Vec<(String, watch::Receiver<bool>)>,
}

impl Claimed {
    pub fn is_empty(&self) -> bool {
        self.to_start.is_empty() && self.starting.is_empty()
    }

    /// The servers this session must start, then those it waits for.
    pub fn names(&self) -> Vec<&str> {
        self.to_start
            .iter()
            .map(|(server, _)| server.name.as_str())
            .chain(self.starting.iter().map(|(name, _)| name.as_str()))
            .collect()
    }
}

enum Claim {
    Start(Box<ToolServerConfig>, watch::Sender<bool>),
    Wait(String, watch::Receiver<bool>),
    Ready,
}

/// Reference-counts tool servers by [`ToolServerConfig::name`] across the
/// sessions that requested them, starting a server on its first user and
/// stopping it `linger` after its last user goes away. A server's own
/// [`ToolServerConfig::linger`] replaces the worker-wide `linger`; `never`
/// leaves it running until the worker shuts down.
pub struct ServerReconciler {
    launcher: Arc<dyn ServerLauncher>,
    state: Mutex<HashMap<String, Slot>>,
    linger: Duration,
}

impl ServerReconciler {
    pub fn new(launcher: Arc<dyn ServerLauncher>, linger: Duration) -> Self {
        Self {
            launcher,
            state: Mutex::new(HashMap::new()),
            linger,
        }
    }

    /// Register `session_id` as a user of each of `servers`, starting any
    /// that have no other user yet. A server already running for another
    /// session is reused, not restarted. A server mid-teardown is waited out
    /// and then started fresh — see `claim_or_wait`.
    ///
    /// Split into [`Self::claim_users`] (registration) and
    /// [`Self::start_claimed`] (the slow part) so a caller that wants to bound
    /// only the slow part — see `WorkerRuntime::start_session_tool_servers`,
    /// which times out and detaches `start_claimed` into the background but
    /// must not do that to `claim_users` — can call them separately instead.
    pub async fn session_started(&self, session_id: &str, servers: Vec<ToolServerConfig>) {
        let claimed = self.claim_users(session_id, servers).await;
        self.start_claimed(claimed).await;
    }

    /// Register `session_id` as a user of each of `servers`, returning the
    /// subset that actually need starting (first user of a fresh entry, or
    /// waited out a teardown and must start fresh) and the subset another
    /// session is still starting.
    ///
    /// Always run this to completion before any call to [`Self::session_ended`]
    /// for the same `session_id` — once it returns, `session_ended` is
    /// guaranteed to see (and release) every registration it made, even if
    /// the caller then abandons [`Self::start_claimed`] to a timeout. A
    /// caller that instead spawns this whole registration step into the
    /// background and times out on it can lose the race: `session_ended`
    /// runs first, sees nothing to release, and the registration that lands
    /// afterward pins the server as a "user" that will never end.
    pub async fn claim_users(&self, session_id: &str, servers: Vec<ToolServerConfig>) -> Claimed {
        // Claim each name concurrently, not one at a time: a name that is
        // mid-teardown can make `claim_or_wait` wait a while, and that must
        // not delay a different server this same session also asked for.
        let claims = servers
            .into_iter()
            .map(|server| self.claim_or_wait(session_id, server));
        let mut claimed = Claimed::default();
        for claim in futures_util::future::join_all(claims).await {
            match claim {
                Claim::Start(server, started) => claimed.to_start.push((*server, started)),
                Claim::Wait(name, started) => claimed.starting.push((name, started)),
                Claim::Ready => {}
            }
        }
        claimed
    }

    /// Start every server [`Self::claim_users`] said needs it, wait for those
    /// another session is still starting, then sweep. Without that wait, a
    /// session that joins a server mid-start goes on to discover tools before
    /// the server has registered any, and sees none of them.
    ///
    /// Safe to time out or abandon into the background: the only effect of
    /// skipping this is that `to_start`'s servers stay unregistered for this
    /// activation (degraded tools, not a correctness bug), because the user
    /// registration this depends on already landed in `claim_users`.
    pub async fn start_claimed(&self, claimed: Claimed) {
        // Never hold `state` across a launcher await: starting a process and
        // waiting on its registration can take seconds, and holding the lock
        // here would serialize every session activation behind whichever
        // server is slowest to come up.
        //
        // Start them concurrently rather than one at a time: sequential starts
        // sum each server's own startup timeout (three servers, one missing a
        // binary, is 3x that timeout), which the caller must fit inside the
        // activation's own ack window.
        let Claimed { to_start, starting } = claimed;
        let starts = to_start
            .into_iter()
            .map(|(server, started)| self.start_or_forget(server, started));
        let waits = starting.into_iter().map(|(_, mut started)| async move {
            // An error means the start failed or was abandoned: stop waiting.
            let _ = started.wait_for(|started| *started).await;
        });
        futures_util::future::join(
            futures_util::future::join_all(starts),
            futures_util::future::join_all(waits),
        )
        .await;
        self.sweep().await;
    }

    /// Register `session_id` as a user of `server`, first waiting out any
    /// teardown already in flight for the same name. Returns `Claim::Start`
    /// exactly when this call must start it itself: either it is the first
    /// user of a freshly inserted entry, or the entry it waited on finished
    /// tearing down, in which case it is now gone and needs a fresh start
    /// same as a first user would. Either way the caller starts it outside
    /// the lock. `Claim::Wait` means another session is still starting it.
    async fn claim_or_wait(&self, session_id: &str, server: ToolServerConfig) -> Claim {
        loop {
            let mut waiter = {
                let mut state = self.state.lock().await;
                match state.get_mut(&server.name) {
                    Some(Slot::Running {
                        users,
                        idle_since,
                        started,
                        ..
                    }) => {
                        users.insert(session_id.to_string());
                        *idle_since = None;
                        if *started.borrow() {
                            return Claim::Ready;
                        }
                        if start_abandoned(started) {
                            // Nobody is starting it and no process exists,
                            // so this session takes over the first start.
                            // Waiting out linger instead would strand the
                            // name forever under `linger: never`, and for as
                            // long as any user stays joined otherwise.
                            log::info!(
                                "tool server '{}': earlier start was abandoned; starting it for session {session_id}",
                                server.name
                            );
                            let (started_tx, fresh) = watch::channel(false);
                            *started = fresh;
                            return Claim::Start(Box::new(server), started_tx);
                        }
                        return Claim::Wait(server.name, started.clone());
                    }
                    Some(Slot::Stopping { done }) => done.clone(),
                    None => {
                        let (started_tx, started) = watch::channel(false);
                        state.insert(
                            server.name.clone(),
                            Slot::Running {
                                users: HashSet::from([session_id.to_string()]),
                                idle_since: None,
                                linger: server.idle_linger(self.linger),
                                started,
                            },
                        );
                        return Claim::Start(Box::new(server), started_tx);
                    }
                }
            };
            // A `watch` channel, not a `Notify`: `sweep` sends (or, on its
            // last iteration, just drops the sender) only after it has
            // already removed the entry under the same lock, but that send
            // can happen before this task ever gets here to await it. A
            // `Notify::notify_waiters` sent in that window would be lost;
            // `watch`'s "changed since this receiver was cloned" semantics
            // cannot miss it.
            let _ = waiter.changed().await;
        }
    }

    /// Start `server` and, on failure, remove it from `state` rather than
    /// leave it counted as running.
    ///
    /// There is deliberately no background retry loop for a failed start:
    /// on-demand starting means the next session that wants this server
    /// tries fresh, since it isn't in `state`. The trade-off is real — a
    /// session already running when a broken server gets fixed will not see
    /// it come back; only a later activation will. The old worker-wide retry
    /// loop this replaced covered that case, at the cost of retrying forever
    /// in the background for a server no active session wanted.
    async fn start_or_forget(&self, server: ToolServerConfig, started: watch::Sender<bool>) {
        match self.launcher.start(&server).await {
            Ok(()) => {
                started.send_replace(true);
            }
            Err(error) => {
                log::warn!("tool server '{}' unavailable: {error:#}", server.name);
                self.state.lock().await.remove(&server.name);
            }
        }
    }

    /// Remove `session_id` from every server's user set. A server that drops
    /// to zero users starts its linger window rather than stopping
    /// immediately.
    pub async fn session_ended(&self, session_id: &str) {
        self.release_users(session_id).await;
        self.sweep().await;
    }

    /// Release refcounts without waiting for child teardown. Reservation
    /// control uses this before replying, with sweeps owned by its loop.
    /// As with `session_ended`, claim registration must finish or be canceled
    /// before releasing the same user token.
    pub(super) async fn release_users(&self, session_id: &str) {
        let mut state = self.state.lock().await;
        for slot in state.values_mut() {
            if let Slot::Running {
                users, idle_since, ..
            } = slot
            {
                if users.remove(session_id) && users.is_empty() {
                    *idle_since = Some(Instant::now());
                }
            }
        }
    }

    /// Stop servers whose linger window has passed with no users left. A
    /// server whose start is still in flight waits for a later sweep (see
    /// `start_in_flight`).
    ///
    /// Moves each expired entry to `Slot::Stopping` before releasing the
    /// lock and awaiting `stop`, rather than leaving the `Running` entry in
    /// place until `stop` returns: a session that asks for this name during
    /// that window must not be handed a place in an entry that is already on
    /// its way out (see `claim_or_wait`). The transition happens under the
    /// same lock as the expiry check, so two concurrent sweeps can't both
    /// pick the same name and call `stop` on it twice.
    pub(super) async fn sweep(&self) {
        let expired: Vec<(String, watch::Sender<()>)> = {
            let mut state = self.state.lock().await;
            let names: Vec<String> = state
                .iter()
                .filter_map(|(name, slot)| match slot {
                    // `>=` rather than `>`: with `linger` at zero this must
                    // fire on the same call that dropped the last user.
                    Slot::Running {
                        idle_since,
                        linger: Some(linger),
                        started,
                        ..
                    } if !start_in_flight(started)
                        && idle_since.is_some_and(|since| since.elapsed() >= *linger) =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect();
            names
                .into_iter()
                .map(|name| {
                    let (done_tx, done_rx) = watch::channel(());
                    state.insert(name.clone(), Slot::Stopping { done: done_rx });
                    (name, done_tx)
                })
                .collect()
        };
        for (name, done) in expired {
            self.launcher.stop(&name).await;
            self.state.lock().await.remove(&name);
            // Wakes any `claim_or_wait` loop parked on this name's `done`
            // clone: dropping the sender closes the channel, and `changed`
            // reports that the same as a value change. The entry is already
            // gone by the time this runs, so whoever wakes retries into a
            // fresh start rather than a second `Stopping`.
            drop(done);
        }
    }

    /// Sorted names of servers currently believed running, for tests. A name
    /// mid-teardown (`Slot::Stopping`) is deliberately excluded — it is not
    /// running, it is on its way out.
    pub async fn running(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .state
            .lock()
            .await
            .iter()
            .filter_map(|(name, slot)| match slot {
                Slot::Running { .. } => Some(name.clone()),
                Slot::Stopping { .. } => None,
            })
            .collect();
        names.sort();
        names
    }
}

/// Whether the session that created this slot is still inside
/// `ServerLauncher::start`. `sweep` must leave such a slot alone even if its
/// users are gone and its linger has passed: `stop` would find no process to
/// stop yet, and the start finishing afterwards would leave a process no slot
/// tracks. Once the start succeeds (`true`) the next sweep can expire it; a
/// failed start removes the slot itself, and an abandoned one drops the
/// sender, which closes the channel.
fn start_in_flight(started: &watch::Receiver<bool>) -> bool {
    !*started.borrow() && started.has_changed().is_ok()
}

/// Whether this slot's first start was abandoned: its future was dropped
/// before `ServerLauncher::start` returned (a reservation setup timeout, an
/// aborted activation), closing the channel while still `false`. A failed
/// start removes its slot, so only abandonment leaves one in this state.
///
/// Closure is checked before the value, never after: a successful start
/// sends `true` and then drops the sender outside the `state` lock, so
/// reading `false` first and closure second could mistake that start for an
/// abandoned one and launch the server twice. Once the sender is gone the
/// value can't change, so reading it after closure is final.
fn start_abandoned(started: &watch::Receiver<bool>) -> bool {
    started.has_changed().is_err() && !*started.borrow()
}

/// Every enabled tool server across the whole config, regardless of which
/// agent (if any) uses it.
///
/// The gate for building a [`ServerReconciler`] at all: a superset here is
/// safe (a session only ever asks the reconciler to start the subset its own
/// agent uses; see `PreparedActivationAgent::tool_servers`), but an empty result must
/// stop this worker from resolving a broker address for nothing, same as
/// [`should_start_tool_servers`].
pub(super) fn all_enabled_tool_servers(config: &GlobalConfig) -> Vec<ToolServerConfig> {
    config
        .read()
        .tool_servers
        .iter()
        .filter(|server| server.enabled)
        .cloned()
        .collect()
}

/// Build the reconciler that starts and stops this worker's own tool servers
/// as sessions activate and finish, or `None` when there is nothing this
/// worker could ever be asked to start.
///
/// Resolves the broker address once, eagerly, here at startup — exactly like
/// the old one-shot batch start used to — which is safe only because the
/// caller gates this on [`should_start_tool_servers`] over the *unfiltered*
/// server list first: nothing configured anywhere means no resolution, same
/// invariant the old one-shot start honored per agent.
pub(super) async fn build_server_reconciler(
    daemon: &WorkerDaemonConfig,
    client: async_nats::Client,
    instance_id: &ServerScope,
    all_servers: &[ToolServerConfig],
) -> Option<Arc<ServerReconciler>> {
    if !should_start_tool_servers(daemon.manage_servers, all_servers) {
        return None;
    }
    if let Some(launcher) = daemon.server_launcher() {
        return Some(Arc::new(ServerReconciler::new(
            launcher,
            daemon.tool_server_linger,
        )));
    }
    let result = async {
        let server = resolve_local_nats_server_config().await?;
        let token = server
            .token
            .as_deref()
            .context("local NATS tool servers require HARNX_NATS_TOKEN")?;
        let start = ToolServerStartConfig::new(client, instance_id.clone(), &server.url, token)
            .with_replicas(server.replicas)
            .with_broker_settings(&harnx_nats_common::connect::NatsEndpoint::from(&server));
        anyhow::Result::<SupervisorLauncher>::Ok(SupervisorLauncher::new(start))
    }
    .await;
    match result {
        Ok(launcher) => Some(Arc::new(ServerReconciler::new(
            Arc::new(launcher),
            daemon.tool_server_linger,
        ))),
        Err(error) => {
            log::warn!("local NATS tool servers disabled; continuing with stdio tools: {error:#}");
            None
        }
    }
}
