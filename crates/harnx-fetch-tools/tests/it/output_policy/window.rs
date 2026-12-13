use super::*;
use harnx_core::cid_url::CidUrl;
use harnx_toolset_server::output_policy::ResultShape;

fn text_url(mock: &MockServer) -> String {
    format!("{}/text", mock.uri())
}

struct Broker {
    _server: harnx_test_bins::NatsServerHandle,
    js: async_nats::jetstream::Context,
}

impl Broker {
    async fn start() -> Self {
        let server = harnx_test_bins::spawn_nats_server()
            .await
            .unwrap()
            .expect("pinned nats-server required");
        let client = async_nats::connect(server.url()).await.unwrap();
        Self {
            _server: server,
            js: async_nats::jetstream::new(client),
        }
    }

    fn toolset(&self) -> FetchToolset {
        FetchToolset::with_allow_private_ip(true).with_result_storage(self.js.clone(), 1)
    }

    async fn original(&self, result: &Value) -> (String, String) {
        let text = preview_text(result, CAP);
        let cid = CidUrl::parse(cid_in(text)).unwrap();
        let store = self
            .js
            .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
            .await
            .unwrap();
        let (bytes, mime) = harnx_blob_store::get_media(&store, &cid)
            .await
            .unwrap()
            .unwrap();
        (String::from_utf8(bytes).unwrap(), mime)
    }
}

#[tokio::test]
async fn nats_each_window_retains_full_200000_character_source_and_suffix() {
    let broker = Broker::start().await;
    let body = "0123456789".repeat(20_000);
    let mock = serve("/text", body.clone(), "text/plain").await;
    let toolset = broker.toolset();
    let windows = [
        json!({"max_length": 50000}),
        json!({"start_index": 0}),
        json!({"max_length": 0}),
        json!({"max_length": 131072}),
        json!({"head_lines": 250}),
        json!({"tail_lines": 750}),
        json!({"max_output_bytes": 131072}),
        json!({"max_output_bytes": 4096}),
        json!({"start_index": 150000, "max_length": 100}),
        json!({"start_index": 200000}),
        json!({"start_index": 300000}),
    ];
    for mut args in windows {
        args["url"] = json!(format!("{}/text", mock.uri()));
        let result = call(&toolset, "fetch_html", args.clone(), Some(session())).await;
        let text = preview_text(&result, CAP);
        assert!(
            text.contains("Selection omitted source content"),
            "{args}: {text}"
        );
        assert_eq!(broker.original(&result).await.0, body, "{args}");
        assert!(!text.contains("original not retained"), "{args}");
        // Recovery ranges must not be made from the selected excerpt.
        assert!(!text.contains("\"byte_offset\""));
        assert!(!text.contains("v3-"));
        if args["max_length"] == 50000 {
            assert!(text.ends_with(&body[..50000]));
            assert!(!text.contains("exceeded"));
        }
        if args["start_index"] == 200000 || args["start_index"] == 300000 {
            assert!(!text.contains("more characters"));
            assert!(!text.contains("exceeded"));
        }
    }
}

#[tokio::test]
async fn nats_line_windows_json_and_all_page_transformations_retain_transformed_source() {
    let broker = Broker::start().await;
    let html = include_str!("../../fixtures/article.html");
    let mock = serve("/article", html.into(), "text/html").await;
    let url = format!("{}/article", mock.uri());
    let expected = [
        ("fetch_html", html.to_owned()),
        (
            "fetch_markdown",
            harnx_fetch_tools::format::html_to_md(html),
        ),
        (
            "fetch_txt",
            harnx_fetch_tools::format::html_to_text(html).unwrap(),
        ),
        (
            "fetch_readable",
            harnx_fetch_tools::format::readable_markdown(html, &url).unwrap(),
        ),
    ];
    for (tool, full) in expected {
        let result = call(
            &broker.toolset(),
            tool,
            json!({"url": url, "start_index": 5, "max_length": 20}),
            Some(session()),
        )
        .await;
        let text = preview_text(&result, CAP);
        assert!(
            text.contains("Selection omitted source content"),
            "{tool}: {text}"
        );
        assert_eq!(broker.original(&result).await.0, full, "{tool}");
    }
    let body = json!({"items": ["é😀\"\\\n".repeat(1000)], "suffix": "OUTSIDE_SELECTION"});
    let pretty = serde_json::to_string_pretty(&body).unwrap();
    let mock = serve("/json", body.to_string(), "application/json").await;
    let result = call(&broker.toolset(), "fetch_json", json!({"url": format!("{}/json", mock.uri()), "start_index": 20, "max_length": 200, "head_lines": 1, "tail_lines": 1}), Some(session())).await;
    assert_eq!(
        broker.original(&result).await,
        (pretty, "application/json".into())
    );
    let text = preview_text(&result, CAP);
    assert!(text.contains("Selected JSON is a preview"));
    assert!(!text.contains("v3-"));
    assert!(!text.contains("\"byte_offset\""));
    let selected = read(
        &broker.js,
        json!({"url": cid_in(text), "select": "/suffix"}),
    )
    .await;
    assert_eq!(selected, "\"suffix\": \"OUTSIDE_SELECTION\"");
}

