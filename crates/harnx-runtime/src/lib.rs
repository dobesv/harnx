//! harnx-runtime — Config-aware runtime glue extracted from the `harnx`
//! crate (plan P46, β+ progressive peel). Holds the `Config`, `Session`,
//! `Agent`, `Input` runtime types plus the provider-client orchestration
//! (`call_chat_completions`, retry/fallback), dot-commands dispatch,
//! and the `ToolEvalContext` bridge to `harnx-engine`.
//!
//! Downstream front-end crates (`harnx-serve`,
//! `harnx-tui`) depend on this crate rather than on `harnx` directly.

#[macro_use]
extern crate log;

// Unit tests here run `python3` in-process, which needs the script VM's allocator.
#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: harnx_script::VmAllocator = harnx_script::VM_ALLOCATOR;

pub mod a2a_events;
pub mod access;
pub mod agent_loop;
pub mod async_session_log;
pub mod bash_inner;
pub mod bash_provider;
pub mod bootstrap;
pub mod client;
pub mod commands;
pub mod config;
pub mod config_check;
mod event_hook_operations;
pub mod event_hooks;
pub mod fault_injection;
mod file_lock;
mod handoff_result;
pub mod identity;
pub mod interaction_checkpoint;
pub mod interactions;
pub mod local_orchestrator;
pub mod manual_session_cleanup;
pub mod middleware;
pub mod nats_admin;
pub mod nats_attachments;
pub mod nats_event_sink;
pub mod nats_lease;
pub mod nats_local_server;
pub mod nats_metrics;
pub mod nats_session;
pub mod nats_session_log;
pub mod nats_session_metadata;
pub mod nats_tool_confirmation;
pub mod nats_tool_provider;
pub mod nats_worker;
pub mod observer_replay;
pub mod operator_tools;
pub mod remote_session_cleanup;
mod retained_output;
mod script_shape;
pub mod script_tool_provider;
pub mod script_usage;
pub use script_shape::ScriptShape;
pub mod cohort_stream_gc;
pub mod cohort_stream_orphans;
mod script_tools;
pub mod server_identity;
pub mod session_compact_tool;
pub mod session_follower;
pub mod session_history;
pub mod session_log_layout;
pub mod session_meta_tool;
pub mod session_notices;
pub mod session_stats;
pub mod session_stream_gc;
pub mod session_stream_orphans;
mod stream_request_timeouts;
#[cfg(test)]
mod structured_provider;
pub mod surfaces;
pub mod terminated_result;
#[cfg(test)]
mod test_environment;
pub mod test_utils;
pub mod timing_notice;
pub mod tool;
pub mod tool_context;
pub mod tool_loop_guard;
pub mod tool_output;
pub mod tool_registry_watch;
pub mod tool_reservation_client;
mod tool_selector;
pub mod users;
pub mod utils;
pub mod web_url;
mod worker_identity;

// Re-export session types for frontends
pub use nats_session::{
    replay_default_view_to_sink, replay_entries_to_sink, replay_entries_to_sink_with_decls,
    replay_transcript_view_to_sink, send_control_command, ApprovalRef, DurableTextEnqueue,
    FollowBoundary, FollowBoundaryOptions, HitlDecisionOutcome, HitlDecisionReceipt, NatsSession,
    NatsSessionConfig, NatsTurnResult, PendingHitlApproval, PromptProgress, RunTurnOptions,
    SessionLeaseWatchdog,
};
pub use nats_session_metadata::{SessionInitializer, SessionOverrides};
pub use nats_worker::{ControlCommand, SessionActivationRoute};
pub use terminated_result::{
    budget_terminal_message, compaction_limit_terminal_message, parse_budget_terminal,
    parse_compaction_limit_terminal, parse_timeout_terminal, parse_worker_terminal,
    synthesize_terminated_result, BudgetTerminal, CompactionLimitTerminal, InvocationBufferingSink,
    PublicProgress, SynthesizedResult, TerminationDetails, TerminationInputs, TerminationKind,
    TerminationUsage, TimeoutScope, TimeoutTerminal, WorkerTerminal,
    INVOCATION_TEXT_TAIL_CAP_BYTES, PUBLIC_REFERENCE_CAP,
};

pub use agent_loop::{
    continue_agent_loop_from_tool_round, run_agent_loop, run_agent_loop_with_local_handoff,
    AgentCallFn, AgentLoopContext, LoopResult, OnTextResponseFn, OnToolRoundFn, PendingToolRound,
    ToolApprovalDecision,
};

pub use tool::{ConfirmToolUseFn, ToolUseConfirmation};

#[cfg(test)]
#[path = "../tests/it/common/mod.rs"]
mod nats_test_common;
