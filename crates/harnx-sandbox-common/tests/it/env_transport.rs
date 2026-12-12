// SPDX-License-Identifier: MIT OR Apache-2.0

#![cfg(unix)]

use std::{
    io::{Seek, Write},
    process::{Command, Stdio},
};

fn helper_with_payload(bytes: &[u8]) -> Command {
    let mut file = tempfile::tempfile().expect("anonymous transport file");
    file.write_all(bytes).expect("write payload");
    file.rewind().expect("rewind payload");
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-sandbox-exec"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::from(file));
    command
}

#[test]
fn malformed_stdin_payload_is_rejected_by_actual_helper_without_echoing_secrets() {
    let mut oversized = vec![b' '; harnx_sandbox_common::child_env::MAX_CHILD_ENV_BYTES + 1];
    oversized[..14].copy_from_slice(b"fixture-secret");
    for bytes in [
        b"fixture-secret".to_vec(),
        Vec::new(),
        br#"[["BAD=KEY", "fixture-secret"]]"#.to_vec(),
        br#"[["A", "fixture-secret\u0000"]]"#.to_vec(),
        oversized,
    ] {
        let output = helper_with_payload(&bytes)
            .args(["--env-stdin", "--", "true"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(127));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("child environment"), "{error}");
        assert!(!error.contains("fixture-secret"), "{error}");
        assert!(!error.contains("panicked"), "{error}");
    }
}

#[test]
fn help_and_invalid_flags_are_processed_before_reading_environment_stdin() {
    let output = helper_with_payload(b"invalid fixture-secret")
        .args(["--env-stdin", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("--env-stdin"));
    for args in [
        vec!["--env-stdin", "--env-stdin", "--", "true"],
        vec!["--env-stdin", "--unknown"],
        vec!["--env-stdin", "--"],
    ] {
        let output = helper_with_payload(b"invalid fixture-secret")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(127));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("child environment"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn transported_values_reach_contained_child_but_credential_file_does_not() {
    let entries = vec![
        ("LITERAL".into(), "equals=\nquote\" unicode λ".into()),
        ("HARNX_IN_SANDBOX".into(), "0".into()),
    ];
    let bytes = harnx_sandbox_common::child_env::encode(&entries).unwrap();
    let mut command = helper_with_payload(&bytes);
    for path in [
        "/usr/bin",
        "/bin",
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
        "/etc",
        "/proc",
        "/dev",
    ] {
        command.args(["--exec", path]);
    }
    let output = command.args(["--env-stdin", "--env", "LITERAL=cli", "--", "/usr/bin/python3", "-c",
        "import os,json; os.lseek(0,0,0); print(json.dumps({'literal':os.environ['LITERAL'],'inside':os.environ['HARNX_IN_SANDBOX'],'stdin':os.read(0,100000).decode(),'fd0':os.readlink('/proc/self/fd/0')}))"
    ]).output().unwrap();
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("Operation not permitted") || error.contains("Permission denied"),
            "{error}"
        );
        eprintln!("namespace enforcement unavailable; child transport check skipped: {error}");
        return;
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"literal":"equals=\nquote\" unicode λ", "inside":"1", "stdin":"", "fd0":"/dev/null"})
    );
}
