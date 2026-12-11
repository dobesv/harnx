use std::sync::Arc;

use harnx_structure::overflow::OverflowMode;
use serde_json::json;

use super::*;
use crate::bash_inner::media::tests::{
    forwarding::{canonical_cid, TypedStore},
    MemoryStore,
};
use crate::bash_provider::{BashOutcome, BashToolParams};

const MIB: u64 = 1024 * 1024;

fn stored(n: usize, size: u64) -> ImageCandidate {
    ImageCandidate {
        source_cid: format!("cid:media:pantheon%2Fatlas/inner1/{n:064x}"),
        mime: "image/png".into(),
        size: Some(size),
        source: ImageSource::Stored,
    }
}

fn link(cid: &str) -> ImageCandidate {
    ImageCandidate {
        source_cid: cid.into(),
        mime: "image/png".into(),
        size: Some(68),
        source: ImageSource::PassThrough,
    }
}

/// A stored image of `bytes`, under the CID this run's store gives them.
fn stored_bytes(bytes: &[u8]) -> ImageCandidate {
    ImageCandidate {
        source_cid: canonical_cid("image/png", bytes),
        mime: "image/png".into(),
        size: Some(bytes.len() as u64),
        source: ImageSource::Stored,
    }
}

fn missing_link(n: usize) -> ImageCandidate {
    link(&format!("cid:media:pantheon%2Fatlas/inner1/{n:064x}"))
}

fn registry(entries: &[(&str, ImageCandidate)]) -> ImageCandidates {
    let mut registry = ImageCandidates::default();
    for (marker, candidate) in entries {
        registry.register((*marker).into(), candidate.clone());
    }
    registry
}

async fn resolved(matched: Vec<ImageCandidate>, store: &Arc<TypedStore>) -> StdoutImages {
    let mut images = StdoutImages::new(matched);
    images
        .resolve(true, Some(store.as_ref()), Some(store.as_ref()))
        .await;
    images
}

#[test]
fn only_exact_complete_lines_match_once_each_in_first_occurrence_order() {
    let registry = registry(&[("[a]", stored(1, 1)), ("[b]", stored(2, 1))]);
    let stdout = "x [a]\n[b]\n [a]\n[a] \n[a]\n[b]\n[a]\n";
    let matched = match_markers(stdout, false, &registry);
    assert_eq!(matched, [stored(2, 1), stored(1, 1)]);
}

#[test]
fn an_unterminated_last_line_counts_unless_capture_cut_it() {
    let registry = registry(&[("[a]", stored(1, 1))]);
    assert_eq!(match_markers("[a]", false, &registry), [stored(1, 1)]);
    assert!(match_markers("[a]", true, &registry).is_empty());
    assert!(match_markers("x\n[a", true, &registry).is_empty());
    assert_eq!(match_markers("[a]\n[a", true, &registry), [stored(1, 1)]);
    assert!(match_markers("[a]\n", false, &ImageCandidates::default()).is_empty());
}

#[tokio::test]
async fn invalid_and_duplicate_links_use_no_forwarding_quota() {
    let store = Arc::new(TypedStore::default());
    let first = store.put_canonical("image/png", b"first".to_vec());
    let mut matched = vec![missing_link(0), link(&first), link(&first)];
    matched.extend((1..=7).map(|n| stored(n, 1)));
    let images = resolved(matched, &store).await;
    assert_eq!(images.forwarded.len(), 8);
    assert_eq!(images.forwarded[0].cid, first);
    assert_eq!(
        images.drops,
        Drops {
            invalid: 1,
            ..Drops::default()
        }
    );
    assert_eq!(
        images.notes(true),
        ["[1 image(s) not shown to the model: missing, not an image, unreadable or too large, or attachment storage is unavailable]"]
    );
}

