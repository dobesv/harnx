use super::*;
use crate::config::session::SessionAppendSink;
use crate::config::{Config, ConfigLock};
use crate::nats_session_metadata::{SessionInitializer, SESSION_PROPERTIES_NAMESPACE};
use harnx_core::session::{Session, SessionLogEntry};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

type MetadataFuture<'a> =
    Pin<Box<dyn Future<Output = anyhow::Result<Option<SessionMetadata>>> + Send + 'a>>;

/// A sink holding one session's metadata in memory.
struct MemoryMetadataSink(Mutex<SessionMetadata>);

impl SessionAppendSink for MemoryMetadataSink {
    fn append(&self, _entry: &SessionLogEntry) -> anyhow::Result<u64> {
        anyhow::bail!("the session metadata tools never append to the log")
    }

    fn load_metadata(&self) -> MetadataFuture<'_> {
        let metadata = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(Some(metadata)) })
    }

    fn persist_session_properties<'a>(
        &'a self,
        update: &'a SessionPropertiesUpdate,
    ) -> MetadataFuture<'a> {
        Box::pin(async move {
            let mut metadata = self.0.lock().unwrap();
            let mut properties = session_properties(&metadata)?;
            update.apply(&mut properties)?;
            metadata.extensions.insert(
                SESSION_PROPERTIES_NAMESPACE.to_string(),
                serde_json::to_value(properties)?,
            );
            Ok(Some(metadata.clone()))
        })
    }
}

fn metadata() -> SessionMetadata {
    let mut metadata = SessionMetadata::new(
        "abc123",
        SessionInitializer::named("pantheon/atlas", Default::default()),
    );
    metadata.title.value = Some("Session metadata tools".to_string());
    metadata
}

fn provider(session: Option<Session>) -> SessionMetaProvider {
    let config = Config {
        session,
        ..Config::default()
    };
    SessionMetaProvider::new(Arc::new(ConfigLock::new(config)))
}

fn provider_for(metadata: SessionMetadata) -> SessionMetaProvider {
    let sink: Arc<dyn SessionAppendSink> = Arc::new(MemoryMetadataSink(Mutex::new(metadata)));
    provider(Some(Session {
        id: "abc123".to_string(),
        runtime: Some(Arc::new(sink)),
        ..Default::default()
    }))
}

/// The JSON view a call returns, or its error as `recoverable: ...` or
/// `fatal: ...`.
async fn call(provider: &SessionMetaProvider, tool: &str, args: Value) -> Result<Value, String> {
    let output = provider
        .call_tool(tool, args, &harnx_core::abort::create_abort_signal())
        .await
        .map_err(|error| match error {
            ToolError::Recoverable(error) => format!("recoverable: {error:#}"),
            ToolError::Fatal(error) => format!("fatal: {error:#}"),
        })?;
    let text = output.value["content"][0]["text"]
        .as_str()
        .expect("text content");
    Ok(serde_json::from_str(text).expect("JSON view"))
}

async fn call_error(provider: &SessionMetaProvider, tool: &str, args: Value) -> String {
    let error = call(provider, tool, args)
        .await
        .expect_err("the call must fail");
    assert!(error.starts_with("recoverable: "), "{error}");
    error
}

#[test]
fn declarations_are_generated_from_the_property_table() {
    let read = read_tool_declaration();
    assert_eq!(read.name, READ_TOOL_NAME);
    assert_eq!(read.kind, Some(ToolKind::Read));
    assert_eq!(read.read_only_hint, Some(true));
    assert!(read
        .parameters
        .properties()
        .is_some_and(|properties| properties.is_empty()));

    let write = write_tool_declaration();
    assert_eq!(write.name, WRITE_TOOL_NAME);
    assert_eq!(write.kind, Some(ToolKind::Edit));
    for definition in PROPERTY_DEFINITIONS {
        assert!(
            read.description.contains(definition.name)
                && write.description.contains(definition.name),
            "{} is missing from a description",
            definition.name
        );
    }
    let parameters = write.parameters.properties().expect("write parameters");
    let mut names: Vec<_> = parameters.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["add_labels", "clear", "remove_labels", "set"]);
    assert_eq!(
        write.parameters.as_value()["additionalProperties"],
        json!(false)
    );
}

