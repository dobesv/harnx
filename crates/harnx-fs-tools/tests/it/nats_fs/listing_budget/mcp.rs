use super::*;
use harnx_toolset_server::McpToolsetAdapter;
use rmcp::{
    model::{CallToolRequestParams, RequestParamsMeta},
    service::{RunningService, ServiceError},
    RoleClient, ServiceExt,
};

struct CurrentClient;
impl rmcp::ClientHandler for CurrentClient {
    fn get_info(&self) -> rmcp::model::InitializeRequestParams {
        let mut info = rmcp::model::InitializeRequestParams::default();
        info.protocol_version = rmcp::model::ProtocolVersion::V_2026_07_28;
        info
    }
}

async fn client(server: impl rmcp::ServerHandler) -> RunningService<RoleClient, CurrentClient> {
    let (left, right) = tokio::io::duplex(1_048_576);
    tokio::spawn(async move {
        server.serve(left).await.unwrap().waiting().await.unwrap();
    });
    CurrentClient.serve(right).await.unwrap()
}

async fn call(
    client: &RunningService<RoleClient, CurrentClient>,
    tool: &str,
    args: Value,
    observe: bool,
    script: bool,
) -> Result<Value, ServiceError> {
    let mut request = CallToolRequestParams::new(tool.to_owned())
        .with_arguments(args.as_object().unwrap().clone());
    let meta = request.meta_mut().get_or_insert_with(Default::default);
    if observe {
        meta.insert(NS.into(), json!(true));
    }
    if script {
        meta.insert(
            harnx_toolset::CAPABILITY_STRUCTURED_RESULT.into(),
            json!(true),
        );
    }
    client
        .peer()
        .call_tool(request)
        .await
        .map(|result| serde_json::to_value(result).unwrap())
}

