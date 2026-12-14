use super::*;
use futures_util::StreamExt;
use harnx_toolset::{ProgressChunk, ProgressMessage, CAPABILITY_TOOL_PROGRESS};

struct Native {
    broker: NatsServerHandle,
    client: async_nats::Client,
    scope: ServerScope,
    task: tokio::task::JoinHandle<Result<()>>,
    shutdown: CancellationToken,
}

impl Native {
    async fn new(fixture: &Fixture) -> Self {
        let broker = spawn_nats_server().await.unwrap().expect("NATS required");
        let client = async_nats::ConnectOptions::new()
            .token(TOKEN.to_owned())
            .request_timeout(Some(Duration::from_secs(90)))
            .connect(&broker.url)
            .await
            .unwrap();
        let scope = ServerScope::new();
        let shutdown = CancellationToken::new();
        let task = Self::start(fixture, &scope, &broker.url, shutdown.clone());
        Self {
            broker,
            client,
            scope,
            task,
            shutdown,
        }
    }
    fn start(
        fixture: &Fixture,
        scope: &ServerScope,
        url: &str,
        shutdown: CancellationToken,
    ) -> tokio::task::JoinHandle<Result<()>> {
        let (toolset, scope, url) = (fixture.toolset(), scope.clone(), url.to_owned());
        tokio::spawn(async move {
            let client = async_nats::ConnectOptions::new()
                .token(TOKEN.to_owned())
                .connect(&url)
                .await?;
            harnx_toolset_server::serve_with_shutdown(
                Arc::new(toolset),
                scope,
                harnx_nats_common::connect::NatsConnection {
                    client,
                    replicas: 1,
                },
                harnx_toolset_server::ServeLifecycle::new(shutdown, None),
            )
            .await
        })
    }
    async fn restart(&mut self, fixture: &Fixture) {
        self.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(30), &mut self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        self.shutdown = CancellationToken::new();
        self.task = Self::start(
            fixture,
            &self.scope,
            &self.broker.url,
            self.shutdown.clone(),
        );
    }
    async fn call(
        &self,
        id: &str,
        tool: &str,
        args: Value,
        observe: bool,
        progress: bool,
    ) -> ToolReply {
        let mut capabilities = std::collections::BTreeSet::new();
        if observe {
            capabilities.insert(NS.to_owned());
        }
        if progress {
            capabilities.insert(CAPABILITY_TOOL_PROGRESS.to_owned());
        }
        let request = ToolRequest {
            user_id: None,
            input_responses: None,
            request_state: None,
            run_context: None,
            replay: None,
            operation_id: id.into(),
            call_id: id.into(),
            tool: tool.into(),
            args,
            parent_session_id: Some("listing-budget".into()),
            parent_agent: None,
            parent_local_session_id: None,
            tool_call_id: Some(id.into()),
            capabilities,
            tool_round: None,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            match self
                .client
                .request_with_headers(
                    self.scope.tool_subject("____fs", tool),
                    request_headers(id, id),
                    serde_json::to_vec(&request).unwrap().into(),
                )
                .await
            {
                Ok(message) => return serde_json::from_slice(&message.payload).unwrap(),
                Err(error) if error.kind() == async_nats::RequestErrorKind::NoResponders => {
                    assert!(tokio::time::Instant::now() < deadline);
                    assert!(!self.task.is_finished(), "server stopped");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("request failed: {error}"),
            }
        }
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listings_native_final_cap_provenance_error_and_minimum_failure() {
    let dir = rows();
    let fixture = Fixture::new(dir.path());
    let server = Native::new(&fixture).await;
    for tool in ["ls", "find"] {
        for (mode, observe) in [("off", false), ("yes", true)] {
            fixture.pad(0);
            let args = json!({"path":dir.path(), "pattern":"*"});
            let baseline = server
                .call(
                    &format!("{tool}-{mode}-base"),
                    tool,
                    args.clone(),
                    observe,
                    false,
                )
                .await
                .result
                .unwrap();
            assert_attested(&baseline, observe, "nats");
            fixture.pad(CAP - bytes(&baseline));
            let exact = server
                .call(
                    &format!("{tool}-{mode}-fits"),
                    tool,
                    args.clone(),
                    observe,
                    false,
                )
                .await
                .result
                .unwrap();
            assert_eq!(bytes(&exact), CAP);
            assert_eq!(exact["content"], baseline["content"]);
            fixture.pad(CAP - bytes(&baseline) + 1);
            let over = server
                .call(&format!("{tool}-{mode}-over"), tool, args, observe, false)
                .await
                .result
                .unwrap();
            assert_attested(&over, observe, "nats");
            assert_whole_row_prefix(&over, &baseline);
        }
    }
    fixture.pad(0);
    let file = dir.path().join("plain");
    std::fs::write(&file, "").unwrap();
    let error = server
        .call("file-error", "ls", json!({"path":file}), true, false)
        .await
        .result
        .unwrap();
    assert_eq!(error["isError"], true);
    assert_attested(&error, true, "nats");
    fixture.pad(CAP);
    let error = server
        .call("cannot-fit", "ls", json!({"path":dir.path()}), true, false)
        .await
        .result
        .unwrap_err();
    assert!(
        matches!(error, ToolErrorPayload::Recoverable(ref message) if message == harnx_toolset_server::listing_presentation::DELIVERY_FAILURE)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listings_native_find_final_progress_cache_and_restart_identity() {
    let dir = rows();
    let fixture = Fixture::new(dir.path());
    let mut server = Native::new(&fixture).await;
    let args = json!({"path":dir.path(), "pattern":"*", "max_results":12});
    let base = server
        .call("measure-find", "find", args.clone(), true, true)
        .await
        .result
        .unwrap();
    let overhead = bytes(&base) - bytes(&base["content"]);
    fixture.pad(CAP - overhead - 300);
    let mut updates = server
        .client
        .subscribe(server.scope.control_subject())
        .await
        .unwrap();
    server.client.flush().await.unwrap();
    let first = server
        .call("chosen-find!", "find", args.clone(), true, true)
        .await;
    let result = first.result.as_ref().unwrap();
    assert_attested(result, true, "nats");
    assert!(
        text(result).starts_with('['),
        "expected explicit zero-row notice: {}",
        text(result)
    );
    assert_eq!(
        first
            .final_progress
            .as_ref()
            .unwrap()
            .locations
            .as_ref()
            .unwrap()
            .len(),
        0
    );
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(200), updates.next()).await
    {
        let progress: ProgressMessage = serde_json::from_slice(&message.payload).unwrap();
        let ProgressChunk::V1(patch) = progress.chunk;
        for location in patch.locations.unwrap_or_default() {
            let encoded = serde_json::to_value(location).unwrap().to_string();
            assert!(!encoded.contains("00-"), "speculative discovery: {encoded}");
        }
    }
    let calls = fixture.calls.load(Ordering::SeqCst);
    fixture.pad(0);
    let cached = server
        .call("chosen-find!", "find", args.clone(), true, true)
        .await;
    assert_eq!(
        serde_json::to_value(&cached).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    server.restart(&fixture).await;
    let replay = server.call("chosen-find!", "find", args, true, true).await;
    assert_eq!(
        serde_json::to_value(&replay).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    assert_eq!(
        fixture.calls.load(Ordering::SeqCst),
        calls,
        "replay reexecuted handler"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listings_native_find_progress_contains_only_delivered_prefix() {
    let dir = rows();
    let fixture = Fixture::new(dir.path());
    let server = Native::new(&fixture).await;
    let args = json!({"path":dir.path(), "pattern":"*", "max_results":12});
    let base = server
        .call("prefix-base", "find", args.clone(), true, true)
        .await
        .result
        .unwrap();
    fixture.pad(CAP - bytes(&base) + 700);
    let mut updates = server
        .client
        .subscribe(server.scope.control_subject())
        .await
        .unwrap();
    server.client.flush().await.unwrap();
    let reply = server.call("prefix-over", "find", args, true, true).await;
    let result = reply.result.unwrap();
    assert_attested(&result, true, "nats");
    // The server canonicalizes the search root (a verbatim `\\?\` path on
    // Windows, the resolved target of a symlinked TMPDIR elsewhere), so
    // compare against that form.
    let root = dir.path().canonicalize().unwrap();
    let delivered: Vec<_> = text(&result)
        .lines()
        .take_while(|line| !line.is_empty() && !line.starts_with('['))
        .collect();
    assert!(!delivered.is_empty() && delivered.len() < 12);
    let delivered: Vec<_> = delivered
        .iter()
        .map(|row| root.join(row).to_str().unwrap().to_owned())
        .collect();
    let final_locations = reply.final_progress.unwrap().locations.unwrap();
    assert_eq!(final_locations.len(), delivered.len());
    for location in &final_locations {
        let value = serde_json::to_value(location).unwrap();
        assert!(delivered
            .iter()
            .any(|path| path == value["path"].as_str().unwrap()));
    }
    while let Ok(Some(message)) =
        tokio::time::timeout(Duration::from_millis(200), updates.next()).await
    {
        let progress: ProgressMessage = serde_json::from_slice(&message.payload).unwrap();
        let ProgressChunk::V1(patch) = progress.chunk;
        for location in patch.locations.unwrap_or_default() {
            let value = serde_json::to_value(location).unwrap();
            let path = value["path"].as_str().unwrap();
            assert!(
                path == root.to_str().unwrap() || delivered.iter().any(|item| item == path),
                "undelivered progress path: {path}"
            );
        }
    }
}
