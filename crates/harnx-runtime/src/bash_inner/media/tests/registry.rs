//! The per-run image registry is filled from what inner calls return to the
//! script, keyed by the exact line the script sees.

use super::*;
use crate::bash_inner::{ImageCandidate, ImageCandidates, ImageSource, MAX_IMAGE_CANDIDATES};
use harnx_script::commands::media_block_marker;

/// A second, different inline image.
const OTHER: &str = "AP8B";

fn image_data(data: &str) -> Value {
    json!({"type":"image", "mimeType":"image/png", "data":data})
}

fn stored_cid(data: &str) -> String {
    cid_for_data_url_with_session(&owner(), &format!("data:image/png;base64,{data}"))
}

fn stored_marker_for(data: &str, size: usize) -> String {
    let cid = stored_cid(data);
    format!(
        "{} path=/attachments/{cid}",
        crate::config::attachment_marker(&cid, "image/png", size)
    )
}

/// A `cid:media:` link of the kind native reply limits produce.
fn link(seed: &str, mime: &str) -> (String, Value) {
    let cid = cid_for_data_url_with_session(&owner(), &format!("data:{mime};base64,{seed}"));
    let block = json!({"type":"resource_link", "uri":cid, "mimeType":mime, "size":68});
    (cid, block)
}

fn registry(provider: &BashProvider) -> ImageCandidates {
    provider
        .last_run
        .lock()
        .unwrap()
        .as_ref()
        .expect("bash ran")
        .image_candidates()
}

fn stdout_lines(result: &Value) -> Vec<&str> {
    result["stdout"].as_str().unwrap().lines().collect()
}

fn stored_candidate(data: &str, size: u64) -> ImageCandidate {
    ImageCandidate {
        source_cid: stored_cid(data),
        mime: "image/png".into(),
        size: Some(size),
        source: ImageSource::Stored,
    }
}

const PYTHON_PRINT: &str = "python3 - <<'EOF'\nprint(tools.screenshot(), end='')\nEOF";

/// One shell call, then one Python call, of the `screenshot` tool.
fn shell_then_python() -> String {
    format!("screenshot\n{PYTHON_PRINT}")
}

#[tokio::test]
async fn inline_png_is_one_stored_candidate_with_the_line_shell_and_python_print() {
    let store = Arc::new(MemoryStore::default());
    // fs_read's shape: the image for the assistant, a summary for the user.
    let (provider, _ctx) = harness(
        json!({"content":[
            {"type":"image", "mimeType":"image/png", "data":PNG, "annotations":{"audience":["assistant"]}},
            {"type":"text", "text":"Read a.png", "annotations":{"audience":["user"]}}
        ]}),
        Some(store.clone()),
        Some(store.clone()),
        false,
    );
    let result = run(
        &provider,
        &format!("screenshot\nscreenshot -o text\n{PYTHON_PRINT}"),
    )
    .await;
    assert_exit_code(&result, 0);
    let marker = stored_marker_for(PNG, 68);
    assert_eq!(
        stdout_lines(&result),
        [&marker, &marker, &marker],
        "{result}"
    );

    let images = registry(&provider);
    assert_eq!(images.len(), 1);
    assert_eq!(images.get(&marker), Some(&stored_candidate(PNG, 68)));
    assert_single_upload(&store);
}

#[tokio::test]
async fn cid_media_image_link_is_one_pass_through_candidate_with_the_rendered_marker() {
    let (cid, block) = link("bGluaw==", "image/png");
    let (provider, _ctx) = harness(
        json!({"content":[{"type":"text","text":"large image"}, block]}),
        Some(Arc::new(MemoryStore::default())),
        None,
        false,
    );
    let result = run(&provider, &shell_then_python()).await;
    assert_exit_code(&result, 0);
    let marker = format!("[attachment: {cid} image/png]");
    assert_eq!(media_block_marker(&block).as_deref(), Some(marker.as_str()));
    assert_eq!(
        stdout_lines(&result),
        ["large image", &marker, "large image", &marker],
        "{result}"
    );

    let images = registry(&provider);
    assert_eq!(images.len(), 1);
    assert_eq!(
        images.get(&marker),
        Some(&ImageCandidate {
            source_cid: cid,
            mime: "image/png".into(),
            size: Some(68),
            source: ImageSource::PassThrough,
        })
    );
}

#[tokio::test]
async fn audio_pdf_and_other_non_images_register_nothing() {
    let store = Arc::new(MemoryStore::default());
    let (_, pdf_link) = link("cGRm", "application/pdf");
    let (image_cid, _) = link("aW1n", "image/png");
    let (provider, _ctx) = harness(
        json!({"content":[
            {"type":"audio", "mimeType":"audio/wav", "data":"AP8B"},
            {"type":"resource", "resource":{"uri":"file:///a.pdf", "mimeType":"application/pdf", "blob":PNG}},
            {"type":"resource", "resource":{"uri":"file:///note.txt", "mimeType":"text/plain", "text":"hello"}},
            pdf_link,
            {"type":"resource_link", "uri":"https://example.com/a.png", "mimeType":"image/png"},
            // Only resource_link blocks pass through as forwardable links.
            {"type":"resource", "resource":{"uri":image_cid, "mimeType":"image/png"}},
            {"type":"resource_link", "uri":image_cid, "mime_type":"image/png"}
        ]}),
        Some(store.clone()),
        Some(store.clone()),
        false,
    );
    let result = run(&provider, "screenshot").await;
    assert_exit_code(&result, 0);
    assert_eq!(stdout_lines(&result).len(), 7, "{result}");
    assert!(registry(&provider).is_empty());
    assert_eq!(store.0.lock().unwrap().len(), 3, "media was still stored");
}

