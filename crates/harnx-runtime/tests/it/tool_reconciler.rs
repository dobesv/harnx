//! Refcount and linger rules for `ServerReconciler`, pinned against a fake
//! launcher so they need no broker and no child processes.
//!
//! Sibling files split by topic: `tool_reconciler_race.rs` (teardown/start
//! races and concurrency) and `tool_reconciler_e2e.rs` (a real managing
//! worker against a real broker and real server binaries).

use async_trait::async_trait;
use harnx_runtime::config::{ToolServerConfig, ToolServerLinger};
use harnx_runtime::nats_worker::server_reconciler::{ServerLauncher, ServerReconciler};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct FakeLauncher {
    started: Mutex<Vec<String>>,
    stopped: Mutex<Vec<String>>,
}

#[async_trait]
impl ServerLauncher for FakeLauncher {
    async fn start(&self, server: &ToolServerConfig) -> anyhow::Result<()> {
        self.started.lock().unwrap().push(server.name.clone());
        Ok(())
    }
    async fn stop(&self, config_name: &str) {
        self.stopped.lock().unwrap().push(config_name.to_string());
    }
}

/// A launcher whose `start` always fails, for the "one bad server must not
/// cost the session the others" rule.
#[derive(Default)]
struct FailingLauncher {
    started_attempts: Mutex<Vec<String>>,
}

#[async_trait]
impl ServerLauncher for FailingLauncher {
    async fn start(&self, server: &ToolServerConfig) -> anyhow::Result<()> {
        self.started_attempts
            .lock()
            .unwrap()
            .push(server.name.clone());
        anyhow::bail!("boom")
    }
    async fn stop(&self, _config_name: &str) {}
}

fn tool_server(name: &str) -> ToolServerConfig {
    // `ToolServerConfig` does not derive `Default`, so every field is
    // explicit. Same shape as `fn tool_server` in the `daemon.rs` test module
    // and this file's siblings — keep them in sync.
    ToolServerConfig {
        middleware: Default::default(),
        name: name.to_string(),
        command: format!("harnx-{name}-server"),
        args: Vec::new(),
        env: Default::default(),
        enabled: true,
        description: None,
        package: None,
        hooks: None,
        linger: None,
    }
}

#[tokio::test]
async fn a_server_two_sessions_share_stays_up_until_both_end() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::ZERO);

    reconciler
        .session_started("s1", vec![tool_server("time")])
        .await;
    reconciler
        .session_started("s2", vec![tool_server("time")])
        .await;
    assert_eq!(reconciler.running().await, vec!["time"]);
    assert_eq!(
        launcher.started.lock().unwrap().len(),
        1,
        "the second session must reuse the running server, not start a second one"
    );

    reconciler.session_ended("s1").await;
    assert_eq!(
        reconciler.running().await,
        vec!["time"],
        "s2 still needs it"
    );
    assert!(launcher.stopped.lock().unwrap().is_empty());

    reconciler.session_ended("s2").await;
    assert!(reconciler.running().await.is_empty());
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);
}

#[tokio::test]
async fn linger_keeps_a_server_up_across_back_to_back_sessions() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(30));

    reconciler
        .session_started("s1", vec![tool_server("time")])
        .await;
    reconciler.session_ended("s1").await;
    assert_eq!(
        reconciler.running().await,
        vec!["time"],
        "within the linger window the process should be reused, not restarted"
    );

    reconciler
        .session_started("s2", vec![tool_server("time")])
        .await;
    assert_eq!(
        launcher.started.lock().unwrap().len(),
        1,
        "no restart should have happened"
    );
    assert!(launcher.stopped.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unrelated_servers_do_not_share_a_refcount() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::ZERO);

    reconciler
        .session_started("s1", vec![tool_server("time"), tool_server("plans")])
        .await;
    assert_eq!(reconciler.running().await, vec!["plans", "time"]);

    reconciler.session_ended("s1").await;
    assert!(
        reconciler.running().await.is_empty(),
        "both servers lost their only user"
    );
    let mut stopped = launcher.stopped.lock().unwrap().clone();
    stopped.sort();
    assert_eq!(stopped, vec!["plans", "time"]);
}