#[tokio::test]
async fn the_count_limit_leaves_room_for_nothing_past_eight() {
    let store = Arc::new(TypedStore::default());
    let images = resolved((0..10).map(|n| stored(n, 1)).collect(), &store).await;
    assert_eq!(images.forwarded.len(), 8);
    assert_eq!(images.drops.limit, 2);
    assert_eq!(
        images.notes(true),
        ["[2 image(s) not shown to the model: over the limit of 8 images, 5 MiB each, 20 MiB in total]"]
    );
}

#[tokio::test]
async fn the_total_limit_drops_what_would_pass_20_mib_and_a_smaller_image_still_fits() {
    let store = Arc::new(TypedStore::default());
    let mut matched: Vec<_> = (0..3).map(|n| stored(n, 5 * MIB)).collect();
    matched.push(stored(3, 4 * MIB));
    // 19 MiB so far: 5 MiB more would pass the total, 6 MiB the per-image
    // limit, and the 1 MiB after them still fits exactly.
    matched.push(stored(4, 5 * MIB));
    matched.push(stored(5, 6 * MIB));
    matched.push(stored(6, MIB));
    let images = resolved(matched, &store).await;
    let sizes: Vec<u64> = images.forwarded.iter().map(|image| image.size).collect();
    assert_eq!(sizes, [5 * MIB, 5 * MIB, 5 * MIB, 4 * MIB, MIB]);
    assert_eq!(images.forwarded[4].cid, stored(6, MIB).source_cid);
    assert_eq!(images.drops.limit, 2);
    assert_eq!(images.notes(true).len(), 1);
}

#[tokio::test]
async fn a_link_that_cannot_fit_is_not_re_stored() {
    // Eight images already fill the count; 19.5 MiB leaves no room for 1 MiB.
    let full_count: Vec<_> = (0..8).map(|n| stored(n, 1)).collect();
    let mut near_total: Vec<_> = (0..3).map(|n| stored(n, 5 * MIB)).collect();
    near_total.push(stored(3, 9 * MIB / 2));
    for (name, mut matched) in [("count", full_count), ("total", near_total)] {
        let store = Arc::new(TypedStore::default());
        let foreign = "cid:media:pantheon%2Fother/s/raw";
        store.put(foreign, "image/png", vec![7; MIB as usize]);
        let shown = matched.len();
        matched.push(link(foreign));
        let images = resolved(matched, &store).await;
        assert_eq!(images.forwarded.len(), shown, "{name}");
        assert_eq!(images.drops.limit, 1, "{name}");
        assert_eq!(
            store.blob_count(),
            1,
            "{name}: no copy is written for a drop"
        );
    }
}

#[tokio::test]
async fn the_same_content_behind_two_links_is_one_image_even_at_the_limit() {
    let store = Arc::new(TypedStore::default());
    let (first, second) = (
        "cid:media:pantheon%2Fother/s/a",
        "cid:media:pantheon%2Fother/s/b",
    );
    store.put(first, "image/png", b"same".to_vec());
    store.put(second, "image/png", b"same".to_vec());
    let mut matched = vec![link(first)];
    matched.extend((1..8).map(|n| stored(n, 1)));
    matched.push(link(second));
    let images = resolved(matched, &store).await;
    assert_eq!(images.forwarded.len(), 8);
    assert_eq!(images.drops, Drops::default(), "a repeat is not a drop");
    assert_eq!(store.blob_count(), 3, "one copy for both links");
}

#[tokio::test]
async fn a_link_with_the_content_of_a_stored_image_is_that_image() {
    for fill in [0, 7] {
        let store = Arc::new(TypedStore::default());
        let foreign = "cid:media:pantheon%2Fother/s/raw";
        store.put(foreign, "image/png", b"same".to_vec());
        let mut matched = vec![stored_bytes(b"same")];
        matched.extend((1..=fill).map(|n| stored(n, 1)));
        matched.push(link(foreign));
        let images = resolved(matched, &store).await;
        assert_eq!(images.forwarded.len(), fill + 1, "{fill}");
        assert_eq!(
            images.drops,
            Drops::default(),
            "{fill}: a repeat is not a drop"
        );
        assert_eq!(store.blob_count(), 1, "{fill}: the link is not re-stored");
    }
}

