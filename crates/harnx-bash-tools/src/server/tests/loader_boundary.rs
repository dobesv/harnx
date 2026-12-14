// SPDX-License-Identifier: MIT OR Apache-2.0

use super::credential_env::{invoke, stdout};
use super::{sandboxed_read_exec_server, TestDir};
use crate::{server::sandbox_run_test_path, BashToolset};
use serde_json::{json, Value};
use std::{path::Path, process::Command, sync::Arc};

/// An actual ELF constructor, not an env-name assertion. The positive control
/// below proves this host's loader executes it before the helper's main().
fn compile_loader_probe(directory: &Path) -> std::path::PathBuf {
    let source = directory.join("loader-probe.c");
    let library = directory.join("loader-probe.so");
    std::fs::write(
        &source,
        r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
__attribute__((constructor)) static void probe(void) {
    const char *path = getenv("HARNX_LOADER_PROBE");
    if (!path) return;
    FILE *file = fopen(path, "a");
    if (!file) return;
    const char *inside = getenv("HARNX_IN_SANDBOX");
    fputs(inside && strcmp(inside, "1") == 0 ? "inside\n" : "OUTSIDE\n", file);
    fclose(file);
}
"#,
    )
    .unwrap();
    let output = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(&source)
        .output()
        .expect("compile loader probe with cc");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    library
}

fn assert_probe_detects_real_helper_startup(library: &Path, marker: &Path) {
    let output = Command::new(sandbox_run_test_path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LD_PRELOAD", library)
        .env("HARNX_LOADER_PROBE", marker)
        .arg("--help")
        .output()
        .expect("run actual helper loader positive control");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(marker).unwrap(),
        "OUTSIDE\n",
        "test needs a dynamically linked helper, not a static-release assumption"
    );
    std::fs::remove_file(marker).unwrap();
}

#[tokio::test]
async fn actual_helper_exec_and_spawn_do_not_run_caller_loader_before_containment() {
    let directory = TestDir::new();
    let library = compile_loader_probe(directory.path());
    let marker = directory.path().join("loader-stage");
    assert_probe_detects_real_helper_startup(&library, &marker);
    let mut config = sandboxed_read_exec_server(directory.path())
        .inner
        .sandbox_config
        .clone();
    let mut allowlist = (*config.allowlist).clone();
    allowlist.insert_write(directory.path());
    config.allowlist = Arc::new(allowlist);
    let toolset = BashToolset::from_server(crate::server::BashServer::new_with_sandbox(config));
    let script = "#!/usr/bin/python3\nimport json, os\nprint(json.dumps({k:os.environ.get(k) for k in ['LITERAL','LD_PRELOAD','HARNX_IN_SANDBOX']}))\n";
    for tool in ["exec", "spawn"] {
        let mut args = json!({"command":script, "working_dir":directory.path(), "diff":"none", "env":{
            "LD_PRELOAD":library, "HARNX_LOADER_PROBE":marker,
            "HARNX_IN_SANDBOX":"0", "LITERAL":"fixture-value=\nλ"
        }});
        if tool == "spawn" {
            args["wait"] = json!({"seconds":10});
        }
        let result = invoke(&toolset, tool, args).await;
        if let Ok(stage) = std::fs::read_to_string(&marker) {
            assert!(
                stage.lines().all(|line| line == "inside"),
                "loader ran before containment for {tool}: {stage:?}: {result}"
            );
            std::fs::remove_file(&marker).unwrap();
        }
        let text = result["content"][0]["text"].as_str().unwrap();
        if text.contains("Operation not permitted") || text.contains("Permission denied") {
            eprintln!("namespace enforcement unavailable; actual helper startup probe passed for {tool}: {text}");
        } else {
            let value: Value = stdout(&result).expect("contained child JSON");
            assert_eq!(
                value,
                json!({"LITERAL":"fixture-value=\nλ", "LD_PRELOAD":library, "HARNX_IN_SANDBOX":"1"})
            );
            assert!(!marker.exists());
        }
    }
    toolset.cleanup_log_dir().await.unwrap();
}
