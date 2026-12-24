#![cfg(unix)]

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

/// Only ends a test whose hook is stuck. Starting python and importing the
/// script's modules takes seconds on a busy machine, and these tests don't
/// check how long that takes.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// A resident auth hook script from `example_config`, driven over its stdio.
pub(crate) struct HookProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl HookProcess {
    /// Starts `script` and waits until it is ready. Returns `None`, so the
    /// test can skip, when the machine has no python3.
    pub(crate) fn spawn(script: &str, envs: &[(&str, &str)]) -> Option<Self> {
        let script_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../example_config")
            .join(script)
            .canonicalize()
            .expect("canonicalize hook script path");
        let python = match find_python3() {
            Some(python) => python,
            None => {
                eprintln!("skipping {script} test: python3 not present");
                return None;
            }
        };

        let mut command = Command::new(python);
        command
            .arg(script_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (key, value) in envs {
            command.env(key, value);
        }

        let mut child = command.spawn().expect("spawn hook script");
        let stdin = child.stdin.take().expect("hook stdin");
        let stdout = child.stdout.take().expect("hook stdout");
        let mut process = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        };

        let ready = process.read_line();
        assert_eq!(ready.as_deref(), Some("READY"));
        Some(process)
    }

    pub(crate) fn request(&mut self, request: Value) -> Value {
        writeln!(
            self.stdin,
            "{}",
            serde_json::to_string(&request).expect("serialize request")
        )
        .expect("write request");
        self.stdin.flush().expect("flush request");

        let line = self.read_line().expect("hook response line");
        serde_json::from_str(&line).expect("parse hook response")
    }

    fn read_line(&mut self) -> Option<String> {
        let child = &mut self.child;
        let reader = &mut self.stdout;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut line = String::new();
                let result = reader.read_line(&mut line);
                let _ = tx.send((result, line));
            });

            match rx.recv_timeout(HANG_GUARD) {
                Ok((Ok(0), _)) => None,
                Ok((Ok(_), line)) => Some(line.trim_end_matches(['\r', '\n']).to_owned()),
                Ok((Err(err), _)) => panic!("read hook output: {err}"),
                Err(_) => {
                    // The scope joins the reader before the panic leaves it,
                    // and only end of file unblocks the reader.
                    let _ = child.kill();
                    panic!("timed out waiting for hook output")
                }
            }
        })
    }
}

impl Drop for HookProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_python3() -> Option<&'static str> {
    for candidate in ["python3", "/usr/bin/env"] {
        let mut command = Command::new(candidate);
        if candidate == "/usr/bin/env" {
            command.arg("python3");
        }
        if command
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()
            .is_some_and(|status| status.success())
        {
            return Some(candidate);
        }
    }
    None
}