#[tokio::test]
async fn nats_transcript_retains_full_text_and_preserves_script_fields() {
    let broker = Broker::start().await;
    let mock = MockServer::start().await;
    let captions = "<transcript><text start=\"0\">First &amp; second</text><text start=\"1\">Final suffix</text></transcript>";
    let full = harnx_fetch_tools::format::transcript_lines(captions).unwrap();
    let player = json!({"captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [{"baseUrl": format!("{}/captions", mock.uri()), "languageCode": "en"}]}}});
    Mock::given(path("/watch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "<script>var ytInitialPlayerResponse = {player};</script>"
        )))
        .mount(&mock)
        .await;
    Mock::given(path("/captions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(captions, "text/xml"))
        .mount(&mock)
        .await;
    let args = json!({"url": format!("{}/watch", mock.uri()), "start_index": 2, "max_length": 5});
    let result = call(
        &broker.toolset(),
        "fetch_youtube_transcript",
        args.clone(),
        Some(session()),
    )
    .await;
    assert_eq!(broker.original(&result).await.0, full);
    let script = broker
        .toolset()
        .invoke_with_context(ToolInvocation {
            tool: "fetch_youtube_transcript".into(),
            args,
            context: ToolInvocationContext {
                capabilities: [harnx_toolset::CAPABILITY_STRUCTURED_RESULT.into()].into(),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        script["structuredContent"]["text"],
        full.chars().skip(2).take(5).collect::<String>()
    );
    assert_eq!(
        script["structuredContent"]["notes"],
        json!([format!(
            "{} more characters. Use start_index=7 to continue",
            full.chars().count() - 7
        )])
    );
}

#[tokio::test]
async fn no_storage_continuation_is_source_based_and_disappears_after_fitting() {
    let body = "a\u{fffd}\u{1}ébSUFFIX";
    let mock = serve("/text", body.into(), "text/plain").await;
    let toolset = FetchToolset::with_allow_private_ip(true);
    let url = text_url(&mock);
    let result = call(
        &toolset,
        "fetch_html",
        json!({"url": url, "max_length": 5}),
        None,
    )
    .await;
    let text = preview_text(&result, CAP);
    assert!(text.contains("\naéb\n"), "{text}");
    assert!(text.contains("start_index=5"), "{text}");
    assert!(!text.contains("exceeded"));
    let next = call(
        &toolset,
        "fetch_html",
        json!({"url": url, "start_index": 5}),
        None,
    )
    .await;
    assert!(preview_text(&next, CAP).ends_with("SUFFIX"));
    for args in [
        json!({"max_output_bytes": 0}),
        json!({"max_output_bytes": 1}),
        json!({"max_output_bytes": 2}),
        json!({"start_index": 99}),
    ] {
        let mut args = args;
        args["url"] = json!(url);
        let result = call(&toolset, "fetch_html", args, None).await;
        let text = preview_text(&result, CAP);
        assert!(text.contains("original not retained"));
        assert!(!text.contains("Use start_index="), "{text}");
        assert!(!text.contains("cid:"));
    }
    let mock = serve("/large", "é\"\\\n".repeat(5000), "text/plain").await;
    let policies = OutputPolicies::builder().max_bytes(1024).build().unwrap();
    let toolset = toolset.with_output_policies(policies);
    let result = call(
        &toolset,
        "fetch_html",
        json!({"url": format!("{}/large", mock.uri()), "max_length": 10000}),
        None,
    )
    .await;
    let text = preview_text(&result, 1024);
    assert!(text.contains("exceeded"));
    assert!(!text.contains("Use start_index="), "{text}");
    assert!(text.contains("excerpt-local bytes"));
}

#[tokio::test]
async fn nats_raw_selection_overflow_overrides_and_unretained_modes() {
    let broker = Broker::start().await;
    let body = "DO_NOT_PREVIEW".repeat(2000);
    let mock = serve("/text", body.clone(), "text/plain").await;
    let url = text_url(&mock);
    let policies = OutputPolicies::builder()
        .tool_override("fetch_html=max_bytes:1024,shape:raw".parse().unwrap())
        .build()
        .unwrap();
    let toolset = broker
        .toolset()
        .with_output_policies(policies.clone())
        .with_result_storage(broker.js.clone(), 1);
    for max_length in [10, 10000] {
        let result = call(
            &toolset,
            "fetch_html",
            json!({"url": url, "max_length": max_length}),
            Some(session()),
        )
        .await;
        let text = preview_text(&result, 1024);
        assert!(!text.contains("DO_NOT"));
        assert_eq!(text.contains("exceeded"), max_length == 10000, "{text}");
        assert_eq!(broker.original(&result).await.0, body);
    }
    for retain in [false, true] {
        let policies = OutputPolicies::builder()
            .max_bytes(1024)
            .retain(retain)
            .shape(ResultShape::Raw)
            .build()
            .unwrap();
        let toolset = FetchToolset::with_allow_private_ip(true)
            .with_output_policies(policies)
            .with_result_storage(broker.js.clone(), 1);
        for owner in [None, Some(session())] {
            let result = call(
                &toolset,
                "fetch_html",
                json!({"url": url, "max_length": 10}),
                owner.clone(),
            )
            .await;
            let text = preview_text(&result, 1024);
            assert_eq!(
                text.contains("cid:media:"),
                retain && owner.is_some(),
                "{text}"
            );
            assert_eq!(
                text.contains("original not retained"),
                !retain || owner.is_none(),
                "{text}"
            );
            assert!(!text.contains("exceeded"));
        }
    }
}

#[tokio::test]
async fn nats_storage_failure_is_success_and_uncut_fitting_calls_never_open_storage() {
    let broker = Broker::start().await;
    let mut unavailable =
        async_nats::jetstream::with_prefix(broker.js.client().clone(), "UNAVAILABLE.API");
    unavailable.set_timeout(std::time::Duration::from_millis(100));
    let toolset = FetchToolset::with_allow_private_ip(true).with_result_storage(unavailable, 1);
    let mock = serve("/text", "hello world".into(), "text/plain").await;
    let url = text_url(&mock);
    for args in [
        json!({}),
        json!({"start_index": 0}),
        json!({"max_length": 0}),
        json!({"head_lines": 250, "tail_lines": 750, "max_output_bytes": 131072}),
    ] {
        let mut args = args;
        args["url"] = json!(url);
        let result = call(&toolset, "fetch_html", args, Some(session())).await;
        assert_eq!(preview_text(&result, CAP), "hello world");
    }
    assert!(broker
        .js
        .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
        .await
        .is_err());
    let result = call(
        &toolset,
        "fetch_html",
        json!({"url": url, "max_length": 5}),
        Some(session()),
    )
    .await;
    let text = preview_text(&result, CAP);
    assert!(text.contains("original not retained"));
    assert!(!text.contains("cid:"));
    assert!(!text.contains("exceeded"));
    assert!(text.contains("start_index=5"));
}

#[tokio::test]
async fn nats_full_unsanitized_source_survives_line_and_byte_selection() {
    let broker = Broker::start().await;
    let body = "a\u{fffd}\u{1}é😀\"\\\n".repeat(3000);
    let mock = serve("/text", body.clone(), "text/plain").await;
    for window in [
        json!({"max_length": 5}),
        json!({"head_lines": 1, "tail_lines": 1}),
        json!({"head_lines": 0, "tail_lines": 1}),
        json!({"head_lines": 1, "tail_lines": 0}),
        json!({"max_output_bytes": 1}),
        json!({"max_output_bytes": 0}),
    ] {
        let mut args = window;
        args["url"] = json!(format!("{}/text", mock.uri()));
        let result = call(&broker.toolset(), "fetch_html", args, Some(session())).await;
        let text = preview_text(&result, CAP);
        assert!(!text.contains('\u{fffd}') && !text.contains('\u{1}'));
        assert_eq!(broker.original(&result).await.0, body);
        assert!(!text.contains("Use start_index="));
    }
}

#[tokio::test]
async fn fitting_uncut_raw_explicit_defaults_and_missing_storage_are_truthful() {
    let mock = serve("/text", "hello world".into(), "text/plain").await;
    let url = text_url(&mock);
    let policies = OutputPolicies::builder()
        .max_bytes(1024)
        .shape(ResultShape::Raw)
        .build()
        .unwrap();
    let raw = FetchToolset::with_allow_private_ip(true).with_output_policies(policies);
    for owner in [
        None,
        Some(session()),
        Some(SessionRef {
            agent: None,
            session_id: "invalid identity".into(),
        }),
    ] {
        for args in [
            json!({}),
            json!({"start_index": 0}),
            json!({"max_length": 0}),
        ] {
            let mut args = args;
            args["url"] = json!(url);
            let result = call(&raw, "fetch_html", args, owner.clone()).await;
            assert_eq!(preview_text(&result, 1024), "hello world");
        }
        let result = call(
            &raw,
            "fetch_html",
            json!({"url": url, "max_length": 5}),
            owner,
        )
        .await;
        let text = preview_text(&result, 1024);
        assert!(text.contains("original not retained"));
        assert!(!text.contains("cid:"));
        assert!(!text.contains("hello"));
        assert!(!text.contains("exceeded"));
    }
}