#[tokio::test]
async fn recoverable_error_partial_result_images_are_registered() {
    let store = Arc::new(MemoryStore::default());
    let (provider, _ctx) = harness(
        json!({"content":[image()]}),
        Some(store.clone()),
        Some(store),
        true,
    );
    let result = run(&provider, "set +e; screenshot; true").await;
    assert_exit_code(&result, 0);
    let marker = stored_marker_for(PNG, 68);
    assert_eq!(stdout_lines(&result), [&marker], "{result}");
    let images = registry(&provider);
    assert_eq!(images.len(), 1);
    assert_eq!(images.get(&marker), Some(&stored_candidate(PNG, 68)));
}

#[tokio::test]
async fn discarded_nested_and_user_only_media_register_nothing() {
    let (_, user_link) = link("dXNlcg==", "image/png");
    let mut user_link = user_link;
    user_link["annotations"] = json!({"audience":["user"]});
    let mirror = json!({"content":[image()]}).to_string();
    for value in [
        // MCP domain error: classify_output keeps no output for the script.
        json!({"content":[image()], "isError":true}),
        // JSON mirror and structuredContent copies are not returned blocks.
        json!({"content":[{"type":"text", "text":mirror}], "structuredContent":{"image":image()}}),
        // Nested and non-content values.
        json!({"result":{"content":[image()]}, "content":[{"type":"text","text":"ok"}]}),
        // A partial_result key on a successful result is just data.
        json!({"content":[], "partial_result":{"content":[image()]}}),
        // User-only media.
        json!({"content":[
            {"type":"image", "mimeType":"image/png", "data":PNG, "annotations":{"audience":["user"]}},
            user_link
        ]}),
    ] {
        let store = Arc::new(MemoryStore::default());
        let (provider, _ctx) = harness(value.clone(), Some(store.clone()), Some(store), false);
        let result = run(&provider, "set +e; screenshot -o text; true").await;
        assert_exit_code(&result, 0);
        assert!(registry(&provider).is_empty(), "{value} -> {result}");
    }
}

#[tokio::test]
async fn invalid_media_replacing_the_output_registers_nothing() {
    let store = Arc::new(MemoryStore::default());
    let (provider, _ctx) = harness(
        json!({"content":[image(), {"type":"resource_link", "uri":"cid:media:bad", "mimeType":"image/png"}]}),
        Some(store.clone()),
        None,
        false,
    );
    let result = run(&provider, "set +e; screenshot; true").await;
    assert_exit_code(&result, 0);
    assert!(registry(&provider).is_empty());
    assert!(store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn look_alike_stored_text_without_a_media_write_registers_nothing() {
    // The exact block this run's store would have produced, returned by the
    // tool itself.
    let mut forged = json!({"content":[image()]});
    InnerMedia::new(Some(Arc::new(MemoryStore::default())))
        .prepare(&mut forged)
        .await
        .unwrap();
    let marker = stored_marker_for(PNG, 68);
    assert_eq!(forged["content"][0]["text"], marker);

    let store = Arc::new(MemoryStore::default());
    let (provider, _ctx) = harness(
        forged.clone(),
        Some(store.clone()),
        Some(store.clone()),
        false,
    );
    let result = run(&provider, &shell_then_python()).await;
    assert_exit_code(&result, 0);
    assert_eq!(
        stdout_lines(&result),
        [&marker, &marker],
        "passes through as text"
    );
    assert!(registry(&provider).is_empty());
    assert!(store.0.lock().unwrap().is_empty(), "no media write");
}

#[tokio::test]
async fn shell_and_python_calls_share_one_registry() {
    let store = Arc::new(MemoryStore::default());
    let (provider, _ctx) = harness_with_post_hook(
        Value::Null,
        HarnessOptions {
            store: Some(store.clone()),
            fetcher: Some(store),
            fail: false,
            mutation: None,
            sequence: vec![
                json!({"content":[image_data(PNG)]}),
                json!({"content":[image_data(OTHER)]}),
            ],
            operator: true,
        },
    );
    let result = run(&provider, &shell_then_python()).await;
    assert_exit_code(&result, 0);
    let shell = stored_marker_for(PNG, 68);
    let python = stored_marker_for(OTHER, 3);
    assert_eq!(stdout_lines(&result), [&shell, &python], "{result}");
    let images = registry(&provider);
    assert_eq!(images.len(), 2);
    assert_eq!(images.get(&shell), Some(&stored_candidate(PNG, 68)));
    assert_eq!(images.get(&python), Some(&stored_candidate(OTHER, 3)));
}

#[tokio::test]
async fn registry_keeps_the_first_candidates_up_to_its_bound() {
    let links: Vec<(String, Value)> = (0..MAX_IMAGE_CANDIDATES + 20)
        .map(|i| {
            link(
                &harnx_core::crypto::base64_encode(i.to_string().as_bytes()),
                "image/png",
            )
        })
        .collect();
    let blocks: Vec<Value> = links.iter().map(|(_, block)| block.clone()).collect();
    let (provider, _ctx) = harness(
        json!({"content":blocks}),
        Some(Arc::new(MemoryStore::default())),
        None,
        false,
    );
    let result = run(&provider, "screenshot >/dev/null; screenshot >/dev/null").await;
    assert_exit_code(&result, 0);
    let images = registry(&provider);
    assert_eq!(images.len(), MAX_IMAGE_CANDIDATES);
    for (i, (cid, _)) in links.iter().enumerate() {
        let marker = format!("[attachment: {cid} image/png]");
        assert_eq!(
            images.get(&marker).is_some(),
            i < MAX_IMAGE_CANDIDATES,
            "candidate {i}"
        );
    }
}