#[tokio::test]
async fn a_server_that_fails_to_start_is_not_counted_as_running() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FailingLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::ZERO);

    reconciler
        .session_started("s1", vec![tool_server("broken")])
        .await;

    assert!(
        reconciler.running().await.is_empty(),
        "a server that failed to start must not be tracked as running"
    );
    assert_eq!(
        launcher.started_attempts.lock().unwrap().as_slice(),
        ["broken"]
    );
}

fn tool_server_with_linger(name: &str, linger: Option<ToolServerLinger>) -> ToolServerConfig {
    ToolServerConfig {
        linger,
        ..tool_server(name)
    }
}

/// Runs a sweep without ending or starting anything real: `session_started`
/// sweeps once its (empty) claim is done.
async fn sweep(reconciler: &ServerReconciler) {
    reconciler.session_started("sweeper", Vec::new()).await;
}

#[tokio::test(start_paused = true)]
async fn unset_linger_uses_the_worker_wide_linger() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(30));

    reconciler
        .session_started("s1", vec![tool_server("time")])
        .await;
    reconciler.session_ended("s1").await;

    tokio::time::advance(Duration::from_secs(29)).await;
    sweep(&reconciler).await;
    assert_eq!(reconciler.running().await, vec!["time"]);

    tokio::time::advance(Duration::from_secs(1)).await;
    sweep(&reconciler).await;
    assert!(reconciler.running().await.is_empty());
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);
}

#[tokio::test(start_paused = true)]
async fn shorter_linger_override_stops_the_server_sooner() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(60));
    let server = tool_server_with_linger(
        "time",
        Some(ToolServerLinger::After(Duration::from_secs(5))),
    );

    reconciler.session_started("s1", vec![server]).await;
    reconciler.session_ended("s1").await;

    tokio::time::advance(Duration::from_secs(4)).await;
    sweep(&reconciler).await;
    assert_eq!(reconciler.running().await, vec!["time"]);

    tokio::time::advance(Duration::from_secs(1)).await;
    sweep(&reconciler).await;
    assert!(
        reconciler.running().await.is_empty(),
        "the 5 s override must win over the 60 s worker linger"
    );
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);
}

#[tokio::test(start_paused = true)]
async fn longer_linger_override_outlives_the_worker_wide_linger() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(30));
    let server = tool_server_with_linger(
        "time",
        Some(ToolServerLinger::After(Duration::from_secs(120))),
    );

    reconciler.session_started("s1", vec![server]).await;
    reconciler.session_ended("s1").await;

    tokio::time::advance(Duration::from_secs(119)).await;
    sweep(&reconciler).await;
    assert_eq!(reconciler.running().await, vec!["time"]);
    assert!(launcher.stopped.lock().unwrap().is_empty());

    tokio::time::advance(Duration::from_secs(1)).await;
    sweep(&reconciler).await;
    assert!(reconciler.running().await.is_empty());
}

/// Covers the reconciler's half of `never`: it never stops the server for
/// idleness, reuses it for later sessions, and holds no reference to the
/// launcher once the worker drops it. Killing the child on that drop is
/// `SupervisorLauncher`'s job (`kill_on_drop` in `tool_supervisor.rs`), which
/// this fake launcher doesn't model.
#[tokio::test(start_paused = true)]
async fn never_is_not_stopped_for_idleness() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(60));

    reconciler
        .session_started(
            "s1",
            vec![
                tool_server_with_linger("reviews", Some(ToolServerLinger::Never)),
                tool_server("time"),
            ],
        )
        .await;
    reconciler.session_ended("s1").await;

    // Far past the 60 s worker linger, over many sweeps.
    for _ in 0..24 {
        tokio::time::advance(Duration::from_secs(300)).await;
        sweep(&reconciler).await;
    }
    assert_eq!(
        reconciler.running().await,
        vec!["reviews"],
        "`never` must survive; the default-linger server must not"
    );
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);

    // A later session reuses it instead of restarting it.
    reconciler
        .session_started(
            "s2",
            vec![tool_server_with_linger(
                "reviews",
                Some(ToolServerLinger::Never),
            )],
        )
        .await;
    assert_eq!(
        launcher.started.lock().unwrap().as_slice(),
        ["reviews", "time"],
        "no restart for a server that never lingered out"
    );
    reconciler.session_ended("s2").await;
    tokio::time::advance(Duration::from_secs(3600)).await;
    sweep(&reconciler).await;
    assert_eq!(reconciler.running().await, vec!["reviews"]);
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);

    // Worker shutdown drops the reconciler; nothing in it may keep the
    // launcher (and with it the supervised children) alive.
    drop(reconciler);
    assert_eq!(Arc::strong_count(&launcher), 1);
}

