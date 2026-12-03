//! All of this crate's integration tests, built as one binary. A separate
//! binary per file links the whole dependency graph again for each, which
//! dominated build time; nextest still runs every test in its own process.

mod child_output_sink_file;
mod child_output_sink_stderr;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod nextest_sandbox;
mod reasoning_provenance;
mod scope_from_env;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod test_sandbox_canary;
mod trace_capture_config;
mod trace_capture_record;
mod trace_capture_shrink;
