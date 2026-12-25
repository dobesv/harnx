//! Startup retries (issue #3704): with NATS or the upstream unavailable at
//! startup, the process keeps retrying instead of exiting, registers nothing
//! until the catalog loads, and ends promptly and cleanly on a signal.

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};

use super::fixture::{first_text, ok, poll_until, text_args, tool_names, Broker, Launch, Remote};
use super::upstream::MockUpstream;

/// Logged once per failed upstream startup attempt.
const UPSTREAM_RETRY: &str = "remote MCP startup attempt";
/// Logged once per failed NATS connect attempt.
const NATS_RETRY: &str = "NATS connect attempt";
/// How long a signalled process may take to exit.
const SHUTDOWN_BOUND: Duration = Duration::from_secs(5);
/// Covers a few backoff delays (1 s, 2 s, 4 s) plus one 10 s startup budget.
const RETRY_WAIT: Duration = Duration::from_secs(45);
/// The startup error of an attempt that ran out of time.
const CONNECT_TIMED_OUT: &str = "timed out connecting to the remote MCP server";
/// The first NATS warning comes after the connect's own 15 s recovery window.
const NATS_RETRY_WAIT: Duration = Duration::from_secs(60);

/// A free loopback port. The listener is dropped, so the port is only
/// reserved by convention until the caller binds it.
fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

/// Binds a loopback port without listening on it: connects to it fail, and
/// no other process (or ephemeral outbound socket) can take the port while
/// the binary waits on it. Linux refuses the connects, as with no broker
/// running. macOS drops them, so there each one lasts until the client's own
/// 2-second connect timeout; the 15-second recovery window the test waits
/// for ends the same either way. A port
/// freed right away could be taken by another test's broker during the
/// 15-second NATS recovery window, and the binary would register there.
fn hold_refusing_port() -> Result<(tokio::net::TcpSocket, u16)> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))?;
    let port = socket.local_addr()?.port();
    Ok((socket, port))
}

async fn healthz_status(client: &reqwest::Client, addr: &str) -> Result<u16> {
    Ok(client
        .get(format!("http://{addr}/healthz"))
        .send()
        .await?
        .status()
        .as_u16())
}

