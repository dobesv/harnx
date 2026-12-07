//! Resume loads stay bounded: a cluster that never answers times out
//! without hiding the others, and no listing outlives the TUI.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn hung_cluster_times_out_without_hiding_others() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    // `shared` never answers, like a managed-local broker that never
    // becomes ready; no permit is ever added.
    let never = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([
            (
                "shared",
                Listing::Gated(never, vec![matching("s1", "coder", 20)]),
            ),
            ("other", Listing::Ready(vec![matching("b1", "coder", 10)])),
        ]),
    );
    let tui = harness.tui();
    tui.resume_load_override.as_mut().unwrap().timeout = Some(Duration::from_millis(100));
    tui.open_agent_picker().await;
    tokio::time::timeout(Duration::from_secs(5), tui.join_resume_load_for_test())
        .await
        .expect("the hung cluster's task never ended");
    drain(tui).await;

    assert_eq!(probe.ended(), 2, "the hung listing was dropped");
    assert_eq!(probe.finished(), 1, "only the healthy listing finished");
    assert!(
        !probe.abort_for("shared").aborted(),
        "the listing timed out; the load itself was not cancelled"
    );
    assert_eq!(
        shown_resume_rows(tui),
        vec![resume_item("other", "coder", "b1")]
    );
    assert_eq!(picker(tui).3.error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn exiting_the_tui_cancels_the_load() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let never = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([
            ("shared", Listing::Gated(never.clone(), Vec::new())),
            ("other", Listing::Gated(never, Vec::new())),
        ]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "both listings to start", |_| probe.listed() == 2).await;
    let aborts = [probe.abort_for("shared"), probe.abort_for("other")];

    // Ctrl+D exits straight from the open picker without closing it.
    tui.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .await
        .unwrap();
    assert!(tui.app.should_quit || tui.abort_signal.aborted_ctrld());
    // Exit cleanup runs however the TUI ends; dropping it is the last step
    // of every exit path.
    drop(harness);

    assert!(
        aborts.iter().all(|abort| abort.aborted()),
        "exit aborts listings"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while probe.ended() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "listings outlived the TUI"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(probe.finished(), 0);
}
