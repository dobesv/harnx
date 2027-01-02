//! NATS worker entrypoint.
//!
//! P1.3 implementation: drives `run_agent_loop` with NATS-backed session persistence.
//!
//! ## Persistence seam design
//!
//! The existing `run_agent_loop` persists session entries through:
//!   `Config::after_chat_completion` → `save_message` → `session::add_assistant_text`
//!   → `append_event(session, entry)` → active session append sink
//!
//! For NATS mode, we need to redirect this sync file write to async JetStream.
//! Since `run_agent_loop` is async but the persistence path is sync, we use
//! `tokio::task::block_in_place` to safely block on async NATS calls.
//!
//! **Seam:** Add `session_log_backend: SessionLogBackend` field to `AgentLoopContext`.
//! The loop's persistence calls remain unchanged. When the backend is `Nats`,
//! `Config::save_message` uses `block_in_place` to await the async NATS append.
//!
//! This approach:
//! - Keeps LOCAL mode byte-identical (`SessionLogBackend::Local` → sync file write)
//! - Adds minimal changes to the loop (just the backend enum check in Config)
//! - Supports future HA/lease wraps around the same `session_log_backend` seam

mod activation;
mod activation_agent;
#[cfg(test)]
mod activation_agent_tests;
mod activation_delivery;
mod activation_failure;
mod activation_recovery;
mod activation_transport;
mod agent_loop;
#[cfg(test)]
mod ancestor_check;
mod backend;
mod control;
mod daemon;
mod daemon_background;
mod daemon_config;
mod daemon_runtime;
mod daemon_session_exec;
mod daemon_turn_input;
mod diagnostics;
mod listener_notices;
mod operator_tools;
mod remote_cleanup;
pub mod server_reconciler;
mod session_turn;
mod session_watcher;
mod subagent_progress;
mod subagent_toolset;
#[cfg(test)]
pub(crate) use subagent_toolset::offline_registration as subagent_registration_for_test;
pub(crate) use subagent_toolset::subagent_tool_prompt;
mod tool_registry;
pub mod tool_reservation;
mod tool_result_budget;
pub(crate) mod tool_supervisor;
pub(crate) use daemon_background::tool_servers_for_view;
pub(crate) use subagent_toolset::offline_registration as subagent_registration;
pub(crate) use subagent_toolset::session_read;
mod web_session_url;
mod wind_up;

/// Build the production send/wait tool specs for schema export integrations.
/// This delegates to the same constructors used by the configured sub-agent toolset.
#[doc(hidden)]
pub fn subagent_async_tool_specs(agent: &str) -> Vec<harnx_toolset::ToolSpec> {
    vec![
        subagent_toolset::async_session::session_send_spec(agent, None),
        subagent_toolset::async_session::session_wait_spec(agent),
    ]
}

#[cfg(test)]
mod agent_patch_tests;
#[cfg(test)]
mod agent_skill_tests;
#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod experiment_patch_tests;
#[cfg(test)]
mod fenced_append_tests;
#[cfg(test)]
mod session_start_hook_tests;
#[cfg(test)]
mod session_watcher_tests;
#[cfg(test)]
mod subagent_attachment_tests;
#[cfg(test)]
mod subagent_partial_result_tests;
#[cfg(test)]
mod subagent_progress_async_tests;
#[cfg(test)]
mod subagent_progress_tests;
#[cfg(test)]
mod subagent_replay_tests;
#[cfg(test)]
mod subagent_tool_context_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod wind_up_tests;

// Re-export test-only items for integration tests
pub use agent_loop::derive_attention_seq;
pub(crate) use agent_loop::derive_pending_hitl_approvals;
pub(crate) use agent_loop::executable_user_message_id;
pub use agent_loop::{run_agent_loop_with_nats, run_agent_loop_with_nats_inner, RunAgentLoopArgs};
pub use backend::{FencedSessionLogSink, NatsSessionLogBackend};
pub use control::{
    control_subject, publish_control_command, request_control_command, ControlCommand,
};
pub use daemon::{
    new_remote_session_id, new_worker_id, notify_subject, publish_session_activate,
    publish_targeted_session_activate, resolve_worker_scope, run_worker_daemon,
    run_worker_daemon_with_shutdown, targeted_consumer_name, targeted_notify_subject,
    targeted_worker_ready_subject, validate_worker_id, worker_ready_subject, ActivationFaults,
    ActivationPause, BusyWaiterProbe, ControlListenerDropGate, DaemonRunOptions, LocalWorkerTarget,
    NatsConnectionSource, SessionActivate, SessionActivationRoute, WorkerActivationMode,
    WorkerDaemonConfig, WorkerShutdownDeadlineExceeded, WORKER_SHUTDOWN_TIMEOUT,
};
#[doc(hidden)]
pub use daemon_background::{
    configured_worker_services_for_test, start_local_tool_servers_for_test,
};
pub use daemon_runtime::MAX_ACTIVATION_DELIVERIES;
pub use diagnostics::diagnose_tool_servers;
pub use tool_supervisor::{ToolServerStartConfig, ToolServerSupervisor};

mod execution_control;
