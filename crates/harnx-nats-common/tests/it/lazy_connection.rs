//! `LazyNatsConnection` opens one connection for all callers and clones,
//! shares one failed attempt among the callers that waited on it, and
//! retries on the next call instead of keeping the error.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use harnx_nats_common::lazy_connection::LazyNatsConnection;

const CALLERS: usize = 4;

fn local_lazy(port: u16) -> LazyNatsConnection {
    LazyNatsConnection::with_url(format!("nats://127.0.0.1:{port}"))
}

#[tokio::test]
async fn concurrent_cold_callers_and_clones_share_one_connection() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = harnx_test_bins::spawn_nats_server().await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    let lazy = LazyNatsConnection::with_url(server.url());
    let clones: Vec<_> = (0..CALLERS).map(|_| lazy.clone()).collect();

    let connections =
        futures_util::future::try_join_all(clones.iter().map(LazyNatsConnection::get)).await?;
    let first = connections[0];
    for connection in &connections {
        assert!(std::ptr::eq(first, *connection));
    }
    assert!(std::ptr::eq(first, lazy.get().await?));
    Ok(())
}

/// Callers that queue behind a failing connect get that attempt's error
/// rather than each running their own: one TCP connection reaches the
/// listener, not one per caller.
#[tokio::test]
async fn concurrent_cold_callers_share_one_failed_attempt() -> Result<()> {
    harnx_core::require_nextest();
    // Accepts and then hangs up without the NATS INFO line, after a pause
    // long enough that every caller is queued behind the first attempt.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let fake = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                drop(socket);
            });
        }
    });

    let lazy = local_lazy(port);
    let clones: Vec<_> = (0..CALLERS).map(|_| lazy.clone()).collect();
    let results = futures_util::future::join_all(clones.iter().map(LazyNatsConnection::get)).await;
    let accepted_by_cold_callers = accepted.load(Ordering::SeqCst);

    let errors: Vec<String> = results
        .into_iter()
        .map(|result| result.expect_err("nothing speaks NATS here").to_string())
        .collect();
    assert!(errors.iter().all(|error| error == "connect to NATS server"));
    assert_eq!(
        accepted_by_cold_callers, 1,
        "one attempt for {CALLERS} callers"
    );

    // The failure isn't cached: a later call makes a new attempt.
    assert!(lazy.get().await.is_err());
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    fake.abort();
    Ok(())
}

#[tokio::test]
async fn failed_connect_is_retried_on_next_call() -> Result<()> {
    harnx_core::require_nextest();
    // Reserve a free port, then release it so nothing is listening yet.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let lazy = local_lazy(port);
    let error = lazy
        .get()
        .await
        .expect_err("connect with no server must fail");
    // The shared error keeps the original's message and chain.
    let chain = format!("{error:#}");
    assert!(chain.starts_with("connect to NATS server: "), "{chain}");
    assert_eq!(
        chain.matches("connect to NATS server").count(),
        1,
        "{chain}"
    );

    let Some(_server) = harnx_test_bins::spawn_nats_server_on_port(port).await? else {
        eprintln!("skipping: no nats-server binary available");
        return Ok(());
    };
    lazy.get().await?;
    Ok(())
}

/// Cancelling the caller that holds the attempt mid-connect releases it: a
/// caller queued behind it makes its own attempt rather than hanging.
#[tokio::test]
async fn queued_caller_survives_cancelled_attempt() -> Result<()> {
    harnx_core::require_nextest();
    // The first connection is held open without the NATS INFO line, so its
    // connect never finishes; later ones are hung up on at once.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let fake = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                held.push(socket);
            }
        }
    });

    let lazy = local_lazy(port);
    let holder = tokio::spawn({
        let lazy = lazy.clone();
        async move { lazy.get().await.map(|_| ()) }
    });
    while accepted.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let waiter = tokio::spawn({
        let lazy = lazy.clone();
        async move { lazy.get().await.map(|_| ()) }
    });
    // Give the waiter time to queue behind the holder before cancelling it.
    tokio::time::sleep(Duration::from_millis(100)).await;
    holder.abort();

    let result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("the queued caller must not hang")?;
    assert!(result.is_err(), "nothing speaks NATS here");
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        2,
        "the waiter made its own attempt"
    );
    fake.abort();
    Ok(())
}