#[tokio::test]
async fn read_returns_identity_properties_and_observed_repositories() {
    let mut metadata = metadata();
    metadata.extensions.insert(
        SESSION_PROPERTIES_NAMESPACE.to_string(),
        json!({"github_issue": {"value": 2296, "inherit": true}}),
    );
    metadata.extensions.insert(
        harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE.to_string(),
        json!({
            "version": 1,
            "contexts": [{
                "version": 1,
                "observed_at": "2026-10-03T00:00:00Z",
                "workspace_root": "/private/workspace",
                "working_directory": "/private/workspace/repo",
                "repository": {
                    "worktree_root": "/private/workspace/repo",
                    "branch": "feature",
                    "remotes": [{"name": "origin", "repository": "github.com/acme/repo", "primary": true}]
                },
                "provenance": {
                    "server_scope": "scope",
                    "server_identity": "fs",
                    "tool_name": "read",
                    "call_id": "call",
                    "worker_received_at": "2026-10-03T00:00:00Z"
                }
            }]
        }),
    );
    let created_at = metadata.created_at;
    let view = call(&provider_for(metadata), READ_TOOL_NAME, json!({}))
        .await
        .unwrap();
    assert_eq!(
        view,
        json!({
            "session_id": "abc123",
            "agent": "pantheon/atlas",
            "title": "Session metadata tools",
            "created_at": created_at,
            "properties": {"github_issue": {"value": 2296, "inherit": true}},
            "observed_repositories": [{"repository": "github.com/acme/repo", "branch": "feature"}],
        })
    );
    assert!(!view.to_string().contains("/private/workspace"));
    meta_output_validator()
        .validate(&view)
        .expect("populated view must match help schema");
}

