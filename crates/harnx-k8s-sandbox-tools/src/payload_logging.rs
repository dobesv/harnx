//! Keeps sandbox files out of this process's log and trace export.
//!
//! The gateway handles the same file contents as the pod, and RMCP's client
//! traces whole messages, as its server does.

use harnx_core::logging::{settings, LogSettings, LogSink};
use harnx_telemetry::TelemetryOptions;

fn payload_trace_targets() -> Vec<String> {
    harnx_fs_tools::SANDBOX_PAYLOAD_TRACE_TARGETS
        .iter()
        .map(|target| target.to_string())
        .collect()
}

/// Settings for the gateway's own log, read from the environment.
pub fn log_settings() -> LogSettings {
    LogSettings {
        exclude_targets: payload_trace_targets(),
        ..settings(LogSink::Stderr)
    }
}

/// Options for the gateway's OTLP trace export.
pub fn telemetry_options() -> TelemetryOptions {
    TelemetryOptions {
        exclude_targets: payload_trace_targets(),
    }
}