/// Polls /healthz until it answers `status`.
async fn wait_for_healthz(addr: &str, status: u16) -> Result<()> {
    // Loopback only: a proxy from the environment must not see the probe.
    let client = reqwest::Client::builder().no_proxy().build()?;
    let deadline = tokio::time::Instant::now() + super::fixture::DEADLINE;
    loop {
        match healthz_status(&client, addr).await {
            Ok(actual) if actual == status => return Ok(()),
            last => anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "/healthz never answered {status}; last {last:?}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A1: an upstream that refuses `initialize` at startup is retried with the
/// process alive, unregistered and not ready; once it recovers, the
/// registration carries the filtered and patched catalog and calls work.
#[tokio::test(flavor = "multi_thread")]
async fn upstream_down_at_startup_is_retried_until_it_registers() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream.state.fail_initialize.store(true, Ordering::SeqCst);
    let healthz = format!("127.0.0.1:{}", free_port()?);
    let mut remote = Launch::new(
        "startup-retry",
        &[
            "--url",
            &upstream.url,
            "--enable-tool",
            "echo",
            "--enable-tool",
            "admin_*",
            "--enable-tool",
            "big",
            "--tools-list-patch",
            r#".tools |= map(select(.name != "admin_delete"))"#,
            "--healthz-addr",
            &healthz,
        ],
    )
    .spawn(&broker)?;
    remote
        .wait_for_stderr(UPSTREAM_RETRY, 2, RETRY_WAIT)
        .await?;
    assert!(remote.is_running()?, "{}", remote.stderr.text());
    assert!(
        broker.registry_keys().await?.is_empty(),
        "nothing may be registered while retrying"
    );
    wait_for_healthz(&healthz, 503).await?;

    upstream
        .state
        .fail_initialize
        .store(false, Ordering::SeqCst);
    let registration = remote.registration(&broker).await?;
    assert_eq!(tool_names(&registration), vec!["big", "echo"]);
    let result = ok(remote.call(&broker, "echo", text_args("hi")).await?)?;
    assert!(first_text(&result).contains("hi"), "{result}");
    wait_for_healthz(&healthz, 200).await?;

    let stderr = remote.shutdown().await?;
    assert!(stderr.contains("succeeded after"), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

/// Shared by the A2 tests: the listing fails (or stalls) after a successful
/// `initialize`, then a later attempt's `initialize` is refused, and only
/// then does the upstream recover. Each retry opens a fresh session rather
/// than reusing the half-started one, and none of it reads as a lost or
/// failed-to-reconnect serving session: those lines belong to calls.
async fn assert_failed_listing_is_retried(stall: bool) -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    let state = std::sync::Arc::clone(&upstream.state);
    if stall {
        state.list_gate.hold();
    } else {
        state.fail_list.store(true, Ordering::SeqCst);
    }
    let mut remote = Launch::new("listing-retry", &["--url", &upstream.url]).spawn(&broker)?;
    remote
        .wait_for_stderr(UPSTREAM_RETRY, 1, RETRY_WAIT)
        .await?;
    assert!(
        state.list_count.load(Ordering::SeqCst) >= 1,
        "the first attempt must reach tools/list: {}",
        remote.stderr.text()
    );
    if stall {
        assert!(
            remote.stderr.text().contains(CONNECT_TIMED_OUT),
            "{}",
            remote.stderr.text()
        );
    }
    assert!(broker.registry_keys().await?.is_empty());

    // The listing keeps failing until an attempt's `initialize` has been
    // refused, so at least one startup handshake fails after an earlier
    // one succeeded, whatever the backoff timing.
    state.fail_initialize.store(true, Ordering::SeqCst);
    anyhow::ensure!(
        poll_until(|| state.refused_initialize.load(Ordering::SeqCst) >= 1).await,
        "no startup attempt reached the refused initialize: {}",
        remote.stderr.text()
    );
    state.fail_initialize.store(false, Ordering::SeqCst);
    state.fail_list.store(false, Ordering::SeqCst);
    state.list_gate.release();
    remote.registration(&broker).await?;
    // The first listing's session, the refused one, and the one that
    // registered.
    let initialized = state.initialize_count.load(Ordering::SeqCst);
    assert!(
        initialized >= 3,
        "each retry must initialize a new session ({initialized})"
    );
    let stderr = remote.shutdown().await?;
    assert!(!stderr.contains("session was lost"), "{stderr}");
    assert!(!stderr.contains("the next call tries again"), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

/// A2(a): `tools/list` errors after a successful `initialize`.
#[tokio::test(flavor = "multi_thread")]
async fn failed_tool_listing_at_startup_is_retried_on_a_new_session() -> Result<()> {
    harnx_core::require_nextest();
    assert_failed_listing_is_retried(false).await
}

/// A2(b): `tools/list` outlasts the per-attempt startup budget.
#[tokio::test(flavor = "multi_thread")]
async fn stalled_tool_listing_at_startup_is_retried_on_a_new_session() -> Result<()> {
    harnx_core::require_nextest();
    assert_failed_listing_is_retried(true).await
}

/// Signals `remote` and asserts a clean exit within [`SHUTDOWN_BOUND`].
async fn assert_signal_exits_cleanly(remote: Remote, signal: &str) -> Result<String> {
    remote.signal(signal).await?;
    let (status, stderr) = remote.exit_within(SHUTDOWN_BOUND).await?;
    assert!(
        status.success(),
        "SIG{signal} must exit 0 ({status}): {stderr}"
    );
    Ok(stderr)
}

/// A4(i): a signal during the backoff sleep between upstream attempts.
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_the_startup_backoff_exits_cleanly() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream.state.fail_initialize.store(true, Ordering::SeqCst);
    let mut remote = Launch::new("backoff-signal", &["--url", &upstream.url]).spawn(&broker)?;
    // After the second failure the process sleeps for 2 s before the next.
    remote
        .wait_for_stderr(UPSTREAM_RETRY, 2, RETRY_WAIT)
        .await?;
    assert_signal_exits_cleanly(remote, "TERM").await?;
    assert!(broker.registry_keys().await?.is_empty());
    upstream.shutdown().await;
    Ok(())
}

/// A4(ii): a signal while an upstream attempt is in flight (its
/// `initialize` held open by the mock).
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_an_upstream_attempt_exits_cleanly() -> Result<()> {
    harnx_core::require_nextest();
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let upstream = MockUpstream::spawn().await?;
    upstream.state.fail_initialize.store(true, Ordering::SeqCst);
    upstream.state.initialize_gate.hold();
    let remote = Launch::new("attempt-signal", &["--url", &upstream.url]).spawn(&broker)?;
    let state = std::sync::Arc::clone(&upstream.state);
    anyhow::ensure!(
        poll_until(|| state.initialize_count.load(Ordering::SeqCst) >= 1).await,
        "the upstream never saw initialize: {}",
        remote.stderr.text()
    );
    let stderr = assert_signal_exits_cleanly(remote, "TERM").await?;
    assert!(!stderr.contains(UPSTREAM_RETRY), "{stderr}");
    assert!(broker.registry_keys().await?.is_empty());
    upstream.state.initialize_gate.release();
    upstream.shutdown().await;
    Ok(())
}

/// A4(iii): SIGINT while the NATS connect is in flight, against a listener
/// that accepts the TCP connection but never sends the NATS `INFO`.
#[tokio::test(flavor = "multi_thread")]
async fn sigint_during_a_nats_connect_exits_cleanly() -> Result<()> {
    harnx_core::require_nextest();
    let upstream = MockUpstream::spawn().await?;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let nats_url = format!("nats://{}", silent.local_addr()?);
    let remote = Launch::new("connect-signal", &["--url", &upstream.url]).spawn_at(&nats_url)?;
    let (_held, _) = tokio::time::timeout(super::fixture::DEADLINE, silent.accept())
        .await
        .context("harnx-mcp-remote never dialled NATS")??;
    let stderr = assert_signal_exits_cleanly(remote, "INT").await?;
    assert_eq!(
        upstream.state.initialize_count.load(Ordering::SeqCst),
        0,
        "the upstream is only started after NATS: {stderr}"
    );
    upstream.shutdown().await;
    Ok(())
}

/// A5: NATS absent at startup, then started on the URL's port: the process
/// keeps retrying and registers once the broker is up.
#[tokio::test(flavor = "multi_thread")]
async fn nats_absent_at_startup_is_retried_until_it_registers() -> Result<()> {
    harnx_core::require_nextest();
    let upstream = MockUpstream::spawn().await?;
    let (held, port) = hold_refusing_port()?;
    let mut remote = Launch::new("nats-retry", &["--url", &upstream.url])
        .spawn_at(&format!("nats://127.0.0.1:{port}"))?;
    remote
        .wait_for_stderr(NATS_RETRY, 1, NATS_RETRY_WAIT)
        .await?;
    assert!(remote.is_running()?, "{}", remote.stderr.text());
    // The whole line is fixed text: nothing from the error chain, which
    // names the URL, reaches it. A refused connect ends as an IO error, or
    // as the connect's recovery deadline when that cuts the last try short.
    let text = remote.stderr.text();
    let warning = text
        .lines()
        .find(|line| line.contains(NATS_RETRY))
        .context("NATS warning line")?;
    assert!(
        ["IO error", "recovery deadline exceeded"]
            .iter()
            .any(|kind| {
                warning.ends_with(&format!(
                    "harnx-mcp-remote: NATS connect attempt 1 failed ({kind}); retrying in 1s"
                ))
            }),
        "{warning}"
    );
    drop(held);
    let Some(broker) = Broker::on_port(port).await? else {
        return Ok(());
    };
    remote.registration(&broker).await?;
    let result = ok(remote.call(&broker, "echo", text_args("late")).await?)?;
    assert!(first_text(&result).contains("late"), "{result}");
    let stderr = remote.shutdown().await?;
    assert!(stderr.contains("NATS connect succeeded after"), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}