#[tokio::test]
async fn write_applies_the_change_and_returns_the_new_view() {
    let provider = provider_for(metadata());
    let view = call(
        &provider,
        WRITE_TOOL_NAME,
        json!({
            "set": [
                {"name": "github_owner_repo", "value": "dobesv/harnx"},
                {"name": "github_pull_request", "value": "#2300"},
                {"name": "customer", "value": "acme", "inherit": true},
            ],
            "add_labels": ["in-review"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        view["properties"],
        json!({
            "_experiment": {"value": {"state": "pending"}, "inherit": false},
            "github_owner_repo": {"value": "dobesv/harnx", "inherit": true},
            "github_pull_request": {"value": 2300, "inherit": true},
            "customer": {"value": "acme", "inherit": true},
            "labels": {"value": ["in-review"], "inherit": false},
        })
    );
    let read = call(&provider, READ_TOOL_NAME, json!({})).await.unwrap();
    assert_eq!(read["properties"], view["properties"]);
}

#[tokio::test]
async fn write_reports_bad_arguments_as_recoverable_errors() {
    let provider = provider_for(metadata());
    for (args, expected) in [
        (json!({"labels": ["a"]}), "unknown field `labels`"),
        (
            json!({"set": [{"name": "github_issue", "value": "soon"}]}),
            "github_issue must be a positive integer",
        ),
        (
            json!({"set": [{"name": "user_id", "value": "mallory"}]}),
            "user_id is set by Harnx",
        ),
    ] {
        let message = call_error(&provider, WRITE_TOOL_NAME, args).await;
        assert!(message.contains(expected), "{message}");
    }
    let read = call(&provider, READ_TOOL_NAME, json!({})).await.unwrap();
    assert_eq!(
        read["properties"],
        json!({"_experiment": {"value": {"state": "pending"}, "inherit": false}}),
        "a rejected change writes nothing"
    );
}

#[tokio::test]
async fn sessions_without_canonical_metadata_fail_recoverably() {
    let message = call_error(&provider(None), READ_TOOL_NAME, json!({})).await;
    assert!(message.contains("no canonical metadata"), "{message}");

    // A sink that keeps no metadata, such as the in-memory log, answers None.
    let mut session = Session {
        id: "abc123".to_string(),
        ..Default::default()
    };
    crate::config::session::attach_memory_log(&mut session);
    let message = call_error(&provider(Some(session)), WRITE_TOOL_NAME, json!({})).await;
    assert!(message.contains("no canonical metadata"), "{message}");
}

fn meta_output_validator() -> jsonschema::Validator {
    let shape = SessionMetaProvider::script_shape();
    jsonschema::validator_for(&shape.output_schema.expect("meta output schema"))
        .expect("valid meta output schema")
}

#[tokio::test]
async fn metadata_providers_preserve_text_and_opt_into_schema_matching_objects() {
    let provider = provider_for(SessionMetadata::new(
        "abc123",
        SessionInitializer::inline("test", Default::default(), Default::default()),
    ));
    let schema = meta_output_validator();
    let abort = harnx_core::abort::create_abort_signal();
    for (tool, args) in [
        (READ_TOOL_NAME, json!({})),
        (WRITE_TOOL_NAME, json!({"add_labels": ["checked"]})),
    ] {
        let mut text_only = None;
        for structured_result in [false, true] {
            let output = provider
                .call_tool_with_progress(
                    tool,
                    args.clone(),
                    ToolCallOrigin {
                        structured_result,
                        ..Default::default()
                    },
                    &abort,
                    Arc::new(NoopToolProgress),
                )
                .await
                .ok()
                .expect("metadata tool succeeded")
                .value;
            let text = output["content"][0]["text"].as_str().expect("JSON text");
            let view: Value = serde_json::from_str(text).expect("valid JSON view");
            schema.validate(&view).expect("view must match help schema");
            assert_eq!(view["session_id"], "abc123");
            assert_eq!(view["agent"], Value::Null);
            assert_eq!(view["title"], Value::Null);
            if tool == WRITE_TOOL_NAME {
                assert_eq!(view["properties"]["labels"]["value"], json!(["checked"]));
            }
            if structured_result {
                assert_eq!(output.get("structuredContent"), Some(&view));
                assert_eq!(text_only.as_deref(), Some(text));
            } else {
                assert_eq!(output, json!({"content": [{"type": "text", "text": text}]}));
                text_only = Some(text.to_string());
            }
        }
    }
}

#[tokio::test]
async fn experiment_read_tool_exposes_both_arms_separately_from_writable_custom_text() {
    use crate::nats_session_metadata::{ExperimentArm, ExperimentState};
    for arm in [ExperimentArm::Baseline, ExperimentArm::Variant] {
        let state = ExperimentState::Assigned {
            label: "trial".into(),
            arm,
        };
        let metadata = SessionMetadata::new(
            "abc123",
            SessionInitializer::named("helper", Default::default())
                .with_experiment_state(state.clone())
                .unwrap(),
        );
        let provider = provider_for(metadata);
        call(
            &provider,
            WRITE_TOOL_NAME,
            json!({"set":[{"name":"experiment","value":"old custom text"}]}),
        )
        .await
        .unwrap();
        let view = call(&provider, READ_TOOL_NAME, json!({})).await.unwrap();
        assert_eq!(
            view["properties"]["_experiment"],
            json!({"value":state,"inherit":true})
        );
        assert_eq!(view["properties"]["experiment"]["value"], "old custom text");
        assert!(view.get("experiment").is_none());
        meta_output_validator()
            .validate(&view)
            .expect("existing output schema admits internal properties");
    }
}

mod oversized {
    use super::*;
    use crate::retained_output::test_support::{cid_in, owner, FailingStore, MemoryStore};
    use crate::retained_output::{serialized_len, MAX_RESULT_BYTES};

    /// A view well over the result cap: many custom text properties.
    fn large_view() -> Value {
        let mut metadata = metadata();
        let properties: serde_json::Map<String, Value> = (0..600)
            .map(|index| {
                let value = format!("note {index}: {}", "x".repeat(400));
                (
                    format!("note-{index:04}"),
                    json!({"value": value, "inherit": false}),
                )
            })
            .collect();
        metadata.extensions.insert(
            SESSION_PROPERTIES_NAMESPACE.to_string(),
            Value::Object(properties),
        );
        session_meta_view(&metadata).expect("view")
    }

    fn text(output: &ToolProviderOutput) -> &str {
        output.value["content"][0]["text"].as_str().expect("text")
    }

    fn assert_bounded(output: &ToolProviderOutput) {
        assert!(serialized_len(&output.value) <= MAX_RESULT_BYTES);
        assert!(output.value.get("isError").is_none(), "{}", output.value);
        assert!(output.value.get("structuredContent").is_none());
    }

    #[tokio::test]
    async fn normal_size_results_are_unchanged() {
        let store = MemoryStore::default();
        let small = session_meta_view(&metadata()).unwrap();
        for structured in [false, true] {
            let output = bounded_output(small.clone(), structured, Some(&store)).await;
            assert_eq!(
                output.value,
                session_json_output(small.clone(), structured).value
            );
        }
        assert!(store.is_empty(), "nothing retained");
    }

    #[tokio::test]
    async fn oversized_view_is_retained_exactly_and_previewed() {
        for structured in [false, true] {
            let store = MemoryStore::default();
            let view = large_view();
            let original = view.to_string();
            assert!(original.len() > MAX_RESULT_BYTES);
            let output = bounded_output(view, structured, Some(&store)).await;
            assert_bounded(&output);
            let preview = text(&output);
            assert!(preview.contains("Session metadata exceeded"), "{preview}");
            assert!(preview.contains("/properties/note-0000"), "{preview}");
            let (bytes, mime) = store.get(&cid_in(preview));
            assert!(bytes == original.as_bytes(), "stored bytes differ");
            assert_eq!(mime, "application/json");
        }
    }

    #[tokio::test]
    async fn without_storage_the_preview_is_bounded_and_says_so() {
        let failing = FailingStore;
        for store in [
            None,
            Some(&failing as &dyn crate::bash_inner::media::MediaStore),
        ] {
            let output = bounded_output(large_view(), false, store).await;
            assert_bounded(&output);
            let preview = text(&output);
            assert!(preview.contains("original not retained"), "{preview}");
            assert!(!preview.contains("cid:"), "{preview}");
        }
    }

    /// The provider passes its store through, and the broker-stored original
    /// reads back byte for byte.
    #[tokio::test]
    async fn nats_provider_retains_through_the_session_store() -> anyhow::Result<()> {
        harnx_core::require_nextest();
        let Some(server) = harnx_test_bins::spawn_nats_server().await? else {
            return Ok(());
        };
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = crate::bash_inner::media::nats_store(js.clone(), Some(owner()), 1);
        let mut metadata = metadata();
        let view = large_view();
        metadata.extensions.insert(
            SESSION_PROPERTIES_NAMESPACE.to_string(),
            view["properties"].clone(),
        );
        let expected = session_meta_view(&metadata)?.to_string();
        let provider = provider_for(metadata).with_media_store(Some(store));
        let output = match provider
            .call_tool(
                READ_TOOL_NAME,
                json!({}),
                &harnx_core::abort::create_abort_signal(),
            )
            .await
        {
            Ok(output) => output,
            Err(_) => panic!("oversized metadata must stay a success"),
        };
        assert_bounded(&output);
        let url = harnx_core::cid_url::CidUrl::parse(&cid_in(text(&output)))?;
        let bucket = harnx_blob_store::optional_attachments_bucket(&js)
            .await?
            .expect("attachments bucket");
        let (bytes, mime) = harnx_blob_store::get_media(&bucket, &url)
            .await?
            .expect("stored original");
        assert!(bytes == expected.as_bytes(), "stored bytes differ");
        assert_eq!(mime, "application/json");
        Ok(())
    }
}