#[tokio::test]
async fn listings_shared_mcp_exact_final_cap_and_one_over() {
    let dir = rows();
    let fixture = Fixture::new(dir.path());
    for tool in ["ls", "find"] {
        let service = client(McpToolsetAdapter {
            toolset: Arc::new(fixture.toolset()),
        })
        .await;
        for observe in [false, true] {
            let args = json!({"path":dir.path(), "pattern":"*"});
            fixture.pad(0);
            let baseline = call(&service, tool, args.clone(), observe, false)
                .await
                .unwrap();
            assert_attested(&baseline, observe, "mcp");
            fixture.pad(CAP - bytes(&baseline));
            let exact = call(&service, tool, args.clone(), observe, false)
                .await
                .unwrap();
            assert_eq!(bytes(&exact), CAP, "observe={observe}");
            assert_eq!(exact["content"], baseline["content"]);
            fixture.pad(CAP - bytes(&baseline) + 1);
            let over = call(&service, tool, args, observe, false).await.unwrap();
            assert_attested(&over, observe, "mcp");
            assert_ne!(over["content"], baseline["content"]);
            assert!(text(&over).contains("withheld"));
        }
        fixture.pad(CAP);
        let failure = call(
            &service,
            tool,
            json!({"path":dir.path(), "pattern":"*"}),
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(failure
            .to_string()
            .contains(harnx_toolset_server::listing_presentation::DELIVERY_FAILURE));
        service.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn listings_bespoke_mcp_raw_helpers_and_script_contracts() {
    let dir = rows();
    let (fixture, server, raw) = raw_listing(dir.path()).await;
    let service = client(server).await;
    let args = json!({"path":dir.path()});
    let model = call(&service, "ls", args.clone(), true, false)
        .await
        .unwrap();
    assert_eq!(model["content"], raw["content"]);
    assert!(model["_meta"][NS]["provenance"].is_object());
    let file = dir.path().join("plain");
    std::fs::write(&file, "").unwrap();
    let error = call(&service, "ls", json!({"path":file}), true, false)
        .await
        .unwrap();
    assert_eq!(error["isError"], true);
    assert!(text(&error).contains("not a directory"));
    assert!(error["_meta"][NS]["provenance"].is_object());
    service.cancel().await.unwrap();
    // Bespoke FsServer keeps its model-only contract; shared adapter negotiates script.
    let service = client(McpToolsetAdapter {
        toolset: Arc::new(FsToolset::new(fixture.allowlist.clone())),
    })
    .await;
    for tool in ["ls", "find"] {
        let args = if tool == "find" {
            json!({"path":dir.path(), "pattern":"*", "max_results":0})
        } else {
            args.clone()
        };
        let expected = FsToolset::new(fixture.allowlist.clone())
            .invoke_with_context(harnx_toolset::ToolInvocation {
                tool: tool.into(),
                args: args.clone(),
                context: harnx_toolset::ToolInvocationContext {
                    capabilities: std::collections::BTreeSet::from([
                        harnx_toolset::CAPABILITY_STRUCTURED_RESULT.into(),
                    ]),
                    ..Default::default()
                },
                cancel: CancellationToken::new(),
            })
            .await
            .unwrap();
        let actual = call(&service, tool, args, false, true).await.unwrap();
        assert_eq!(actual["content"], expected["content"]);
        assert_eq!(actual["structuredContent"], expected["structuredContent"]);
    }
    service.cancel().await.unwrap();
}

#[tokio::test]
async fn listings_bespoke_mcp_long_rows_stay_whole_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    // Avoid Windows-invalid escaped names. Short portable UTF-8 components keep
    // aggregate serialized size comparable while still crossing the response cap.
    let names: Vec<_> = (0..1200)
        .map(|n| format!("{n:04}-{}", "qééé".repeat(19)))
        .collect();
    for name in &names {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    #[cfg(windows)]
    let plain_root = {
        // Model find keeps absolute glob paths when its plain Windows prefix
        // cannot strip the verbatim canonical search root.
        let canonical = dir.path().canonicalize().unwrap();
        let canonical = canonical.to_str().unwrap();
        if let Some(unc) = canonical.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            canonical.strip_prefix(r"\\?\").unwrap().to_owned()
        }
    };
    let fixture = Fixture::new(dir.path());
    let server = FsServer::new(fixture.allowlist.clone());
    let args = json!({"path":dir.path(), "pattern":"*", "max_results":1500});
    let local = fixture
        .toolset()
        .inner
        .invoke("find", args.clone(), CancellationToken::new())
        .await
        .unwrap();
    let service = client(server).await;
    let actual = call(&service, "find", args, true, false).await.unwrap();
    for result in [local, actual] {
        assert!(bytes(&result) <= CAP);
        let kept: Vec<_> = text(&result)
            .lines()
            .take_while(|row| !row.is_empty() && !row.starts_with('['))
            .collect();
        #[cfg(windows)]
        let kept: Vec<_> = kept
            .iter()
            // Require the complete known root, not an arbitrary filename suffix.
            .map(|row| {
                Path::new(row)
                    .strip_prefix(&plain_root)
                    .unwrap()
                    .to_str()
                    .unwrap()
            })
            .collect();
        assert!(!kept.is_empty() && kept.len() < names.len());
        assert_eq!(kept, names[..kept.len()]);
        assert!(text(&result).contains(&format!(
            "{} count-selected entries withheld",
            names.len() - kept.len()
        )));
    }
    service.cancel().await.unwrap();
}

async fn raw_listing(path: &Path) -> (Fixture, FsServer, Value) {
    let fixture = Fixture::new(path);
    let server = FsServer::new(fixture.allowlist.clone());
    let raw = server
        .list_directory_impl(
            ListDirectoryParams {
                path: path.to_str().unwrap().into(),
                recursive: Some(false),
            },
            ResultStyle::Model,
        )
        .await
        .unwrap();
    (fixture, server, serde_json::to_value(raw).unwrap())
}