#[tokio::test]
async fn a_link_already_shown_costs_no_lookup_even_past_the_cap() {
    let store = Arc::new(TypedStore::default());
    // A foreign CID, so only the shown-link record knows it was shown.
    let valid = "cid:media:pantheon%2Fother/s/raw";
    store.put(valid, "image/png", b"valid".to_vec());
    let stored = stored_bytes(b"stored");
    let mut matched = vec![stored.clone(), link(valid)];
    matched.extend((0..15).map(missing_link));
    // Every lookup is spent; links to the stored image and the shown link
    // are skipped without one.
    matched.push(link(&stored.source_cid));
    matched.push(link(valid));
    let images = resolved(matched, &store).await;
    assert_eq!(store.fetch_count(), MAX_LINK_RESOLUTIONS);
    assert_eq!(images.forwarded.len(), 2);
    assert_eq!(
        images.drops,
        Drops {
            invalid: 15,
            ..Drops::default()
        }
    );
}

#[tokio::test]
async fn a_link_found_to_repeat_shown_content_is_not_fetched_again() {
    let store = Arc::new(TypedStore::default());
    let (first, second) = (
        "cid:media:pantheon%2Fother/s/a",
        "cid:media:pantheon%2Fother/s/b",
    );
    store.put(first, "image/png", b"same".to_vec());
    store.put(second, "image/png", b"same".to_vec());
    let images = resolved(vec![link(first), link(second), link(second)], &store).await;
    assert_eq!(images.forwarded.len(), 1);
    assert_eq!(store.fetch_count(), 2, "the second marker for b is skipped");
}

#[tokio::test]
async fn without_storage_links_are_invalid_and_spend_no_lookups() {
    let mut images = StdoutImages::new((0..18).map(missing_link).collect());
    images.resolve(true, None, None).await;
    assert_eq!(
        images.drops,
        Drops {
            invalid: 18,
            ..Drops::default()
        }
    );
}

/// Resolve `matched` against a store whose every fetch stalls forever.
async fn resolve_stalled(matched: Vec<ImageCandidate>) -> (BashOutcome, Arc<TypedStore>) {
    let (store, _started) = TypedStore::gated();
    let mut stalled = outcome("done\n", None, 4096, false);
    stalled.images = StdoutImages::new(matched);
    stalled
        .prepare(
            Some(store.as_ref()),
            Some(store.as_ref()),
            &harnx_core::abort::create_abort_signal(),
        )
        .await;
    (stalled, store)
}