/// A reservation whose setup times out drops its `Claimed` before starting
/// anything, closing the slot's start channel while still `false`. Under
/// `never` no sweep reaps that slot, so the next claim must take over the
/// first start instead of waiting on a start nobody is running.
#[tokio::test(start_paused = true)]
async fn an_abandoned_start_under_never_is_retried_by_the_next_claim() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(60));
    let reviews = || tool_server_with_linger("reviews", Some(ToolServerLinger::Never));

    drop(reconciler.claim_users("s1", vec![reviews()]).await);
    reconciler.session_ended("s1").await;
    tokio::time::advance(Duration::from_secs(3600)).await;
    sweep(&reconciler).await;
    assert!(launcher.started.lock().unwrap().is_empty());

    let claimed = reconciler.claim_users("s2", vec![reviews()]).await;
    assert_eq!(
        claimed.names(),
        ["reviews"],
        "the next claim must start the server the abandoned claim never did"
    );
    reconciler.start_claimed(claimed).await;
    assert_eq!(launcher.started.lock().unwrap().as_slice(), ["reviews"]);
    assert_eq!(reconciler.running().await, vec!["reviews"]);

    // Once started, it's an ordinary live `never` slot again: reused, kept.
    reconciler.session_ended("s2").await;
    tokio::time::advance(Duration::from_secs(3600)).await;
    reconciler.session_started("s3", vec![reviews()]).await;
    assert_eq!(launcher.started.lock().unwrap().as_slice(), ["reviews"]);
    assert!(launcher.stopped.lock().unwrap().is_empty());
}

/// Same takeover with a finite linger while another user is still joined:
/// sweep can't reap a slot that has users, so before this a retry would
/// wait on the dead channel and leave the server unstarted.
#[tokio::test(start_paused = true)]
async fn an_abandoned_start_with_users_left_is_retried_by_the_next_claim() {
    harnx_core::require_nextest();
    let launcher = Arc::new(FakeLauncher::default());
    let reconciler = ServerReconciler::new(launcher.clone(), Duration::from_secs(60));

    let first = reconciler
        .claim_users("s1", vec![tool_server("time")])
        .await;
    let joined = reconciler
        .claim_users("s2", vec![tool_server("time")])
        .await;
    assert_eq!(joined.names(), ["time"], "s2 waits on s1's start");
    drop(first);
    reconciler.session_ended("s1").await;
    // s2's wait sees the closed channel and gives up without starting.
    reconciler.start_claimed(joined).await;
    assert!(launcher.started.lock().unwrap().is_empty());

    reconciler
        .session_started("s3", vec![tool_server("time")])
        .await;
    assert_eq!(launcher.started.lock().unwrap().as_slice(), ["time"]);
    assert_eq!(reconciler.running().await, vec!["time"]);

    // The takeover kept s2 as a user: s3 leaving doesn't idle the server.
    reconciler.session_ended("s3").await;
    tokio::time::advance(Duration::from_secs(120)).await;
    sweep(&reconciler).await;
    assert_eq!(reconciler.running().await, vec!["time"]);
    assert!(launcher.stopped.lock().unwrap().is_empty());

    reconciler.session_ended("s2").await;
    tokio::time::advance(Duration::from_secs(120)).await;
    sweep(&reconciler).await;
    assert!(reconciler.running().await.is_empty());
    assert_eq!(launcher.stopped.lock().unwrap().as_slice(), ["time"]);
}
