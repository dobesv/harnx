use super::helpers::{assert_strict_error, spawn_ready};
use super::{call, fixture, json, BashToolset};

const OVER_CEILING_BYTES: usize = 4 * 1024 * 1024 + 1;

async fn assert_over_ceiling_rejected(
    toolset: &BashToolset,
    id: &str,
    stream: (&str, &str),
    oversized: &[u8],
    running: bool,
) {
    let state = if running {
        ("running", "null")
    } else {
        ("exited", "7")
    };
    std::fs::write(stream.0, oversized).unwrap();
    for (script, tool) in [
        (false, "wait"),
        (false, "status"),
        (true, "wait"),
        (true, "status"),
    ] {
        let mut args = json!({
            "execution_id": id,
            "on_overflow": "error",
            "head_lines": 0,
            "max_output_bytes": 8192,
            "diff": "none",
        });
        if !running && tool == "wait" {
            args["seconds"] = json!(30);
        }
        let result = call(toolset, tool, args, script, running && tool == "wait")
            .await
            .unwrap();
        assert_strict_error(
            &result,
            id,
            state,
            &[
                "retained log could not be read completely",
                "4194304-byte input ceiling",
            ],
        );
    }
    std::fs::write(stream.0, stream.1).unwrap();
}

async fn assert_head_zero_ok(toolset: &BashToolset, id: &str, running: bool) {
    let result = call(
        toolset,
        "status",
        json!({
            "execution_id": id,
            "on_overflow": "error",
            "head_lines": 0,
            "max_output_bytes": 8192,
            "diff": "none",
        }),
        true,
        false,
    )
    .await
    .unwrap();
    assert_ne!(result["isError"], true, "{result}");
    let fields = &result["structuredContent"];
    if running {
        assert_eq!(fields["status"], "running");
        assert_eq!(fields["available_stdout"], "");
        assert_eq!(fields["available_stderr"], "");
    } else {
        assert_eq!(fields["status"], "exited");
        assert_eq!(fields["exit_code"], 7);
        assert_eq!(fields["stdout"], "");
        assert_eq!(fields["stderr"], "");
    }
}

#[tokio::test]
async fn strict_background_rejects_over_four_mib_retained_streams_while_running_and_finished() {
    let (dir, server) = fixture();
    let toolset = BashToolset::from_server(server);
    let (id, out_path, err_path) = spawn_ready(
        &toolset,
        dir.path(),
        "printf 'out\n'; printf 'err\n' >&2; printf ready > ready.tmp && mv ready.tmp ready; while [ ! -f release ]; do sleep 0.05; done; exit 7",
    )
    .await;

    let oversized = vec![b'a'; OVER_CEILING_BYTES];
    let streams = [(out_path.as_str(), "out\n"), (err_path.as_str(), "err\n")];

    for stream in streams {
        assert_over_ceiling_rejected(&toolset, &id, stream, &oversized, true).await;
    }
    assert_head_zero_ok(&toolset, &id, true).await;

    std::fs::write(dir.path().join("release"), "go").unwrap();
    let waited = call(
        &toolset,
        "wait",
        json!({"execution_id": id, "seconds": 30, "diff": "none"}),
        true,
        false,
    )
    .await
    .unwrap();
    assert_eq!(waited["structuredContent"]["status"], "exited", "{waited}");
    assert_eq!(waited["structuredContent"]["exit_code"], 7, "{waited}");

    for stream in streams {
        assert_over_ceiling_rejected(&toolset, &id, stream, &oversized, false).await;
    }
    assert_head_zero_ok(&toolset, &id, false).await;
}