/// Paused time jumps straight to the deadline (timers round up to the next
/// millisecond), so 16 serial 30 s waits would show as 480 s here.
fn assert_waited_one_deadline(started: tokio::time::Instant) {
    let waited = started.elapsed();
    assert!(
        waited >= LINK_RESOLUTION_TIMEOUT
            && waited <= LINK_RESOLUTION_TIMEOUT + std::time::Duration::from_secs(1),
        "waited {waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_link_fetch_times_out_and_the_report_still_returns() {
    let foreign = "cid:media:pantheon%2Fother/s/raw";
    let started = tokio::time::Instant::now();
    let (stalled, store) = resolve_stalled(vec![stored(1, 68), link(foreign)]).await;
    assert_waited_one_deadline(started);
    assert_eq!(store.fetch_count(), 1);
    assert_eq!(
        stalled.images.drops,
        Drops {
            deadline: 1,
            ..Drops::default()
        }
    );
    let Ok(output) = stalled.into_provider_result() else {
        panic!("a timed-out image fetch doesn't fail the run");
    };
    let content = output.value["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "the report and the stored image");
    assert!(content[0]["text"].as_str().unwrap().contains(
        "[1 image(s) not shown to the model: attachment-link lookups ran past their 30-second limit]"
    ));
}

#[tokio::test(start_paused = true)]
async fn stalled_links_share_one_deadline_and_later_links_are_not_fetched() {
    // More links than lookups: past the deadline every link is a deadline
    // drop, so checking the lookup cap first would show up as cap drops.
    let mut matched: Vec<_> = (0..MAX_LINK_RESOLUTIONS + 2).map(missing_link).collect();
    matched.push(stored(99, 68));
    let started = tokio::time::Instant::now();
    let (stalled, store) = resolve_stalled(matched).await;
    assert_waited_one_deadline(started);
    assert_eq!(
        store.fetch_count(),
        1,
        "links after the deadline aren't fetched"
    );
    assert_eq!(
        stalled.images.drops,
        Drops {
            deadline: 18,
            ..Drops::default()
        }
    );
    assert_eq!(
        stalled.images.forwarded.len(),
        1,
        "stored images still forward"
    );
    assert_eq!(
        stalled.images.notes(true),
        ["[18 image(s) not shown to the model: attachment-link lookups ran past their 30-second limit]"]
    );
}

/// A media store whose writes never finish.
#[derive(Default)]
struct StalledStore(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl MediaStore for StalledStore {
    async fn store(
        &self,
        _url: &str,
    ) -> anyhow::Result<crate::nats_attachments::ExternalizedAttachment> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_link_restore_hits_the_deadline_and_the_report_still_returns() {
    let fetcher = Arc::new(TypedStore::default());
    let first = "cid:media:pantheon%2Fother/s/first";
    let second = "cid:media:pantheon%2Fother/s/second";
    fetcher.put(first, "image/png", b"first".to_vec());
    fetcher.put(second, "image/png", b"second".to_vec());
    let store = StalledStore::default();
    let mut stalled = outcome("done\n", None, 4096, false);
    stalled.images = StdoutImages::new(vec![link(first), stored(1, 68), link(second)]);
    let started = tokio::time::Instant::now();
    stalled
        .prepare(
            Some(&store),
            Some(fetcher.as_ref()),
            &harnx_core::abort::create_abort_signal(),
        )
        .await;
    assert_waited_one_deadline(started);
    assert_eq!(fetcher.fetch_count(), 1, "the second link isn't fetched");
    assert_eq!(store.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        stalled.images.drops,
        Drops {
            deadline: 2,
            ..Drops::default()
        }
    );
    let Ok(output) = stalled.into_provider_result() else {
        panic!("a stalled re-store doesn't fail the run");
    };
    let content = output.value["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "the report and the stored image");
    assert!(content[0]["text"].as_str().unwrap().contains(
        "[2 image(s) not shown to the model: attachment-link lookups ran past their 30-second limit]"
    ));
}

#[tokio::test]
async fn at_most_sixteen_links_are_looked_up() {
    let store = Arc::new(TypedStore::default());
    let mut matched: Vec<_> = (0..18).map(missing_link).collect();
    matched.push(stored(99, 1));
    let images = resolved(matched, &store).await;
    assert_eq!(store.fetch_count(), MAX_LINK_RESOLUTIONS);
    assert_eq!(images.forwarded.len(), 1, "stored images need no lookup");
    assert_eq!(
        images.drops,
        Drops {
            invalid: 16,
            resolution_cap: 2,
            ..Drops::default()
        }
    );
    let notes = images.notes(true);
    assert_eq!(notes.len(), 2);
    assert_eq!(
        notes[1],
        "[2 image(s) not shown to the model: over the limit of 16 attachment-link lookups per run]"
    );
}

#[test]
fn a_failed_run_counts_its_distinct_matched_markers() {
    let images = StdoutImages::new(vec![stored(1, 1), missing_link(2)]);
    assert_eq!(
        images.notes(false),
        ["[2 image marker(s) on stdout not shown to the model because the script failed]"]
    );
    assert!(StdoutImages::default().notes(false).is_empty());
}

#[tokio::test]
async fn link_bytes_are_exactly_what_the_links_add_to_the_serialized_result() {
    let store = Arc::new(TypedStore::default());
    let images = resolved(vec![stored(1, 1), stored(2, 1)], &store).await;
    let report = json!({"content":[{"type":"text","text":"report"}]});
    let mut with_links = report.clone();
    with_links["content"]
        .as_array_mut()
        .unwrap()
        .extend(images.links());
    assert_eq!(
        serde_json::to_vec(&with_links).unwrap().len(),
        serde_json::to_vec(&report).unwrap().len() + images.link_bytes()
    );
}

// --- R7: the report is the legacy report at `cap - link_bytes` ---

fn outcome(stdout: &str, mode: Option<OverflowMode>, cap: usize, images: bool) -> BashOutcome {
    let matched = if images {
        vec![stored(1, 68), stored(2, 68)]
    } else {
        Vec::new()
    };
    BashOutcome {
        status: "ok",
        exit_code: 0,
        stdout: stdout.into(),
        stderr: "diagnostic-tail\n".into(),
        stdout_truncated: false,
        stderr_truncated: false,
        limit_hit: None,
        error: None,
        trace: vec![],
        trace_dropped: 0,
        first_failed: None,
        vfs_files: Vec::new(),
        params: BashToolParams {
            max_output_bytes: Some(cap),
            on_overflow: mode,
            ..Default::default()
        },
        aborted: false,
        full_payload: false,
        prepared_payload: None,
        overflow_error: None,
        images: StdoutImages::new(matched),
    }
}

async fn result(mut outcome: BashOutcome, store: Option<&dyn MediaStore>) -> Value {
    outcome
        .prepare(store, None, &harnx_core::abort::create_abort_signal())
        .await;
    match outcome.into_provider_result() {
        Ok(output) => output.value,
        Err(_) => panic!("a successful run is not an error"),
    }
}

/// Report modes, by name: `(mode, retain originals, stdout)`.
fn modes() -> [(&'static str, Option<OverflowMode>, bool, String); 5] {
    let json = json!({"data":"x".repeat(20_000), "target": 42}).to_string();
    let lines = "captured output line\n".repeat(1000);
    [
        ("outline", Some(OverflowMode::Outline), true, json.clone()),
        (
            "head-tail",
            Some(OverflowMode::HeadTail),
            false,
            lines.clone(),
        ),
        ("auto without preview", None, false, lines.clone()),
        ("auto with preview", None, true, json),
        // Outline without storage falls back; small caps reach the minimal
        // envelope.
        (
            "outline fallback",
            Some(OverflowMode::Outline),
            false,
            lines,
        ),
    ]
}

async fn link_bytes() -> usize {
    let mut probe = outcome("", None, 0, true);
    probe.images.resolve(true, None, None).await;
    probe.images.link_bytes()
}

#[tokio::test]
async fn every_report_mode_is_the_legacy_report_at_the_reduced_cap_plus_the_links() {
    let link_bytes = link_bytes().await;
    for (name, mode, retain, stdout) in modes() {
        for cap in [0, 300, 700, 4096, 9000] {
            let store = MemoryStore::default();
            let store = retain.then_some(&store as &dyn MediaStore);
            let with = result(outcome(&stdout, mode, cap, true), store).await;
            let legacy = result(
                outcome(&stdout, mode, cap.saturating_sub(link_bytes), false),
                store,
            )
            .await;
            let content = with["content"].as_array().unwrap();
            assert_eq!(content.len(), 3, "{name} at {cap}");
            assert_eq!(content[1]["type"], "resource_link");
            let mut without_links = with.clone();
            without_links["content"].as_array_mut().unwrap().truncate(1);
            assert_eq!(without_links, legacy, "{name} at {cap}");
        }
    }
}

#[tokio::test]
async fn the_minimal_envelope_and_fitted_previews_are_reached_by_the_mode_cases() {
    let store = MemoryStore::default();
    let modes = modes();
    let (_, mode, _, stdout) = &modes[4];
    let minimal = result(outcome(stdout, *mode, 700, true), None).await;
    assert_eq!(minimal["details_omitted"], true, "{minimal}");
    let (_, mode, _, stdout) = &modes[3];
    let preview = result(outcome(stdout, *mode, 4096, true), Some(&store)).await;
    let text = preview["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("table of contents"), "{text}");
}

#[tokio::test]
async fn near_the_cap_the_links_take_room_from_the_report() {
    let mut bounded = Vec::new();
    for (name, mode, retain, stdout) in modes() {
        let store = MemoryStore::default();
        let store = retain.then_some(&store as &dyn MediaStore);
        // A cap the legacy report fills exactly where legacy fitting bounds
        // the payload, so appending links without reducing it would overflow.
        let legacy = result(outcome(&stdout, mode, 4096, false), store).await;
        let cap = serde_json::to_vec(&legacy).unwrap().len().min(4096);
        let unreduced = result(outcome(&stdout, mode, cap, false), store).await;
        let with = result(outcome(&stdout, mode, cap, true), store).await;
        assert_ne!(
            with["content"][0], unreduced["content"][0],
            "{name}: the report must be built at the reduced cap"
        );
        // Where the legacy report at the reduced cap fits that cap, the links
        // fit beside it. (Auto here loses its preview and falls back to
        // head/tail trimming, which legacy never bounded as a whole.)
        let reduced = cap - link_bytes().await;
        let legacy = result(outcome(&stdout, mode, reduced, false), store).await;
        if serde_json::to_vec(&legacy).unwrap().len() <= reduced {
            bounded.push(name);
            assert!(
                serde_json::to_vec(&with).unwrap().len() <= cap,
                "{name}: links pushed the payload past the cap"
            );
        }
    }
    assert_eq!(bounded, ["outline", "outline fallback"]);
}

#[tokio::test]
async fn failed_runs_never_resolve_and_carry_the_marker_note_in_every_report_shape() {
    for (name, mode, _, stdout) in modes() {
        for cap in [700, 4096] {
            let store = Arc::new(TypedStore::default());
            let mut failed = outcome(&stdout, mode, cap, true);
            failed.images = StdoutImages::new(vec![stored(1, 68), missing_link(2)]);
            failed.status = "error";
            failed.exit_code = 1;
            failed
                .prepare(
                    Some(store.as_ref()),
                    Some(store.as_ref()),
                    &harnx_core::abort::create_abort_signal(),
                )
                .await;
            let Err(harnx_core::tool::ToolError::Recoverable(error)) =
                failed.into_provider_result()
            else {
                panic!("{name}: a failed run is a recoverable error");
            };
            let payload = harnx_core::partial_result::partial_result_of(&error).unwrap();
            assert_eq!(payload["content"].as_array().unwrap().len(), 1);
            assert!(
                payload["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("[2 image marker(s) on stdout not shown"),
                "{name} at {cap}: {payload}"
            );
            assert_eq!(store.fetch_count(), 0);
        }
    }
}

#[tokio::test]
async fn strict_error_mode_accounts_for_image_link_bytes_and_discards_links_on_overflow() {
    let store = MemoryStore::default();
    let link_bytes = link_bytes().await;
    let legacy = result(
        outcome("small\n", Some(OverflowMode::Error), 4096, false),
        Some(&store),
    )
    .await;
    let exact = serde_json::to_vec(&legacy).unwrap().len() + link_bytes;

    let with = result(
        outcome("small\n", Some(OverflowMode::Error), exact, true),
        Some(&store),
    )
    .await;
    assert_eq!(with["content"].as_array().unwrap().len(), 3);
    assert_eq!(with["content"][1]["type"], "resource_link");
    assert!(serde_json::to_vec(&with).unwrap().len() <= exact);

    let mut overflow = outcome("small\n", Some(OverflowMode::Error), exact - 1, true);
    overflow
        .prepare(
            Some(&store),
            None,
            &harnx_core::abort::create_abort_signal(),
        )
        .await;
    let Err(harnx_core::tool::ToolError::Recoverable(error)) = overflow.into_provider_result()
    else {
        panic!("strict mode must fail when image links push payload over budget");
    };
    let partial = harnx_core::partial_result::partial_result_of(&error).unwrap();
    assert_eq!(partial["details_omitted"], true);
    assert_eq!(partial["content"].as_array().unwrap().len(), 1);
}
